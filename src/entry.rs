//! Entry server (Iran). Runs on the public IPv6 server:
//!
//! * accepts ONE multiplexed relay connection on the tunnel port (IPv6),
//! * opens one public TCP or UDP listener per registered inbound,
//! * carries every user TCP connection and every UDP session as streams of
//!   that one connection (`mux.rs`),
//! * keeps public ports and UDP sessions for a short grace period when the
//!   relay reconnects, so short outages do not break user sessions.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

use crate::config::{is_valid_name, Config};
use crate::logger;
use crate::mux::{self, kind, Frame, MuxSession, StreamEvent};
use crate::protocol::{self, Control, OpenMeta, RegisterMeta, RegisteredReply, FEATURES, PROTOCOL_VERSION};

/// Public ports and UDP flows stay alive this long after the relay drops.
const DISCONNECT_GRACE: Duration = Duration::from_secs(6);
const UDP_IDLE: Duration = Duration::from_secs(120);
const MAX_UDP_FLOWS: usize = 100_000;

#[derive(Clone, Default)]
pub struct ProxyInfo {
    pub name: String,
    pub proto: String,
    pub remote_port: u16,
    pub local_port: u16,
    pub active: u64,
    pub total: u64,
}

#[derive(Default)]
pub struct EntryState {
    pub connected: bool,
    pub client: String,
    pub proxies: Vec<ProxyInfo>,
}

struct ProxyRuntime {
    proto: String,
    remote_port: u16,
    local_port: u16,
    abort: AbortHandle,
}

struct FlowRef {
    proxy: String,
    local_port: u16,
    remote_port: u16,
    events_tx: mpsc::Sender<StreamEvent>,
    abort: AbortHandle,
}

pub struct EntryShared {
    pub token: String,
    pub version: String,
    pub udp_packet_size: u16,
    next_stream: AtomicU32,
    session_seq: AtomicU64,
    pub state: Mutex<EntryState>,
    /// Only one relay session runs at a time.
    session_lock: tokio::sync::Mutex<()>,
    current: Mutex<Option<Arc<MuxSession>>>,
    proxies: Mutex<HashMap<String, ProxyRuntime>>,
    flows: Mutex<HashMap<u32, FlowRef>>,
}

impl EntryShared {
    fn new(cfg: &Config) -> Arc<Self> {
        Arc::new(Self {
            token: cfg.token.clone(),
            version: env!("CARGO_PKG_VERSION").into(),
            udp_packet_size: cfg.udp_packet_size,
            next_stream: AtomicU32::new(1),
            session_seq: AtomicU64::new(0),
            state: Mutex::new(EntryState::default()),
            session_lock: tokio::sync::Mutex::new(()),
            current: Mutex::new(None),
            proxies: Mutex::new(HashMap::new()),
            flows: Mutex::new(HashMap::new()),
        })
    }

    fn next_stream_id(&self) -> u32 {
        loop {
            let id = self.next_stream.fetch_add(1, Ordering::SeqCst);
            if id != 0 {
                return id;
            }
        }
    }

    fn next_session_id(&self) -> u64 {
        self.session_seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn current_session(&self) -> Option<Arc<MuxSession>> {
        self.current.lock().unwrap().clone()
    }

    pub fn snapshot(&self) -> serde_json::Value {
        let state = self.state.lock().unwrap();
        let streams = self
            .current
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| s.stream_count())
            .unwrap_or(0);
        serde_json::json!({
            "role": "iran",
            "version": self.version,
            "connected": state.connected,
            "client": state.client,
            "pending": streams,
            "streams": streams,
            "udp_flows": self.flows.lock().unwrap().len(),
            "proxies": state.proxies.iter().map(|p| serde_json::json!({
                "name": p.name,
                "proto": p.proto,
                "remote_port": p.remote_port,
                "local_port": p.local_port,
                "active": p.active,
                "total": p.total,
            })).collect::<Vec<_>>(),
        })
    }

    /// Close every public listener and every UDP flow. Called when the relay
    /// stays away longer than the grace period.
    fn close_all_proxies(&self) {
        let runtimes: Vec<ProxyRuntime> = {
            let mut map = self.proxies.lock().unwrap();
            map.drain().map(|(_, value)| value).collect()
        };
        let had = !runtimes.is_empty();
        for runtime in runtimes {
            runtime.abort.abort();
        }
        let flows: Vec<FlowRef> = {
            let mut map = self.flows.lock().unwrap();
            map.drain().map(|(_, value)| value).collect()
        };
        for flow in flows {
            flow.abort.abort();
        }
        self.state.lock().unwrap().proxies.clear();
        if had {
            logger::info("entry: relay is gone; public ports are closed");
        }
    }

    fn abort_flows_of(&self, proxy: &str) {
        let removed: Vec<FlowRef> = {
            let mut map = self.flows.lock().unwrap();
            let ids: Vec<u32> = map
                .iter()
                .filter(|(_, flow)| flow.proxy == proxy)
                .map(|(id, _)| *id)
                .collect();
            ids.into_iter().filter_map(|id| map.remove(&id)).collect()
        };
        for flow in removed {
            flow.abort.abort();
        }
    }

    /// New relay session is active: keep existing public ports, give the new
    /// session a clean stream table and re-open existing UDP sessions on it.
    async fn activate(self: &Arc<Self>, session: &Arc<MuxSession>, peer: SocketAddr) {
        *self.current.lock().unwrap() = Some(session.clone());
        {
            let mut state = self.state.lock().unwrap();
            state.connected = true;
            state.client = peer.to_string();
        }
        logger::info(&format!(
            "entry: relay connected from {} (multiplexed, protocol v{})",
            peer, PROTOCOL_VERSION
        ));

        let flows: Vec<(u32, String, u16, u16, mpsc::Sender<StreamEvent>)> = {
            let map = self.flows.lock().unwrap();
            map.iter()
                .map(|(id, flow)| {
                    (
                        *id,
                        flow.proxy.clone(),
                        flow.local_port,
                        flow.remote_port,
                        flow.events_tx.clone(),
                    )
                })
                .collect()
        };
        let resumed = flows.len();
        for (id, proxy, local_port, remote_port, events_tx) in flows {
            let meta = OpenMeta {
                kind: "udp".into(),
                proxy,
                local_port,
                remote_port,
                resume: true,
            };
            let payload = serde_json::to_vec(&meta).unwrap_or_default();
            // OPEN goes first, so the relay binds the session before any DATA.
            if !session.sender.send(Frame::open(id, payload)).await {
                break;
            }
            session.bind(id, events_tx);
        }
        if resumed > 0 {
            logger::info(&format!(
                "entry: {} UDP session(s) resumed on the new connection",
                resumed
            ));
        }
    }

    fn deactivate(self: &Arc<Self>, session: &Arc<MuxSession>) {
        let is_current = {
            let mut current = self.current.lock().unwrap();
            let same = current.as_ref().map(|s| s.id) == Some(session.id);
            if same {
                *current = None;
            }
            same
        };
        session.close();
        if !is_current {
            return;
        }
        {
            let mut state = self.state.lock().unwrap();
            state.connected = false;
            state.client.clear();
        }
        logger::info(&format!(
            "entry: relay disconnected; public ports stay open for {}s",
            DISCONNECT_GRACE.as_secs()
        ));
        let shared = self.clone();
        let dead_id = session.id;
        tokio::spawn(async move {
            tokio::time::sleep(DISCONNECT_GRACE).await;
            let still_gone = {
                let current = shared.current.lock().unwrap();
                match current.as_ref() {
                    None => true,
                    Some(active) => active.id == dead_id,
                }
            };
            if still_gone && shared.current_session().is_none() {
                shared.close_all_proxies();
            }
        });
    }
}

fn bump(shared: &Arc<EntryShared>, name: &str, active: i64, total: bool) {
    if let Ok(mut state) = shared.state.lock() {
        if let Some(proxy) = state.proxies.iter_mut().find(|p| p.name == name) {
            if total {
                proxy.total += 1;
            }
            if active > 0 {
                proxy.active += 1;
            } else if active < 0 {
                proxy.active = proxy.active.saturating_sub(1);
            }
        }
    }
}

fn addr_text(ip: IpAddr, port: u16) -> String {
    match ip {
        IpAddr::V6(v) => format!("[{}]:{}", v, port),
        IpAddr::V4(v) => format!("{}:{}", v, port),
    }
}

pub async fn run_entry(cfg: Config) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let shared = EntryShared::new(&cfg);
    let bind: IpAddr = cfg
        .bind_addr
        .parse()
        .unwrap_or(IpAddr::V6(Ipv6Addr::UNSPECIFIED));
    let port = cfg.tunnel_port;
    let listener = TcpListener::bind(SocketAddr::new(bind, port)).await?;
    logger::info(&format!(
        "entry: tunnel listener on {} (TCP, IPv6 + IPv4, protocol v{})",
        addr_text(bind, port),
        PROTOCOL_VERSION
    ));

    let admin_port = cfg.api_port();
    let admin_state = shared.clone();
    tokio::spawn(async move {
        if let Err(e) = crate::admin::serve(admin_port, Arc::new(move || admin_state.snapshot())).await
        {
            logger::warn(&format!(
                "entry: admin API on 127.0.0.1:{} is not available: {}",
                admin_port, e
            ));
        }
    });

    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(value) => value,
            Err(e) => {
                logger::warn(&format!("entry: accept failed: {}", e));
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let shared = shared.clone();
        tokio::spawn(async move {
            handle_conn(stream, peer, shared).await;
        });
    }
}

/// The tunnel port accepts the relay connection: one JSON handshake line,
/// then binary mux frames.
async fn handle_conn(mut stream: TcpStream, peer: SocketAddr, shared: Arc<EntryShared>) {
    let _ = stream.set_nodelay(true);
    let first = match tokio::time::timeout(
        Duration::from_secs(5),
        protocol::read_line_raw(&mut stream, protocol::MAX_LINE),
    )
    .await
    {
        Ok(Ok(Some(line))) => line,
        _ => return,
    };
    let control: Control = match serde_json::from_str(&first) {
        Ok(value) => value,
        Err(_) => return,
    };
    let Control::Hello { token, role, version, proto } = control else {
        return;
    };
    if role != "relay" || !protocol::token_eq(&token, &shared.token) {
        logger::warn(&format!("entry: rejected client {} (bad token)", peer));
        let _ = protocol::write_json_line(
            &mut stream,
            &Control::Error { error: "authentication failed".into() },
        )
        .await;
        return;
    }
    if proto != PROTOCOL_VERSION {
        logger::warn(&format!(
            "entry: client {} uses protocol v{}, this server uses v{}",
            peer, proto, PROTOCOL_VERSION
        ));
        let _ = protocol::write_json_line(
            &mut stream,
            &Control::Error {
                error: format!(
                    "incompatible protocol version: client v{}, server v{}. Update both servers.",
                    proto, PROTOCOL_VERSION
                ),
            },
        )
        .await;
        return;
    }
    logger::info(&format!("entry: relay {} accepted (version {})", peer, version));
    control_session(stream, peer, shared).await;
}

async fn control_session(mut stream: TcpStream, peer: SocketAddr, shared: Arc<EntryShared>) {
    let _session_guard = shared.session_lock.lock().await;
    let welcome = Control::Welcome {
        version: shared.version.clone(),
        proto: PROTOCOL_VERSION,
        udp_packet_size: shared.udp_packet_size,
        features: FEATURES.iter().map(|s| s.to_string()).collect(),
    };
    if protocol::write_json_line(&mut stream, &welcome).await.is_err() {
        return;
    }
    let (read_half, write_half) = stream.into_split();
    let (sender, writer_task) = mux::spawn_writer(write_half);
    let mut reader = mux::buffered(read_half);
    let session = MuxSession::new(shared.next_session_id(), sender);
    shared.activate(&session, peer).await;

    let mut registered: HashSet<String> = HashSet::new();
    loop {
        let next = tokio::time::timeout(
            mux::HEARTBEAT_TIMEOUT,
            mux::read_frame(&mut reader),
        )
        .await;
        let frame = match next {
            Ok(Ok(Some(frame))) => frame,
            Ok(Ok(None)) => break,
            Ok(Err(e)) => {
                logger::warn(&format!("entry: relay connection error: {}", e));
                break;
            }
            Err(_) => {
                logger::warn("entry: relay connection timed out");
                break;
            }
        };
        match frame.kind {
            kind::PING => {
                session.sender.try_send(Frame::pong());
            }
            kind::REGISTER => {
                if let Ok(meta) = serde_json::from_slice::<RegisterMeta>(&frame.payload) {
                    let reply = register_proxy(&shared, meta).await;
                    if reply.ok {
                        registered.insert(reply.name.clone());
                    }
                    let payload = serde_json::to_vec(&reply).unwrap_or_default();
                    session
                        .sender
                        .try_send(Frame::control(kind::REGISTERED, payload));
                }
            }
            kind::REGISTER_END => {
                finish_registration(&shared, &registered);
            }
            kind::DATA => {
                let delivered = match session.ctx(frame.stream) {
                    Some(ctx) => ctx
                        .events_tx
                        .send(StreamEvent::Data(frame.payload))
                        .await
                        .is_ok(),
                    None => false,
                };
                if !delivered {
                    session.sender.try_send(Frame::reset(frame.stream));
                }
            }
            kind::WINDOW => {
                if let (Some(ctx), Some(bytes)) = (session.ctx(frame.stream), frame.window_bytes()) {
                    ctx.window.add(bytes);
                }
            }
            kind::FIN => {
                if let Some(ctx) = session.ctx(frame.stream) {
                    let _ = ctx.events_tx.send(StreamEvent::Fin).await;
                }
            }
            kind::RESET => {
                if let Some(ctx) = session.ctx(frame.stream) {
                    let _ = ctx.events_tx.send(StreamEvent::Reset).await;
                    session.remove(frame.stream);
                }
            }
            _ => {}
        }
    }

    shared.deactivate(&session);
    writer_task.abort();
}

async fn register_proxy(shared: &Arc<EntryShared>, meta: RegisterMeta) -> RegisteredReply {
    let name = meta.name.clone();
    let valid = is_valid_name(&name)
        && matches!(meta.proto.as_str(), "tcp" | "udp")
        && meta.remote_port > 0
        && meta.local_port > 0;
    if !valid {
        return RegisteredReply { name, ok: false };
    }

    // A reconnect with the same inbound keeps the running listener.
    let keep = {
        let proxies = shared.proxies.lock().unwrap();
        match proxies.get(&name) {
            Some(runtime) => {
                runtime.proto == meta.proto
                    && runtime.remote_port == meta.remote_port
                    && runtime.local_port == meta.local_port
            }
            None => false,
        }
    };
    if keep {
        return RegisteredReply { name, ok: true };
    }

    if let Some(runtime) = shared.proxies.lock().unwrap().remove(&name) {
        runtime.abort.abort();
    }
    shared.abort_flows_of(&name);
    shared.state.lock().unwrap().proxies.retain(|p| p.name != name);

    match spawn_proxy(shared, &name, &meta).await {
        Ok(abort) => {
            shared.proxies.lock().unwrap().insert(
                name.clone(),
                ProxyRuntime {
                    proto: meta.proto.clone(),
                    remote_port: meta.remote_port,
                    local_port: meta.local_port,
                    abort,
                },
            );
            {
                let mut state = shared.state.lock().unwrap();
                state.proxies.push(ProxyInfo {
                    name: name.clone(),
                    proto: meta.proto.clone(),
                    remote_port: meta.remote_port,
                    local_port: meta.local_port,
                    active: 0,
                    total: 0,
                });
                state.proxies.sort_by(|a, b| a.name.cmp(&b.name));
            }
            logger::info(&format!(
                "entry: public port {}/{} is open for {}",
                meta.remote_port,
                meta.proto.to_uppercase(),
                name
            ));
            RegisteredReply { name, ok: true }
        }
        Err(e) => {
            logger::warn(&format!(
                "entry: cannot open public port {}/{} for {}: {}",
                meta.remote_port,
                meta.proto.to_uppercase(),
                name, e
            ));
            RegisteredReply { name, ok: false }
        }
    }
}

/// The relay sent its complete inbound list: close public ports that are no
/// longer registered (edited or deleted tunnels).
fn finish_registration(shared: &Arc<EntryShared>, registered: &HashSet<String>) {
    let stale: Vec<String> = {
        let proxies = shared.proxies.lock().unwrap();
        proxies
            .keys()
            .filter(|name| !registered.contains(*name))
            .cloned()
            .collect()
    };
    for name in stale {
        let removed = shared.proxies.lock().unwrap().remove(&name);
        if let Some(runtime) = removed {
            runtime.abort.abort();
            shared.abort_flows_of(&name);
            shared.state.lock().unwrap().proxies.retain(|p| p.name != name);
            logger::info(&format!("entry: public port for {} is closed (removed)", name));
        }
    }
}

async fn spawn_proxy(
    shared: &Arc<EntryShared>,
    name: &str,
    meta: &RegisterMeta,
) -> Result<AbortHandle, String> {
    let any = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), meta.remote_port);
    match meta.proto.as_str() {
        "tcp" => {
            let listener = TcpListener::bind(any).await.map_err(|e| e.to_string())?;
            let handle = tokio::spawn(tcp_proxy_loop(
                listener,
                name.to_string(),
                meta.remote_port,
                meta.local_port,
                shared.clone(),
            ));
            Ok(handle.abort_handle())
        }
        "udp" => {
            let socket = UdpSocket::bind(any).await.map_err(|e| e.to_string())?;
            let handle = tokio::spawn(udp_proxy_loop(
                Arc::new(socket),
                name.to_string(),
                meta.remote_port,
                meta.local_port,
                shared.clone(),
            ));
            Ok(handle.abort_handle())
        }
        other => Err(format!("bad proto {}", other)),
    }
}

async fn tcp_proxy_loop(
    listener: TcpListener,
    name: String,
    remote_port: u16,
    local_port: u16,
    shared: Arc<EntryShared>,
) {
    loop {
        let (user, _peer) = match listener.accept().await {
            Ok(value) => value,
            Err(e) => {
                logger::warn(&format!("entry: accept on {} failed: {}", name, e));
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let _ = user.set_nodelay(true);
        let shared = shared.clone();
        let name = name.clone();
        tokio::spawn(async move {
            let Some(session) = shared.current_session() else {
                return;
            };
            let id = shared.next_stream_id();
            let (events_tx, events_rx) = mpsc::channel::<StreamEvent>(mux::EVENT_QUEUE);
            // Bind before OPEN, so an early answer from the relay finds the stream.
            session.bind(id, events_tx);
            let meta = OpenMeta {
                kind: "tcp".into(),
                proxy: name.clone(),
                local_port,
                remote_port,
                resume: false,
            };
            let payload = serde_json::to_vec(&meta).unwrap_or_default();
            if !session.sender.send(Frame::open(id, payload)).await {
                session.remove(id);
                return;
            }
            bump(&shared, &name, 1, true);
            mux::bridge_tcp(user, session.clone(), id, events_rx).await;
            session.remove(id);
            bump(&shared, &name, -1, false);
        });
    }
}

type UdpFlows = Arc<Mutex<HashMap<SocketAddr, mpsc::Sender<Vec<u8>>>>>;

async fn udp_proxy_loop(
    socket: Arc<UdpSocket>,
    name: String,
    remote_port: u16,
    local_port: u16,
    shared: Arc<EntryShared>,
) {
    let flows: UdpFlows = Arc::new(Mutex::new(HashMap::new()));
    let mut buf = vec![0u8; 65535];
    let cap = shared.udp_packet_size as usize;
    loop {
        let (n, peer) = match socket.recv_from(&mut buf).await {
            Ok(value) => value,
            Err(_) => {
                // A user that vanished can cause an error (ICMP). Keep serving.
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
        };
        if n > cap {
            // Larger than the configured UDP packet size: drop the datagram.
            continue;
        }
        let Some(session) = shared.current_session() else {
            continue;
        };
        let data = buf[..n].to_vec();
        let (existing, at_limit) = {
            let map = flows.lock().unwrap();
            (map.get(&peer).cloned(), map.len() >= MAX_UDP_FLOWS)
        };
        if let Some(sender) = existing {
            let _ = sender.try_send(data);
            continue;
        }
        if at_limit {
            continue;
        }
        let id = shared.next_stream_id();
        let meta = OpenMeta {
            kind: "udp".into(),
            proxy: name.clone(),
            local_port,
            remote_port,
            resume: false,
        };
        let payload = serde_json::to_vec(&meta).unwrap_or_default();
        let (events_tx, events_rx) = mpsc::channel::<StreamEvent>(mux::EVENT_QUEUE);
        // OPEN first, then bind: the flow task does not exist yet.
        if !session.sender.send(Frame::open(id, payload)).await {
            continue;
        }
        session.bind(id, events_tx.clone());

        let (user_tx, user_rx) = mpsc::channel::<Vec<u8>>(256);
        let flows_for_task = flows.clone();
        let shared_for_task = shared.clone();
        let name_for_task = name.clone();
        let task = tokio::spawn(udp_flow_task(
            socket.clone(),
            peer,
            id,
            user_rx,
            events_rx,
            name_for_task,
            flows_for_task,
            shared_for_task,
            local_port,
            remote_port,
        ));
        let abort = task.abort_handle();
        shared.flows.lock().unwrap().insert(
            id,
            FlowRef {
                proxy: name.clone(),
                local_port,
                remote_port,
                events_tx,
                abort,
            },
        );
        flows.lock().unwrap().insert(peer, user_tx.clone());
        let _ = user_tx.try_send(data);
    }
}

#[allow(clippy::too_many_arguments)]
async fn udp_flow_task(
    socket: Arc<UdpSocket>,
    peer: SocketAddr,
    id: u32,
    mut user_rx: mpsc::Receiver<Vec<u8>>,
    mut events_rx: mpsc::Receiver<StreamEvent>,
    name: String,
    flows: UdpFlows,
    shared: Arc<EntryShared>,
    local_port: u16,
    remote_port: u16,
) {
    bump(&shared, &name, 1, true);
    let mut deadline = tokio::time::Instant::now() + UDP_IDLE;
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => break,
            event = events_rx.recv() => {
                match event {
                    Some(StreamEvent::Data(datagram)) => {
                        deadline = tokio::time::Instant::now() + UDP_IDLE;
                        let len = datagram.len();
                        if socket.send_to(&datagram, peer).await.is_ok() {
                            if let Some(session) = shared.current_session() {
                                session.credit(id, len).await;
                            }
                        }
                    }
                    Some(StreamEvent::Fin) | Some(StreamEvent::Reset) | None => break,
                }
            }
            message = user_rx.recv() => {
                match message {
                    Some(datagram) => {
                        deadline = tokio::time::Instant::now() + UDP_IDLE;
                        if let Some(session) = shared.current_session() {
                            let _ = session.send_data(id, datagram).await;
                        }
                    }
                    None => break,
                }
            }
        }
    }
    shared.flows.lock().unwrap().remove(&id);
    flows.lock().unwrap().remove(&peer);
    if let Some(session) = shared.current_session() {
        session.sender.try_send(Frame::reset(id));
        session.remove(id);
    }
    bump(&shared, &name, -1, false);
    let _ = (local_port, remote_port);
}
