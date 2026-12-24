//! Relay client (foreign panel server):
//!
//! * dials the Iran server on its IPv6 address (control connection),
//! * registers every proxy (one per tunnel and protocol),
//! * for every Open message dials the local panel port and a data connection
//!   to the Iran server, then copies bytes (TCP) or datagrams (UDP).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::AsyncBufReadExt;
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::config::{Config, ProxyDef};
use crate::logger;
use crate::protocol::{self, Control, DataHello};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub struct RelayShared {
    pub version: String,
    pub entry: String,
    connected: AtomicBool,
    proxies: Vec<ProxyDef>,
    counters: Mutex<HashMap<String, (u64, u64)>>,
}

impl RelayShared {
    fn new(cfg: &Config, entry: SocketAddr) -> Arc<Self> {
        Arc::new(Self {
            version: env!("CARGO_PKG_VERSION").into(),
            entry: format!("[{}]:{}", entry.ip(), entry.port()),
            connected: AtomicBool::new(false),
            proxies: cfg.expected_proxies(),
            counters: Mutex::new(HashMap::new()),
        })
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
    logger::info(&format!(
        "relay: target {} over IPv6, {} proxies",
        shared.entry,
        shared.proxies.len()
    ));

    loop {
        match session(&cfg, entry, &shared).await {
            Ok(()) => logger::warn("relay: control connection closed; reconnecting"),
            Err(e) => logger::warn(&format!(
                "relay: control connection failed: {}; reconnecting",
                e
            )),
        }
        shared.connected.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
}

async fn session(cfg: &Config, entry: SocketAddr, shared: &Arc<RelayShared>) -> Result<(), BoxError> {
    let stream = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(entry)).await??;
    let _ = stream.set_nodelay(true);
    let (read_half, mut write_half) = stream.into_split();
    protocol::write_json_line(
        &mut write_half,
        &Control::Hello {
            token: cfg.token.clone(),
            role: "relay".into(),
            version: shared.version.clone(),
        },
    )
    .await?;

    let mut reader = protocol::buffered(read_half);
    let mut first_line = String::new();
    let n = tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut first_line)).await??;
    if n == 0 {
        return Err("entry closed the connection".into());
    }
    match serde_json::from_str::<Control>(first_line.trim()) {
        Ok(Control::Welcome { .. }) => {}
        Ok(Control::Error { error }) => return Err(format!("entry refused: {}", error).into()),
        _ => return Err("unexpected answer from the entry server".into()),
    }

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

    shared.connected.store(true, Ordering::SeqCst);
    logger::info(&format!("relay: connected to entry {}", shared.entry));
    for proxy in &shared.proxies {
        tx.send(Control::Register {
            name: proxy.name.clone(),
            proto: proxy.proto.to_string(),
            remote_port: proxy.remote_port,
            local_port: proxy.local_port,
        })
        .await?;
    }

    let mut tasks: JoinSet<()> = JoinSet::new();
    let result: Result<(), BoxError> = async {
        loop {
            let mut line = String::new();
            let read = tokio::time::timeout(
                protocol::HEARTBEAT_TIMEOUT,
                reader.read_line(&mut line),
            )
            .await;
            let n = match read {
                Ok(Ok(n)) => n,
                Ok(Err(e)) => return Err(e.into()),
                Err(_) => return Err("control connection timed out".into()),
            };
            if n == 0 {
                break;
            }
            if n > protocol::MAX_LINE {
                return Err("control line too long".into());
            }
            let text = line.trim();
            if text.is_empty() {
                continue;
            }
            match serde_json::from_str::<Control>(text) {
                Ok(Control::Open {
                    id,
                    proxy,
                    kind,
                    local_port,
                    ..
                }) => {
                    let tx = tx.clone();
                    let shared = shared.clone();
                    let token = cfg.token.clone();
                    tasks.spawn(async move {
                        handle_open(entry, token, id, proxy, kind, local_port, tx, shared).await;
                    });
                }
                Ok(Control::Registered { name, ok }) => {
                    if ok {
                        logger::info(&format!("relay: proxy {} is registered", name));
                    } else {
                        logger::warn(&format!("relay: entry could not open the public port for {}", name));
                    }
                }
                Ok(_) => {}
                Err(_) => {}
            }
        }
        Ok(())
    }
    .await;

    shared.connected.store(false, Ordering::SeqCst);
    tasks.abort_all();
    writer.abort();
    result
}

#[allow(clippy::too_many_arguments)]
async fn handle_open(
    entry: SocketAddr,
    token: String,
    id: u64,
    proxy: String,
    kind: String,
    local_port: u16,
    tx: mpsc::Sender<Control>,
    shared: Arc<RelayShared>,
) {
    shared.bump(&proxy, true);
    let result = match kind.as_str() {
        "tcp" => tcp_open(entry, &token, id, local_port).await,
        "udp" => udp_open(entry, &token, id, local_port).await,
        other => Err(format!("unknown kind {}", other)),
    };
    shared.bump(&proxy, false);
    if let Err(e) = result {
        let _ = tx.send(Control::OpenFailed { id, error: e }).await;
    }
}

async fn dial_data(entry: SocketAddr, token: &str, id: u64) -> Result<TcpStream, String> {
    let mut stream = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(entry))
        .await
        .map_err(|_| "data connect timeout".to_string())?
        .map_err(|e| e.to_string())?;
    let _ = stream.set_nodelay(true);
    protocol::write_json_line(
        &mut stream,
        &DataHello {
            kind: "data".into(),
            token: token.to_string(),
            id,
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(stream)
}

async fn tcp_open(entry: SocketAddr, token: &str, id: u64, local_port: u16) -> Result<(), String> {
    let mut panel = tokio::time::timeout(
        Duration::from_secs(5),
        TcpStream::connect(("127.0.0.1", local_port)),
    )
    .await
    .map_err(|_| "panel connect timeout".to_string())?
    .map_err(|e| format!("panel connect failed: {}", e))?;
    let _ = panel.set_nodelay(true);
    let mut data = dial_data(entry, token, id).await?;
    let _ = tokio::io::copy_bidirectional_with_sizes(&mut panel, &mut data, 64 * 1024, 64 * 1024)
        .await;
    Ok(())
}

async fn udp_open(entry: SocketAddr, token: &str, id: u64, local_port: u16) -> Result<(), String> {
    let socket = UdpSocket::bind(("127.0.0.1", 0))
        .await
        .map_err(|e| e.to_string())?;
    socket
        .connect(("127.0.0.1", local_port))
        .await
        .map_err(|e| e.to_string())?;
    let data = dial_data(entry, token, id).await?;
    let (read_half, mut write_half) = data.into_split();
    let mut reader = protocol::buffered(read_half);
    let mut buf = vec![0u8; 65535];
    loop {
        tokio::select! {
            frame = protocol::read_frame(&mut reader) => {
                match frame.map_err(|e| e.to_string())? {
                    Some(datagram) => {
                        socket.send(&datagram).await.map_err(|e| e.to_string())?;
                    }
                    None => break,
                }
            }
            got = socket.recv(&mut buf) => {
                let n = got.map_err(|e| e.to_string())?;
                protocol::write_frame(&mut write_half, &buf[..n]).await.map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}
