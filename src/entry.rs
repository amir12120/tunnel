//! Entry server (Iran). Runs on the public IPv6 server:
//!
//! * accepts the relay control connection on the tunnel port (IPv6 dual-stack),
//! * opens one public TCP or UDP listener per registered inbound,
//! * accepts the relay data connections on the same tunnel port,
//! * pairs each data connection with the user TCP connection or UDP flow.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::AsyncBufReadExt;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use crate::config::Config;
use crate::logger;
use crate::protocol::{self, Control, DataHello};

const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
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

pub struct EntryShared {
    pub token: String,
    pub version: String,
    pub udp_packet_size: u16,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, oneshot::Sender<TcpStream>>>,
    pub state: Mutex<EntryState>,
    /// Only one relay control session runs at a time. A new one waits until
    /// the old session has closed its public ports.
    session_lock: tokio::sync::Mutex<()>,
}

impl EntryShared {
    fn new(cfg: &Config) -> Arc<Self> {
        Arc::new(Self {
            token: cfg.token.clone(),
            version: env!("CARGO_PKG_VERSION").into(),
            udp_packet_size: cfg.udp_packet_size,
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            state: Mutex::new(EntryState::default()),
            session_lock: tokio::sync::Mutex::new(()),
        })
    }

    fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::SeqCst)
    }

    pub fn snapshot(&self) -> serde_json::Value {
        let state = self.state.lock().unwrap();
        let pending = self.pending.lock().unwrap().len();
        serde_json::json!({
            "role": "iran",
            "version": self.version,
            "connected": state.connected,
            "client": state.client,
            "pending": pending,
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
        "entry: tunnel listener on {} (TCP, IPv6 + IPv4)",
        addr_text(bind, port)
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

/// The tunnel port accepts both control connections (Hello) and data
/// connections (DataHello). The first JSON line tells them apart.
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
    let value: serde_json::Value = match serde_json::from_str(&first) {
        Ok(value) => value,
        Err(_) => return,
    };
    match value.get("type").and_then(|v| v.as_str()) {
        Some("hello") => {
            let control: Control = match serde_json::from_value(value) {
                Ok(value) => value,
                Err(_) => return,
            };
            if let Control::Hello { token, role, .. } = control {
                if role != "relay" || !protocol::token_eq(&token, &shared.token) {
                    logger::warn(&format!("entry: rejected client {} (bad token)", peer));
                    let _ = protocol::write_json_line(
                        &mut stream,
                        &Control::Error {
                            error: "authentication failed".into(),
                        },
                    )
                    .await;
                    return;
                }
                control_session(stream, peer, shared).await;
            }
        }
        Some("data") => {
            let hello: DataHello = match serde_json::from_value(value) {
                Ok(value) => value,
                Err(_) => return,
            };
            if !protocol::token_eq(&hello.token, &shared.token) {
                return;
            }
            let sender = shared.pending.lock().unwrap().remove(&hello.id);
            if let Some(tx) = sender {
                let _ = tx.send(stream);
            }
        }
        _ => {}
    }
}

async fn control_session(stream: TcpStream, peer: SocketAddr, shared: Arc<EntryShared>) {
    let _session_guard = shared.session_lock.lock().await;
    let (read_half, mut write_half) = stream.into_split();
    if protocol::write_json_line(
        &mut write_half,
        &Control::Welcome {
            version: shared.version.clone(),
            udp_packet_size: shared.udp_packet_size,
        },
    )
    .await
    .is_err()
    {
        return;
    }
    let mut reader = protocol::buffered(read_half);
    let (tx, mut rx) = mpsc::channel::<Control>(1024);
    let writer = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(protocol::HEARTBEAT);
        ticker.tick().await;
        loop {
            let message = tokio::select! {
                received = rx.recv() => match received {
                    Some(message) => message,
                    None => break,
                },
                _ = ticker.tick() => Control::Keepalive,
            };
            if protocol::write_json_line(&mut write_half, &message).await.is_err() {
                break;
            }
        }
    });

    {
        let mut state = shared.state.lock().unwrap();
        state.connected = true;
        state.client = peer.to_string();
        state.proxies.clear();
    }
    logger::info(&format!("entry: relay connected from {}", peer));

    let mut tasks: JoinSet<()> = JoinSet::new();
    let mut handles: HashMap<String, tokio::task::AbortHandle> = HashMap::new();
    loop {
        let mut line = String::new();
        let read = tokio::time::timeout(
            protocol::HEARTBEAT_TIMEOUT,
            reader.read_line(&mut line),
        )
        .await;
        match read {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) if n > protocol::MAX_LINE => break,
            Ok(Ok(_)) => {}
            Ok(Err(_)) => break,
            Err(_) => {
                logger::warn("entry: relay control connection timed out");
                break;
            }
        }
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        let message: Control = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(_) => continue,
        };
        if matches!(message, Control::Keepalive) {
            continue;
        }
        if let Control::Register {
            name,
            proto,
            remote_port,
            local_port,
        } = message
        {
            if let Some(old) = handles.remove(&name) {
                old.abort();
            }
            shared.state.lock().unwrap().proxies.retain(|p| p.name != name);
            let valid = crate::config::is_valid_name(&name)
                && matches!(proto.as_str(), "tcp" | "udp")
                && remote_port > 0
                && local_port > 0;
            if !valid {
                let _ = tx
                    .send(Control::Registered {
                        name,
                        ok: false,
                    })
                    .await;
                continue;
            }
            match spawn_proxy(
                &name,
                &proto,
                remote_port,
                local_port,
                shared.clone(),
                tx.clone(),
                &mut tasks,
            )
            .await
            {
                Ok(handle) => {
                    handles.insert(name.clone(), handle);
                    {
                        let mut state = shared.state.lock().unwrap();
                        state.proxies.push(ProxyInfo {
                            name: name.clone(),
                            proto: proto.clone(),
                            remote_port,
                            local_port,
                            active: 0,
                            total: 0,
                        });
                        state.proxies.sort_by(|a, b| a.name.cmp(&b.name));
                    }
                    logger::info(&format!(
                        "entry: public port {}/{} is open for {}",
                        remote_port,
                        proto.to_uppercase(),
                        name
                    ));
                    let _ = tx
                        .send(Control::Registered {
                            name,
                            ok: true,
                        })
                        .await;
                }
                Err(e) => {
                    logger::warn(&format!(
                        "entry: cannot open public port {}/{} for {}: {}",
                        remote_port,
                        proto.to_uppercase(),
                        name,
                        e
                    ));
                    let _ = tx
                        .send(Control::Registered {
                            name,
                            ok: false,
                        })
                        .await;
                }
            }
        }
    }

    for handle in handles.into_values() {
        handle.abort();
    }
    tasks.abort_all();
    drop(tx);
    writer.abort();
    {
        let mut state = shared.state.lock().unwrap();
        state.connected = false;
        state.client.clear();
        state.proxies.clear();
    }
    logger::info("entry: relay disconnected; public ports are closed");
}

async fn spawn_proxy(
    name: &str,
    proto: &str,
    remote_port: u16,
    local_port: u16,
    shared: Arc<EntryShared>,
    tx: mpsc::Sender<Control>,
    tasks: &mut JoinSet<()>,
) -> Result<tokio::task::AbortHandle, String> {
    let any = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), remote_port);
    match proto {
        "tcp" => {
            let listener = TcpListener::bind(any).await.map_err(|e| e.to_string())?;
            Ok(tasks.spawn(tcp_proxy_loop(
                listener,
                name.to_string(),
                remote_port,
                local_port,
                shared,
                tx,
            )))
        }
        "udp" => {
            let socket = UdpSocket::bind(any).await.map_err(|e| e.to_string())?;
            Ok(tasks.spawn(udp_proxy_loop(
                Arc::new(socket),
                name.to_string(),
                remote_port,
                local_port,
                shared,
                tx,
            )))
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
    tx: mpsc::Sender<Control>,
) {
    loop {
        let (mut user, _peer) = match listener.accept().await {
            Ok(value) => value,
            Err(e) => {
                logger::warn(&format!("entry: accept on {} failed: {}", name, e));
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let _ = user.set_nodelay(true);
        let shared = shared.clone();
        let tx = tx.clone();
        let name = name.clone();
        tokio::spawn(async move {
            let id = shared.next_id();
            let (open_tx, open_rx) = oneshot::channel();
            shared.pending.lock().unwrap().insert(id, open_tx);
            bump(&shared, &name, 1, true);
            if tx
                .send(Control::Open {
                    id,
                    proxy: name.clone(),
                    kind: "tcp".into(),
                    local_port,
                    remote_port,
                })
                .await
                .is_err()
            {
                shared.pending.lock().unwrap().remove(&id);
                bump(&shared, &name, -1, false);
                return;
            }
            let mut data = match tokio::time::timeout(OPEN_TIMEOUT, open_rx).await {
                Ok(Ok(stream)) => stream,
                _ => {
                    shared.pending.lock().unwrap().remove(&id);
                    bump(&shared, &name, -1, false);
                    return;
                }
            };
            let _ = data.set_nodelay(true);
            let _ = tokio::io::copy_bidirectional_with_sizes(
                &mut user,
                &mut data,
                64 * 1024,
                64 * 1024,
            )
            .await;
            shared.pending.lock().unwrap().remove(&id);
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
    tx: mpsc::Sender<Control>,
) {
    let flows: UdpFlows = Arc::new(Mutex::new(HashMap::new()));
    let mut buf = vec![0u8; 65535];
    loop {
        let (n, peer) = match socket.recv_from(&mut buf).await {
            Ok(value) => value,
            Err(e) => {
                // A user that vanished can cause an error (ICMP). Keep serving.
                let _ = e;
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
        };
        let data = buf[..n].to_vec();
        let (flow, existing) = {
            let mut map = flows.lock().unwrap();
            if let Some(sender) = map.get(&peer) {
                (None, Some(sender.clone()))
            } else if map.len() >= MAX_UDP_FLOWS {
                (None, None)
            } else {
                let (user_tx, user_rx) = mpsc::channel::<Vec<u8>>(256);
                map.insert(peer, user_tx);
                (Some(user_rx), None)
            }
        };
        let Some(user_rx) = flow else {
            if let Some(sender) = existing {
                let _ = sender.try_send(data);
            }
            continue;
        };
        tokio::spawn(udp_flow(
            socket.clone(),
            peer,
            user_rx,
            data,
            name.clone(),
            flows.clone(),
            shared.clone(),
            tx.clone(),
            local_port,
            remote_port,
        ));
    }
}

#[allow(clippy::too_many_arguments)]
async fn udp_flow(
    socket: Arc<UdpSocket>,
    peer: SocketAddr,
    mut user_rx: mpsc::Receiver<Vec<u8>>,
    first: Vec<u8>,
    name: String,
    flows: UdpFlows,
    shared: Arc<EntryShared>,
    tx: mpsc::Sender<Control>,
    local_port: u16,
    remote_port: u16,
) {
    let id = shared.next_id();
    let (open_tx, open_rx) = oneshot::channel();
    shared.pending.lock().unwrap().insert(id, open_tx);
    bump(&shared, &name, 1, true);

    let open_result: Result<TcpStream, String> = async {
        tx.send(Control::Open {
            id,
            proxy: name.clone(),
            kind: "udp".into(),
            local_port,
            remote_port,
        })
        .await
        .map_err(|_| "control connection is closed".to_string())?;
        match tokio::time::timeout(OPEN_TIMEOUT, open_rx).await {
            Ok(Ok(stream)) => Ok(stream),
            Ok(Err(_)) => Err("open cancelled".to_string()),
            Err(_) => Err("open timeout".to_string()),
        }
    }
    .await;

    if let Ok(data) = open_result {
        let _ = data.set_nodelay(true);
        let (read_half, mut write_half) = data.into_split();
        let mut reader = protocol::buffered(read_half);
        let result: Result<(), String> = async {
            protocol::write_frame(&mut write_half, &first)
                .await
                .map_err(|e| e.to_string())?;
            loop {
                tokio::select! {
                    message = user_rx.recv() => {
                        match message {
                            Some(datagram) => {
                                protocol::write_frame(&mut write_half, &datagram).await.map_err(|e| e.to_string())?;
                            }
                            None => break,
                        }
                    }
                    frame = protocol::read_frame(&mut reader) => {
                        match frame.map_err(|e| e.to_string())? {
                            Some(datagram) => {
                                let _ = socket.send_to(&datagram, peer).await;
                            }
                            None => break,
                        }
                    }
                    _ = tokio::time::sleep(UDP_IDLE) => break,
                }
            }
            Ok(())
        }
        .await;
        if let Err(e) = result {
            logger::info(&format!("entry: udp flow {} ({}): {}", name, peer, e));
        }
    }

    shared.pending.lock().unwrap().remove(&id);
    flows.lock().unwrap().remove(&peer);
    bump(&shared, &name, -1, false);
}
