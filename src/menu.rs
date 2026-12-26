//! Interactive menu. Shown after install, and again with `sudo tunnel`.

use crate::commands::{self, prompt, prompt_bool, prompt_choice, prompt_int};
use crate::config::{self, Config, PROTOS};
use crate::service;
use crate::tune;
use crate::{ConnectArgs, ListArgs, LogsArgs, StatusArgs, UninstallArgs, UpdateArgs};

/// Clear the terminal before a new menu page. Piped output stays plain.
fn clear_screen() {
    use std::io::{IsTerminal, Write};
    let mut out = std::io::stdout();
    if out.is_terminal() {
        let _ = write!(out, "\x1b[2J\x1b[3J\x1b[H");
        let _ = out.flush();
    }
}

/// On a terminal, wait for Enter before the menu clears the result page.
fn pause_hint() {
    use std::io::{IsTerminal, Write};
    if std::io::stdout().is_terminal() {
        print!("\nPress Enter to return to the menu...");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
    }
}

fn menu_new(cfg: &mut Config) {
    println!();
    let raw_ports = match prompt(
        "Ports (one port, or comma-separated; each port uses the same port on both servers)",
        "443",
    ) {
        Ok(value) => value,
        Err(e) => {
            println!("  {}", e);
            return;
        }
    };
    let ports = match config::parse_ports(&raw_ports) {
        Ok(ports) => ports,
        Err(e) => {
            println!("  {}", e);
            return;
        }
    };
    let is_list = raw_ports.contains(',') || raw_ports.split_whitespace().count() > 1;
    if is_list || ports.len() > 1 {
        let proto = match prompt_choice("Protocol", &PROTOS, "both") {
            Ok(value) => value,
            Err(e) => {
                println!("  {}", e);
                return;
            }
        };
        match cfg.add_batch(&ports, &proto) {
            Ok(outcomes) => {
                let (added, updated, _unchanged, _failed) = commands::report_batch(cfg, &outcomes);
                if added + updated == 0 {
                    println!("  Nothing changed.");
                    return;
                }
                if let Err(e) = commands::reload(cfg, true) {
                    println!("  {}", e);
                }
            }
            Err(e) => println!("  {}", e),
        }
        return;
    }
    let local = ports[0];
    let remote = match prompt_int("Public port on the Iran server", local) {
        Ok(value) => value,
        Err(e) => {
            println!("  {}", e);
            return;
        }
    };
    let name = match prompt("Tunnel name", &format!("vpn-{}", remote)) {
        Ok(value) => value,
        Err(e) => {
            println!("  {}", e);
            return;
        }
    };
    let proto = match prompt_choice("Protocol", &PROTOS, "both") {
        Ok(value) => value,
        Err(e) => {
            println!("  {}", e);
            return;
        }
    };
    // A same-port tunnel that already exists: add the other protocol instead of failing.
    if local == remote {
        if let Some(old) = cfg
            .tunnels
            .iter()
            .find(|t| t.local_port == local && t.remote_port == remote)
            .cloned()
        {
            if old.proto == "both" || old.proto == proto {
                println!(
                    "Tunnel '{}' already has port {}/{} (no change).",
                    old.name, remote, old.proto
                );
                return;
            }
            let tunnel = match cfg.edit_tunnel(&old.name, None, None, None, Some("both")) {
                Ok(tunnel) => tunnel,
                Err(e) => {
                    println!("  {}", e);
                    return;
                }
            };
            if let Err(e) = commands::reload(cfg, true) {
                println!("  {}", e);
                return;
            }
            println!(
                "Tunnel '{}' updated: public {}/{} -> panel 127.0.0.1:{}.",
                tunnel.name, tunnel.remote_port, tunnel.proto, tunnel.local_port
            );
            return;
        }
    }
    let tunnel = match cfg.add_tunnel(local, Some(remote), &proto, Some(&name)) {
        Ok(tunnel) => tunnel,
        Err(e) => {
            println!("  {}", e);
            return;
        }
    };
    if let Err(e) = commands::reload(cfg, true) {
        println!("  {}", e);
        return;
    }
    println!(
        "Tunnel '{}' added: public {}/{} on the Iran server -> panel 127.0.0.1:{} on the foreign server.",
        tunnel.name, tunnel.remote_port, tunnel.proto, tunnel.local_port
    );
    println!(
        "Open public port {} ({}) on the Iran server firewall.",
        tunnel.remote_port, tunnel.proto
    );
    if cfg.role == "iran" {
        println!("Note: on the Iran server the tunnel list is a record for status.");
        println!("Run the same command on the foreign server so the relay opens the port.");
    }
}

fn menu_edit(cfg: &mut Config) {
    println!();
    if cfg.tunnels.is_empty() {
        println!("  No tunnels yet. Use New tunnel first.");
        return;
    }
    let names: Vec<String> = cfg.tunnels.iter().map(|t| t.name.clone()).collect();
    println!("Tunnels: {}", names.join(", "));
    let name = match prompt("Tunnel name to edit", &names[0]) {
        Ok(value) => value,
        Err(e) => {
            println!("  {}", e);
            return;
        }
    };
    let old = match cfg.find_tunnel(&name) {
        Some(tunnel) => tunnel.clone(),
        None => {
            println!("  tunnel '{}' does not exist", name);
            return;
        }
    };
    println!(
        "Current: public {}/{} -> panel 127.0.0.1:{}",
        old.remote_port, old.proto, old.local_port
    );
    let new_name = prompt("Name", &old.name).unwrap_or_else(|_| old.name.clone());
    let local = prompt_int("Panel port on the foreign server", old.local_port).unwrap_or(old.local_port);
    let remote = prompt_int("Public port on the Iran server", old.remote_port).unwrap_or(old.remote_port);
    let proto = prompt_choice("Protocol", &PROTOS, &old.proto).unwrap_or_else(|_| old.proto.clone());
    let tunnel = match cfg.edit_tunnel(&name, Some(&new_name), Some(local), Some(remote), Some(&proto)) {
        Ok(tunnel) => tunnel,
        Err(e) => {
            println!("  {}", e);
            return;
        }
    };
    if let Err(e) = commands::reload(cfg, true) {
        println!("  {}", e);
        return;
    }
    println!(
        "Tunnel '{}' updated: public {}/{} -> panel 127.0.0.1:{}.",
        tunnel.name, tunnel.remote_port, tunnel.proto, tunnel.local_port
    );
    if cfg.role == "iran" {
        println!("Note: on the Iran server the tunnel list is a record for status.");
        println!("Run the same command on the foreign server so the relay opens the port.");
    }
}

fn menu_delete(cfg: &mut Config) {
    println!();
    if cfg.tunnels.is_empty() {
        println!("  No tunnels yet.");
        return;
    }
    let names: Vec<String> = cfg.tunnels.iter().map(|t| t.name.clone()).collect();
    println!("Tunnels: {}", names.join(", "));
    let name = match prompt("Tunnel name to delete", names.last().map(|s| s.as_str()).unwrap_or("")) {
        Ok(value) => value,
        Err(e) => {
            println!("  {}", e);
            return;
        }
    };
    if cfg.find_tunnel(&name).is_none() {
        println!("  tunnel '{}' does not exist", name);
        return;
    }
    match prompt_bool(&format!("Delete tunnel '{}'", name), false) {
        Ok(true) => {}
        _ => {
            println!("  Cancelled.");
            return;
        }
    }
    if let Err(e) = cfg.delete_tunnel(&name) {
        println!("  {}", e);
        return;
    }
    if let Err(e) = commands::reload(cfg, true) {
        println!("  {}", e);
        return;
    }
    println!("Tunnel '{}' deleted.", name);
}

fn menu_settings(cfg: &mut Config) {
    println!();
    println!(
        "Current settings: tunnel port {}, {} {}",
        cfg.tunnel_port,
        if cfg.role == "iran" { "public IPv6" } else { "Iran IPv6" },
        if cfg.role == "iran" { &cfg.public_addr } else { &cfg.foreign_addr }
    );
    let port = prompt_int("Tunnel port", cfg.tunnel_port).unwrap_or(cfg.tunnel_port);
    if cfg.role == "iran" {
        let addr = prompt("Public IPv6 address", &cfg.public_addr).unwrap_or_else(|_| cfg.public_addr.clone());
        if let Err(e) = cfg.set_public_addr(&addr) {
            println!("  {}", e);
            return;
        }
    } else {
        let addr = prompt("Iran server IPv6 address", &cfg.foreign_addr).unwrap_or_else(|_| cfg.foreign_addr.clone());
        if let Err(e) = cfg.set_foreign_addr(&addr) {
            println!("  {}", e);
            return;
        }
    }
    let token = prompt("New token (empty = keep current)", "").unwrap_or_default();
    cfg.tunnel_port = port;
    if !token.is_empty() {
        cfg.token = token;
    }
    if cfg.role == "foreign" {
        println!(
            "Current transport: {} (the Iran server accepts tcp and ws on the same port).",
            cfg.transport
        );
        cfg.transport = prompt_choice("Transport", &config::TRANSPORTS, &cfg.transport)
            .unwrap_or_else(|_| cfg.transport.clone());
        let max_pool = config::MAX_POOL as u16;
        let pool = prompt_int(
            &format!("Connection pool (1-{})", max_pool),
            cfg.pool.clamp(1, config::MAX_POOL) as u16,
        )
        .unwrap_or(cfg.pool.min(config::MAX_POOL) as u16);
        cfg.pool = (pool as u32).clamp(1, config::MAX_POOL);
    }
    if let Err(e) = commands::reload(cfg, true) {
        println!("  {}", e);
        return;
    }
    println!("Settings saved. tunnel port {}, token {} characters.", cfg.tunnel_port, cfg.token.len());
    if cfg.role == "foreign" {
        println!("Transport {}, pool {} connection(s).", cfg.transport, cfg.pool);
    }
    if cfg.role == "iran" {
        println!("The foreign server needs the same settings. Copy the new pairing code with option 7 (Show pairing code).");
        if let Ok(text) = cfg.make_pair() {
            let _ = crate::util::write_private(&Config::path().with_file_name("pair.txt"), &format!("{}\n", text));
        }
    } else {
        println!("Make sure the Iran server uses the same tunnel port and token.");
    }
}

fn menu_tune(cfg: &mut Config) {
    println!();
    println!(
        "Tuning is {}, every {} minutes, bbr={}, mtu_auto={}, probe={}",
        if cfg.tuning.enabled { "on" } else { "off" },
        cfg.tuning.interval_min,
        if cfg.tuning.bbr { "on" } else { "off" },
        if cfg.tuning.mtu_auto { "on" } else { "off" },
        {
            let target = tune::target(cfg);
            if target.is_empty() { "-".to_string() } else { target }
        }
    );
    let choice = match prompt_choice(
        "Action",
        &["now", "verify", "rollback", "show", "on", "off", "interval", "bbr", "mtu"],
        "now",
    ) {
        Ok(value) => value,
        Err(e) => {
            println!("  {}", e);
            return;
        }
    };
    match choice.as_str() {
        "now" => {
            if !crate::util::is_root() {
                println!("  Run tuning with sudo: sudo tunnel tune --apply");
                return;
            }
            let report = tune::apply(cfg);
            println!("{}", tune::summary(&report));
        }
        "verify" => {
            println!("{}", tune::verify_text());
        }
        "rollback" => {
            if !crate::util::is_root() {
                println!("  Run rollback with sudo: sudo tunnel tune --rollback");
                return;
            }
            match tune::rollback() {
                Ok(text) => println!("{}", text),
                Err(e) => println!("  {}", e),
            }
        }
        "show" => match tune::last_report() {
            Some(report) => println!("{}", tune::summary(&report)),
            None => println!("No tuning report yet. Run it with: now"),
        },
        "on" | "off" => {
            cfg.tuning.enabled = choice == "on";
            match cfg.save() {
                Ok(()) => {
                    if service::available() && service::unit_path().exists() {
                        let _ = service::refresh_timer(cfg);
                    }
                    println!("Hourly tuning is {}.", choice);
                }
                Err(e) => println!("  {}", e),
            }
        }
        "interval" => {
            let value = prompt_int("Minutes between tuning runs", cfg.tuning.interval_min.min(65535) as u16)
                .unwrap_or(cfg.tuning.interval_min.min(65535) as u16);
            cfg.tuning.interval_min = (value as u32).max(5);
            match cfg.save() {
                Ok(()) => {
                    if service::available() && service::unit_path().exists() {
                        let _ = service::refresh_timer(cfg);
                    }
                    println!("Tuning runs every {} minutes.", cfg.tuning.interval_min);
                }
                Err(e) => println!("  {}", e),
            }
        }
        "bbr" => {
            let value = prompt_bool("Enable BBR congestion control", cfg.tuning.bbr).unwrap_or(cfg.tuning.bbr);
            cfg.tuning.bbr = value;
            match cfg.save() {
                Ok(()) => println!("BBR is {}.", if value { "on" } else { "off" }),
                Err(e) => println!("  {}", e),
            }
        }
        _ => {
            let value = prompt_bool("Probe the path MTU and set the interface MTU", cfg.tuning.mtu_auto)
                .unwrap_or(cfg.tuning.mtu_auto);
            cfg.tuning.mtu_auto = value;
            match cfg.save() {
                Ok(()) => println!("MTU probing is {}.", if value { "on" } else { "off" }),
                Err(e) => println!("  {}", e),
            }
        }
    }
}

fn show_config(cfg: &Config) {
    println!();
    // Config files from older versions do not have the transport and pool keys.
    // Write the active values back so the file shows all settings.
    if !cfg.role.is_empty() {
        let _ = cfg.save();
    }
    println!("==> {} <==", Config::path().display());
    match std::fs::read_to_string(Config::path()) {
        Ok(text) => print!("{}", text),
        Err(_) => println!("(no config file yet)"),
    }
    println!();
    if cfg.role == "foreign" {
        println!(
            "Transport: {} | Pool: {} connection(s).",
            cfg.transport, cfg.pool
        );
    }
    println!("Token length: {} characters. Role: {}.", cfg.token.len(), cfg.role);
}

pub fn menu() -> i32 {
    if !crate::util::is_root() {
        println!("Tunnel needs root for most actions. Start the menu with: sudo tunnel");
    }
    loop {
        let mut cfg = Config::load();
        clear_screen();
        println!();
        commands::header(&cfg);
        // The Iran entry server does not manage tunnels: the foreign server
        // sends its tunnel list and the entry server opens those public ports.
        // So the Iran menu only shows the options that do something there.
        let items: Vec<(&str, &str)> = if cfg.role == "iran" {
            vec![
                ("status", "Status"),
                ("start", "Start"),
                ("stop", "Stop"),
                ("restart", "Restart"),
                ("logs", "Logs"),
                ("settings", "Edit settings (peer, port, token)"),
                ("pair", "Show pairing code"),
                ("tune", "Network tuning (BBR, sysctl, MTU)"),
                ("config", "Show config file"),
                ("update", "Update from GitHub"),
                ("uninstall", "Uninstall Tunnel"),
            ]
        } else {
            vec![
                ("status", "Status"),
                ("new", "New tunnel"),
                ("edit", "Edit tunnel"),
                ("delete", "Delete tunnel"),
                ("list", "List tunnels"),
                ("start", "Start"),
                ("stop", "Stop"),
                ("restart", "Restart"),
                ("logs", "Logs"),
                ("settings", "Edit settings (peer, port, token, transport, pool)"),
                ("pair", "Connect with pairing code"),
                ("tune", "Network tuning (BBR, sysctl, MTU)"),
                ("config", "Show config file"),
                ("update", "Update from GitHub"),
                ("uninstall", "Uninstall Tunnel"),
            ]
        };
        for (index, (_, label)) in items.iter().enumerate() {
            println!("  {}) {}", index + 1, label);
        }
        println!("  0) Exit");
        let choice = match prompt("Select", "0") {
            Ok(value) => value,
            Err(_) => return 0,
        };
        if matches!(choice.as_str(), "0" | "q" | "exit") {
            return 0;
        }
        clear_screen();
        let action = choice
            .parse::<usize>()
            .ok()
            .and_then(|number| number.checked_sub(1))
            .and_then(|index| items.get(index))
            .map(|(action, _)| *action);
        match action {
            Some("status") => {
                if cfg.role.is_empty() {
                    println!("  Run setup first.");
                } else {
                    commands::cmd_status(&StatusArgs { json: false });
                }
            }
            Some("new") => menu_new(&mut cfg),
            Some("edit") => menu_edit(&mut cfg),
            Some("delete") => menu_delete(&mut cfg),
            Some("list") => {
                commands::cmd_list(&ListArgs { json: false });
            }
            Some("start") | Some("stop") | Some("restart") => {
                if !service::available() || !service::unit_path().exists() {
                    println!("  Tunnel service is not installed (systemd unit not found).");
                    println!("  Install it first, or run the tunnel in the foreground with: sudo tunnel run");
                } else {
                    match action {
                        Some("start") => commands::cmd_start(),
                        Some("stop") => commands::cmd_stop(),
                        _ => commands::cmd_restart(),
                    };
                }
            }
            Some("logs") => {
                commands::cmd_logs(&LogsArgs { lines: 40, follow: false });
            }
            Some("settings") => menu_settings(&mut cfg),
            Some("pair") => {
                if cfg.role == "iran" {
                    commands::cmd_pair();
                } else if cfg.role == "foreign" {
                    commands::cmd_connect(&ConnectArgs {
                        pair: None,
                        no_restart: false,
                    });
                } else {
                    println!("  Run setup first.");
                }
            }
            Some("tune") => menu_tune(&mut cfg),
            Some("config") => show_config(&cfg),
            Some("update") => {
                if !crate::util::is_root() {
                    println!("  Run update with sudo: sudo tunnel update");
                } else {
                    commands::cmd_update(&UpdateArgs { force: false });
                }
            }
            Some("uninstall") => {
                if !crate::util::is_root() {
                    println!("  Run uninstall with sudo: sudo tunnel uninstall");
                } else {
                    commands::cmd_uninstall(&UninstallArgs { yes: false });
                }
            }
            _ => println!("  Unknown option."),
        }
        pause_hint();
    }
}
