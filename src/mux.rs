//! Multiplexed transport: TCP (and WebSocket) connections between the two
//! servers carry every TCP stream and every UDP session as frames.
//!
//! A relay may keep several such connections open (`pool`); the entry server
//! picks the least loaded one for each new stream.
//!
//! Frame layout (big-endian):
//!   [kind: u8][stream: u32][len: u32][payload: len bytes]
//!
//! Flow control: every stream has a byte window (`STREAM_WINDOW`). A sender
//! reserves bytes before it queues a DATA frame; the receiver gives the bytes
//! back with a WINDOW frame after it wrote them to the local socket or sent
//! the UDP datagram. The send window also bounds the bytes waiting in the
//! per-stream event queue, so slow sockets push back on the senders instead
//! of growing memory.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, Notify};

pub const HEADER: usize = 9;
pub const MAX_PAYLOAD: usize = 65535;
/// Size of one TCP chunk in a DATA frame.
pub const TCP_CHUNK: usize = 32 * 1024;
/// Initial credit in bytes for each stream or UDP session, in each direction.
pub const STREAM_WINDOW: u32 = 4 << 20;
/// Bound of the frame queue to the writer task (frames).
pub const WRITE_QUEUE: usize = 128;
/// Largest number of queued frame bytes written with one write call.
const WRITE_BATCH: usize = 128 * 1024;
pub const HEARTBEAT: Duration = Duration::from_secs(10);
pub const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(35);

pub mod kind {
    pub const REGISTER: u8 = 1;
    pub const REGISTERED: u8 = 2;
    pub const REGISTER_END: u8 = 3;
    pub const OPEN: u8 = 4;
    pub const DATA: u8 = 5;
    pub const WINDOW: u8 = 6;
    pub const FIN: u8 = 7;
    pub const RESET: u8 = 8;
    pub const PING: u8 = 9;
    pub const PONG: u8 = 10;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: u8,
    pub stream: u32,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn control(kind: u8, payload: Vec<u8>) -> Frame {
        Frame { kind, stream: 0, payload }
    }

    pub fn open(stream: u32, payload: Vec<u8>) -> Frame {
        Frame { kind: kind::OPEN, stream, payload }
    }

    pub fn data(stream: u32, payload: Vec<u8>) -> Frame {
        Frame { kind: kind::DATA, stream, payload }
    }

    pub fn window(stream: u32, bytes: u32) -> Frame {
        Frame { kind: kind::WINDOW, stream, payload: bytes.to_be_bytes().to_vec() }
    }

    pub fn fin(stream: u32) -> Frame {
        Frame { kind: kind::FIN, stream, payload: Vec::new() }
    }

    pub fn reset(stream: u32) -> Frame {
        Frame { kind: kind::RESET, stream, payload: Vec::new() }
    }

    pub fn ping() -> Frame {
        Frame { kind: kind::PING, stream: 0, payload: Vec::new() }
    }

    pub fn pong() -> Frame {
        Frame { kind: kind::PONG, stream: 0, payload: Vec::new() }
    }

    pub fn window_bytes(&self) -> Option<u32> {
        if self.payload.len() != 4 {
            return None;
        }
        Some(u32::from_be_bytes([
            self.payload[0],
            self.payload[1],
            self.payload[2],
            self.payload[3],
        ]))
    }
}

/// Append one encoded frame to a buffer.
fn append_frame(buf: &mut Vec<u8>, frame: &Frame) {
    buf.reserve(HEADER + frame.payload.len());
    buf.push(frame.kind);
    buf.extend_from_slice(&frame.stream.to_be_bytes());
    buf.extend_from_slice(&(frame.payload.len() as u32).to_be_bytes());
    buf.extend_from_slice(&frame.payload);
}

#[cfg(test)]
pub async fn write_frame<W: AsyncWrite + Unpin + ?Sized>(writer: &mut W, frame: &Frame) -> io::Result<()> {
    if frame.payload.len() > MAX_PAYLOAD {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame payload too large"));
    }
    let mut buf = Vec::with_capacity(HEADER + frame.payload.len());
    append_frame(&mut buf, frame);
    writer.write_all(&buf).await?;
    writer.flush().await
}

/// Read one frame. `Ok(None)` means the stream ended between frames.
pub async fn read_frame<R: AsyncRead + Unpin + ?Sized>(reader: &mut R) -> io::Result<Option<Frame>> {
    let mut header = [0u8; HEADER];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let kind = header[0];
    let stream = u32::from_be_bytes([header[1], header[2], header[3], header[4]]);
    let len = u32::from_be_bytes([header[5], header[6], header[7], header[8]]) as usize;
    if len > MAX_PAYLOAD {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame payload too large"));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut payload).await?;
    }
    Ok(Some(Frame { kind, stream, payload }))
}

pub fn buffered<R: AsyncRead + Unpin>(stream: R) -> BufReader<R> {
    BufReader::with_capacity(64 * 1024, stream)
}

/// Cloneable handle to the writer task of one connection.
#[derive(Clone)]
pub struct FrameSender {
    tx: mpsc::Sender<Frame>,
    closed: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

/// Start the writer task. It sends a PING when nothing else was written for
/// `HEARTBEAT`, and marks the connection closed when writing fails.
///
/// Frames that are already waiting in the queue are written together with one
/// write call (up to `WRITE_BATCH` bytes). This is the write buffer: it lowers
/// the number of system calls and, on WebSocket, the number of small frames.
pub fn spawn_writer<W: AsyncWrite + Unpin + Send + 'static>(mut writer: W) -> (FrameSender, tokio::task::JoinHandle<()>) {
    let (tx, mut rx) = mpsc::channel::<Frame>(WRITE_QUEUE);
    let closed = Arc::new(AtomicBool::new(false));
    let notify = Arc::new(Notify::new());
    let sender = FrameSender { tx, closed: closed.clone(), notify: notify.clone() };
    let handle = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(HEARTBEAT);
        ticker.tick().await;
        // Reused for every batch, so steady traffic does not allocate.
        let mut batch: Vec<u8> = Vec::with_capacity(WRITE_BATCH);
        let mut pending: Option<Frame> = None;
        loop {
            let frame = match pending.take() {
                Some(frame) => frame,
                None => tokio::select! {
                    received = rx.recv() => match received {
                        Some(frame) => frame,
                        None => break,
                    },
                    _ = ticker.tick() => Frame::ping(),
                    _ = notify.notified() => break,
                },
            };
            batch.clear();
            let mut current = Some(frame);
            let mut disconnected = false;
            while let Some(frame) = current.take() {
                if frame.payload.len() > MAX_PAYLOAD {
                    disconnected = true;
                    break;
                }
                let size = HEADER + frame.payload.len();
                if !batch.is_empty() && batch.len() + size > WRITE_BATCH {
                    // Write the full batch first, then this frame.
                    pending = Some(frame);
                    break;
                }
                append_frame(&mut batch, &frame);
                match rx.try_recv() {
                    Ok(next) => current = Some(next),
                    Err(mpsc::error::TryRecvError::Empty) => break,
                    Err(mpsc::error::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            if batch.is_empty() {
                if disconnected {
                    break;
                }
                continue;
            }
            let written = async {
                writer.write_all(&batch).await?;
                writer.flush().await
            }
            .await;
            if written.is_err() {
                break;
            }
            if disconnected || closed.load(Ordering::SeqCst) {
                break;
            }
        }
        closed.store(true, Ordering::SeqCst);
        notify.notify_waiters();
        let _ = writer.shutdown().await;
    });
    (sender, handle)
}

impl FrameSender {
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// True when the writer queue is full (backpressure on this connection).
    pub fn is_full(&self) -> bool {
        self.tx.capacity() == 0
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.notify.notify_one();
    }

    /// Queue one frame. Waits when the queue is full (backpressure).
    pub async fn send(&self, frame: Frame) -> bool {
        if self.is_closed() {
            return false;
        }
        match self.tx.send(frame).await {
            Ok(()) => true,
            Err(_) => {
                self.close();
                false
            }
        }
    }

    pub fn try_send(&self, frame: Frame) -> bool {
        if self.is_closed() {
            return false;
        }
        self.tx.try_send(frame).is_ok()
    }
}

/// Byte credit for one direction of one stream (or UDP session).
pub struct Window {
    available: AtomicU32,
    notify: Notify,
    closed: AtomicBool,
}

pub const MAX_WINDOW: u32 = 64 << 20;

impl Window {
    pub fn new(bytes: u32) -> Arc<Window> {
        Arc::new(Window {
            available: AtomicU32::new(bytes),
            notify: Notify::new(),
            closed: AtomicBool::new(false),
        })
    }

    /// Wait until `bytes` of credit are available, then take them.
    /// A zero-length UDP datagram needs no credit.
    pub async fn reserve(&self, bytes: usize) -> bool {
        let need = bytes as u32;
        if bytes == 0 {
            return !self.closed.load(Ordering::SeqCst);
        }
        if bytes > MAX_PAYLOAD {
            return false;
        }
        loop {
            if self.closed.load(Ordering::SeqCst) {
                return false;
            }
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let current = self.available.load(Ordering::Acquire);
            if current >= need {
                if self
                    .available
                    .compare_exchange(current, current - need, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    return true;
                }
                continue;
            }
            notified.await;
        }
    }

    pub fn add(&self, bytes: u32) {
        let _ = self.available.try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
            Some(cur.saturating_add(bytes).min(MAX_WINDOW))
        });
        self.notify.notify_waiters();
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
}

#[derive(Debug)]
pub enum StreamEvent {
    Data(Vec<u8>),
    /// The remote side closed its write direction (half close).
    Fin,
    /// The stream is aborted (error, unknown stream, timeout).
    Reset,
}

/// One stream inside one connection.
pub struct StreamCtx {
    /// Unbounded on purpose: the send window bounds the bytes in flight
    /// (STREAM_WINDOW per stream), so this queue is bounded by that window.
    /// The connection reader must never wait on one stream, or it could stop
    /// reading WINDOW frames for the other direction.
    pub events_tx: mpsc::UnboundedSender<StreamEvent>,
    pub window: Arc<Window>,
}

#[derive(Default)]
pub struct StreamMap {
    inner: Mutex<HashMap<u32, Arc<StreamCtx>>>,
}

impl StreamMap {
    fn get(&self, id: u32) -> Option<Arc<StreamCtx>> {
        self.inner.lock().unwrap().get(&id).cloned()
    }

    fn insert(&self, id: u32, ctx: Arc<StreamCtx>) {
        self.inner.lock().unwrap().insert(id, ctx);
    }

    fn remove(&self, id: u32) {
        self.inner.lock().unwrap().remove(&id);
    }

    fn len(&self) -> usize {
        self.inner.lock().unwrap().len()
    }

    fn close_all(&self) {
        let mut map = self.inner.lock().unwrap();
        for ctx in map.values() {
            ctx.window.close();
        }
        map.clear();
    }
}

/// One multiplexed connection and its stream table.
pub struct MuxSession {
    pub id: u64,
    pub sender: FrameSender,
    streams: StreamMap,
}

impl MuxSession {
    pub fn new(id: u64, sender: FrameSender) -> Arc<MuxSession> {
        Arc::new(MuxSession { id, sender, streams: StreamMap::default() })
    }

    /// Register a stream with a new receive queue and a fresh send window.
    pub fn bind(&self, id: u32, events_tx: mpsc::UnboundedSender<StreamEvent>) -> Arc<StreamCtx> {
        let ctx = Arc::new(StreamCtx { events_tx, window: Window::new(STREAM_WINDOW) });
        self.streams.insert(id, ctx.clone());
        ctx
    }

    pub fn ctx(&self, id: u32) -> Option<Arc<StreamCtx>> {
        self.streams.get(id)
    }

    pub fn remove(&self, id: u32) {
        if let Some(ctx) = self.streams.get(id) {
            ctx.window.close();
        }
        self.streams.remove(id);
    }

    pub fn stream_count(&self) -> usize {
        self.streams.len()
    }

    /// Send one DATA frame (one TCP chunk or one UDP datagram) after taking
    /// the same number of bytes from the send window.
    pub async fn send_data(&self, id: u32, data: Vec<u8>) -> bool {
        let Some(ctx) = self.ctx(id) else {
            return false;
        };
        if data.len() > MAX_PAYLOAD {
            return false;
        }
        if !ctx.window.reserve(data.len()).await {
            return false;
        }
        self.sender.send(Frame::data(id, data)).await
    }

    /// Give credit back to the remote sender after consuming data.
    pub async fn credit(&self, id: u32, bytes: usize) {
        if bytes == 0 || self.ctx(id).is_none() {
            return;
        }
        let _ = self.sender.send(Frame::window(id, bytes as u32)).await;
    }

    pub fn close(&self) {
        self.sender.close();
        self.streams.close_all();
    }
}

/// Bridge one local TCP socket and one mux stream.
///
/// * local read -> DATA frames (reserving window credit)
/// * DATA frames -> local write, then WINDOW credit back
/// * local EOF -> FIN; remote FIN -> shutdown of the local write half
/// * RESET or an I/O error -> RESET frame and stop
pub async fn bridge_tcp(
    socket: TcpStream,
    session: Arc<MuxSession>,
    id: u32,
    mut events: mpsc::UnboundedReceiver<StreamEvent>,
) {
    let _ = socket.set_nodelay(true);
    let (mut reader, mut writer) = socket.into_split();
    let mut buf = vec![0u8; TCP_CHUNK];
    // The two directions run as separate futures. Waiting for window credit
    // on the send side must not stop this task from writing received DATA to
    // the local socket, and a slow local write must not stop the read side.
    let read_side = async {
        loop {
            match reader.read(&mut buf).await {
                Ok(0) => {
                    let _ = session.sender.send(Frame::fin(id)).await;
                    return Ok::<(), ()>(());
                }
                Ok(n) => {
                    let data = buf[..n].to_vec();
                    if !session.send_data(id, data).await {
                        return Err(());
                    }
                }
                Err(_) => return Err(()),
            }
        }
    };
    let write_side = async {
        loop {
            match events.recv().await {
                Some(StreamEvent::Data(data)) => {
                    if writer.write_all(&data).await.is_err() {
                        return Err(());
                    }
                    session.credit(id, data.len()).await;
                }
                Some(StreamEvent::Fin) | None => {
                    let _ = writer.shutdown().await;
                    return Ok(());
                }
                Some(StreamEvent::Reset) => return Err(()),
            }
        }
    };
    tokio::pin!(read_side);
    tokio::pin!(write_side);
    let mut read_done = false;
    let mut write_done = false;
    let mut failed = false;
    while !(read_done && write_done) && !failed {
        tokio::select! {
            result = &mut read_side, if !read_done => {
                read_done = true;
                if result.is_err() {
                    failed = true;
                }
            }
            result = &mut write_side, if !write_done => {
                write_done = true;
                if result.is_err() {
                    failed = true;
                }
            }
        }
    }
    if failed {
        let _ = session.sender.try_send(Frame::reset(id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_roundtrip_on_a_stream() {
        let (mut a, mut b) = tokio::io::duplex(4096);
        let frames = vec![
            Frame::control(kind::REGISTER, b"{\"name\":\"x\"}".to_vec()),
            Frame::open(7, b"meta".to_vec()),
            Frame::data(7, vec![9u8; 1024]),
            Frame::window(7, 512),
            Frame::fin(7),
            Frame::reset(8),
            Frame::ping(),
            Frame::pong(),
        ];
        let to_send = frames.clone();
        let sender = tokio::spawn(async move {
            for frame in &to_send {
                write_frame(&mut a, frame).await.unwrap();
            }
            a.shutdown().await.unwrap();
        });
        let mut got = Vec::new();
        while let Some(frame) = read_frame(&mut b).await.unwrap() {
            got.push(frame);
        }
        sender.await.unwrap();
        assert_eq!(got, frames);
        assert_eq!(got[3].window_bytes(), Some(512));
        assert!(read_frame(&mut b).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn frame_header_is_nine_bytes_big_endian() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &Frame::data(0x01020304, vec![1, 2, 3])).await.unwrap();
        assert_eq!(buf.len(), HEADER + 3);
        assert_eq!(buf[0], kind::DATA);
        assert_eq!(&buf[1..5], &[1, 2, 3, 4]);
        assert_eq!(&buf[5..9], &[0, 0, 0, 3]);
        assert_eq!(&buf[9..], &[1, 2, 3]);
    }

    #[tokio::test]
    async fn window_reserves_waits_and_releases() {
        let window = Window::new(100);
        assert!(window.reserve(60).await);
        let w2 = window.clone();
        let waiter = tokio::spawn(async move { w2.reserve(60).await });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!waiter.is_finished());
        window.add(40);
        assert!(waiter.await.unwrap());
        // 100 - 60 - 60 + 40 = 20 bytes are left.
        window.add(10);
        assert!(window.reserve(30).await);
        let w3 = window.clone();
        let blocked = tokio::spawn(async move { w3.reserve(1).await });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!blocked.is_finished());
        blocked.abort();
    }

    #[tokio::test]
    async fn zero_length_datagram_needs_no_credit() {
        let window = Window::new(0);
        assert!(window.reserve(0).await);
        window.close();
        assert!(!window.reserve(0).await);
        // A zero-length frame is valid (empty UDP datagram).
        let (mut a, mut b) = tokio::io::duplex(256);
        write_frame(&mut a, &Frame::data(3, Vec::new())).await.unwrap();
        let frame = read_frame(&mut b).await.unwrap().unwrap();
        assert_eq!(frame.kind, kind::DATA);
        assert_eq!(frame.stream, 3);
        assert!(frame.payload.is_empty());
    }

    #[tokio::test]
    async fn window_close_wakes_waiters() {
        let window = Window::new(10);
        let w2 = window.clone();
        let waiter = tokio::spawn(async move { w2.reserve(50).await });
        tokio::time::sleep(Duration::from_millis(30)).await;
        window.close();
        assert!(!waiter.await.unwrap());
        assert!(!window.reserve(1).await);
    }

    #[tokio::test]
    async fn closed_sender_refuses_frames() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).await.unwrap();
        let (_server, _) = listener.accept().await.unwrap();
        let (_, writer) = client.into_split();
        let (sender, handle) = spawn_writer(writer);
        assert!(sender.send(Frame::ping()).await);
        sender.close();
        assert!(!sender.send(Frame::ping()).await);
        handle.abort();
    }

    #[tokio::test]
    async fn writer_batches_frames_and_keeps_order_under_backpressure() {
        let (mut a, b) = tokio::io::duplex(16 * 1024);
        let (sender, handle) = spawn_writer(b);
        let mut frames = Vec::new();
        for i in 0..200u32 {
            let size = match i % 4 {
                0 => 1,
                1 => 100,
                2 => 7000,
                _ => 20000,
            };
            frames.push(Frame::data(i + 1, vec![(i % 251) as u8; size]));
        }
        let to_send = frames.clone();
        let producer = tokio::spawn(async move {
            for frame in to_send {
                assert!(sender.send(frame).await);
            }
            // Dropping the last sender ends the writer after the queue drains.
        });
        let mut reader = buffered(&mut a);
        let mut got = Vec::new();
        loop {
            let next = tokio::time::timeout(Duration::from_secs(5), read_frame(&mut reader))
                .await
                .expect("writer stopped before all frames arrived")
                .unwrap();
            match next {
                Some(frame) => got.push(frame),
                None => break,
            }
        }
        producer.await.unwrap();
        handle.await.unwrap();
        assert_eq!(got.len(), frames.len());
        for (i, (a, b)) in got.iter().zip(frames.iter()).enumerate() {
            assert_eq!(a, b, "frame {} differs", i);
        }
    }

    #[tokio::test]
    async fn stream_window_holds_four_mib_and_chunk_fits_one_frame() {
        assert_eq!(STREAM_WINDOW, 4 * 1024 * 1024);
        assert!(TCP_CHUNK <= MAX_PAYLOAD);
        let window = Window::new(STREAM_WINDOW);
        // A full window of chunks fits without any WINDOW frame from the peer.
        let chunks = STREAM_WINDOW as usize / TCP_CHUNK;
        for _ in 0..chunks {
            assert!(window.reserve(TCP_CHUNK).await);
        }
        assert_eq!((STREAM_WINDOW as usize) - chunks * TCP_CHUNK, 0);
        let w2 = window.clone();
        let waiter = tokio::spawn(async move { w2.reserve(TCP_CHUNK).await });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!waiter.is_finished());
        window.add(TCP_CHUNK as u32);
        assert!(waiter.await.unwrap());
    }

    #[test]
    fn oversized_frame_is_rejected() {
        let frame = Frame::data(1, vec![0u8; MAX_PAYLOAD + 1]);
        let mut buf = Vec::new();
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        runtime.block_on(async {
            assert!(write_frame(&mut buf, &frame).await.is_err());
        });
    }
}
