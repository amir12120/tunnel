//! Network tuning: sysctl profile, BBR, IPv6 path MTU probe and interface MTU.

use serde::{Deserialize, Serialize};
use std::fs;

use crate::config::Config;
use crate::util;

pub const SYSCTL_FILE: &str = "/etc/sysctl.d/99-tunnel.conf";
pub const MODULES_FILE: &str = "/etc/modules-load.d/tunnel-bbr.conf";

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Report {
    pub ts: String,
    pub role: String,
    pub sysctl: Vec<String>,
    pub skipped: Vec<String>,
    pub errors: Vec<String>,
    pub pmtu: u16,
    pub iface: String,
    pub mtu: u16,
    pub bbr: bool,
    pub cc: String,
}

pub fn sysctl_profile(cfg: &Config) -> String {
    let mut items: Vec<(&str, &str)> = vec![
        ("net.core.rmem_max", "134217728"),
        ("net.core.wmem_max", "134217728"),
        ("net.core.rmem_default", "1048576"),
        ("net.core.wmem_default", "1048576"),
        ("net.core.somaxconn", "65535"),
        ("net.core.netdev_max_backlog", "65535"),
        ("net.ipv4.tcp_rmem", "4096 1048576 134217728"),
        ("net.ipv4.tcp_wmem", "4096 1048576 134217728"),
        ("net.ipv4.tcp_fastopen", "3"),
        ("net.ipv4.tcp_mtu_probing", "1"),
        ("net.ipv4.tcp_slow_start_after_idle", "0"),
        ("net.ipv4.tcp_notsent_lowat", "131072"),
        ("net.ipv4.tcp_tw_reuse", "1"),
        ("net.ipv4.tcp_max_syn_backlog", "65535"),
        ("net.ipv4.ip_local_port_range", "10240 65535"),
        ("net.ipv4.tcp_syncookies", "1"),
        // Dual-stack listeners accept IPv4 and IPv6 users on one socket.
        ("net.ipv6.bindv6only", "0"),
    ];
    if cfg.tuning.bbr {
        items.push(("net.core.default_qdisc", "fq"));
        items.push(("net.ipv4.tcp_congestion_control", "bbr"));
    }
    let mut lines = vec!["# Managed by Tunnel. Regenerated when tuning runs.".to_string()];
    for (key, value) in items {
        lines.push(format!("{} = {}", key, value));
    }
    lines.push(String::new());
    lines.join("\n")
}

pub fn profile_items(text: &str) -> Vec<(String, String)> {
    let mut items = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            items.push((key.trim().to_string(), value.trim().to_string()));
        }
    }
    items
}

pub fn target(cfg: &Config) -> String {
    let custom = cfg.tuning.probe_target.trim();
    if !custom.is_empty() {
        return custom.to_string();
    }
    if cfg.role == "foreign" {
        return cfg.foreign_addr.clone();
    }
    String::new()
}

fn bbr_available() -> bool {
    let (code, out, _) = util::run_cmd("sysctl", &["-n", "net.ipv4.tcp_available_congestion_control"]);
    code == 0 && out.contains("bbr")
}

fn load_bbr() -> bool {
    for tool in ["modprobe", "/sbin/modprobe", "/usr/sbin/modprobe"] {
        let (code, _, _) = util::run_cmd(tool, &["tcp_bbr"]);
        if code == 0 {
            return true;
        }
    }
    false
}

fn enable_bbr() -> bool {
    if bbr_available() {
        return true;
    }
    load_bbr();
    bbr_available()
}

fn current_cc() -> String {
    let (code, out, _) = util::run_cmd("sysctl", &["-n", "net.ipv4.tcp_congestion_control"]);
    if code != 0 {
        return String::new();
    }
    out.trim().to_string()
}

pub fn default_iface() -> String {
    for flag in ["-6", "-4"] {
        let (code, out, _) = util::run_cmd("ip", &[flag, "route", "show", "default"]);
        if code != 0 {
            continue;
        }
        let mut parts = out.split_whitespace();
        while let Some(part) = parts.next() {
            if part == "dev" {
                if let Some(name) = parts.next() {
                    return name.to_string();
                }
            }
        }
    }
    String::new()
}

pub fn iface_mtu(name: &str) -> u16 {
    let (code, out, _) = util::run_cmd("ip", &["link", "show", "dev", name]);
    if code != 0 {
        return 0;
    }
    let mut parts = out.split_whitespace();
    while let Some(part) = parts.next() {
        if part == "mtu" {
            return parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        }
    }
    0
}

/// Binary search the IPv6 path MTU with a ping payload.
pub fn probe_pmtu(host: &str, low: u16, high: u16) -> u16 {
    let ping = match util::which("ping") {
        Some(path) => path.display().to_string(),
        None => "/bin/ping".to_string(),
    };
    if host.is_empty() {
        return 0;
    }
    let works = |mtu: u16| -> bool {
        let payload = match mtu.checked_sub(48) {
            Some(value) if value > 0 => value,
            _ => return false,
        };
        let payload = payload.to_string();
        let (code, _, _) = util::run_cmd(
            &ping,
            &["-6", "-c", "1", "-W", "2", "-s", &payload, host],
        );
        code == 0
    };
    if !works(low) {
        return 0;
    }
    if works(high) {
        return high;
    }
    let mut best = low;
    let (mut lo, mut hi) = (low as i32, high as i32);
    while lo <= hi {
        let mid = (lo + hi) / 2;
        if works(mid as u16) {
            best = mid as u16;
            lo = mid + 1;
        } else {
            hi = mid - 1;
        }
    }
    best
}

pub fn last_report() -> Option<Report> {
    let path = util::state_dir().join("tune.json");
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn apply(cfg: &Config) -> Report {
    let mut report = Report {
        ts: util::now_iso(),
        role: cfg.role.clone(),
        ..Report::default()
    };
    if !cfg!(target_os = "linux") {
        report.errors.push("tuning is only available on Linux".into());
        return report;
    }
    let mut items = profile_items(&sysctl_profile(cfg));
    let bbr = enable_bbr();
    report.bbr = bbr;
    if !bbr {
        items.retain(|(key, _)| !key.contains("congestion_control") && !key.contains("default_qdisc"));
        report
            .skipped
            .push("tcp_congestion_control=bbr (not available in this kernel)".into());
    }
    let text = items
        .iter()
        .map(|(k, v)| format!("{} = {}", k, v))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    if let Err(e) = fs::write(SYSCTL_FILE, text) {
        report.errors.push(format!("cannot write {}: {}", SYSCTL_FILE, e));
    }
    if bbr {
        if let Err(e) = fs::write(MODULES_FILE, "tcp_bbr\n") {
            report.errors.push(format!("cannot write {}: {}", MODULES_FILE, e));
        }
    }
    for (key, value) in &items {
        let arg = format!("{}={}", key, value);
        let (code, _, _) = util::run_cmd("sysctl", &["-q", "-w", &arg]);
        if code == 0 {
            report.sysctl.push(key.clone());
        } else {
            report.skipped.push(arg);
        }
    }
    if bbr {
        report.cc = current_cc();
        if report.cc != "bbr" {
            load_bbr();
            let _ = util::run_cmd("sysctl", &["-q", "-w", "net.core.default_qdisc=fq"]);
            let _ = util::run_cmd("sysctl", &["-q", "-w", "net.ipv4.tcp_congestion_control=bbr"]);
            report.cc = current_cc();
        }
        if report.cc != "bbr" {
            report.errors.push(format!(
                "tcp_congestion_control is {}, not bbr",
                if report.cc.is_empty() { "unknown" } else { &report.cc }
            ));
        }
    }
    let probe = target(cfg);
    if !probe.is_empty() && cfg.tuning.mtu_auto {
        let pmtu = probe_pmtu(&probe, cfg.tuning.mtu_min, cfg.tuning.mtu_max);
        report.pmtu = pmtu;
        if pmtu > 0 {
            let iface = default_iface();
            report.iface = iface.clone();
            if !iface.is_empty() {
                let current = iface_mtu(&iface);
                let wanted = pmtu.max(cfg.tuning.mtu_min).min(cfg.tuning.mtu_max);
                if current == wanted {
                    report.mtu = current;
                } else {
                    let (code, _, err) = util::run_cmd("ip", &["link", "set", "dev", &iface, "mtu", &wanted.to_string()]);
                    if code == 0 {
                        report.mtu = wanted;
                    } else {
                        report.errors.push(format!("cannot set MTU on {}: {}", iface, err.trim()));
                    }
                }
            }
        } else {
            report.errors.push(format!("path MTU probe to {} failed", probe));
        }
    } else {
        report
            .skipped
            .push("MTU auto tuning (no probe target or disabled)".into());
    }
    let path = util::state_dir().join("tune.json");
    if let Ok(text) = serde_json::to_string_pretty(&report) {
        let _ = util::write_private(&path, &text);
    }
    report
}

pub fn summary(report: &Report) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "tuning run at {}",
        if report.ts.is_empty() { "-" } else { &report.ts }
    ));
    lines.push(format!("  applied sysctl keys: {}", report.sysctl.len()));
    if !report.skipped.is_empty() {
        lines.push(format!("  skipped: {}", report.skipped.join(", ")));
    }
    if !report.cc.is_empty() {
        lines.push(format!("  congestion control: {}", report.cc));
    }
    if report.pmtu > 0 {
        lines.push(format!("  path MTU: {}", report.pmtu));
    }
    if !report.iface.is_empty() {
        lines.push(format!(
            "  interface: {} (MTU {})",
            report.iface,
            if report.mtu == 0 { "-".to_string() } else { report.mtu.to_string() }
        ));
    }
    if !report.errors.is_empty() {
        lines.push(format!("  errors: {}", report.errors.join(" | ")));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(role: &str) -> Config {
        let mut cfg = Config::default();
        cfg.role = role.into();
        cfg.foreign_addr = "2001:db8::1".into();
        cfg
    }

    #[test]
    fn profile_has_performance_and_ipv6_settings() {
        let text = sysctl_profile(&cfg("foreign"));
        assert!(text.contains("net.core.somaxconn = 65535"), "{}", text);
        assert!(text.contains("net.ipv6.bindv6only = 0"), "{}", text);
        assert!(text.contains("net.core.default_qdisc = fq"), "{}", text);
        assert!(text.contains("net.ipv4.tcp_congestion_control = bbr"), "{}", text);
        assert!(text.contains("4096 1048576 134217728"), "{}", text);
    }

    #[test]
    fn profile_without_bbr() {
        let mut cfg = cfg("foreign");
        cfg.tuning.bbr = false;
        let text = sysctl_profile(&cfg);
        assert!(!text.contains("tcp_congestion_control"), "{}", text);
        assert!(!text.contains("default_qdisc"), "{}", text);
    }

    #[test]
    fn profile_items_parser() {
        let items = profile_items("# c\nnet.core.somaxconn = 65535\n\nbad line\n");
        assert_eq!(items, vec![("net.core.somaxconn".to_string(), "65535".to_string())]);
    }

    #[test]
    fn probe_target_selection() {
        let mut c = cfg("foreign");
        assert_eq!(target(&c), "2001:db8::1");
        c.tuning.probe_target = "2001:db8::9".into();
        assert_eq!(target(&c), "2001:db8::9");
        assert_eq!(target(&cfg("iran")), "");
    }

    #[test]
    fn summary_lists_report() {
        let report = Report {
            ts: "2026-01-01T00:00:00Z".into(),
            sysctl: vec!["net.core.somaxconn".into()],
            skipped: vec!["x=1".into()],
            cc: "bbr".into(),
            pmtu: 1480,
            iface: "eth0".into(),
            mtu: 1480,
            errors: vec![],
            ..Report::default()
        };
        let text = summary(&report);
        assert!(text.contains("applied sysctl keys: 1"), "{}", text);
        assert!(text.contains("congestion control: bbr"), "{}", text);
        assert!(text.contains("path MTU: 1480"), "{}", text);
        assert!(text.contains("interface: eth0 (MTU 1480)"), "{}", text);
    }

    #[test]
    fn apply_on_non_linux_is_safe() {
        if cfg!(target_os = "linux") {
            return;
        }
        let report = apply(&cfg("foreign"));
        assert!(!report.errors.is_empty());
    }
}
