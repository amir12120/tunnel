//! Own WebSocket (RFC 6455) transport layer for the tunnel.
//!
//! The tunnel carries its own length-prefixed frames. This module only moves
//! bytes: every `poll_write` becomes one binary WebSocket frame and the
//! payload of incoming binary frames is handed back as a byte stream. Text
//! frames are skipped. No external WebSocket library is used.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

const MAX_FRAME: usize = 256 * 1024;
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

pub const OP_TEXT: u8 = 0x1;
pub const OP_BINARY: u8 = 0x2;
pub const OP_CLOSE: u8 = 0x8;
pub const OP_PING: u8 = 0x9;
pub const OP_PONG: u8 = 0xA;

/// Any stream that can carry the tunnel after the transport wraps it.
pub trait AsyncStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncStream for T {}
pub type BoxStream = Box<dyn AsyncStream>;

#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Client,
    Server,
}

// ------------------------------------------------------------------ SHA-1
/// Minimal SHA-1, only used for the WebSocket handshake key.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub fn accept_key(key: &str) -> String {
    use base64::Engine as _;
    let mut input = key.trim().as_bytes().to_vec();
    input.extend_from_slice(WS_GUID.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(sha1(&input))
}

pub const WS_PATH: &str = "/tunnel";

/// Client handshake: send the HTTP upgrade and check the answer.
pub async fn client_handshake<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    host: &str,
) -> io::Result<()> {
    let raw: [u8; 16] = rand::random();
    use base64::Engine as _;
    let key = base64::engine::general_purpose::STANDARD.encode(raw);
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n\r\n",
        WS_PATH, host, key
    );
    stream.write_all(request.as_bytes()).await?;
    stream.flush().await?;

    let mut head = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        let n = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            stream.read(&mut byte),
        )
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "websocket handshake timeout"))??;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "server closed during websocket handshake",
            ));
        }
        head.push(byte[0]);
        if head.len() > 8192 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "websocket answer too long"));
        }
        if head.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&head).to_string();
    let status = text.lines().next().unwrap_or("");
    if !status.contains(" 101 ") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("websocket upgrade refused: {}", status.trim()),
        ));
    }
    let expected = accept_key(&key);
    let mut got = String::new();
    for line in text.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("sec-websocket-accept") {
                got = value.trim().to_string();
            }
        }
    }
    if got != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "websocket accept key mismatch",
        ));
    }
    Ok(())
}

/// Server side of the upgrade. `first_line` must already be read from the
/// connection. Writes the 101 answer.
pub async fn server_handshake<S: AsyncWrite + Unpin>(
    stream: &mut S,
    first_line: &str,
    headers: &str,
) -> io::Result<()> {
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    if method != "GET" || !target.starts_with(WS_PATH) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a websocket request"));
    }
    let mut key = String::new();
    let mut upgrade = false;
    for line in headers.lines() {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim();
            if name.eq_ignore_ascii_case("sec-websocket-key") {
                key = value.trim().to_string();
            } else if name.eq_ignore_ascii_case("upgrade")
                && value.trim().eq_ignore_ascii_case("websocket")
            {
                upgrade = true;
            }
        }
    }
    if key.is_empty() || !upgrade {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "incomplete websocket request"));
    }
    let answer = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        accept_key(&key)
    );
    stream.write_all(answer.as_bytes()).await?;
    stream.flush().await
}

// ---------------------------------------------------------------- framing
fn encode_frame(opcode: u8, payload: &[u8], mask: Option<[u8; 4]>) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | (opcode & 0x0F));
    let mask_bit = if mask.is_some() { 0x80 } else { 0 };
    let len = payload.len();
    if len < 126 {
        out.push(mask_bit | len as u8);
    } else if len <= 0xFFFF {
        out.push(mask_bit | 126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(mask_bit | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    match mask {
        Some(key) => {
            out.extend_from_slice(&key);
            out.extend(payload.iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
        }
        None => out.extend_from_slice(payload),
    }
    out
}

struct InFrame {
    opcode: u8,
    data: Vec<u8>,
    filled: usize,
    mask: Option<[u8; 4]>,
    pos: usize,
    complete: bool,
}

/// Byte stream over WebSocket binary frames. Use `tokio::io::split` to get
/// separate read and write halves.
pub struct WsStream<S> {
    inner: S,
    role: Role,
    eof: bool,
    // read state
    hdr: [u8; 14],
    hdr_len: usize,
    hdr_need: usize,
    frame: Option<InFrame>,
    // write state
    out: Vec<u8>,
    out_pos: usize,
    pong: Vec<u8>,
    pong_pos: usize,
}

impl<S> WsStream<S> {
    pub fn new(inner: S, role: Role) -> Self {
        WsStream {
            inner,
            role,
            eof: false,
            hdr: [0u8; 14],
            hdr_len: 0,
            hdr_need: 2,
            frame: None,
            out: Vec::new(),
            out_pos: 0,
            pong: Vec::new(),
            pong_pos: 0,
        }
    }

    fn mask_out(&self) -> Option<[u8; 4]> {
        match self.role {
            Role::Client => Some(rand::random::<[u8; 4]>()),
            Role::Server => None,
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> WsStream<S> {
    /// Write pending pong bytes into the inner stream (non-blocking).
    fn poll_flush_pong(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.pong_pos < self.pong.len() {
            let data = self.pong[self.pong_pos..].to_vec();
            match Pin::new(&mut self.inner).poll_write(cx, &data) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Ready(Ok(0)) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "websocket write zero",
                    )))
                }
                Poll::Ready(Ok(n)) => self.pong_pos += n,
            }
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for WsStream<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let start_filled = buf.filled().len();
        loop {
            if this.eof {
                return Poll::Ready(Ok(()));
            }
            // Deliver the payload of a complete data frame.
            if let Some(frame) = this.frame.as_mut() {
                if frame.complete {
                    if frame.pos < frame.data.len() {
                        if buf.remaining() == 0 {
                            return Poll::Ready(Ok(()));
                        }
                        let take = buf.remaining().min(frame.data.len() - frame.pos);
                        let start = frame.pos;
                        buf.put_slice(&frame.data[start..start + take]);
                        frame.pos += take;
                        if frame.pos >= frame.data.len() {
                            this.frame = None;
                        }
                        if buf.remaining() == 0 {
                            return Poll::Ready(Ok(()));
                        }
                        continue;
                    }
                    this.frame = None;
                    continue;
                }
                // An incomplete frame keeps reading its payload below.
            }
            // Fill an in-progress frame payload.
            let hdr_len = this.hdr_len;
            let hdr_need = this.hdr_need;
            if this.frame.is_none() && hdr_len < hdr_need {
                let mut tmp = [0u8; 14];
                let mut rb = ReadBuf::new(&mut tmp[..hdr_need - hdr_len]);
                match Pin::new(&mut this.inner).poll_read(cx, &mut rb) {
                    Poll::Pending => {
                        return if buf.filled().len() > start_filled {
                            Poll::Ready(Ok(()))
                        } else {
                            Poll::Pending
                        }
                    }
                    Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                    Poll::Ready(Ok(())) => {
                        let got = rb.filled().len();
                        if got == 0 {
                            this.eof = true;
                            return Poll::Ready(Ok(()));
                        }
                        let start = this.hdr_len;
                        this.hdr[start..start + got].copy_from_slice(&tmp[..got]);
                        this.hdr_len += got;
                    }
                }
                if this.hdr_len < this.hdr_need {
                    continue;
                }
                // Try to parse the header.
                let masked = this.hdr[1] & 0x80 != 0;
                let mut len = (this.hdr[1] & 0x7F) as usize;
                let mut offset = 2;
                if len == 126 {
                    if this.hdr_len < 4 {
                        this.hdr_need = 4;
                        continue;
                    }
                    len = u16::from_be_bytes([this.hdr[2], this.hdr[3]]) as usize;
                    offset = 4;
                } else if len == 127 {
                    if this.hdr_len < 10 {
                        this.hdr_need = 10;
                        continue;
                    }
                    let mut bytes = [0u8; 8];
                    bytes.copy_from_slice(&this.hdr[2..10]);
                    let big = u64::from_be_bytes(bytes);
                    if big > MAX_FRAME as u64 {
                        this.eof = true;
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "websocket frame too large",
                        )));
                    }
                    len = big as usize;
                    offset = 10;
                }
                if len > MAX_FRAME {
                    this.eof = true;
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "websocket frame too large",
                    )));
                }
                let mut mask = None;
                if masked {
                    if this.hdr_len < offset + 4 {
                        this.hdr_need = offset + 4;
                        continue;
                    }
                    let mut key = [0u8; 4];
                    key.copy_from_slice(&this.hdr[offset..offset + 4]);
                    mask = Some(key);
                }
                let opcode = this.hdr[0] & 0x0F;
                this.hdr_len = 0;
                this.hdr_need = 2;
                this.frame = Some(InFrame {
                    opcode,
                    data: vec![0u8; len],
                    filled: 0,
                    mask,
                    pos: 0,
                    complete: false,
                });
                if len == 0 {
                    // Fall through to completion handling below.
                }
            }
            // Read payload bytes of the current frame.
            if let Some(frame) = this.frame.as_mut() {
                if frame.filled < frame.data.len() {
                    let mut rb = ReadBuf::new(&mut frame.data[frame.filled..]);
                    match Pin::new(&mut this.inner).poll_read(cx, &mut rb) {
                        Poll::Pending => {
                            return if buf.filled().len() > start_filled {
                                Poll::Ready(Ok(()))
                            } else {
                                Poll::Pending
                            }
                        }
                        Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                        Poll::Ready(Ok(())) => {
                            let got = rb.filled().len();
                            if got == 0 {
                                this.eof = true;
                                return Poll::Ready(Ok(()));
                            }
                            frame.filled += got;
                        }
                    }
                    if frame.filled < frame.data.len() {
                        continue;
                    }
                }
                // Frame is complete: unmask and handle control frames.
                let opcode = frame.opcode;
                if let Some(key) = frame.mask {
                    for (i, b) in frame.data.iter_mut().enumerate() {
                        *b ^= key[i % 4];
                    }
                }
                frame.mask = None;
                frame.complete = true;
                if opcode == OP_CLOSE {
                    this.frame = None;
                    this.eof = true;
                    return Poll::Ready(Ok(()));
                }
                if opcode == OP_PING || opcode == OP_PONG {
                    if opcode == OP_PING && this.pong_pos >= this.pong.len() {
                        let payload = this.frame.as_ref().map(|f| f.data.clone()).unwrap_or_default();
                        this.pong = encode_frame(OP_PONG, &payload, this.mask_out());
                        this.pong_pos = 0;
                        let _ = this.poll_flush_pong(cx);
                    }
                    this.frame = None;
                    continue;
                }
                if opcode == OP_TEXT {
                    // Text frames are not used by the tunnel; skip them.
                    this.frame = None;
                    continue;
                }
                // Binary frame: deliver in the next loop iteration.
                continue;
            }
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for WsStream<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        while this.out_pos < this.out.len() {
            let data = this.out[this.out_pos..].to_vec();
            match Pin::new(&mut this.inner).poll_write(cx, &data) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Ready(Ok(0)) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "websocket write zero",
                    )))
                }
                Poll::Ready(Ok(n)) => this.out_pos += n,
            }
        }
        if this.pong_pos < this.pong.len() {
            let _ = this.poll_flush_pong(cx);
        }
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        this.out = encode_frame(OP_BINARY, buf, this.mask_out());
        this.out_pos = 0;
        while this.out_pos < this.out.len() {
            let data = this.out[this.out_pos..].to_vec();
            match Pin::new(&mut this.inner).poll_write(cx, &data) {
                Poll::Pending => break,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Ready(Ok(0)) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "websocket write zero",
                    )))
                }
                Poll::Ready(Ok(n)) => this.out_pos += n,
            }
        }
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        while this.out_pos < this.out.len() {
            let data = this.out[this.out_pos..].to_vec();
            match Pin::new(&mut this.inner).poll_write(cx, &data) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Ready(Ok(0)) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "websocket write zero",
                    )))
                }
                Poll::Ready(Ok(n)) => this.out_pos += n,
            }
        }
        if this.pong_pos < this.pong.len() {
            match this.poll_flush_pong(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Ready(Ok(())) => {}
            }
        }
        Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.out_pos >= this.out.len() {
            this.out = encode_frame(OP_CLOSE, &[], this.mask_out());
            this.out_pos = 0;
        }
        while this.out_pos < this.out.len() {
            let data = this.out[this.out_pos..].to_vec();
            match Pin::new(&mut this.inner).poll_write(cx, &data) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(_)) => break,
                Poll::Ready(Ok(0)) => break,
                Poll::Ready(Ok(n)) => this.out_pos += n,
            }
        }
        Pin::new(&mut this.inner).poll_shutdown(cx)
    }
}

/// Read the HTTP header lines after the first request line.
pub async fn read_request_headers<S: AsyncRead + Unpin>(stream: &mut S) -> io::Result<String> {
    let mut headers = String::new();
    loop {
        let line = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            crate::protocol::read_line_raw(stream, 4096),
        )
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "websocket header timeout"))??;
        match line {
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "closed in websocket headers",
                ))
            }
            Some(line) if line.is_empty() => break,
            Some(line) => {
                headers.push_str(&line);
                headers.push('\n');
                if headers.len() > 8192 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "websocket headers too long",
                    ));
                }
            }
        }
    }
    Ok(headers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_known_vectors() {
        let hex = |bytes: [u8; 20]| bytes.iter().map(|b| format!("{:02x}", b)).collect::<String>();
        assert_eq!(hex(sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(hex(sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn accept_key_rfc_example() {
        assert_eq!(accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[tokio::test]
    async fn ws_stream_moves_bytes_both_ways() {
        let (client, server) = tokio::io::duplex(8192);
        let mut client = WsStream::new(client, Role::Client);
        let mut server = WsStream::new(server, Role::Server);
        let payload = vec![7u8; 40000];
        let p2 = payload.clone();
        let task = tokio::spawn(async move {
            client.write_all(&p2).await.unwrap();
            client.flush().await.unwrap();
            let mut back = vec![0u8; p2.len()];
            client.read_exact(&mut back).await.unwrap();
            assert_eq!(back, p2);
        });
        let mut got = vec![0u8; payload.len()];
        server.read_exact(&mut got).await.unwrap();
        assert_eq!(got, payload);
        server.write_all(&got).await.unwrap();
        server.flush().await.unwrap();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn ws_stream_skips_ping_and_reads_binary() {
        let (mut raw, server) = tokio::io::duplex(8192);
        let mut server_side = WsStream::new(server, Role::Server);
        // A masked ping frame, then a masked binary frame with the same bytes.
        raw.write_all(&encode_frame(OP_PING, b"hi", Some([1, 2, 3, 4])))
            .await
            .unwrap();
        raw.write_all(&encode_frame(OP_BINARY, b"hello", Some([9, 8, 7, 6])))
            .await
            .unwrap();
        raw.flush().await.unwrap();
        let mut got = [0u8; 5];
        server_side.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"hello");
    }

    #[tokio::test]
    async fn handshake_client_and_server_agree() {
        let (client, server) = tokio::io::duplex(4096);
        let server_task = tokio::spawn(async move {
            let mut server = server;
            let first = crate::protocol::read_line_raw(&mut server, 4096)
                .await
                .unwrap()
                .unwrap();
            let headers = read_request_headers(&mut server).await.unwrap();
            server_handshake(&mut server, &first, &headers).await.unwrap();
        });
        let mut client = client;
        client_handshake(&mut client, "example").await.unwrap();
        server_task.await.unwrap();
    }
}
