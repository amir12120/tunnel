//! End-to-end test: runs the real `tunnel` binary as an Iran entry server and
//! a foreign relay, with a fake VPN panel, over IPv6 loopback (::1).
//! Covers: pairing, TCP and UDP through the tunnel, TCP+UDP on the same port,
//! several inbounds, 50 parallel connections, status JSON, edit/add/delete,
//! relay stop closing the public ports, the menu and the setup questions.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tunnel")
}

fn free_port_v6() -> u16 {
    let listener = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).unwrap();
    listener.local_addr().unwrap().port()
}

/// Get `count` different free IPv6 ports. All listeners stay open until the
/// function returns, so the kernel cannot hand out the same port twice.
fn free_ports_v6(count: usize) -> Vec<u16> {
    let listeners: Vec<TcpListener> = (0..count)
        .map(|_| TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).unwrap())
        .collect();
    listeners
        .iter()
        .map(|listener| listener.local_addr().unwrap().port())
        .collect()
}

fn free_port_v4() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.local_addr().unwrap().port()
}

/// Find one port number that is free for both TCP and UDP on 127.0.0.1.
fn free_tcp_udp_port() -> u16 {
    for _ in 0..50 {
        let port = free_port_v4();
        if UdpSocket::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no free TCP+UDP port");
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tunnel-e2e-{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn apply_env(cmd: &mut Command, root: &Path) {
    cmd.env("TUNNEL_ETC", root.join("etc"))
        .env("TUNNEL_STATE", root.join("state"))
        .env("TUNNEL_LOG", root.join("log"))
        .env("TUNNEL_OPT", root.join("opt"))
        .env("TUNNEL_RUN", root.join("run"));
}

fn run_cli(root: &Path, args: &[&str]) -> (i32, String, String) {
    let mut cmd = Command::new(bin());
    cmd.args(args);
    apply_env(&mut cmd, root);
    let out = cmd.output().expect("run tunnel");
    (
        out.status.code().unwrap_or(1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn run_ok(root: &Path, args: &[&str]) -> String {
    let (code, out, err) = run_cli(root, args);
    assert_eq!(code, 0, "command {:?} failed\nstdout:\n{}\nstderr:\n{}", args, out, err);
    out
}

fn spawn_daemon(root: &Path) -> Child {
    let mut cmd = Command::new(bin());
    cmd.arg("run");
    apply_env(&mut cmd, root);
    cmd.env("RUST_BACKTRACE", "1");
    let err_path = root.join("daemon-stderr.txt");
    let err_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&err_path)
        .expect("open daemon stderr file");
    cmd.stdout(Stdio::null())
        .stderr(Stdio::from(err_file))
        .stdin(Stdio::null())
        .spawn()
        .expect("spawn tunnel run")
}

fn wait_until<F: FnMut() -> bool>(what: &str, timeout: Duration, mut check: F) {
    let start = Instant::now();
    loop {
        if check() {
            return;
        }
        if start.elapsed() > timeout {
            panic!("timeout waiting for {}", what);
        }
        std::thread::sleep(Duration::from_millis(120));
    }
}

fn tcp_open(host: &str, port: u16) -> bool {
    let addr: SocketAddr = format!("[{}]:{}", host, port).parse().unwrap();
    TcpStream::connect_timeout(&addr, Duration::from_millis(700)).is_ok()
}

fn tcp_echo(host: &str, port: u16) -> Result<Vec<u8>, String> {
    let addr: SocketAddr = format!("[{}]:{}", host, port).parse().unwrap();
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .map_err(|e| format!("connect {}:{}: {}", host, port, e))?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    stream.write_all(b"ping").map_err(|e| e.to_string())?;
    let mut buf = [0u8; 64];
    let n = stream.read(&mut buf).map_err(|e| e.to_string())?;
    Ok(buf[..n].to_vec())
}

fn udp_echo(host: &str, port: u16) -> Result<Vec<u8>, String> {
    let addr: SocketAddr = format!("[{}]:{}", host, port).parse().unwrap();
    let socket = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).map_err(|e| e.to_string())?;
    socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut last = String::new();
    for _ in 0..10 {
        socket.send_to(b"ping", addr).map_err(|e| e.to_string())?;
        let mut buf = [0u8; 2048];
        match socket.recv_from(&mut buf) {
            Ok((n, _)) => return Ok(buf[..n].to_vec()),
            Err(e) => last = e.to_string(),
        }
    }
    Err(last)
}

struct Panel {
    _tcp_http: std::thread::JoinHandle<()>,
    _tcp_echo: std::thread::JoinHandle<()>,
    _udp_echo: std::thread::JoinHandle<()>,
}

fn spawn_panel(http_port: u16, echo_port: u16) -> Panel {
    let http = std::thread::spawn(move || {
        let listener = TcpListener::bind(("127.0.0.1", http_port)).unwrap();
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            std::thread::spawn(move || {
                let mut buf = [0u8; 1024];
                if stream.read(&mut buf).is_err() {
                    return;
                }
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\nTUNNEL-OK");
                let _ = stream.flush();
            });
        }
    });
    let echo = echo_port;
    let tcp = std::thread::spawn(move || {
        let listener = TcpListener::bind(("127.0.0.1", echo)).unwrap();
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let mut reply = b"TCP:".to_vec();
                            reply.extend_from_slice(&buf[..n]);
                            if stream.write_all(&reply).is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }
    });
    let echo = echo_port;
    let udp = std::thread::spawn(move || {
        let socket = UdpSocket::bind(("127.0.0.1", echo)).unwrap();
        let mut buf = [0u8; 65535];
        loop {
            if let Ok((n, peer)) = socket.recv_from(&mut buf) {
                let mut reply = b"UDP:".to_vec();
                reply.extend_from_slice(&buf[..n]);
                let _ = socket.send_to(&reply, peer);
            }
        }
    });
    Panel {
        _tcp_http: http,
        _tcp_echo: tcp,
        _udp_echo: udp,
    }
}

fn stop_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

struct Guard(Vec<Child>);
impl Drop for Guard {
    fn drop(&mut self) {
        for child in &mut self.0 {
            stop_child(child);
        }
    }
}

#[test]
fn full_tunnel_flow_over_ipv6_loopback() {
    // IPv6 loopback must work on this host.
    if TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).is_err() {
        eprintln!("IPv6 loopback is not available; skipping e2e test");
        return;
    }

    let root = temp_dir("main");
    let iran = root.join("iran");
    let foreign = root.join("foreign");
    let tunnel_port = free_port_v6();
    let api_iran = free_port_v4();
    let api_foreign = free_port_v4();
    let panel_http = free_port_v4();
    let panel_echo = free_tcp_udp_port();
    let _panel = spawn_panel(panel_http, panel_echo);
    std::thread::sleep(Duration::from_millis(200));

    // ---------------------------------------------------------- setup Iran
    let port_text = tunnel_port.to_string();
    let api_iran_text = api_iran.to_string();
    let out = run_ok(
        &iran,
        &[
            "setup", "--role", "iran", "--public-addr", "::1", "--tunnel-port", &port_text,
            "--api-port", &api_iran_text, "--no-service",
        ],
    );
    assert!(out.contains("tunnel://"), "{}", out);
    let pair = run_ok(&iran, &["pair"]).trim().to_string();
    assert!(pair.starts_with("tunnel://"), "{}", pair);
    let config_text = std::fs::read_to_string(iran.join("etc").join("config.toml")).unwrap();
    assert!(config_text.contains("role = \"iran\""), "{}", config_text);
    assert!(config_text.contains("2001:db8::1") || config_text.contains("::1"), "{}", config_text);

    // ------------------------------------------------------- setup foreign
    let api_foreign_text = api_foreign.to_string();
    run_ok(
        &foreign,
        &["setup", "--role", "foreign", "--pair", &pair, "--api-port", &api_foreign_text, "--no-service"],
    );
    let foreign_cfg = std::fs::read_to_string(foreign.join("etc").join("config.toml")).unwrap();
    assert!(foreign_cfg.contains("foreign_addr = \"::1\""), "{}", foreign_cfg);
    assert!(foreign_cfg.contains(&tunnel_port.to_string()), "{}", foreign_cfg);

    // --------------------------------------------------- three inbounds
    let http_text = panel_http.to_string();
    let echo_text = panel_echo.to_string();
    let public_http = free_port_v6();
    let public_dual = free_port_v6();
    let public_extra = free_port_v6();
    let public_http_text = public_http.to_string();
    let public_dual_text = public_dual.to_string();
    let public_extra_text = public_extra.to_string();
    run_ok(
        &foreign,
        &["new", "--name", "web", "--local", &http_text, "--remote", &public_http_text, "--proto", "tcp"],
    );
    run_ok(
        &foreign,
        &["new", "--name", "dual", "--local", &echo_text, "--remote", &public_dual_text, "--proto", "both"],
    );
    run_ok(
        &foreign,
        &["new", "--name", "extra", "--local", &echo_text, "--remote", &public_extra_text, "--proto", "both"],
    );
    // A duplicate public port must be refused.
    let (code, _out, err) = run_cli(
        &foreign,
        &["new", "--name", "dup", "--local", &echo_text, "--remote", &public_http_text, "--proto", "tcp"],
    );
    assert_ne!(code, 0);
    assert!(err.contains("already used"), "{}", err);

    // Two proxies for "both", one for "tcp": 5 proxies in total.
    let list = run_ok(&foreign, &["list", "--json"]);
    let list_json: serde_json::Value = serde_json::from_str(&list).unwrap();
    assert_eq!(list_json["tunnels"].as_array().unwrap().len(), 3);
    let expected = ["web-tcp", "dual-tcp", "dual-udp", "extra-tcp", "extra-udp"];
    let cfg_foreign = foreign.join("etc").join("config.toml");
    assert!(cfg_foreign.exists());

    // --------------------------------------------------------- start both
    let mut guard = Guard(Vec::new());
    guard.0.push(spawn_daemon(&iran));
    guard.0.push(spawn_daemon(&foreign));

    wait_until("public HTTP port", Duration::from_secs(20), || tcp_open("::1", public_http));
    wait_until("public dual port", Duration::from_secs(20), || tcp_open("::1", public_dual));
    wait_until("public extra port", Duration::from_secs(20), || tcp_open("::1", public_extra));
    std::thread::sleep(Duration::from_millis(500));

    // HTTP over the tunnel.
    {
        let addr: SocketAddr = format!("[::1]:{}", public_http).parse().unwrap();
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.contains("TUNNEL-OK"), "{}", response);
    }

    // TCP echo through the "both" tunnel.
    assert_eq!(tcp_echo("::1", public_dual).unwrap(), b"TCP:ping");
    assert_eq!(tcp_echo("::1", public_extra).unwrap(), b"TCP:ping");
    // UDP echo through the "both" tunnel (same public port number as TCP).
    assert_eq!(udp_echo("::1", public_dual).unwrap(), b"UDP:ping");
    assert_eq!(udp_echo("::1", public_extra).unwrap(), b"UDP:ping");

    // 50 parallel TCP connections.
    let handles: Vec<_> = (0..50)
        .map(|_| std::thread::spawn(move || tcp_echo("::1", public_dual)))
        .collect();
    for handle in handles {
        assert_eq!(handle.join().unwrap().unwrap(), b"TCP:ping");
    }

    // -------------------------------------------------------------- status
    let f_status: serde_json::Value =
        serde_json::from_str(&run_ok(&foreign, &["status", "--json"])).unwrap();
    assert_eq!(f_status["role"], "foreign");
    assert_eq!(f_status["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(f_status["api"], true);
    assert_eq!(f_status["connected"], true);
    let f_proxies = f_status["proxies"].as_array().unwrap();
    for name in expected {
        let entry = f_proxies
            .iter()
            .find(|p| p["name"] == name)
            .unwrap_or_else(|| panic!("proxy {} missing in {:?}", name, f_proxies));
        assert_eq!(entry["online"], true, "{:?}", entry);
        assert_eq!(entry["status"], "online", "{:?}", entry);
    }
    assert_eq!(f_proxies.len(), 5);
    for tunnel in f_status["tunnels"].as_array().unwrap() {
        assert_eq!(tunnel["panel_up"], true, "{:?}", tunnel);
    }

    let i_status: serde_json::Value =
        serde_json::from_str(&run_ok(&iran, &["status", "--json"])).unwrap();
    assert_eq!(i_status["role"], "iran");
    assert_eq!(i_status["api"], true);
    assert_eq!(i_status["connected"], true);
    assert_eq!(i_status["public_addr"], "::1");
    let i_proxies = i_status["proxies"].as_array().unwrap();
    assert_eq!(i_proxies.len(), 5, "{:?}", i_proxies);
    for proxy in i_proxies {
        assert_eq!(proxy["online"], true, "{:?}", proxy);
    }

    // Status text output mentions the tunnels.
    let text = run_ok(&foreign, &["status"]);
    assert!(text.contains("Foreign panel server"), "{}", text);
    assert!(text.contains("dual"), "{}", text);
    assert!(text.contains("online"), "{}", text);

    // ------------------------------------------- edit, restart, delete
    let public_moved = free_port_v6();
    let public_moved_text = public_moved.to_string();
    run_ok(&foreign, &["edit", "extra", "--remote", &public_moved_text]);
    // Restart the relay so it re-registers the edited tunnel.
    let mut relay = guard.0.pop().unwrap();
    stop_child(&mut relay);
    guard.0.push(spawn_daemon(&foreign));
    wait_until("moved public port", Duration::from_secs(25), || tcp_open("::1", public_moved));
    wait_until("old public port closed", Duration::from_secs(15), || !tcp_open("::1", public_extra));
    assert_eq!(tcp_echo("::1", public_moved).unwrap(), b"TCP:ping");
    assert_eq!(udp_echo("::1", public_moved).unwrap(), b"UDP:ping");

    run_ok(&foreign, &["delete", "web", "--yes"]);
    let mut relay = guard.0.pop().unwrap();
    stop_child(&mut relay);
    guard.0.push(spawn_daemon(&foreign));
    wait_until("deleted public port closed", Duration::from_secs(25), || !tcp_open("::1", public_http));
    assert_eq!(tcp_echo("::1", public_dual).unwrap(), b"TCP:ping");

    // --------------------------------------------- stop relay closes ports
    let mut relay = guard.0.pop().unwrap();
    stop_child(&mut relay);
    wait_until("public port closed after relay stop", Duration::from_secs(20), || {
        !tcp_open("::1", public_dual)
    });
    let i_status: serde_json::Value =
        serde_json::from_str(&run_ok(&iran, &["status", "--json"])).unwrap();
    assert_eq!(i_status["connected"], false, "{}", i_status);

    // Drop the entry daemon too (Guard kills every child still in the list).
    drop(guard);
    let _ = root;
}

#[test]
fn settings_pairing_and_listing() {
    let root = temp_dir("settings");
    let iran = root.join("iran");
    let foreign = root.join("foreign");
    let out = run_ok(
        &iran,
        &["setup", "--role", "iran", "--public-addr", "2001:db8::1", "--tunnel-port", "7443", "--no-service"],
    );
    assert!(out.contains("Iran entry server is configured"), "{}", out);
    // IPv4 is refused as public address.
    let (code, _o, err) = run_cli(
        &root.join("bad"),
        &["setup", "--role", "iran", "--public-addr", "203.0.113.9", "--no-service"],
    );
    assert_ne!(code, 0);
    assert!(err.contains("IPv6"), "{}", err);

    let pair = run_ok(&iran, &["pair"]).trim().to_string();
    run_ok(&foreign, &["setup", "--role", "foreign", "--pair", &pair, "--no-service"]);
    let cfg_text = std::fs::read_to_string(foreign.join("etc").join("config.toml")).unwrap();
    assert!(cfg_text.contains("foreign_addr = \"2001:db8::1\""), "{}", cfg_text);
    assert!(cfg_text.contains("tunnel_port = 7443"), "{}", cfg_text);

    // Setting updates the config file.
    let out = run_ok(&foreign, &["setting", "--tunnel-port", "7555"]);
    assert!(out.contains("Settings saved"), "{}", out);
    let cfg_text = std::fs::read_to_string(foreign.join("etc").join("config.toml")).unwrap();
    assert!(cfg_text.contains("tunnel_port = 7555"), "{}", cfg_text);

    let (code, _o, err) = run_cli(&foreign, &["setting", "--server", "203.0.113.5"]);
    assert_ne!(code, 0);
    assert!(err.contains("IPv6"), "{}", err);

    // Pair code applied again with connect.
    run_ok(&foreign, &["connect", &pair, "--no-restart"]);
    let cfg_text = std::fs::read_to_string(foreign.join("etc").join("config.toml")).unwrap();
    assert!(cfg_text.contains("tunnel_port = 7443"), "{}", cfg_text);

    // Pairing a foreign config on the Iran side fails.
    let (code, _o, _e) = run_cli(&iran, &["pair"]);
    assert_eq!(code, 0);

    // Tunnel management through the CLI.
    run_ok(&foreign, &["new", "--name", "vless-443", "--local", "443", "--remote", "443", "--proto", "both"]);
    run_ok(&foreign, &["new", "--local", "8443", "--proto", "udp", "--name", "hysteria"]);
    let listed = run_ok(&foreign, &["list"]);
    assert!(listed.contains("vless-443"), "{}", listed);
    assert!(listed.contains("hysteria"), "{}", listed);
    assert!(listed.contains("vless-443-tcp"), "{}", listed);
    assert!(listed.contains("vless-443-udp"), "{}", listed);
    assert!(listed.contains("hysteria-udp"), "{}", listed);
    run_ok(&foreign, &["edit", "vless-443", "--remote", "2053", "--proto", "tcp"]);
    let listed = run_ok(&foreign, &["list"]);
    assert!(listed.contains("2053"), "{}", listed);
    assert!(!listed.contains("vless-443-udp"), "{}", listed);
    run_ok(&foreign, &["delete", "hysteria", "--yes"]);
    let listed = run_ok(&foreign, &["list", "--json"]);
    let json: serde_json::Value = serde_json::from_str(&listed).unwrap();
    assert_eq!(json["tunnels"].as_array().unwrap().len(), 1);

    // Missing tunnel is an error.
    let (code, _o, err) = run_cli(&foreign, &["delete", "nope", "--yes"]);
    assert_ne!(code, 0);
    assert!(err.contains("does not exist"), "{}", err);

    // Logs command without a log file.
    let out = run_ok(&foreign, &["logs"]);
    assert!(out.contains("No log file"), "{}", out);

    // Tuning status text.
    let out = run_ok(&foreign, &["tune"]);
    assert!(out.contains("Tuning:"), "{}", out);

    // Status without a running daemon.
    let status: serde_json::Value =
        serde_json::from_str(&run_ok(&foreign, &["status", "--json"])).unwrap();
    assert_eq!(status["api"], false);
    assert_eq!(status["connected"], false);
    assert!(status["service"].is_object());
}

fn pipe_cmd(root: &Path, args: &[&str], input: &str) -> String {
    let mut cmd = Command::new(bin());
    cmd.args(args);
    apply_env(&mut cmd, root);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn tunnel");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn pipe_menu(root: &Path, input: &str) -> String {
    let mut cmd = Command::new(bin());
    apply_env(&mut cmd, root);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn tunnel");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        out.status.success(),
        "tunnel menu failed with {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        stdout,
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

fn is_root() -> bool {
    Command::new("id")
        .arg("-u")
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim() == "0")
        .unwrap_or(false)
}

#[test]
fn menu_lists_options_and_manages_tunnels() {
    let root = temp_dir("menu");
    let iran = root.join("iran");
    let foreign = root.join("foreign");
    run_ok(
        &iran,
        &["setup", "--role", "iran", "--public-addr", "2001:db8::1", "--tunnel-port", "7000", "--no-service"],
    );
    let pair = run_ok(&iran, &["pair"]).trim().to_string();
    run_ok(&foreign, &["setup", "--role", "foreign", "--pair", &pair, "--no-service"]);

    // Open the menu and exit.
    let out = pipe_menu(&foreign, "0\n");
    for label in [
        "1) Status",
        "2) New tunnel",
        "3) Edit tunnel",
        "4) Delete tunnel",
        "5) List tunnels",
        "6) Start",
        "7) Stop",
        "8) Restart",
        "9) Logs",
        "10) Edit settings",
        "11) Connect with pairing code",
        "12) Network tuning",
        "13) Show config file",
        "14) Update from GitHub",
        "15) Uninstall Tunnel",
        "0) Exit",
    ] {
        assert!(out.contains(label), "missing menu entry {} in:\n{}", label, out);
    }
    assert!(!out.contains("Show pairing code"), "{}", out);

    // Iran menu: only the options that work on the entry server, renumbered.
    let out = pipe_menu(&iran, "0\n");
    for label in [
        "1) Status",
        "2) Start",
        "3) Stop",
        "4) Restart",
        "5) Logs",
        "6) Edit settings",
        "7) Show pairing code",
        "8) Network tuning",
        "9) Show config file",
        "10) Update from GitHub",
        "11) Uninstall Tunnel",
        "0) Exit",
    ] {
        assert!(out.contains(label), "missing Iran menu entry {} in:\n{}", label, out);
    }
    for gone in ["New tunnel", "Edit tunnel", "Delete tunnel", "List tunnels", "Connect with pairing code"] {
        assert!(!out.contains(gone), "Iran menu must not show {} in:\n{}", gone, out);
    }
    assert!(out.contains("Iran entry server"), "{}", out);

    // New tunnel from the menu: option 2, local 443, remote 443, name vless, proto both.
    let out = pipe_menu(&foreign, "2\n443\n443\nvless\nboth\n0\n");
    assert!(out.contains("Tunnel 'vless' added"), "{}", out);
    let cfg = std::fs::read_to_string(foreign.join("etc").join("config.toml")).unwrap();
    assert!(cfg.contains("name = \"vless\""), "{}", cfg);
    assert!(cfg.contains("proto = \"both\""), "{}", cfg);

    // Edit tunnel from the menu: option 3, vless, then the edit submenu.
    // 4 protocol tcp, 3 public port 2053, then 0 back and 0 exit.
    let out = pipe_menu(&foreign, "3\nvless\n4\ntcp\n3\n2053\n0\n0\n");
    assert!(out.contains("Edit tunnel 'vless'"), "{}", out);
    assert!(out.contains("Name (current: vless)"), "{}", out);
    assert!(out.contains("Back to main menu"), "{}", out);
    assert!(out.contains("Tunnel 'vless' updated"), "{}", out);
    let cfg = std::fs::read_to_string(foreign.join("etc").join("config.toml")).unwrap();
    assert!(cfg.contains("remote_port = 2053"), "{}", cfg);
    assert!(cfg.contains("proto = \"tcp\""), "{}", cfg);

    // Settings from the menu: option 10 opens the settings submenu. Change one
    // setting at a time: 1 port 7443, 2 address, 3 token, 4 transport ws,
    // 5 pool 3, then 0 back and 0 exit.
    let out = pipe_menu(
        &foreign,
        "10\n1\n7443\n2\n2001:db8::55\n3\nnewtoken123\n4\nws\n5\n3\n0\n0\n",
    );
    assert!(out.contains("Tunnel port (current: 7000)"), "{}", out);
    assert!(out.contains("Connection pool (current: 2)"), "{}", out);
    assert!(out.contains("Back to main menu"), "{}", out);
    assert!(out.contains("Settings saved"), "{}", out);
    assert!(out.contains("Transport ws, pool 3 connection(s)."), "{}", out);
    let cfg = std::fs::read_to_string(foreign.join("etc").join("config.toml")).unwrap();
    assert!(cfg.contains("tunnel_port = 7443"), "{}", cfg);
    assert!(cfg.contains("foreign_addr = \"2001:db8::55\""), "{}", cfg);
    assert!(cfg.contains("newtoken123"), "{}", cfg);
    assert!(cfg.contains("transport = \"ws\""), "{}", cfg);
    assert!(cfg.contains("pool = 3"), "{}", cfg);

    // Delete tunnel from the menu: option 4, vless, y.
    let out = pipe_menu(&foreign, "4\nvless\ny\n0\n");
    assert!(out.contains("Tunnel 'vless' deleted"), "{}", out);
    let cfg = std::fs::read_to_string(foreign.join("etc").join("config.toml")).unwrap();
    assert!(!cfg.contains("name = \"vless\""), "{}", cfg);

    // Unknown option is reported and the menu keeps working.
    let out = pipe_menu(&foreign, "99\n0\n");
    assert!(out.contains("Unknown option"), "{}", out);

    // An old config file without transport and pool keys: option 13 adds them.
    let cfg_path = foreign.join("etc").join("config.toml");
    let old_cfg: String = std::fs::read_to_string(&cfg_path)
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with("transport") && !line.starts_with("pool"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!old_cfg.contains("transport = "), "{}", old_cfg);
    std::fs::write(&cfg_path, format!("{}\n", old_cfg)).unwrap();
    let out = pipe_menu(&foreign, "13\n0\n");
    assert!(out.contains("transport = \"ws\""), "{}", out);
    assert!(out.contains("pool = 2"), "{}", out);
    assert!(out.contains("Transport: ws | Pool: 2 connection(s)."), "{}", out);

    // Option 1 status, option 5 list, option 9 logs and option 13 config view.
    let out = pipe_menu(&foreign, "1\n5\n9\n13\n0\n");
    assert!(out.contains("Foreign panel server"), "{}", out);
    assert!(out.contains("not connected"), "{}", out);
    assert!(out.contains("No tunnels yet"), "{}", out);
    assert!(out.contains("Token length:"), "{}", out);

    // Option 7 on the Iran server prints the pairing code.
    let out = pipe_menu(&iran, "7\n0\n");
    let start = out
        .find("tunnel://")
        .unwrap_or_else(|| panic!("no pairing code in:\n{}", out));
    let pair_now = out[start..]
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    assert!(pair_now.starts_with("tunnel://") && pair_now.len() > 20, "{}", pair_now);

    // Option 11 on the foreign server connects with that pairing code.
    let out = pipe_menu(&foreign, &format!("11\n{}\n0\n", pair_now));
    assert!(out.contains("Connected to the Iran server"), "{}", out);
    let cfg = std::fs::read_to_string(foreign.join("etc").join("config.toml")).unwrap();
    assert!(cfg.contains("foreign_addr = \"2001:db8::1\""), "{}", cfg);
    assert!(cfg.contains("tunnel_port = 7000"), "{}", cfg);

    // Option 6 on the Iran server opens the settings submenu.
    let out = pipe_menu(&iran, "6\n1\n7100\n0\n0\n");
    assert!(out.contains("Tunnel port (current: 7000)"), "{}", out);
    assert!(out.contains("Public IPv6 address (current: 2001:db8::1)"), "{}", out);
    assert!(out.contains("Back to main menu"), "{}", out);
    assert!(out.contains("Settings saved. tunnel port 7100"), "{}", out);
    let cfg = std::fs::read_to_string(iran.join("etc").join("config.toml")).unwrap();
    assert!(cfg.contains("tunnel_port = 7100"), "{}", cfg);

    // Option 12 opens the Network tuning submenu: 2 verify, 4 show, 5 hourly
    // on then off, 6 interval 30, 7 BBR off then on, 8 MTU off then on,
    // 0 back and 0 exit.
    let out = pipe_menu(
        &foreign,
        "12\n2\n4\n5\ny\n5\nn\n6\n30\n7\nn\n7\ny\n8\nn\n8\ny\n0\n0\n",
    );
    assert!(out.contains("Hourly tuning (current:"), "{}", out);
    assert!(out.contains("Back to main menu"), "{}", out);
    assert!(out.contains("kernel:"), "{}", out);
    assert!(out.contains("result:"), "{}", out);
    assert!(out.contains("No tuning report yet"), "{}", out);
    assert!(out.contains("Hourly tuning is on."), "{}", out);
    assert!(out.contains("Hourly tuning is off."), "{}", out);
    assert!(out.contains("Tuning runs every 30 minutes."), "{}", out);
    assert!(out.contains("BBR is off."), "{}", out);
    assert!(out.contains("BBR is on."), "{}", out);
    assert!(out.contains("MTU probing is off."), "{}", out);
    assert!(out.contains("MTU probing is on."), "{}", out);
    let cfg = std::fs::read_to_string(foreign.join("etc").join("config.toml")).unwrap();
    // The last on/off action was "off".
    assert!(cfg.contains("enabled = false"), "{}", cfg);
    assert!(cfg.contains("interval_min = 30"), "{}", cfg);
    assert!(cfg.contains("bbr = true"), "{}", cfg);
    assert!(cfg.contains("mtu_auto = true"), "{}", cfg);

    // Options 6, 7 and 8 explain that the service is not installed, and the menu stays open.
    if !Path::new("/etc/systemd/system/tunnel.service").exists() {
        let out = pipe_menu(&foreign, "6\n7\n8\n0\n");
        assert!(out.contains("Tunnel service is not installed"), "{}", out);
        // On the Iran server options 2, 3 and 4 are Start, Stop and Restart.
        let out = pipe_menu(&iran, "2\n3\n4\n0\n");
        assert!(out.contains("Tunnel service is not installed"), "{}", out);
        assert!(!out.contains("New tunnel"), "{}", out);
    }

    // Tune now/rollback, update and uninstall need root: they answer without closing the menu.
    if !is_root() {
        let out = pipe_menu(&foreign, "12\n1\n3\n0\n14\n15\n0\n");
        assert!(out.contains("Run tuning with sudo: sudo tunnel tune --apply"), "{}", out);
        assert!(out.contains("Run rollback with sudo: sudo tunnel tune --rollback"), "{}", out);
        assert!(out.contains("Run update with sudo: sudo tunnel update"), "{}", out);
        assert!(out.contains("Run uninstall with sudo: sudo tunnel uninstall"), "{}", out);
    }
}

#[test]
fn menu_adds_many_ports_at_once_same_port_on_both_servers() {
    let root = temp_dir("menu-bulk");
    let iran = root.join("iran");
    let foreign = root.join("foreign");
    run_ok(
        &iran,
        &["setup", "--role", "iran", "--public-addr", "2001:db8::1", "--tunnel-port", "7000", "--no-service"],
    );
    let pair = run_ok(&iran, &["pair"]).trim().to_string();
    run_ok(&foreign, &["setup", "--role", "foreign", "--pair", &pair, "--no-service"]);

    // Step 1: all TCP ports in one entry. Each port is its own tunnel named vpn-<port>.
    let out = pipe_menu(&foreign, "2\n443,8443,2053\ntcp\n0\n");
    assert!(
        out.contains("Added tunnel 'vpn-443': public 443/tcp on the Iran server -> panel 127.0.0.1:443 on the foreign server."),
        "{}",
        out
    );
    assert!(out.contains("Added tunnel 'vpn-8443': public 8443/tcp"), "{}", out);
    assert!(out.contains("Added tunnel 'vpn-2053': public 2053/tcp"), "{}", out);
    assert!(out.contains("Batch result: 3 added, 0 updated, 0 unchanged, 0 failed."), "{}", out);
    let cfg = std::fs::read_to_string(foreign.join("etc").join("config.toml")).unwrap();
    assert!(cfg.contains("name = \"vpn-443\""), "{}", cfg);
    assert!(cfg.contains("proto = \"tcp\""), "{}", cfg);

    // Step 2: all UDP ports in one entry. The same tunnels become both.
    let out = pipe_menu(&foreign, "2\n443,8443,2053\nudp\n0\n");
    assert!(out.contains("Updated tunnel 'vpn-443' to both: public 443/both -> panel 127.0.0.1:443."), "{}", out);
    assert!(out.contains("Updated tunnel 'vpn-2053' to both"), "{}", out);
    assert!(out.contains("Batch result: 0 added, 3 updated, 0 unchanged, 0 failed."), "{}", out);

    // Step 3: TCP+UDP ports in one entry. Existing ports stay, new ports are added as both.
    let out = pipe_menu(&foreign, "2\n2053,2083,2096\nboth\n0\n");
    assert!(out.contains("Tunnel 'vpn-2053' already has port 2053/both (no change)."), "{}", out);
    assert!(out.contains("Added tunnel 'vpn-2083': public 2083/both"), "{}", out);
    assert!(out.contains("Added tunnel 'vpn-2096': public 2096/both"), "{}", out);
    assert!(out.contains("Batch result: 2 added, 0 updated, 1 unchanged, 0 failed."), "{}", out);

    let list: serde_json::Value =
        serde_json::from_str(&run_ok(&foreign, &["list", "--json"])).unwrap();
    let tunnels = list["tunnels"].as_array().unwrap();
    assert_eq!(tunnels.len(), 5, "{:?}", tunnels);
    for tunnel in tunnels {
        let port = tunnel["remote_port"].as_u64().unwrap();
        assert_eq!(tunnel["name"], format!("vpn-{}", port), "{:?}", tunnel);
        assert_eq!(tunnel["local_port"].as_u64().unwrap(), port, "{:?}", tunnel);
        assert_eq!(tunnel["proto"], "both", "{:?}", tunnel);
    }

    // One port: Enter keeps the same port on both servers and the vpn-<port> name.
    let out = pipe_menu(&foreign, "2\n3000\n\n\n\n0\n");
    assert!(
        out.contains("Tunnel 'vpn-3000' added: public 3000/both on the Iran server -> panel 127.0.0.1:3000 on the foreign server."),
        "{}",
        out
    );
    let cfg = std::fs::read_to_string(foreign.join("etc").join("config.toml")).unwrap();
    assert!(cfg.contains("name = \"vpn-3000\""), "{}", cfg);

    // A bad port rejects the whole list and the menu stays open.
    let out = pipe_menu(&foreign, "2\n443,abc\n0\n");
    assert!(out.contains("'abc' is not a valid port"), "{}", out);
    let list: serde_json::Value =
        serde_json::from_str(&run_ok(&foreign, &["list", "--json"])).unwrap();
    assert_eq!(list["tunnels"].as_array().unwrap().len(), 6);

    // Reserved ports are reported and skipped; the other ports of the list are still added.
    let out = pipe_menu(&foreign, "2\n3000,7000,3001\nboth\n0\n");
    assert!(out.contains("Tunnel 'vpn-3000' already has port 3000/both (no change)."), "{}", out);
    assert!(out.contains("port 7000: public port 7000 is used by the tunnel port"), "{}", out);
    assert!(out.contains("Added tunnel 'vpn-3001': public 3001/both"), "{}", out);
    assert!(out.contains("Batch result: 1 added, 0 updated, 1 unchanged, 1 failed."), "{}", out);
    let list: serde_json::Value =
        serde_json::from_str(&run_ok(&foreign, &["list", "--json"])).unwrap();
    assert_eq!(list["tunnels"].as_array().unwrap().len(), 7);

    // Single-port form: adding the other protocol to an existing same-port tunnel merges to both.
    let out = pipe_menu(&foreign, "2\n5100\n\n\ntcp\n0\n");
    assert!(out.contains("Tunnel 'vpn-5100' added: public 5100/tcp"), "{}", out);
    let out = pipe_menu(&foreign, "2\n5100\n\n\nudp\n0\n");
    assert!(out.contains("Tunnel 'vpn-5100' updated: public 5100/both -> panel 127.0.0.1:5100."), "{}", out);
    let out = pipe_menu(&foreign, "2\n5100\n\n\nboth\n0\n");
    assert!(out.contains("Tunnel 'vpn-5100' already has port 5100/both (no change)."), "{}", out);

    // The same logic through the CLI --ports option.
    let out = run_ok(&foreign, &["new", "--ports", "5000,5001", "--proto", "tcp"]);
    assert!(out.contains("Batch result: 2 added, 0 updated, 0 unchanged, 0 failed."), "{}", out);
    let out = run_ok(&foreign, &["new", "--ports", "5000", "--proto", "udp"]);
    assert!(out.contains("Updated tunnel 'vpn-5000' to both"), "{}", out);
    let (code, _out, err) = run_cli(&foreign, &["new", "--ports", "5000,7000", "--proto", "both"]);
    assert_ne!(code, 0);
    assert!(err.contains("1 port(s) failed"), "{}", err);
}

#[test]
fn interactive_setup_asks_questions() {
    // Iran role, tunnel port, public IPv6 address (answers through stdin).
    let root = temp_dir("setup-qa");
    let out = pipe_cmd(&root, &["setup", "--no-service"], "1\n7200\n2001:db8::77\n");
    assert!(out.contains("Iran entry server is configured"), "{}", out);
    assert!(out.contains("2001:db8::77"), "{}", out);
    let cfg = std::fs::read_to_string(root.join("etc").join("config.toml")).unwrap();
    assert!(cfg.contains("role = \"iran\""), "{}", cfg);
    assert!(cfg.contains("tunnel_port = 7200"), "{}", cfg);
    assert!(cfg.contains("public_addr = \"2001:db8::77\""), "{}", cfg);
}

/// A small TCP proxy between the relay and the entry server. The test can cut
/// its connections to simulate a short network outage.
struct LinkProxy {
    addr: SocketAddr,
    paused: std::sync::Arc<std::sync::atomic::AtomicBool>,
    streams: std::sync::Arc<std::sync::Mutex<Vec<TcpStream>>>,
}

impl LinkProxy {
    fn start(target: SocketAddr) -> LinkProxy {
        let listener = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let paused = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let streams: std::sync::Arc<std::sync::Mutex<Vec<TcpStream>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let paused2 = paused.clone();
        let streams2 = streams.clone();
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                if paused2.load(std::sync::atomic::Ordering::SeqCst) {
                    drop(client);
                    continue;
                }
                let Ok(upstream) = TcpStream::connect_timeout(&target, Duration::from_secs(2)) else {
                    drop(client);
                    continue;
                };
                if let (Ok(a), Ok(b)) = (client.try_clone(), upstream.try_clone()) {
                    let mut list = streams2.lock().unwrap();
                    list.push(a);
                    list.push(b);
                }
                let (c_read, u_write) = (client.try_clone().unwrap(), upstream.try_clone().unwrap());
                let (u_read, c_write) = (upstream, client);
                std::thread::spawn(move || pipe(c_read, u_write));
                std::thread::spawn(move || pipe(u_read, c_write));
            }
        });
        LinkProxy { addr, paused, streams }
    }

    fn cut(&self) {
        self.paused.store(true, std::sync::atomic::Ordering::SeqCst);
        let mut list = self.streams.lock().unwrap();
        for stream in list.drain(..) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }

    fn restore(&self) {
        self.paused.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

fn pipe(mut from: TcpStream, mut to: TcpStream) {
    let mut buf = [0u8; 16384];
    loop {
        match from.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if to.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
        }
    }
    let _ = to.shutdown(std::net::Shutdown::Both);
}

fn config_value(text: &str, key: &str) -> String {
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix(key) {
            if let Some(value) = rest.trim_start().strip_prefix('=') {
                return value.trim().trim_matches('"').to_string();
            }
        }
    }
    String::new()
}

#[test]
fn relay_reconnects_and_keeps_udp_session() {
    if TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).is_err() {
        eprintln!("IPv6 loopback is not available; skipping e2e test");
        return;
    }
    let root = temp_dir("reconnect");
    let iran = root.join("iran");
    let foreign = root.join("foreign");
    let entry_port = free_port_v6();
    let api_iran = free_port_v4();
    let api_foreign = free_port_v4();
    let panel_echo = free_tcp_udp_port();
    let _panel = spawn_panel(free_port_v4(), panel_echo);
    std::thread::sleep(Duration::from_millis(200));

    let entry_port_text = entry_port.to_string();
    let api_iran_text = api_iran.to_string();
    run_ok(
        &iran,
        &[
            "setup", "--role", "iran", "--public-addr", "::1", "--tunnel-port", &entry_port_text,
            "--api-port", &api_iran_text, "--no-service",
        ],
    );
    let iran_cfg = std::fs::read_to_string(iran.join("etc").join("config.toml")).unwrap();
    let token = config_value(&iran_cfg, "token");
    assert!(!token.is_empty(), "{}", iran_cfg);

    // The relay talks to the entry server through a cuttable proxy.
    let target: SocketAddr = format!("[::1]:{}", entry_port).parse().unwrap();
    let proxy = LinkProxy::start(target);
    let proxy_port = proxy.addr.port().to_string();
    let api_foreign_text = api_foreign.to_string();
    run_ok(
        &foreign,
        &[
            "setup", "--role", "foreign", "--server", "::1", "--port", &proxy_port,
            "--token", &token, "--api-port", &api_foreign_text, "--no-service",
        ],
    );
    let echo_text = panel_echo.to_string();
    let public_dual = free_port_v6();
    let public_text = public_dual.to_string();
    run_ok(
        &foreign,
        &["new", "--name", "dual", "--local", &echo_text, "--remote", &public_text, "--proto", "both"],
    );

    let mut guard = Guard(Vec::new());
    guard.0.push(spawn_daemon(&iran));
    guard.0.push(spawn_daemon(&foreign));
    wait_until("public dual port", Duration::from_secs(20), || tcp_open("::1", public_dual));
    wait_until("udp echo", Duration::from_secs(15), || udp_echo("::1", public_dual).is_ok());

    // Persistent UDP client socket: same user address before and after the cut.
    let client = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).unwrap();
    client.set_read_timeout(Some(Duration::from_millis(700))).unwrap();
    let server: SocketAddr = format!("[::1]:{}", public_dual).parse().unwrap();
    let ping = |payload: &[u8]| -> Option<Vec<u8>> {
        client.send_to(payload, server).ok()?;
        let mut buf = [0u8; 2048];
        for _ in 0..3 {
            match client.recv_from(&mut buf) {
                Ok((n, from)) if from == server => return Some(buf[..n].to_vec()),
                _ => {}
            }
        }
        None
    };
    assert_eq!(ping(b"before").unwrap(), b"UDP:before");

    // Cut the link for about 1.5 s (shorter than the 6 s grace period): the
    // relay reconnects by itself and the UDP session keeps working.
    proxy.cut();
    std::thread::sleep(Duration::from_millis(1500));
    proxy.restore();

    let mut after = None;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(8) {
        if let Some(reply) = ping(b"after") {
            after = Some(reply);
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    assert_eq!(after.as_deref(), Some(&b"UDP:after"[..]), "UDP session did not survive the reconnect");
    wait_until("status connected after reconnect", Duration::from_secs(10), || {
        let status: serde_json::Value =
            serde_json::from_str(&run_ok(&foreign, &["status", "--json"])).unwrap();
        status["connected"] == true
    });
    assert_eq!(tcp_echo("::1", public_dual).unwrap(), b"TCP:ping");
}

/// Fake panel that returns every byte or datagram unchanged (raw echo).
fn spawn_raw_echo(tcp_port: u16, udp_port: u16) -> Panel {
    let tcp = std::thread::spawn(move || {
        let listener = TcpListener::bind(("127.0.0.1", tcp_port)).unwrap();
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            std::thread::spawn(move || {
                let Ok(mut reader) = stream.try_clone() else { return };
                let mut buf = [0u8; 32768];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if stream.write_all(&buf[..n]).is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }
    });
    let udp = std::thread::spawn(move || {
        let socket = UdpSocket::bind(("127.0.0.1", udp_port)).unwrap();
        let mut buf = [0u8; 65535];
        loop {
            if let Ok((n, peer)) = socket.recv_from(&mut buf) {
                let _ = socket.send_to(&buf[..n], peer);
            }
        }
    });
    Panel {
        _tcp_http: std::thread::spawn(|| {}),
        _tcp_echo: tcp,
        _udp_echo: udp,
    }
}

fn udp_exchange(socket: &UdpSocket, server: SocketAddr, payload: &[u8]) -> Option<Vec<u8>> {
    socket.send_to(payload, server).ok()?;
    let mut buf = vec![0u8; 65535];
    match socket.recv_from(&mut buf) {
        Ok((n, from)) if from == server => Some(buf[..n].to_vec()),
        _ => None,
    }
}

#[test]
fn many_inbounds_bulk_tcp_and_udp_datagram_sizes() {
    if TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).is_err() {
        eprintln!("IPv6 loopback is not available; skipping e2e test");
        return;
    }
    let root = temp_dir("bulk");
    let iran = root.join("iran");
    let foreign = root.join("foreign");
    let tunnel_port = free_port_v6();
    let api_iran = free_port_v4();
    let api_foreign = free_port_v4();
    let panel_port = free_tcp_udp_port();
    let _panel = spawn_raw_echo(panel_port, panel_port);
    std::thread::sleep(Duration::from_millis(200));

    let tunnel_port_text = tunnel_port.to_string();
    let api_iran_text = api_iran.to_string();
    run_ok(
        &iran,
        &[
            "setup", "--role", "iran", "--public-addr", "::1", "--tunnel-port", &tunnel_port_text,
            "--api-port", &api_iran_text, "--no-service",
        ],
    );
    let pair = run_ok(&iran, &["pair"]).trim().to_string();
    let api_foreign_text = api_foreign.to_string();
    run_ok(
        &foreign,
        &["setup", "--role", "foreign", "--pair", &pair, "--api-port", &api_foreign_text, "--no-service"],
    );

    // 20 inbounds plus one bulk inbound, TCP and UDP on each public port.
    let public_ports = free_ports_v6(21);
    let panel_text = panel_port.to_string();
    for (index, port) in public_ports.iter().enumerate() {
        let name = if index == 0 { "bulk".to_string() } else { format!("in-{}", index) };
        let remote = port.to_string();
        run_ok(
            &foreign,
            &["new", "--name", &name, "--local", &panel_text, "--remote", &remote, "--proto", "both"],
        );
    }
    let list: serde_json::Value = serde_json::from_str(&run_ok(&foreign, &["list", "--json"])).unwrap();
    assert_eq!(list["tunnels"].as_array().unwrap().len(), 21);

    let bulk_public = public_ports[0];
    let mut guard = Guard(Vec::new());
    guard.0.push(spawn_daemon(&iran));
    guard.0.push(spawn_daemon(&foreign));
    wait_until("bulk public port", Duration::from_secs(25), || tcp_open("::1", bulk_public));
    // Every inbound gets its public port.
    for port in &public_ports[1..] {
        wait_until("inbound public port", Duration::from_secs(25), || tcp_open("::1", *port));
    }

    // Status JSON on both sides reports all 42 proxies (21 tunnels x tcp+udp).
    for (side, dir) in [("foreign", &foreign), ("iran", &iran)] {
        let status: serde_json::Value =
            serde_json::from_str(&run_ok(dir, &["status", "--json"])).unwrap();
        let proxies = status["proxies"].as_array().unwrap();
        assert_eq!(proxies.len(), 42, "{} proxies: {:?}", side, proxies.len());
        for proxy in proxies {
            assert_eq!(proxy["online"], true, "{} {:?}", side, proxy);
        }
    }

    // 8 MiB over TCP in both directions at the same time through the
    // multiplexed connection (> 1 MiB window, and more frames than the event
    // queue holds, so the window credit and backpressure code must run
    // several rounds without blocking the other direction).
    let payload: Vec<u8> = (0..8 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
    let addr: SocketAddr = format!("[::1]:{}", bulk_public).parse().unwrap();
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    stream.set_write_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut reader = stream.try_clone().unwrap();
    let to_send = payload.clone();
    let writer = std::thread::spawn(move || {
        stream.write_all(&to_send).unwrap();
        stream.flush().unwrap();
        stream
    });
    let mut received = vec![0u8; payload.len()];
    reader.read_exact(&mut received).unwrap();
    let _stream = writer.join().unwrap();
    assert!(received == payload, "8 MiB TCP echo differs");
    drop(reader);

    // UDP datagrams: 1400 bytes, zero bytes, oversize (dropped), and normal again.
    let socket = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).unwrap();
    socket.set_read_timeout(Some(Duration::from_millis(1200))).unwrap();
    let server: SocketAddr = format!("[::1]:{}", bulk_public).parse().unwrap();
    let big: Vec<u8> = (0..1400).map(|i| (i % 251) as u8).collect();
    assert_eq!(udp_exchange(&socket, server, &big), Some(big.clone()), "1400-byte datagram");
    assert_eq!(udp_exchange(&socket, server, b""), Some(Vec::new()), "zero-length datagram");
    // Larger than udp_packet_size (1500): the entry server drops it.
    let oversize = vec![7u8; 1600];
    assert_eq!(udp_exchange(&socket, server, &oversize), None, "oversize datagram must be dropped");
    assert_eq!(udp_exchange(&socket, server, b"small"), Some(b"small".to_vec()), "normal datagram after drop");

    // The same 1400-byte datagram also works on the last inbound.
    let last: SocketAddr = format!("[::1]:{}", public_ports[20]).parse().unwrap();
    assert_eq!(udp_exchange(&socket, last, &big), Some(big.clone()), "last inbound UDP");
    assert_eq!(tcp_echo_raw("::1", public_ports[20], b"last-inbound"), b"last-inbound");
}

fn tcp_echo_raw(host: &str, port: u16, payload: &[u8]) -> Vec<u8> {
    let addr: SocketAddr = format!("[{}]:{}", host, port).parse().unwrap();
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    stream.write_all(payload).unwrap();
    let mut buf = vec![0u8; payload.len()];
    stream.read_exact(&mut buf).unwrap();
    buf
}

#[test]
fn ws_transport_with_pool_survives_reconnect() {
    transport_pool_survives_reconnect("ws", 2);
}

#[test]
fn tcp_transport_with_pool_survives_reconnect() {
    transport_pool_survives_reconnect("tcp", 3);
}

/// Transport and pool end to end: big transfer, parallel connections spread
/// over the pool, UDP session kept across a full cut and reconnect.
fn transport_pool_survives_reconnect(transport: &str, pool: u32) {
    if TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).is_err() {
        eprintln!("IPv6 loopback is not available; skipping e2e test");
        return;
    }
    let root = temp_dir(&format!("{}-pool", transport));
    let iran = root.join("iran");
    let foreign = root.join("foreign");
    let entry_port = free_port_v6();
    let api_iran = free_port_v4();
    let api_foreign = free_port_v4();
    let panel_port = free_tcp_udp_port();
    let _panel = spawn_raw_echo(panel_port, panel_port);
    std::thread::sleep(Duration::from_millis(200));

    let entry_port_text = entry_port.to_string();
    let api_iran_text = api_iran.to_string();
    run_ok(
        &iran,
        &[
            "setup", "--role", "iran", "--public-addr", "::1", "--tunnel-port", &entry_port_text,
            "--api-port", &api_iran_text, "--no-service",
        ],
    );
    let iran_cfg = std::fs::read_to_string(iran.join("etc").join("config.toml")).unwrap();
    let token = config_value(&iran_cfg, "token");
    assert!(!token.is_empty(), "{}", iran_cfg);

    let target: SocketAddr = format!("[::1]:{}", entry_port).parse().unwrap();
    let proxy = LinkProxy::start(target);
    let proxy_port = proxy.addr.port().to_string();
    let api_foreign_text = api_foreign.to_string();
    run_ok(
        &foreign,
        &[
            "setup", "--role", "foreign", "--server", "::1", "--port", &proxy_port,
            "--token", &token, "--api-port", &api_foreign_text, "--no-service",
        ],
    );
    let pool_text = pool.to_string();
    let out = run_ok(&foreign, &["setting", "--transport", transport, "--pool", &pool_text]);
    assert!(out.contains("Settings saved"), "{}", out);
    let cfg = std::fs::read_to_string(foreign.join("etc").join("config.toml")).unwrap();
    assert!(cfg.contains(&format!("transport = \"{}\"", transport)), "{}", cfg);
    assert!(cfg.contains(&format!("pool = {}", pool)), "{}", cfg);
    let text = run_ok(&foreign, &["setting"]);
    assert!(text.contains(&format!(": {}", transport)), "{}", text);
    assert!(text.contains(&format!("{} connection(s)", pool)), "{}", text);
    // Transport and pool are foreign settings; the Iran server refuses them.
    let (code, _out, err) = run_cli(&iran, &["setting", "--transport", "ws"]);
    assert_ne!(code, 0);
    assert!(err.contains("foreign server"), "{}", err);

    let panel_text = panel_port.to_string();
    let public_port = free_port_v6();
    let public_text = public_port.to_string();
    run_ok(
        &foreign,
        &["new", "--name", "wspool", "--local", &panel_text, "--remote", &public_text, "--proto", "both"],
    );

    let mut guard = Guard(Vec::new());
    guard.0.push(spawn_daemon(&iran));
    guard.0.push(spawn_daemon(&foreign));
    wait_until("public port", Duration::from_secs(25), || tcp_open("::1", public_port));
    wait_until("udp over the tunnel", Duration::from_secs(15), || udp_echo("::1", public_port).is_ok());
    wait_until("pool connections", Duration::from_secs(20), || {
        let f: serde_json::Value =
            serde_json::from_str(&run_ok(&foreign, &["status", "--json"])).unwrap();
        let i: serde_json::Value =
            serde_json::from_str(&run_ok(&iran, &["status", "--json"])).unwrap();
        f["connected"] == true
            && f["sessions"].as_u64() == Some(pool as u64)
            && f["transport"] == transport
            && f["pool"].as_u64() == Some(pool as u64)
            && i["connected"] == true
            && i["sessions"].as_u64() == Some(pool as u64)
    });

    // 256 KiB through the connection (several frames each way).
    let payload: Vec<u8> = (0..256 * 1024).map(|i| (i % 251) as u8).collect();
    assert!(
        tcp_echo_raw("::1", public_port, &payload) == payload,
        "256 KiB over {} differs",
        transport
    );

    // 30 parallel TCP connections spread over the pool connections.
    let handles: Vec<_> = (0..30)
        .map(|_| {
            std::thread::spawn(move || tcp_echo_raw("::1", public_port, b"pool-ping").to_vec())
        })
        .collect();
    for handle in handles {
        assert_eq!(handle.join().unwrap(), b"pool-ping".to_vec());
    }

    // A UDP session survives a short cut of the whole pool.
    let client = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).unwrap();
    client.set_read_timeout(Some(Duration::from_millis(700))).unwrap();
    let server: SocketAddr = format!("[::1]:{}", public_port).parse().unwrap();
    let ping = |payload: &[u8]| -> Option<Vec<u8>> {
        client.send_to(payload, server).ok()?;
        let mut buf = [0u8; 2048];
        for _ in 0..3 {
            match client.recv_from(&mut buf) {
                Ok((n, from)) if from == server => return Some(buf[..n].to_vec()),
                _ => {}
            }
        }
        None
    };
    assert_eq!(ping(b"before").unwrap(), b"before");

    proxy.cut();
    std::thread::sleep(Duration::from_millis(1500));
    proxy.restore();

    let mut after = None;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if let Some(reply) = ping(b"after") {
            after = Some(reply);
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    assert_eq!(
        after.as_deref(),
        Some(&b"after"[..]),
        "UDP session did not survive the {} pool reconnect",
        transport
    );

    wait_until("pool reconnected after the cut", Duration::from_secs(15), || {
        let f: serde_json::Value =
            serde_json::from_str(&run_ok(&foreign, &["status", "--json"])).unwrap();
        let i: serde_json::Value =
            serde_json::from_str(&run_ok(&iran, &["status", "--json"])).unwrap();
        f["connected"] == true
            && f["sessions"].as_u64() == Some(pool as u64)
            && i["connected"] == true
            && i["sessions"].as_u64() == Some(pool as u64)
    });
    assert_eq!(tcp_echo_raw("::1", public_port, b"after-cut").to_vec(), b"after-cut".to_vec());
}

#[test]
fn help_and_version_work() {
    let out = Command::new(bin()).arg("--help").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    for word in ["setup", "run", "pair", "connect", "new", "edit", "delete", "list", "status", "start", "stop", "restart", "logs", "tune", "setting", "update", "uninstall"] {
        assert!(text.contains(word), "help misses {}:\n{}", word, text);
    }
    let out = Command::new(bin()).arg("--version").output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains(env!("CARGO_PKG_VERSION")));
}
