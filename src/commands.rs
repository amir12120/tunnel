//! Command implementations for the `tunnel` command line.

use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;

use crate::config::{self, Config, PAIR_PREFIX};
use crate::logger;
use crate::service;
use crate::tune;
use crate::util;
use crate::{
    ConnectArgs, DeleteArgs, EditArgs, ListArgs, LogsArgs, NewArgs, SettingArgs, SetupArgs,
    StatusArgs, TuneArgs, UninstallArgs, UpdateArgs,
};

pub const REPO: &str = "amir12120/tunnel";

pub fn die(message: &str) -> ! {
    logger::error(message);
    std::process::exit(1);
}

// ------------------------------------------------------------------ input
pub fn prompt(text: &str, default: &str) -> Result<String, String> {
    let suffix = if default.is_empty() {
        String::new()
    } else {
        format!(" [{}]", default)
    };
    print!("{}{}: ", text, suffix);
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let n = std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    if n == 0 {
        println!();
        return Err("No input is available. Use the command options. See: tunnel --help".into());
    }
    let value = line.trim().to_string();
    Ok(if value.is_empty() {
        default.to_string()
    } else {
        value
    })
}

pub fn prompt_int(text: &str, default: u16) -> Result<u16, String> {
    loop {
        let raw = prompt(text, &default.to_string())?;
        match raw.trim().parse::<u16>() {
            Ok(value) => return Ok(value),
            Err(_) => println!("  Please enter a number."),
        }
    }
}

pub fn prompt_choice(text: &str, choices: &[&str], default: &str) -> Result<String, String> {
    loop {
        let raw = prompt(&format!("{} ({})", text, choices.join("/")), default)?.to_lowercase();
        if choices.contains(&raw.as_str()) {
            return Ok(raw);
        }
        println!("  Choose one of: {}", choices.join(", "));
    }
}

pub fn prompt_bool(text: &str, default: bool) -> Result<bool, String> {
    let raw = prompt(
        &format!("{} (y/n)", text),
        if default { "y" } else { "n" },
    )?
    .to_lowercase();
    Ok(raw.starts_with('y'))
}

pub fn parse_onoff(value: &str, label: &str) -> Result<bool, String> {
    match value.trim().to_lowercase().as_str() {
        "on" | "1" | "yes" | "true" | "y" => Ok(true),
        "off" | "0" | "no" | "false" | "n" => Ok(false),
        _ => Err(format!("{} must be on or off (got: {})", label, value)),
    }
}

pub fn install_url() -> String {
    format!(
        "https://raw.githubusercontent.com/{}/v{}/install.sh",
        REPO,
        env!("CARGO_PKG_VERSION")
    )
}

// ---------------------------------------------------------------- helpers
pub fn reload(cfg: &mut Config, restart: bool) -> Result<(), String> {
    let problems = cfg.validate();
    if !problems.is_empty() {
        return Err(format!("configuration problem: {}", problems.join("; ")));
    }
    cfg.save()?;
    if restart {
        if service::available() && service::unit_path().exists() {
            match service::apply(cfg) {
                Ok(()) => println!("Service restarted."),
                Err(e) => logger::warn(&format!(
                    "The config is saved, but the service did not restart: {}",
                    e
                )),
            }
        } else {
            logger::warn(
                "The service is not installed here. The config file is written, but nothing was started.",
            );
        }
    }
    Ok(())
}

pub fn header(cfg: &Config) {
    let detail = if cfg.role == "iran" {
        format!(
            "Iran entry server | public IPv6 {} | tunnel port {} | tunnels: {}",
            if cfg.public_addr.is_empty() { "-" } else { &cfg.public_addr },
            cfg.tunnel_port,
            cfg.tunnels.len()
        )
    } else if cfg.role == "foreign" {
        format!(
            "Foreign panel server | Iran peer {} | tunnels: {}",
            util::hostport(
                if cfg.foreign_addr.is_empty() { "-" } else { &cfg.foreign_addr },
                cfg.tunnel_port
            ),
            cfg.tunnels.len()
        )
    } else {
        "not configured - run setup first".to_string()
    };
    println!("{}", "=".repeat(68));
    println!(" Tunnel {} - IPv6 reverse tunnel (Rust + Tokio)", env!("CARGO_PKG_VERSION"));
    println!(" {}", detail);
    println!("{}", "=".repeat(68));
}

fn write_pair_file(text: &str) {
    let _ = util::write_private(&config::Config::path().with_file_name("pair.txt"), &format!("{}\n", text));
}

fn iran_note(cfg: &Config) {
    if cfg.role == "iran" {
        println!("Note: on the Iran server the tunnel list is a record for status.");
        println!("Run the same command on the foreign server so the relay opens the port.");
    }
}

// ------------------------------------------------------------------ setup
fn setup_iran(mut cfg: Config, args: &SetupArgs, interactive: bool) -> i32 {
    cfg.role = "iran".into();
    if let Some(port) = args.tunnel_port {
        cfg.tunnel_port = port;
    } else if interactive {
        cfg.tunnel_port = prompt_int("Tunnel port (IPv6 control port)", cfg.tunnel_port)
            .unwrap_or_else(|e| die(&e));
    }
    if let Some(bind) = &args.bind_addr {
        cfg.bind_addr = if bind.is_empty() { "::".into() } else { bind.clone() };
    }
    if cfg.bind_addr.is_empty() {
        cfg.bind_addr = "::".into();
    }
    let mut addr = match &args.public_addr {
        Some(value) => value.clone(),
        None => cfg.public_addr.clone(),
    };
    if addr.is_empty() {
        let detected = util::detect_ipv6();
        addr = if interactive {
            prompt("Public IPv6 address of this server", &detected).unwrap_or_else(|e| die(&e))
        } else {
            detected
        };
    }
    if addr.is_empty() {
        die("I cannot detect a public IPv6 address. Add --public-addr <IPv6>, for example: --public-addr 2001:db8::1");
    }
    if let Err(e) = cfg.set_public_addr(&addr) {
        die(&e);
    }
    if cfg.token.is_empty() {
        cfg.token = util::rand_hex(24);
    }
    if let Some(port) = args.api_port {
        cfg.api_port = port;
    }
    let problems = cfg.validate();
    if !problems.is_empty() {
        die(&problems.join("; "));
    }
    if let Err(e) = cfg.save() {
        die(&e);
    }
    let pair_text = cfg.make_pair().unwrap_or_else(|e| die(&e));
    write_pair_file(&pair_text);
    println!();
    println!("Iran entry server is configured.");
    println!("  tunnel port : {} (TCP over IPv6)", cfg.tunnel_port);
    println!("  public IPv6 : {}", cfg.public_addr);
    println!("  listen      : {} (accepts IPv4 and IPv6 users on public ports)", cfg.bind_addr);
    println!("  config file : {}", Config::path().display());
    println!();
    println!("Pairing code for the foreign server (keep it secret):");
    println!("{}", pair_text);
    if !cfg.tunnels.is_empty() {
        let names: Vec<String> = cfg.tunnels.iter().map(|t| t.name.clone()).collect();
        println!();
        println!("Recorded tunnels: {}", names.join(", "));
    }
    println!();
    println!("Next steps:");
    println!(" 1. On the foreign server run:");
    println!("    curl -fsSL {} | sudo bash", install_url());
    println!(" 2. Choose Foreign server and paste the pairing code.");
    println!(" 3. Open the tunnel port {} and every public port on this server firewall (TCP and UDP).", cfg.tunnel_port);
    if !args.no_service {
        match service::install(&cfg) {
            Ok(true) => println!("Service installed, enabled at boot and started."),
            Ok(false) => {}
            Err(e) => logger::warn(&format!("service install: {}", e)),
        }
    }
    0
}

fn setup_foreign(mut cfg: Config, args: &SetupArgs, interactive: bool) -> i32 {
    cfg.role = "foreign".into();
    let mut pair_text = args.pair.clone();
    if interactive && pair_text.is_none() && args.server.is_none() {
        println!();
        println!("Paste the pairing code from the Iran server (starts with {}).", PAIR_PREFIX);
        println!("Leave it empty to type the server address and token by hand.");
        pair_text = Some(prompt("Pairing code", "").unwrap_or_else(|e| die(&e)));
    }
    let pair_text = pair_text.unwrap_or_default();
    if !pair_text.trim().is_empty() {
        let data = config::read_pair(&pair_text).unwrap_or_else(|e| die(&e));
        if let Err(e) = cfg.apply_pair(&data) {
            die(&e);
        }
    } else {
        let mut server = match &args.server {
            Some(value) => value.clone(),
            None => cfg.foreign_addr.clone(),
        };
        if server.is_empty() && interactive {
            server = prompt("IPv6 address of the Iran server", &util::detect_ipv6())
                .unwrap_or_else(|e| die(&e));
        }
        if server.is_empty() {
            die("Give the Iran server address with --server <IPv6> or use --pair <code>.");
        }
        if let Err(e) = cfg.set_foreign_addr(&server) {
            die(&e);
        }
        if let Some(port) = args.port {
            cfg.tunnel_port = port;
        } else if interactive && args.server.is_none() {
            cfg.tunnel_port = prompt_int("Tunnel port on the Iran server", cfg.tunnel_port)
                .unwrap_or_else(|e| die(&e));
        }
        let mut token = match &args.token {
            Some(value) => value.clone(),
            None => cfg.token.clone(),
        };
        if token.is_empty() && interactive {
            token = prompt("Token from the Iran server", "").unwrap_or_else(|e| die(&e));
        }
        if token.is_empty() {
            die("The token is missing. Use --pair <code> or --token <token>.");
        }
        cfg.token = token;
    }
    if let Some(port) = args.tunnel_port {
        cfg.tunnel_port = port;
    }
    if let Some(port) = args.api_port {
        cfg.api_port = port;
    }
    let problems = cfg.validate();
    if !problems.is_empty() {
        die(&problems.join("; "));
    }
    if let Err(e) = cfg.save() {
        die(&e);
    }
    println!();
    println!("Foreign panel server is configured.");
    println!("  Iran peer   : {} (IPv6)", util::hostport(&cfg.foreign_addr, cfg.tunnel_port));
    println!("  config file : {}", Config::path().display());
    println!("  tunnels     : {}", cfg.tunnels.len());
    println!();
    println!("Next steps:");
    println!(" 1. Add each panel inbound: sudo tunnel new  (or from the menu: New tunnel)");
    println!(" 2. Open the matching public ports on the Iran server firewall (TCP and/or UDP).");
    println!(" 3. Point the panel inbound address to the Iran subdomain (Cloudflare). Users connect to Iran.");
    if !args.no_service {
        match service::install(&cfg) {
            Ok(true) => println!("Service installed, enabled at boot and started."),
            Ok(false) => {}
            Err(e) => logger::warn(&format!("service install: {}", e)),
        }
    }
    0
}

pub fn cmd_setup(args: &SetupArgs) -> i32 {
    if !args.no_service && !util::is_root() {
        die("Run setup with sudo.");
    }
    util::ensure_dirs();
    let cfg = Config::load();
    let mut role = match &args.role {
        Some(value) => match config::role_normalize(value) {
            Some(role) => role.to_string(),
            None => die("Role must be iran (entry) or foreign (panel)."),
        },
        None => cfg.role.clone(),
    };
    let interactive = args.role.is_none();
    if role.is_empty() {
        if interactive {
            println!("Tunnel {} setup", env!("CARGO_PKG_VERSION"));
            println!("Which server is this?");
            println!("  1) Iran server (entry, public IPv6, users connect here)");
            println!("  2) Foreign server (panel server, runs the VPN panel)");
            let choice = prompt("Select", "1").unwrap_or_else(|e| die(&e)).to_lowercase();
            role = match config::role_normalize(&choice) {
                Some(value) => value.to_string(),
                None => {
                    if choice == "1" {
                        "iran".into()
                    } else {
                        "foreign".into()
                    }
                }
            };
        } else {
            die("No terminal for the questions. Add --role iran or --role foreign with the options.");
        }
    }
    if role == "iran" {
        setup_iran(cfg, args, interactive)
    } else {
        setup_foreign(cfg, args, interactive)
    }
}

pub fn cmd_pair() -> i32 {
    let cfg = Config::load();
    if cfg.role != "iran" {
        die("Pairing codes come from the Iran server (entry).");
    }
    let text = cfg.make_pair().unwrap_or_else(|e| die(&e));
    write_pair_file(&text);
    println!("{}", text);
    0
}

pub fn cmd_connect(args: &ConnectArgs) -> i32 {
    let mut cfg = Config::load();
    if cfg.role != "foreign" {
        die("Run connect on the foreign server (panel server).");
    }
    let text = match &args.pair {
        Some(value) if value != "-" => value.clone(),
        _ => prompt("Pairing code from the Iran server", "").unwrap_or_else(|e| die(&e)),
    };
    let data = config::read_pair(&text).unwrap_or_else(|e| die(&e));
    if let Err(e) = cfg.apply_pair(&data) {
        die(&e);
    }
    if let Err(e) = reload(&mut cfg, !args.no_restart) {
        die(&e);
    }
    println!(
        "Connected to the Iran server at {} (IPv6).",
        util::hostport(&cfg.foreign_addr, cfg.tunnel_port)
    );
    if cfg.tunnels.is_empty() {
        println!("Add a tunnel next with: sudo tunnel new");
    } else {
        let names: Vec<String> = cfg.tunnels.iter().map(|t| t.name.clone()).collect();
        println!("Tunnels: {}", names.join(", "));
    }
    0
}

// ----------------------------------------------------------------- tunnels
/// Print the result of a port list and return (added, updated, unchanged, failed).
pub fn report_batch(
    cfg: &Config,
    outcomes: &[config::BatchOutcome],
) -> (usize, usize, usize, usize) {
    let mut added = 0;
    let mut updated = 0;
    let mut unchanged = 0;
    let mut failed = 0;
    for outcome in outcomes {
        match outcome.kind {
            config::BatchKind::Added => {
                added += 1;
                println!(
                    "Added tunnel '{}': public {}/{} on the Iran server -> panel 127.0.0.1:{} on the foreign server.",
                    outcome.name, outcome.port, outcome.proto, outcome.port
                );
            }
            config::BatchKind::Updated => {
                updated += 1;
                println!(
                    "Updated tunnel '{}' to {}: public {}/{} -> panel 127.0.0.1:{}.",
                    outcome.name, outcome.proto, outcome.port, outcome.proto, outcome.port
                );
            }
            config::BatchKind::Unchanged => {
                unchanged += 1;
                println!(
                    "Tunnel '{}' already has port {}/{} (no change).",
                    outcome.name, outcome.port, outcome.proto
                );
            }
            config::BatchKind::Failed => {
                failed += 1;
                println!("  port {}: {}", outcome.port, outcome.message);
            }
        }
    }
    println!(
        "Batch result: {} added, {} updated, {} unchanged, {} failed.",
        added, updated, unchanged, failed
    );
    if added + updated > 0 {
        println!("Open the public ports above on the Iran server firewall (TCP and/or UDP).");
        iran_note(cfg);
    }
    (added, updated, unchanged, failed)
}

pub fn cmd_new(args: &NewArgs) -> i32 {
    let mut cfg = Config::load();
    if cfg.role.is_empty() {
        die("Tunnel is not configured yet. Run: sudo tunnel setup");
    }
    if let Some(list) = &args.ports {
        let ports = config::parse_ports(list).unwrap_or_else(|e| die(&e));
        let proto = args.proto.as_deref().unwrap_or("both");
        let outcomes = cfg.add_batch(&ports, proto).unwrap_or_else(|e| die(&e));
        let (added, updated, _unchanged, failed) = report_batch(&cfg, &outcomes);
        if added + updated > 0 {
            if let Err(e) = reload(&mut cfg, true) {
                die(&e);
            }
        }
        if failed > 0 {
            die(&format!("{} port(s) failed.", failed));
        }
        return 0;
    }
    let local = match args.local {
        Some(value) => value,
        None => die("Give the panel port with --local, or a port list with --ports 443,8443, for example: sudo tunnel new --ports 443,8443 --proto both"),
    };
    let tunnel = match cfg.add_tunnel(local, args.remote, args.proto.as_deref().unwrap_or("both"), args.name.as_deref()) {
        Ok(tunnel) => tunnel,
        Err(e) => die(&e),
    };
    if let Err(e) = reload(&mut cfg, true) {
        die(&e);
    }
    println!(
        "Tunnel '{}' added: public {}/{} on the Iran server -> panel 127.0.0.1:{} on the foreign server.",
        tunnel.name, tunnel.remote_port, tunnel.proto, tunnel.local_port
    );
    println!(
        "Open public port {} ({}) on the Iran server firewall.",
        tunnel.remote_port, tunnel.proto
    );
    iran_note(&cfg);
    0
}

pub fn cmd_edit(args: &EditArgs) -> i32 {
    let mut cfg = Config::load();
    if cfg.role.is_empty() {
        die("Tunnel is not configured yet. Run: sudo tunnel setup");
    }
    let name = match &args.name {
        Some(value) => value.clone(),
        None => die("Give the tunnel name: sudo tunnel edit <name> [--remote 443] [--local 443] [--proto both]"),
    };
    if cfg.find_tunnel(&name).is_none() {
        let existing: Vec<String> = cfg.tunnels.iter().map(|t| t.name.clone()).collect();
        die(&format!(
            "tunnel '{}' does not exist. Tunnels: {}",
            name,
            if existing.is_empty() { "none".to_string() } else { existing.join(", ") }
        ));
    }
    let tunnel = match cfg.edit_tunnel(
        &name,
        args.new_name.as_deref(),
        args.local,
        args.remote,
        args.proto.as_deref(),
    ) {
        Ok(tunnel) => tunnel,
        Err(e) => die(&e),
    };
    if let Err(e) = reload(&mut cfg, true) {
        die(&e);
    }
    println!(
        "Tunnel '{}' updated: public {}/{} -> panel 127.0.0.1:{}.",
        tunnel.name, tunnel.remote_port, tunnel.proto, tunnel.local_port
    );
    iran_note(&cfg);
    0
}

pub fn cmd_delete(args: &DeleteArgs) -> i32 {
    let mut cfg = Config::load();
    if cfg.role.is_empty() {
        die("Tunnel is not configured yet. Run: sudo tunnel setup");
    }
    let name = match &args.name {
        Some(value) => value.clone(),
        None => die("Give the tunnel name: sudo tunnel delete <name> [--yes]"),
    };
    if cfg.find_tunnel(&name).is_none() {
        die(&format!("tunnel '{}' does not exist", name));
    }
    if !args.yes {
        let ok = prompt_bool(&format!("Delete tunnel '{}'", name), false).unwrap_or_else(|e| die(&e));
        if !ok {
            println!("Cancelled.");
            return 0;
        }
    }
    if let Err(e) = cfg.delete_tunnel(&name) {
        die(&e);
    }
    if let Err(e) = reload(&mut cfg, true) {
        die(&e);
    }
    println!("Tunnel '{}' deleted.", name);
    iran_note(&cfg);
    0
}

pub fn cmd_list(args: &ListArgs) -> i32 {
    let cfg = Config::load();
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({"role": cfg.role, "tunnels": cfg.tunnels}))
                .unwrap_or_else(|_| "{}".into())
        );
        return 0;
    }
    if cfg.tunnels.is_empty() {
        println!("No tunnels yet. Add one with: sudo tunnel new");
        if cfg.role == "foreign" {
            println!("Example: sudo tunnel new --name vless-443 --local 443 --remote 443 --proto both");
        }
        return 0;
    }
    println!("{:<16} {:<8} {:<6} {:<12}", "TUNNEL", "PUBLIC", "PROTO", "PANEL PORT");
    for item in &cfg.tunnels {
        println!(
            "{:<16} {:<8} {:<6} {:<12}",
            item.name, item.remote_port, item.proto, item.local_port
        );
    }
    if cfg.role == "foreign" {
        let proxies: Vec<String> = cfg.expected_proxies().into_iter().map(|p| p.name).collect();
        println!();
        println!("Relay proxies ({}): {}", proxies.len(), proxies.join(", "));
    }
    0
}

// ------------------------------------------------------------------ status
pub fn collect_status(cfg: &Config) -> serde_json::Value {
    let admin = util::http_get_json(cfg.api_port(), "/api/status");
    let api_ok = admin.is_some();
    let connected = admin
        .as_ref()
        .and_then(|a| a["connected"].as_bool())
        .unwrap_or(false);
    let tunnels: Vec<serde_json::Value> = cfg
        .tunnels
        .iter()
        .map(|tunnel| {
            let mut item = json!({
                "name": tunnel.name,
                "local_port": tunnel.local_port,
                "remote_port": tunnel.remote_port,
                "proto": tunnel.proto,
            });
            if cfg.role == "foreign" && (tunnel.proto == "tcp" || tunnel.proto == "both") {
                item["panel_up"] = json!(util::tcp_open(tunnel.local_port, Duration::from_millis(400)));
            }
            item
        })
        .collect();
    let mut proxies = Vec::new();
    if let Some(admin) = &admin {
        if let Some(list) = admin["proxies"].as_array() {
            for entry in list {
                let mut item = entry.clone();
                item["status"] = json!(if connected { "online" } else { "offline" });
                item["online"] = json!(connected);
                proxies.push(item);
            }
        }
    }
    let mut info = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "role": cfg.role,
        "service": service::status(),
        "api": api_ok,
        "connected": connected,
        "tunnel_port": cfg.tunnel_port,
        "udp_packet_size": cfg.udp_packet_size,
        "tunnels": tunnels,
        "proxies": proxies,
    });
    if cfg.role == "iran" {
        info["public_addr"] = json!(cfg.public_addr);
        info["bind_addr"] = json!(cfg.bind_addr);
    }
    if cfg.role == "foreign" {
        info["foreign_addr"] = json!(cfg.foreign_addr);
        info["transport"] = json!(cfg.transport);
        info["pool"] = json!(cfg.pool);
    }
    if let Some(admin) = &admin {
        if let Some(sessions) = admin.get("sessions") {
            info["sessions"] = sessions.clone();
        }
        if let Some(streams) = admin.get("streams") {
            info["streams"] = streams.clone();
        }
    }
    info
}

fn proxy_tunnel_name(cfg: &Config, proxy_name: &str) -> String {
    for tunnel in &cfg.tunnels {
        if proxy_name == format!("{}-tcp", tunnel.name) || proxy_name == format!("{}-udp", tunnel.name) {
            return tunnel.name.clone();
        }
    }
    proxy_name.to_string()
}

pub fn cmd_status(args: &StatusArgs) -> i32 {
    let cfg = Config::load();
    if cfg.role.is_empty() {
        die("Tunnel is not configured yet. Run: sudo tunnel setup");
    }
    let info = collect_status(&cfg);
    if args.json {
        println!("{}", serde_json::to_string_pretty(&info).unwrap_or_else(|_| "{}".into()));
        return 0;
    }
    header(&cfg);
    let svc = &info["service"];
    println!(
        "service : {} ({})",
        svc["state"].as_str().unwrap_or("unknown"),
        if svc["enabled"].as_bool().unwrap_or(false) {
            "enabled at boot"
        } else {
            "not enabled"
        }
    );
    println!(
        "api     : {} (127.0.0.1:{})",
        if info["api"].as_bool().unwrap_or(false) { "ok" } else { "unreachable" },
        cfg.api_port()
    );
    println!("daemon  : {}", if info["connected"].as_bool().unwrap_or(false) { "connected" } else { "not connected" });
    if cfg.role == "iran" {
        println!(
            "listen  : {} | tunnel port {}/TCP over IPv6 | transport TCP / WS | public IPv6 {}",
            cfg.bind_addr, cfg.tunnel_port, cfg.public_addr
        );
    } else {
        println!(
            "peer    : {} over IPv6 | transport {} | pool {} connection(s)",
            util::hostport(&cfg.foreign_addr, cfg.tunnel_port),
            cfg.transport,
            cfg.pool
        );
    }
    if info["api"].as_bool().unwrap_or(false) && info["sessions"].is_u64() {
        println!("sessions: {}", info["sessions"].as_u64().unwrap_or(0));
    }
    let proxies = info["proxies"].as_array().cloned().unwrap_or_default();
    if !cfg.tunnels.is_empty() {
        println!();
        println!("{:<16} {:<7} {:<6} {:<7} {:<8} {}", "TUNNEL", "PUBLIC", "PROTO", "PANEL", "STATE", "INFO");
        for tunnel in &info["tunnels"].as_array().cloned().unwrap_or_default() {
            let name = tunnel["name"].as_str().unwrap_or("");
            let proto = tunnel["proto"].as_str().unwrap_or("");
            let protos: Vec<&str> = match proto {
                "both" => vec!["tcp", "udp"],
                other => vec![other],
            };
            for one in protos {
                let pname = format!("{}-{}", name, one);
                let entry = proxies.iter().find(|p| p["name"].as_str() == Some(pname.as_str()));
                let state = match entry {
                    Some(p) if p["online"].as_bool().unwrap_or(false) => "online".to_string(),
                    Some(p) => p["status"].as_str().unwrap_or("offline").to_string(),
                    None => if info["api"].as_bool().unwrap_or(false) { "offline".to_string() } else { "unknown".to_string() },
                };
                let panel = if one == "tcp" {
                    if tunnel["panel_up"].as_bool().unwrap_or(false) { "up" } else { "down" }
                } else {
                    "-"
                };
                println!(
                    "{:<16} {:<7} {:<6} {:<7} {:<8} {}",
                    name,
                    tunnel["remote_port"],
                    one,
                    panel,
                    state,
                    if entry.is_some() {
                        format!(
                            "active={} total={}",
                            entry.unwrap()["active"].as_u64().unwrap_or(0),
                            entry.unwrap()["total"].as_u64().unwrap_or(0)
                        )
                    } else {
                        String::new()
                    }
                );
            }
        }
    }
    for entry in &proxies {
        let pname = entry["name"].as_str().unwrap_or("");
        let known = cfg.tunnels.iter().any(|t| {
            pname == format!("{}-tcp", t.name) || pname == format!("{}-udp", t.name)
        });
        if !known {
            println!(
                "{:<16} {:<7} {:<6} {:<7} {:<8} {}",
                proxy_tunnel_name(&cfg, pname),
                entry["remote_port"],
                entry["proto"].as_str().unwrap_or("-"),
                "-",
                entry["status"].as_str().unwrap_or("offline"),
                format!("active={}", entry["active"].as_u64().unwrap_or(0))
            );
        }
    }
    if cfg.role == "iran" && info["api"].as_bool().unwrap_or(false) && proxies.is_empty() {
        println!("No client is connected yet. Run setup on the foreign server.");
    }
    if !info["api"].as_bool().unwrap_or(false) {
        println!();
        println!("The Tunnel service is not running (or its API port {} is closed).", cfg.api_port());
    }
    0
}

// ---------------------------------------------------------------- service
pub fn cmd_start() -> i32 {
    let cfg = Config::load();
    if cfg.role.is_empty() {
        die("Tunnel is not configured yet. Run: sudo tunnel setup");
    }
    if !service::start() {
        die("Cannot start the service (systemd is not available, or run with sudo).");
    }
    println!("Service started ({}).", cfg.role);
    0
}

pub fn cmd_stop() -> i32 {
    if !service::stop() {
        die("Cannot stop the service (systemd is not available, or run with sudo).");
    }
    println!("Service stopped.");
    0
}

pub fn cmd_restart() -> i32 {
    if !service::restart() {
        die("Cannot restart the service (systemd is not available, or run with sudo).");
    }
    println!("Service restarted.");
    0
}

pub fn cmd_enable() -> i32 {
    if !service::enable() {
        die("Cannot enable the service (systemd is not available, or run with sudo).");
    }
    println!("Service will start at boot.");
    0
}

pub fn cmd_disable() -> i32 {
    if !service::disable() {
        die("Cannot disable the service (systemd is not available, or run with sudo).");
    }
    println!("Service will not start at boot.");
    0
}

pub fn cmd_logs(args: &LogsArgs) -> i32 {
    let path = util::log_dir().join("tunnel.log");
    if !path.exists() {
        println!("No log file yet: {}", path.display());
        return 0;
    }
    let text = fs::read_to_string(&path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(args.lines);
    println!("==> {} <==", path.display());
    for line in &lines[start..] {
        println!("{}", line);
    }
    if args.follow {
        let mut offset = text.len() as u64;
        loop {
            std::thread::sleep(Duration::from_millis(300));
            if let Ok(mut file) = fs::File::open(&path) {
                let len = file.metadata().map(|m| m.len()).unwrap_or(0);
                if len < offset {
                    offset = 0;
                }
                if len > offset {
                    use std::io::Seek;
                    let _ = file.seek(std::io::SeekFrom::Start(offset));
                    let mut buf = String::new();
                    if file.read_to_string(&mut buf).is_ok() && !buf.is_empty() {
                        print!("{}", buf);
                        offset = len;
                    }
                }
            }
        }
    }
    0
}

// -------------------------------------------------------------------- tune
pub fn cmd_tune(args: &TuneArgs) -> i32 {
    if args.verify {
        println!("{}", tune::verify_text());
        return 0;
    }
    if args.rollback {
        if !util::is_root() {
            die("Run tune --rollback with sudo.");
        }
        match tune::rollback() {
            Ok(text) => println!("{}", text),
            Err(e) => die(&e),
        }
        return 0;
    }
    let mut cfg = Config::load();
    if cfg.role.is_empty() {
        die("Tunnel is not configured yet. Run: sudo tunnel setup");
    }
    let mut changed = false;
    if args.disable {
        cfg.tuning.enabled = false;
        changed = true;
    }
    if args.enable {
        cfg.tuning.enabled = true;
        changed = true;
    }
    if let Some(value) = args.interval {
        cfg.tuning.interval_min = value.max(5);
        changed = true;
    }
    if let Some(value) = &args.bbr {
        cfg.tuning.bbr = parse_onoff(value, "--bbr").unwrap_or_else(|e| die(&e));
        changed = true;
    }
    if let Some(value) = &args.mtu_auto {
        cfg.tuning.mtu_auto = parse_onoff(value, "--mtu-auto").unwrap_or_else(|e| die(&e));
        changed = true;
    }
    if let Some(value) = &args.probe_target {
        cfg.tuning.probe_target = value.trim().to_string();
        changed = true;
    }
    if changed {
        if let Err(e) = cfg.save() {
            die(&e);
        }
        if service::available() && service::unit_path().exists() {
            if let Err(e) = service::refresh_timer(&cfg) {
                logger::warn(&format!("tuning timer: {}", e));
            }
        }
        if !args.quiet {
            println!(
                "Tuning: {}, every {} minutes, bbr={}, mtu_auto={}",
                if cfg.tuning.enabled { "on" } else { "off" },
                cfg.tuning.interval_min,
                if cfg.tuning.bbr { "on" } else { "off" },
                if cfg.tuning.mtu_auto { "on" } else { "off" }
            );
        }
    }
    if args.now || args.apply {
        if !util::is_root() {
            die("Run tune --apply with sudo.");
        }
        let report = tune::apply(&cfg);
        if !args.quiet {
            println!("{}", tune::summary(&report));
        }
        if report.errors.iter().any(|e| e.contains("tcp_congestion_control")) {
            return 1;
        }
        return 0;
    }
    if args.show {
        match tune::last_report() {
            Some(report) => println!("{}", tune::summary(&report)),
            None => println!("No tuning report yet. Run: sudo tunnel tune --apply"),
        }
        return 0;
    }
    if !changed {
        println!(
            "Tuning: {}, every {} minutes, bbr={}, mtu_auto={}, probe={}",
            if cfg.tuning.enabled { "on" } else { "off" },
            cfg.tuning.interval_min,
            if cfg.tuning.bbr { "on" } else { "off" },
            if cfg.tuning.mtu_auto { "on" } else { "off" },
            if cfg.tuning.probe_target.is_empty() {
                let t = tune::target(&cfg);
                if t.is_empty() { "-".to_string() } else { t }
            } else {
                cfg.tuning.probe_target.clone()
            }
        );
    }
    0
}

// ----------------------------------------------------------------- setting
pub fn cmd_setting(args: &SettingArgs) -> i32 {
    let mut cfg = Config::load();
    if cfg.role.is_empty() {
        die("Tunnel is not configured yet. Run: sudo tunnel setup");
    }
    let mut changed = false;
    if let Some(port) = args.tunnel_port {
        if port == 0 {
            die("The tunnel port must be 1-65535.");
        }
        cfg.tunnel_port = port;
        changed = true;
    }
    if let Some(token) = &args.token {
        if token.is_empty() {
            die("The token cannot be empty.");
        }
        cfg.token = token.clone();
        changed = true;
    }
    if let Some(addr) = &args.public_addr {
        if cfg.role != "iran" {
            die("--public-addr is for the Iran server. Use --server on the foreign server.");
        }
        if let Err(e) = cfg.set_public_addr(addr) {
            die(&e);
        }
        changed = true;
    }
    if let Some(addr) = &args.server {
        if cfg.role != "foreign" {
            die("--server is for the foreign server. Use --public-addr on the Iran server.");
        }
        if let Err(e) = cfg.set_foreign_addr(addr) {
            die(&e);
        }
        changed = true;
    }
    if let Some(port) = args.api_port {
        cfg.api_port = port;
        changed = true;
    }
    if let Some(size) = args.udp_packet_size {
        cfg.udp_packet_size = size;
        changed = true;
    }
    if let Some(value) = &args.transport {
        if cfg.role != "foreign" {
            die("--transport is for the foreign server (the Iran server accepts tcp and ws on the same port).");
        }
        let value = value.trim().to_lowercase();
        if !config::TRANSPORTS.contains(&value.as_str()) {
            die("transport must be tcp or ws.");
        }
        cfg.transport = value;
        changed = true;
    }
    if let Some(value) = args.pool {
        if cfg.role != "foreign" {
            die("--pool is for the foreign server.");
        }
        if value == 0 || value > config::MAX_POOL {
            die(&format!("pool must be 1-{}.", config::MAX_POOL));
        }
        cfg.pool = value;
        changed = true;
    }
    if !changed {
        println!("Current settings:");
        println!("  tunnel port     : {}", cfg.tunnel_port);
        if cfg.role == "iran" {
            println!("  public IPv6     : {}", cfg.public_addr);
            println!("  bind address    : {}", cfg.bind_addr);
        } else {
            println!("  Iran IPv6       : {}", cfg.foreign_addr);
            println!("  transport       : {}", cfg.transport);
            println!("  pool            : {} connection(s)", cfg.pool);
        }
        println!("  token           : {} characters", cfg.token.len());
        println!("  udp packet size : {}", cfg.udp_packet_size);
        println!("  API port        : {}", cfg.api_port());
        println!();
        println!("Change one with --tunnel-port, --server/--public-addr, --token, --udp-packet-size, --api-port, --transport or --pool.");
        println!("Or open the menu (sudo tunnel) and choose Edit settings.");
        return 0;
    }
    if let Err(e) = reload(&mut cfg, true) {
        die(&e);
    }
    println!("Settings saved.");
    println!(
        "tunnel port: {} | udp packet size: {} | API port: {}",
        cfg.tunnel_port,
        cfg.udp_packet_size,
        cfg.api_port()
    );
    if args.server.is_some() || args.public_addr.is_some() || args.token.is_some() || args.tunnel_port.is_some() {
        if cfg.role == "iran" {
            println!("Run the same change on the foreign server, or copy the new pairing code (sudo tunnel pair).");
        } else {
            println!("Make sure the Iran server uses the same tunnel port and token.");
        }
    }
    0
}

// ------------------------------------------------------------------ update
pub fn release_target() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        _ => "",
    }
}

fn find_binary(dir: &std::path::Path) -> Option<PathBuf> {
    let direct = dir.join("tunnel");
    if direct.is_file() {
        return Some(direct);
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let nested = entry.path().join("tunnel");
        if nested.is_file() {
            return Some(nested);
        }
    }
    None
}

pub fn cmd_update(args: &UpdateArgs) -> i32 {
    if !util::is_root() {
        die("Run update with sudo.");
    }
    let target = release_target();
    if target.is_empty() {
        die("update is only available for Linux amd64 or arm64.");
    }
    let api = format!("https://api.github.com/repos/{}/releases/latest", REPO);
    let (code, out, err) = util::run_cmd(
        "curl",
        &["-fsSL", "--max-time", "20", "-H", "User-Agent: tunnel", &api],
    );
    if code != 0 {
        die(&format!("Cannot reach GitHub: {}", err.trim()));
    }
    let data: serde_json::Value = serde_json::from_str(&out).unwrap_or(serde_json::Value::Null);
    let tag = data["tag_name"].as_str().unwrap_or("").to_string();
    if tag.is_empty() {
        die("No release found.");
    }
    if tag.trim_start_matches('v') == env!("CARGO_PKG_VERSION") && !args.force {
        println!("Already on the latest version ({}).", tag);
        return 0;
    }
    let version = tag.trim_start_matches('v');
    let url = format!(
        "https://github.com/{}/releases/download/{}/tunnel-{}-{}.tar.gz",
        REPO, tag, version, target
    );
    let tmp = std::env::temp_dir().join(format!("tunnel-update-{}", util::rand_hex(4)));
    let src = tmp.join("src");
    if let Err(e) = fs::create_dir_all(&src) {
        die(&format!("cannot create {}: {}", src.display(), e));
    }
    let archive = tmp.join("update.tar.gz");
    let (code, _, err) = util::run_cmd(
        "curl",
        &["-fsSL", "--retry", "3", "-o", &archive.display().to_string(), &url],
    );
    if code != 0 {
        let _ = fs::remove_dir_all(&tmp);
        die(&format!("Download failed: {}", err.trim()));
    }
    let (code, _, err) = util::run_cmd(
        "tar",
        &["-xzf", &archive.display().to_string(), "-C", &src.display().to_string()],
    );
    if code != 0 {
        let _ = fs::remove_dir_all(&tmp);
        die(&format!("Cannot extract the update: {}", err.trim()));
    }
    let binary = match find_binary(&src) {
        Some(path) => path,
        None => {
            let _ = fs::remove_dir_all(&tmp);
            die("The release bundle does not contain the tunnel binary.");
        }
    };
    let dest_dir = util::opt_dir().join("bin");
    let _ = fs::create_dir_all(&dest_dir);
    let dest = dest_dir.join("tunnel");
    let staging = dest_dir.join("tunnel.new");
    if let Err(e) = fs::copy(&binary, &staging) {
        let _ = fs::remove_dir_all(&tmp);
        die(&format!("Cannot install the new binary: {}", e));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&staging, fs::Permissions::from_mode(0o755));
    }
    if let Err(e) = fs::rename(&staging, &dest) {
        let _ = fs::remove_dir_all(&tmp);
        die(&format!("Cannot replace the binary: {}", e));
    }
    let _ = fs::remove_dir_all(&tmp);
    if service::available() && service::unit_path().exists() {
        if !service::restart() {
            logger::warn("The binary is updated, but the service did not restart. Run: sudo tunnel restart");
        }
    }
    let cfg = Config::load();
    if !cfg.role.is_empty() {
        if let Err(e) = cfg.save() {
            logger::warn(&format!("The config file was not rewritten: {}", e));
        }
    }
    println!("Updated to {}.", tag);
    if cfg.role == "foreign" {
        println!(
            "Config file: transport {}, pool {} connection(s).",
            cfg.transport, cfg.pool
        );
    }
    0
}

pub fn cmd_uninstall(args: &UninstallArgs) -> i32 {
    if !util::is_root() {
        die("Run uninstall with sudo.");
    }
    if !args.yes {
        println!("This removes Tunnel, its service, its timer and its configuration.");
        let ok = prompt_bool("Continue", false).unwrap_or_else(|e| die(&e));
        if !ok {
            println!("Cancelled.");
            return 0;
        }
    }
    let removed = service::uninstall(false);
    println!("Tunnel removed.");
    for path in removed {
        println!("  removed {}", path);
    }
    0
}
