//! Relay client (foreign panel server):
//!
//! * dials the Iran server on its IPv6 address (a pool of one or more
//!   multiplexed connections over TCP or WebSocket),
//! * registers every proxy (one per tunnel and protocol) and sends
//!   REGISTER_END with the full list on each connection,
//! * for every OPEN frame dials the local panel port and bridges that stream
//!   (TCP) or keeps a UDP session with the panel for that stream id,
//! * reconnects each connection by itself; UDP sessions stay alive for a
//!   short grace period so a quick reconnect keeps them.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio::time::timeout;

use crate::config::{Config, ProxyDef, MAX_POOL};
use crate::logger;
use crate::mux::{self, kind, Frame, MuxSession, StreamEvent};
use crate::protocol::{self, Control, OpenMeta, RegisterMeta, RegisteredReply, PROTOCOL_VERSION};
use crate::ws;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// UDP sessions stay bound to the panel this long after the connection drops.
const DISCONNECT_GRACE: Duration = Duration::from_secs(6);
const UDP_IDLE: Duration = Duration::from_secs(120);
const RECONNECT_DELAY: Duration = Duration::from_millis(1000);
/// After refused WebSocket handshakes the relay uses plain TCP with the same
/// pool for this long, then tries WebSocket again.
const WS_FALLBACK: Duration = Duration::from_secs(300);

struct RelayUdp {
    events_tx: mpsc::UnboundedSender<StreamEvent>,
}

pub struct RelayShared {
    pub version: String,
    pub entry: String,
    connected: AtomicBool,
    proxies: Vec<ProxyDef>,
    counters: Mutex<HashMap<String, (u64, u64)>>,
    session_seq: AtomicU64,
    sessions: Mutex<Vec<Arc<MuxSession>>>,
    udp: Mutex<HashMap<u32, RelayUdp>>,
    /// The entry server uses protocol v2 (old binary): one TCP connection.
    legacy: AtomicBool,
}

impl RelayShared {
    fn new(cfg: &Config, entry: SocketAddr) -> Arc<Self> {
        Arc::new(Self {
            version: env!("CARGO_PKG_VERSION").into(),
            entry: format!("[{}]:{}", entry.ip(), entry.port()),
            connected: AtomicBool::new(false),
            proxies: cfg.expected_proxies(),
            counters: Mutex::new(HashMap::new()),
            session_seq: AtomicU64::new(0),
            sessions: Mutex::new(Vec::new()),
            udp: Mutex::new(HashMap::new()),
            legacy: AtomicBool::new(false),
        })
    }

    fn live_sessions(&self) -> Vec<Arc<MuxSession>> {
        self.sessions.lock().unwrap().clone()
    }

    fn add_session(&self, session: Arc<MuxSession>) {
        self.sessions.lock().unwrap().push(session);
        self.connected.store(true, Ordering::SeqCst);
    }

    fn remove_session(&self, session: &Arc<MuxSession>) {
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|s| s.id != session.id);
        if sessions.is_empty() {
            self.connected.store(false, Ordering::SeqCst);
        }
    }

    /// The live connection on which stream `id` is bound, if any.
    fn session_with_stream(&self, id: u32) -> Option<Arc<MuxSession>> {
        for session in self.live_sessions() {
            if session.ctx(id).is_some() {
                return Some(session);
            }
        }
        None
    }

    fn next_session_id(&self) -> u64 {
        self.session_seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn bump(&self, name: &str, start: bool) {
        let mut counters = self.counters.lock().unwrap();
        let entry = counters.entry(name.to_string()).or_insert((0, 0));
        if start {
            entry.0 += 1;
            entry.1 += 1;
        } else {
            entry.0 = entry.0.saturating_sub(1);
        }
    }

    pub fn snapshot(&self) -> serde_json::Value {
        let connected = self.connected.load(Ordering::SeqCst);
        let counters = self.counters.lock().unwrap();
        serde_json::json!({
            "role": "foreign",
            "version": self.version,
            "connected": connected,
            "entry": self.entry,
            "sessions": self.sessions.lock().unwrap().len(),
            "udp_sessions": self.udp.lock().unwrap().len(),
            "proxies": self.proxies.iter().map(|p| {
                let (active, total) = counters.get(&p.name).copied().unwrap_or((0, 0));
                serde_json::json!({
                    "name": p.name,
                    "proto": p.proto,
                    "remote_port": p.remote_port,
                    "local_port": p.local_port,
                    "active": active,
                    "total": total,
                })
            }).collect::<Vec<_>>(),
        })
    }
}

pub async fn run_relay(cfg: Config) -> Result<(), BoxError> {
    let ip = crate::util::parse_ipv6(&cfg.foreign_addr, "Iran server IPv6 address")?;
    let entry = SocketAddr::new(IpAddr::V6(ip), cfg.tunnel_port);
    let shared = RelayShared::new(&cfg, entry);
    let admin_port = cfg.api_port();
    let admin_state = shared.clone();
    tokio::spawn(async move {
        if let Err(e) = crate::admin::serve(admin_port, Arc::new(move || admin_state.snapshot())).await
        {
            logger::warn(&format!(
                "relay: admin API on 127.0.0.1:{} is not available: {}",
                admin_port, e
            ));
        }
    });

    let transport = match cfg.transport.as_str() {
        "ws" => "ws",
        _ => "tcp",
    };
    let pool = cfg.pool.clamp(1, MAX_POOL);
    let pool_id = format!("{:016x}{:016x}", rand::random::<u64>(), rand::random::<u64>());
    logger::info(&format!(
        "relay: target {} over IPv6, {} proxies, transport {}, {} connection(s)",
        shared.entry,
        shared.proxies.len(),
        transport,
        pool
    ));

    let mut tasks = Vec::new();
    for index in 0..pool {
        let cfg = cfg.clone();
        let shared = shared.clone();
        let pool_id = pool_id.clone();
        tasks.push(tokio::spawn(async move {
            worker(cfg, entry, shared, pool_id, index, pool, transport).await;
        }));
    }
    for task in tasks {
        let _ = task.await;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn worker(
    cfg: Config,
    entry: SocketAddr,
    shared: Arc<RelayShared>,
    pool_id: String,
    index: u32,
    pool: u32,
    transport: &'static str,
) {
    let mut ws_refusals: u32 = 0;
    let mut tcp_until: Option<tokio::time::Instant> = None;
    loop {
        let legacy = shared.legacy.load(Ordering::SeqCst);
        if legacy && index > 0 {
            // The entry server is protocol v2: it supports one connection.
            tokio::time::sleep(Duration::from_secs(3)).await;
            continue;
        }
        let proto_req = if legacy { 2 } else { PROTOCOL_VERSION };
        let use_pool = if legacy { 1 } else { pool };
        if let Some(until) = tcp_until {
            if tokio::time::Instant::now() >= until {
                tcp_until = None;
                ws_refusals = 0;
            }
        }
        let tcp_fallback = tcp_until.is_some();
        // A protocol v2 entry has no WebSocket support: use one plain TCP
        // connection for that fallback. A refused WebSocket handshake on a v3
        // entry keeps the pool and only changes the transport to plain TCP.
        let active_transport = if legacy || tcp_fallback { "tcp" } else { transport };
        match connect_session(
            &cfg,
            entry,
            &shared,
            &pool_id,
            index,
            use_pool,
            active_transport,
            proto_req,
        )
        .await
        {
            Ok(()) => {
                ws_refusals = 0;
                logger::warn(&format!(
                    "relay: connection {}/{} closed; reconnecting",
                    index + 1,
                    use_pool
                ));
            }
            Err(e) => {
                let text = e.to_string();
                if !legacy && text.contains("incompatible protocol version") {
                    shared.legacy.store(true, Ordering::SeqCst);
                    logger::warn(
                        "relay: entry server is protocol v2; using one tcp connection",
                    );
                } else if !legacy && !tcp_fallback && active_transport == "ws" && ws_refused(&text) {
                    // A short network cut also closes the WebSocket handshake.
                    // Use plain TCP with the pool after several refusals in a
                    // row, then try WebSocket again.
                    ws_refusals += 1;
                    if ws_refusals >= 3 {
                        tcp_until = Some(tokio::time::Instant::now() + WS_FALLBACK);
                        ws_refusals = 0;
                        logger::warn(&format!(
                            "relay: websocket handshake failed 3 times; using tcp with the pool for {} minutes",
                            WS_FALLBACK.as_secs() / 60
                        ));
                    } else {
                        logger::warn(&format!(
                            "relay: connection {}/{} failed: {}; reconnecting",
                            index + 1,
                            use_pool,
                            e
                        ));
                    }
                } else {
                    ws_refusals = 0;
                    logger::warn(&format!(
                        "relay: connection {}/{} failed: {}; reconnecting",
                        index + 1,
                        use_pool,
                        e
                    ));
                }
            }
        }
        tokio::time::sleep(RECONNECT_DELAY).await;
    }
}

/// The entry closed or refused the WebSocket upgrade (this also happens while
/// the network is cut, or on an old protocol v2 entry without WebSocket).
fn ws_refused(text: &str) -> bool {
    text.contains("websocket") && !text.contains("timeout")
}

#[allow(clippy::too_many_arguments)]
async fn connect_session(
    cfg: &Config,
    entry: SocketAddr,
    shared: &Arc<RelayShared>,
    pool_id: &str,
    index: u32,
    pool: u32,
    transport: &str,
    proto_req: u32,
) -> Result<(), BoxError> {
    let tcp = timeout(Duration::from_secs(10), TcpStream::connect(entry))
        .await
        .map_err(|_| "connect timeout")??;
    let _ = tcp.set_nodelay(true);
    let host = format!("[{}]:{}", entry.ip(), entry.port());

    let mut stream: ws::BoxStream = Box::new(tcp);
    if transport == "ws" {
        timeout(Duration::from_secs(10), ws::client_handshake(&mut stream, &host))
            .await
            .map_err(|_| "websocket handshake timeout")??;
        stream = Box::new(ws::WsStream::new(stream, ws::Role::Client));
    }

    protocol::write_json_line(
        &mut stream,
        &Control::Hello {
            token: cfg.token.clone(),
            role: "relay".into(),
            version: shared.version.clone(),
            proto: proto_req,
            pool_id: pool_id.to_string(),
            index,
            pool,
            transport: transport.to_string(),
        },
    )
    .await?;

    let first = timeout(
        Duration::from_secs(10),
        protocol::read_line_raw(&mut stream, protocol::MAX_LINE),
    )
    .await
    .map_err(|_| "handshake timeout")??
    .ok_or("entry closed the connection")?;
    let accepted_proto = match serde_json::from_str::<Control>(&first)? {
        Control::Welcome { proto, features, .. } => {
            if proto < 2 || !features.iter().any(|f| f == "mux-v2") {
                return Err(format!(
                    "entry server uses protocol v{} (features: {}); it needs an update to protocol v{}",
                    proto,
                    features.join(", "),
                    PROTOCOL_VERSION
                )
                .into());
            }
            proto
        }
        Control::Error { error } => return Err(format!("entry refused: {}", error).into()),
        _ => return Err("unexpected answer from the entry server".into()),
    };

    let (read_half, write_half) = tokio::io::split(stream);
    let (sender, writer_task) = mux::spawn_writer(write_half);
    let mut reader = mux::buffered(read_half);
    let session = MuxSession::new(shared.next_session_id(), sender.clone());

    shared.add_session(session.clone());
    if index == 0 || pool <= 1 {
        logger::info(&format!(
            "relay: connected to entry {} (multiplexed, protocol v{}, transport {}, pool {}/{})",
            shared.entry, accepted_proto, transport, index + 1, pool
        ));
    }

    for proxy in &shared.proxies {
        let meta = RegisterMeta {
            name: proxy.name.clone(),
            proto: proxy.proto.to_string(),
            local_port: proxy.local_port,
            remote_port: proxy.remote_port,
        };
        let payload = serde_json::to_vec(&meta).unwrap_or_default();
        if !session.sender.send(Frame::control(kind::REGISTER, payload)).await {
            break;
        }
    }
    let _ = session.sender.send(Frame::control(kind::REGISTER_END, Vec::new())).await;

    let result: Result<(), BoxError> = async {
        loop {
            let next = timeout(mux::HEARTBEAT_TIMEOUT, mux::read_frame(&mut reader)).await;
            let frame = match next {
                Ok(Ok(Some(frame))) => frame,
                Ok(Ok(None)) => break,
                Ok(Err(e)) => return Err(e.into()),
                Err(_) => return Err("tunnel connection timed out".into()),
            };
            match frame.kind {
                kind::PING => {
                    session.sender.try_send(Frame::pong());
                }
                kind::OPEN => {
                    let meta: OpenMeta = match serde_json::from_slice(&frame.payload) {
                        Ok(value) => value,
                        Err(e) => {
                            logger::warn(&format!("relay: bad OPEN for stream {}: {}", frame.stream, e));
                            session.sender.try_send(Frame::reset(frame.stream));
                            continue;
                        }
                    };
                    open_stream(session.clone(), shared.clone(), frame.stream, meta);
                }
                kind::DATA => {
                    let delivered = match session.ctx(frame.stream) {
                        Some(ctx) => ctx.events_tx.send(StreamEvent::Data(frame.payload)).is_ok(),
                        None => false,
                    };
                    if !delivered {
                        session.sender.try_send(Frame::reset(frame.stream));
                    }
                }
                kind::WINDOW => {
                    if let (Some(ctx), Some(bytes)) =
                        (session.ctx(frame.stream), frame.window_bytes())
                    {
                        ctx.window.add(bytes);
                    }
                }
                kind::FIN => {
                    if let Some(ctx) = session.ctx(frame.stream) {
                        let _ = ctx.events_tx.send(StreamEvent::Fin);
                    }
                }
                kind::RESET => {
                    if let Some(ctx) = session.ctx(frame.stream) {
                        let _ = ctx.events_tx.send(StreamEvent::Reset);
                        session.remove(frame.stream);
                    }
                }
                kind::REGISTERED => {
                    if index == 0 {
                        if let Ok(reply) = serde_json::from_slice::<RegisteredReply>(&frame.payload) {
                            if reply.ok {
                                logger::info(&format!("relay: proxy {} is registered", reply.name));
                            } else {
                                logger::warn(&format!(
                                    "relay: entry could not open the public port for {}",
                                    reply.name
                                ));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
    .await;

    shared.remove_session(&session);
    session.close();
    writer_task.abort();

    if shared.live_sessions().is_empty() {
        let shared_grace = shared.clone();
        tokio::spawn(async move {
            tokio::time::sleep(DISCONNECT_GRACE).await;
            if shared_grace.live_sessions().is_empty() {
                let count = {
                    let mut map = shared_grace.udp.lock().unwrap();
                    let count = map.len();
                    map.clear();
                    count
                };
                if count > 0 {
                    logger::info(&format!(
                        "relay: {} UDP session(s) closed after the grace period",
                        count
                    ));
                }
            }
        });
    }

    result
}

/// Handle one OPEN frame. Runs synchronously inside the reader loop, so the
/// stream table is ready before the next DATA frame is read.
fn open_stream(session: Arc<MuxSession>, shared: Arc<RelayShared>, id: u32, meta: OpenMeta) {
    let existing_udp = shared.udp.lock().unwrap().get(&id).map(|u| u.events_tx.clone());
    match meta.kind.as_str() {
        "tcp" => {
            let (events_tx, events_rx) = mpsc::unbounded_channel::<StreamEvent>();
            session.bind(id, events_tx);
            tokio::spawn(relay_tcp_task(session, shared, id, meta, events_rx));
        }
        "udp" => {
            if let Some(tx) = existing_udp {
                // Resume of a UDP session kept across a short reconnect.
                session.bind(id, tx);
                return;
            }
            let (events_tx, events_rx) = mpsc::unbounded_channel::<StreamEvent>();
            shared
                .udp
                .lock()
                .unwrap()
                .insert(id, RelayUdp { events_tx: events_tx.clone() });
            session.bind(id, events_tx);
            tokio::spawn(relay_udp_task(
                shared,
                id,
                meta.proxy.clone(),
                meta.local_port,
                events_rx,
            ));
        }
        other => {
            logger::warn(&format!("relay: OPEN with unknown kind {}", other));
            session.sender.try_send(Frame::reset(id));
        }
    }
}

async fn relay_tcp_task(
    session: Arc<MuxSession>,
    shared: Arc<RelayShared>,
    id: u32,
    meta: OpenMeta,
    events_rx: mpsc::UnboundedReceiver<StreamEvent>,
) {
    shared.bump(&meta.proxy, true);
    let panel = timeout(
        Duration::from_secs(5),
        TcpStream::connect(("127.0.0.1", meta.local_port)),
    )
    .await;
    let panel = match panel {
        Ok(Ok(stream)) => stream,
        Ok(Err(e)) => {
            logger::warn(&format!(
                "relay: panel port {} for {} failed: {}",
                meta.local_port, meta.proxy, e
            ));
            session.sender.try_send(Frame::reset(id));
            session.remove(id);
            shared.bump(&meta.proxy, false);
            return;
        }
        Err(_) => {
            logger::warn(&format!(
                "relay: panel port {} for {} timed out",
                meta.local_port, meta.proxy
            ));
            session.sender.try_send(Frame::reset(id));
            session.remove(id);
            shared.bump(&meta.proxy, false);
            return;
        }
    };
    mux::bridge_tcp(panel, session.clone(), id, events_rx).await;
    session.remove(id);
    shared.bump(&meta.proxy, false);
}

/// One UDP session with the panel. The socket stays open across a short
/// reconnect; the entry server re-attaches the stream id to a live connection.
async fn relay_udp_task(
    shared: Arc<RelayShared>,
    id: u32,
    proxy: String,
    local_port: u16,
    mut events: mpsc::UnboundedReceiver<StreamEvent>,
) {
    shared.bump(&proxy, true);
    let socket = match UdpSocket::bind(("127.0.0.1", 0)).await {
        Ok(socket) => socket,
        Err(e) => {
            logger::warn(&format!("relay: udp socket for {} failed: {}", proxy, e));
            if let Some(session) = shared.session_with_stream(id) {
                session.sender.try_send(Frame::reset(id));
                session.remove(id);
            }
            shared.udp.lock().unwrap().remove(&id);
            shared.bump(&proxy, false);
            return;
        }
    };
    if let Err(e) = socket.connect(("127.0.0.1", local_port)).await {
        logger::warn(&format!(
            "relay: panel udp port {} for {} failed: {}",
            local_port, proxy, e
        ));
        if let Some(session) = shared.session_with_stream(id) {
            session.sender.try_send(Frame::reset(id));
            session.remove(id);
        }
        shared.udp.lock().unwrap().remove(&id);
        shared.bump(&proxy, false);
        return;
    }
    let mut buf = vec![0u8; 65535];
    let mut deadline = tokio::time::Instant::now() + UDP_IDLE;
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => break,
            event = events.recv() => {
                match event {
                    Some(StreamEvent::Data(datagram)) => {
                        deadline = tokio::time::Instant::now() + UDP_IDLE;
                        let len = datagram.len();
                        if socket.send(&datagram).await.is_ok() {
                            if let Some(session) = shared.session_with_stream(id) {
                                session.credit(id, len).await;
                            }
                        }
                    }
                    Some(StreamEvent::Fin) | Some(StreamEvent::Reset) | None => break,
                }
            }
            received = socket.recv(&mut buf) => {
                match received {
                    Ok(n) => {
                        deadline = tokio::time::Instant::now() + UDP_IDLE;
                        if let Some(session) = shared.session_with_stream(id) {
                            let datagram = buf[..n].to_vec();
                            let _ = session.send_data(id, datagram).await;
                        }
                    }
                    Err(_) => {
                        // ICMP error from the panel side; keep the session.
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                }
            }
        }
    }
    if let Some(session) = shared.session_with_stream(id) {
        session.sender.try_send(Frame::reset(id));
        session.remove(id);
    }
    shared.udp.lock().unwrap().remove(&id);
    shared.bump(&proxy, false);
}
