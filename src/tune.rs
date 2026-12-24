//! Network tuning: sysctl profile, BBR (prefers genuine Google BBRv3 when the
//! kernel has it), IPv6 path MTU probe, interface MTU, backups and rollback.
//!
//! BBR facts this code relies on (checked December 2026):
//! * mainline Linux (`net/ipv4/tcp_bbr.c`) still carries BBRv1, the module name
//!   is `tcp_bbr` and it has no module version.
//! * genuine BBRv3 comes from Google's `google/bbr` v3 patch set (or a distro
//!   kernel that includes it). It either appears as `tcp_bbr` with module
//!   version `3`, or as a separate `bbr3` congestion control module.
//! * BBR only controls TCP sockets. The tunnel TCP connection (one per relay
//!   session) gets BBR from the kernel; UDP datagrams have no congestion
//!   control by design.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::util;

pub const SYSCTL_FILE: &str = "/etc/sysctl.d/99-tunnel.conf";
pub const MODULES_FILE: &str = "/etc/modules-load.d/tunnel-bbr.conf";
pub const BBR3_DOC: &str = "https://github.com/google/bbr/tree/v3";

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Report {
    pub ts: String,
    pub role: String,
    pub sysctl: Vec<String>,
    pub skipped: Vec<String>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
    pub pmtu: u16,
    pub iface: String,
    pub mtu: u16,
    pub bbr: bool,
    pub cc: String,
    pub kernel: String,
    /// "v3", "v1" or "none" (BBRv3 is never reported unless it is real).
    pub bbr_version: String,
    pub bbr_algo: String,
    pub bbr_source: String,
    pub live_bbr_sockets: usize,
    pub live_tcp_sockets: usize,
    pub previous_cc: String,
    pub previous_qdisc: String,
    pub previous_mtu: u16,
    pub backup_dir: String,
}

/// What congestion control the running kernel offers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BbrStatus {
    pub kernel: String,
    pub available: Vec<String>,
    pub algo: String,
    pub version: String,
    pub source: String,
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

// ------------------------------------------------------------- BBR detection

/// Pure classification, easy to test without a Linux kernel.
///
/// `available` is the list from `tcp_available_congestion_control`,
/// `module_version` is `/sys/module/tcp_bbr/version` (empty for mainline v1).
pub fn classify_bbr(available: &[String], module_version: &str) -> (String, String, String) {
    let has = |name: &str| available.iter().any(|item| item == name);
    if has("bbr3") {
        return (
            "bbr3".into(),
            "v3".into(),
            "separate bbr3 module (Google BBRv3)".into(),
        );
    }
    if has("bbr") {
        let version = module_version.trim();
        if version == "3" {
            return (
                "bbr".into(),
                "v3".into(),
                "tcp_bbr module version 3 (Google BBRv3 kernel)".into(),
            );
        }
        if version.is_empty() {
            return (
                "bbr".into(),
                "v1".into(),
                "mainline tcp_bbr without version (BBRv1, not BBRv3)".into(),
            );
        }
        return (
            "bbr".into(),
            format!("v{}", version),
            format!("tcp_bbr module version {}", version),
        );
    }
    (String::new(), "none".into(), "no BBR in this kernel".into())
}

fn read_trim(path: &str) -> String {
    fs::read_to_string(path)
        .map(|text| text.trim().to_string())
        .unwrap_or_default()
}

pub fn kernel_release() -> String {
    let rel = read_trim("/proc/sys/kernel/osrelease");
    if !rel.is_empty() {
        return rel;
    }
    let (code, out, _) = util::run_cmd("uname", &["-r"]);
    if code == 0 {
        out.trim().to_string()
    } else {
        String::new()
    }
}

pub fn available_cc() -> Vec<String> {
    let text = read_trim("/proc/sys/net/ipv4/tcp_available_congestion_control");
    if !text.is_empty() {
        return text.split_whitespace().map(|s| s.to_string()).collect();
    }
    let (code, out, _) = util::run_cmd("sysctl", &["-n", "net.ipv4.tcp_available_congestion_control"]);
    if code == 0 {
        out.split_whitespace().map(|s| s.to_string()).collect()
    } else {
        Vec::new()
    }
}

fn module_version() -> String {
    let from_sysfs = read_trim("/sys/module/tcp_bbr/version");
    if !from_sysfs.is_empty() {
        return from_sysfs;
    }
    let (code, out, _) = util::run_cmd("modinfo", &["-F", "version", "tcp_bbr"]);
    if code == 0 {
        out.trim().to_string()
    } else {
        String::new()
    }
}

/// Try to load one kernel module. Returns true when modprobe succeeded.
pub fn load_module(name: &str) -> bool {
    for tool in ["modprobe", "/sbin/modprobe", "/usr/sbin/modprobe"] {
        let (code, _, _) = util::run_cmd(tool, &[name]);
        if code == 0 {
            return true;
        }
    }
    false
}

fn detect_bbr(loaded_bbr3_module: &mut String) -> BbrStatus {
    let mut status = BbrStatus {
        kernel: kernel_release(),
        ..BbrStatus::default()
    };
    status.available = available_cc();
    // A kernel with the separate BBRv3 module often has BBRv1 (`bbr`) too, so
    // always try to load the bbr3 module before deciding.
    if !status.available.iter().any(|a| a == "bbr3") {
        let mut changed = false;
        if load_module("tcp_bbr3") {
            *loaded_bbr3_module = "tcp_bbr3".into();
            changed = true;
        } else if load_module("bbr3") {
            *loaded_bbr3_module = "bbr3".into();
            changed = true;
        }
        if !status.available.iter().any(|a| a == "bbr" || a == "bbr3") {
            load_module("tcp_bbr");
            changed = true;
        }
        if changed {
            status.available = available_cc();
        }
    }
    let version = module_version();
    let (algo, version, source) = classify_bbr(&status.available, &version);
    status.algo = algo;
    status.version = version;
    status.source = source;
    status
}

fn current_cc() -> String {
    let text = read_trim("/proc/sys/net/ipv4/tcp_congestion_control");
    if !text.is_empty() {
        return text;
    }
    let (code, out, _) = util::run_cmd("sysctl", &["-n", "net.ipv4.tcp_congestion_control"]);
    if code != 0 {
        return String::new();
    }
    out.trim().to_string()
}

fn current_qdisc() -> String {
    let text = read_trim("/proc/sys/net/core/default_qdisc");
    if !text.is_empty() {
        return text;
    }
    let (code, out, _) = util::run_cmd("sysctl", &["-n", "net.core.default_qdisc"]);
    if code != 0 {
        return String::new();
    }
    out.trim().to_string()
}

fn enable_bbr() -> bool {
    if available_cc().iter().any(|a| a == "bbr" || a == "bbr3") {
        return true;
    }
    load_module("tcp_bbr");
    available_cc().iter().any(|a| a == "bbr" || a == "bbr3")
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

// ------------------------------------------------------- live verification

/// Count live TCP sockets and how many of them use bbr/bbr3, from `ss -tin`.
pub fn parse_ss_cc(text: &str) -> (usize, usize) {
    let mut total = 0usize;
    let mut bbr = 0usize;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if line.starts_with(char::is_whitespace) || line.starts_with('\t') {
            if trimmed.starts_with("bbr3 ") || trimmed.starts_with("bbr3\t") {
                bbr += 1;
            } else if trimmed.starts_with("bbr ") || trimmed.starts_with("bbr\t") {
                bbr += 1;
            }
        } else if line.contains("ESTAB") {
            total += 1;
        }
    }
    (total, bbr)
}

/// Inspect live sockets with `ss` (not just sysctl).
pub fn live_cc() -> (String, usize, usize) {
    let (code, out, _) = util::run_cmd("ss", &["-tinH"]);
    if code != 0 {
        return (String::new(), 0, 0);
    }
    let (total, bbr) = parse_ss_cc(&out);
    let mut names: Vec<String> = Vec::new();
    for line in out.lines() {
        let trimmed = line.trim();
        for name in ["bbr3", "bbr", "cubic", "reno"] {
            if trimmed.starts_with(&format!("{} ", name)) || trimmed.starts_with(&format!("{}\t", name)) {
                if !names.iter().any(|n| n == name) {
                    names.push(name.to_string());
                }
            }
        }
    }
    (names.join(","), total, bbr)
}

// ------------------------------------------------------------- backup/restore

fn backup_root() -> PathBuf {
    util::state_dir().join("tune-backup")
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
struct Backup {
    cc: String,
    qdisc: String,
    mtu: u16,
    iface: String,
    sysctl_existed: bool,
    sysctl_text: String,
    modules_existed: bool,
    modules_text: String,
}

fn backup_now(report: &Report) -> Option<PathBuf> {
    let stamp = report.ts.replace(':', "-");
    let dir = backup_root().join(if stamp.is_empty() { "latest".to_string() } else { stamp });
    if fs::create_dir_all(&dir).is_err() {
        return None;
    }
    let sysctl_path = Path::new(SYSCTL_FILE);
    let modules_path = Path::new(MODULES_FILE);
    let backup = Backup {
        cc: report.previous_cc.clone(),
        qdisc: report.previous_qdisc.clone(),
        mtu: report.previous_mtu,
        iface: report.iface.clone(),
        sysctl_existed: sysctl_path.exists(),
        sysctl_text: fs::read_to_string(sysctl_path).unwrap_or_default(),
        modules_existed: modules_path.exists(),
        modules_text: fs::read_to_string(modules_path).unwrap_or_default(),
    };
    let text = serde_json::to_string_pretty(&backup).ok()?;
    let _ = util::write_private(&dir.join("backup.json"), &text);
    let _ = fs::write(dir.join("99-tunnel.conf.bak"), &backup.sysctl_text);
    let _ = fs::write(dir.join("tunnel-bbr.conf.bak"), &backup.modules_text);
    Some(dir)
}

fn restore_values(backup: &Backup) -> Vec<String> {
    let mut notes = Vec::new();
    if !backup.qdisc.is_empty() {
        let arg = format!("net.core.default_qdisc={}", backup.qdisc);
        let _ = util::run_cmd("sysctl", &["-q", "-w", &arg]);
        notes.push(format!("default_qdisc={}", backup.qdisc));
    }
    if !backup.cc.is_empty() {
        let arg = format!("net.ipv4.tcp_congestion_control={}", backup.cc);
        let _ = util::run_cmd("sysctl", &["-q", "-w", &arg]);
        notes.push(format!("tcp_congestion_control={}", backup.cc));
    }
    if backup.mtu > 0 && !backup.iface.is_empty() {
        let (code, _, _) =
            util::run_cmd("ip", &["link", "set", "dev", &backup.iface, "mtu", &backup.mtu.to_string()]);
        if code == 0 {
            notes.push(format!("{} MTU={}", backup.iface, backup.mtu));
        }
    }
    notes
}

fn restore_from_backup(backup: &Backup) -> Vec<String> {
    let notes = restore_values(backup);
    let sysctl_path = Path::new(SYSCTL_FILE);
    if backup.sysctl_existed {
        let _ = fs::write(sysctl_path, &backup.sysctl_text);
    } else if sysctl_path.exists() {
        let _ = fs::remove_file(sysctl_path);
    }
    let modules_path = Path::new(MODULES_FILE);
    if backup.modules_existed {
        let _ = fs::write(modules_path, &backup.modules_text);
    } else if modules_path.exists() {
        let _ = fs::remove_file(modules_path);
    }
    notes
}

pub fn last_report() -> Option<Report> {
    let path = util::state_dir().join("tune.json");
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Undo the last tuning run: restore the congestion control, qdisc, MTU and
/// the sysctl files that were there before.
pub fn rollback() -> Result<String, String> {
    if !cfg!(target_os = "linux") {
        return Err("rollback is only available on Linux".into());
    }
    let report = last_report().ok_or("no tuning report yet; run: sudo tunnel tune --apply")?;
    let backup_path = if report.backup_dir.is_empty() {
        PathBuf::new()
    } else {
        PathBuf::from(&report.backup_dir).join("backup.json")
    };
    let backup: Backup = if !backup_path.as_os_str().is_empty() {
        fs::read_to_string(&backup_path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| Backup {
                cc: report.previous_cc.clone(),
                qdisc: report.previous_qdisc.clone(),
                mtu: report.previous_mtu,
                iface: report.iface.clone(),
                ..Backup::default()
            })
    } else {
        Backup {
            cc: report.previous_cc.clone(),
            qdisc: report.previous_qdisc.clone(),
            mtu: report.previous_mtu,
            iface: report.iface.clone(),
            ..Backup::default()
        }
    };
    let notes = restore_from_backup(&backup);
    let _ = util::run_cmd("sysctl", &["--system"]);
    let current = current_cc();
    let mut lines = vec![
        "Tunnel tuning rollback".to_string(),
        format!("  restored: {}", if notes.is_empty() { "-".to_string() } else { notes.join(", ") }),
        format!(
            "  congestion control now: {}",
            if current.is_empty() { "unknown" } else { &current }
        ),
    ];
    if backup.sysctl_existed {
        lines.push(format!("  restored {}", SYSCTL_FILE));
    } else {
        lines.push(format!("  removed {}", SYSCTL_FILE));
    }
    let mut rolled = report.clone();
    rolled.ts = util::now_iso();
    rolled.cc = current;
    rolled.warnings.push("rolled back to the settings before the last tuning run".into());
    if let Ok(text) = serde_json::to_string_pretty(&rolled) {
        let _ = util::write_private(&util::state_dir().join("tune.json"), &text);
    }
    Ok(lines.join("\n"))
}

// -------------------------------------------------------------------- apply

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
    report.kernel = kernel_release();
    report.previous_cc = current_cc();
    report.previous_qdisc = current_qdisc();

    let mut items = profile_items(&sysctl_profile(cfg));
    let mut modules_to_load: Vec<String> = Vec::new();
    if cfg.tuning.bbr {
        enable_bbr();
        let mut loaded_bbr3 = String::new();
        let status = detect_bbr(&mut loaded_bbr3);
        report.bbr_version = status.version.clone();
        report.bbr_algo = status.algo.clone();
        report.bbr_source = status.source.clone();
        if status.algo.is_empty() {
            items.retain(|(key, _)| !key.contains("congestion_control") && !key.contains("default_qdisc"));
            report.skipped.push(format!(
                "tcp_congestion_control (no BBR in kernel {}: {})",
                if report.kernel.is_empty() { "?" } else { &report.kernel },
                status.source
            ));
            report.bbr = false;
        } else {
            report.bbr = true;
            for (key, value) in items.iter_mut() {
                if key == "net.ipv4.tcp_congestion_control" {
                    *value = status.algo.clone();
                }
            }
            modules_to_load.push("tcp_bbr".to_string());
            if status.algo == "bbr3" {
                let name = if loaded_bbr3.is_empty() { "bbr3".to_string() } else { loaded_bbr3 };
                modules_to_load.push(name);
            }
            if status.version != "v3" {
                report.warnings.push(format!(
                    "Genuine BBRv3 is NOT available on this kernel ({}): {}. It is configuring {} instead. \
                     Mainline Linux ships BBRv1 only; BBRv3 needs a kernel built from Google's bbr v3 patch set ({}). \
                     This tool does not replace the kernel automatically.",
                    if report.kernel.is_empty() { "unknown" } else { &report.kernel },
                    status.source,
                    status.algo,
                    BBR3_DOC
                ));
            }
        }
    }
    if !cfg.tuning.bbr {
        report.bbr_version = "off".into();
    }

    // Record the interface MTU before any change (for rollback).
    let iface_before = default_iface();
    if !iface_before.is_empty() {
        report.iface = iface_before.clone();
        report.previous_mtu = iface_mtu(&iface_before);
    }

    // Backup the old files and values before writing anything.
    if let Some(dir) = backup_now(&report) {
        report.backup_dir = dir.display().to_string();
    } else {
        report.warnings.push("cannot write the tuning backup directory".into());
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
    if !modules_to_load.is_empty() {
        let body = modules_to_load.join("\n") + "\n";
        if let Err(e) = fs::write(MODULES_FILE, body) {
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
    if report.bbr && !report.bbr_algo.is_empty() {
        let wanted = report.bbr_algo.clone();
        let _ = util::run_cmd("sysctl", &["-q", "-w", "net.core.default_qdisc=fq"]);
        let _ = util::run_cmd(
            "sysctl",
            &["-q", "-w", &format!("net.ipv4.tcp_congestion_control={}", wanted)],
        );
        report.cc = current_cc();
        if report.cc != wanted {
            report.errors.push(format!(
                "tcp_congestion_control is {}, not {}",
                if report.cc.is_empty() { "unknown" } else { &report.cc },
                wanted
            ));
        }
    }

    let probe = target(cfg);
    if !probe.is_empty() && cfg.tuning.mtu_auto {
        let pmtu = probe_pmtu(&probe, cfg.tuning.mtu_min, cfg.tuning.mtu_max);
        report.pmtu = pmtu;
        if pmtu > 0 {
            let iface = if report.iface.is_empty() { default_iface() } else { report.iface.clone() };
            report.iface = iface.clone();
            if !iface.is_empty() {
                let current = iface_mtu(&iface);
                let wanted = pmtu.max(cfg.tuning.mtu_min).min(cfg.tuning.mtu_max);
                if current == wanted {
                    report.mtu = current;
                } else {
                    let (code, _, err) =
                        util::run_cmd("ip", &["link", "set", "dev", &iface, "mtu", &wanted.to_string()]);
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

    // Live check: what do the real sockets use right now?
    let (_, live_total, live_bbr) = live_cc();
    report.live_bbr_sockets = live_bbr;
    report.live_tcp_sockets = live_total;

    // If BBR could not be selected, put the previous values back.
    if report.bbr && report.cc != report.bbr_algo && !report.previous_cc.is_empty() {
        let backup = Backup {
            cc: report.previous_cc.clone(),
            qdisc: report.previous_qdisc.clone(),
            mtu: 0,
            iface: String::new(),
            ..Backup::default()
        };
        let restored = restore_values(&backup);
        if !restored.is_empty() {
            report.warnings.push(format!(
                "restored previous congestion control: {}",
                restored.join(", ")
            ));
        }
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
    if !report.kernel.is_empty() {
        lines.push(format!("  kernel: {}", report.kernel));
    }
    lines.push(format!("  applied sysctl keys: {}", report.sysctl.len()));
    if !report.skipped.is_empty() {
        lines.push(format!("  skipped: {}", report.skipped.join(", ")));
    }
    if !report.cc.is_empty() {
        lines.push(format!("  congestion control: {}", report.cc));
    }
    if !report.bbr_version.is_empty() {
        lines.push(format!(
            "  BBR: {} ({}), {}",
            if report.bbr_algo.is_empty() { "-" } else { &report.bbr_algo },
            report.bbr_version,
            if report.bbr_source.is_empty() { "-" } else { &report.bbr_source }
        ));
    }
    if report.live_tcp_sockets > 0 {
        lines.push(format!(
            "  live sockets: {} use bbr/bbr3 of {} established TCP sockets",
            report.live_bbr_sockets, report.live_tcp_sockets
        ));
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
    if report.previous_cc != report.cc && !report.previous_cc.is_empty() {
        lines.push(format!(
            "  previous congestion control: {} (rollback: sudo tunnel tune --rollback)",
            report.previous_cc
        ));
    }
    if !report.backup_dir.is_empty() {
        lines.push(format!("  backup: {}", report.backup_dir));
    }
    for warning in &report.warnings {
        lines.push(format!("  warning: {}", warning));
    }
    if !report.errors.is_empty() {
        lines.push(format!("  errors: {}", report.errors.join(" | ")));
    }
    lines.join("\n")
}

/// Human readable BBR verification (`tunnel tune --verify`).
pub fn verify_text() -> String {
    let mut loaded = String::new();
    let status = detect_bbr(&mut loaded);
    let (live_names, live_total, live_bbr) = live_cc();
    let mut lines = Vec::new();
    lines.push(format!(
        "kernel: {}",
        if status.kernel.is_empty() { "unknown (not Linux?)" } else { &status.kernel }
    ));
    lines.push(format!(
        "available congestion control: {}",
        if status.available.is_empty() { "unknown".to_string() } else { status.available.join(" ") }
    ));
    lines.push(format!(
        "BBR in this kernel: {} {} - {}",
        if status.algo.is_empty() { "-" } else { &status.algo },
        status.version,
        status.source
    ));
    let cc = current_cc();
    lines.push(format!(
        "tcp_congestion_control now: {}",
        if cc.is_empty() { "unknown".to_string() } else { cc.clone() }
    ));
    let qdisc = current_qdisc();
    lines.push(format!(
        "default_qdisc now: {}",
        if qdisc.is_empty() { "unknown".to_string() } else { qdisc }
    ));
    let verdict = if status.algo.is_empty() {
        "NOT VERIFIED: the kernel does not offer BBR".to_string()
    } else if status.version == "v3" && cc == status.algo {
        "VERIFIED: genuine BBRv3 is selected".to_string()
    } else if status.version == "v3" {
        "BBRv3 is available but not selected (run: sudo tunnel tune --apply)".to_string()
    } else {
        format!(
            "NOT BBRv3: this kernel offers {} ({}). Mainline Linux has BBRv1 only; \
             install a kernel with Google's BBRv3 patch set ({})",
            status.algo, status.version, BBR3_DOC
        )
    };
    lines.push(format!("result: {}", verdict));
    lines.push(format!(
        "live TCP sockets (ss -tinH): {} total, {} with bbr/bbr3{}",
        live_total,
        live_bbr,
        if live_names.is_empty() { String::new() } else { format!(" (seen: {})", live_names) }
    ));
    if let Some(report) = last_report() {
        lines.push(String::new());
        lines.push(summary(&report));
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
    fn classifies_genuine_bbrv3() {
        // XanMod/Google v3 kernels: tcp_bbr with module version 3.
        let (algo, version, source) = classify_bbr(&["cubic".into(), "bbr".into()], "3");
        assert_eq!(algo, "bbr");
        assert_eq!(version, "v3");
        assert!(source.contains("BBRv3"), "{}", source);
        // Newer Google v3 module: separate bbr3 module.
        let (algo, version, _) = classify_bbr(&["cubic".into(), "bbr3".into()], "");
        assert_eq!(algo, "bbr3");
        assert_eq!(version, "v3");
    }

    #[test]
    fn mainline_bbr_is_v1_not_v3() {
        let (algo, version, source) = classify_bbr(&["cubic".into(), "bbr".into()], "");
        assert_eq!(algo, "bbr");
        assert_eq!(version, "v1");
        assert!(source.contains("not BBRv3"), "{}", source);
        let (_, version, _) = classify_bbr(&["cubic".into(), "bbr".into()], "1");
        assert_eq!(version, "v1");
        let (_, version, _) = classify_bbr(&["cubic".into(), "bbr".into()], "2");
        assert_eq!(version, "v2");
    }

    #[test]
    fn no_bbr_in_kernel() {
        let (algo, version, source) = classify_bbr(&["cubic".into(), "reno".into()], "");
        assert!(algo.is_empty());
        assert_eq!(version, "none");
        assert!(source.contains("no BBR"), "{}", source);
    }

    #[test]
    fn ss_parser_counts_live_sockets() {
        let sample = "ESTAB 0 0 [::1]:443 [::1]:5000\n\t bbr wscale:7,7 rto:204 rtt:0.1/0.05\nESTAB 0 0 [::1]:7000 [::1]:5001\n\t cubic wscale:7,7\n\t bbr3 wscale:7,7\n";
        let (total, bbr) = parse_ss_cc(sample);
        assert_eq!(total, 2);
        assert_eq!(bbr, 2);
        let sample2 = "ESTAB 0 0 [::1]:7000 [::1]:5001\n\t bbr wscale:7,7\nESTAB 0 0 [::1]:22 [::1]:5002\n\t cubic wscale:7,7\n";
        assert_eq!(parse_ss_cc(sample2), (2, 1));
    }

    #[test]
    fn summary_lists_report() {
        let report = Report {
            ts: "2026-01-01T00:00:00Z".into(),
            sysctl: vec!["net.core.somaxconn".into()],
            skipped: vec!["x=1".into()],
            cc: "bbr".into(),
            bbr_version: "v3".into(),
            bbr_algo: "bbr".into(),
            bbr_source: "tcp_bbr module version 3".into(),
            pmtu: 1480,
            iface: "eth0".into(),
            mtu: 1480,
            warnings: vec!["note".into()],
            errors: vec![],
            ..Report::default()
        };
        let text = summary(&report);
        assert!(text.contains("applied sysctl keys: 1"), "{}", text);
        assert!(text.contains("congestion control: bbr"), "{}", text);
        assert!(text.contains("BBR: bbr (v3)"), "{}", text);
        assert!(text.contains("path MTU: 1480"), "{}", text);
        assert!(text.contains("interface: eth0 (MTU 1480)"), "{}", text);
        assert!(text.contains("warning: note"), "{}", text);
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
