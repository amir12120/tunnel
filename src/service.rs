//! systemd units, the `tunnel` wrapper and full removal.

use std::fs;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::logger;
use crate::tune;
use crate::util;

pub fn unit_path() -> PathBuf {
    PathBuf::from("/etc/systemd/system/tunnel.service")
}

pub fn tune_service_path() -> PathBuf {
    PathBuf::from("/etc/systemd/system/tunnel-tune.service")
}

pub fn tune_timer_path() -> PathBuf {
    PathBuf::from("/etc/systemd/system/tunnel-tune.timer")
}

pub fn wrapper_path() -> PathBuf {
    PathBuf::from("/usr/local/bin/tunnel")
}

pub fn available() -> bool {
    cfg!(target_os = "linux")
        && Path::new("/run/systemd/system").is_dir()
        && util::which("systemctl").is_some()
}

pub fn unit_text(cfg: &Config) -> String {
    let role = if cfg.role == "iran" { "entry" } else { "panel" };
    let binary = util::opt_dir().join("bin").join("tunnel");
    format!(
        "[Unit]\n\
Description=Tunnel IPv6 reverse tunnel\n\
Documentation=https://github.com/amir12120/tunnel\n\
After=network-online.target\n\
Wants=network-online.target\n\
\n\
[Service]\n\
Type=simple\n\
ExecStart={} run\n\
Restart=always\n\
RestartSec=3\n\
LimitNOFILE=1048576\n\
AmbientCapabilities=CAP_NET_BIND_SERVICE\n\
CapabilityBoundingSet=CAP_NET_BIND_SERVICE\n\
TimeoutStopSec=20\n\
\n\
[Install]\n\
WantedBy=multi-user.target\n",
        binary.display()
    )
    .replace("Tunnel IPv6 reverse tunnel\n", &format!("Tunnel IPv6 reverse tunnel ({})\n", role))
}

pub fn interval_minutes(cfg: &Config) -> u32 {
    cfg.tuning.interval_min.max(5)
}

pub fn tune_service_text() -> String {
    format!(
        "[Unit]\n\
Description=Tunnel network tuning (BBR, sysctl, MTU)\n\
After=network-online.target\n\
Wants=network-online.target\n\
\n\
[Service]\n\
Type=oneshot\n\
ExecStart={} tune --apply --quiet\n",
        wrapper_path().display()
    )
}

pub fn tune_timer_text(cfg: &Config) -> String {
    format!(
        "[Unit]\n\
Description=Run Tunnel network tuning every {minutes} minutes\n\
\n\
[Timer]\n\
OnBootSec=1min\n\
OnUnitActiveSec={minutes}min\n\
Persistent=true\n\
\n\
[Install]\n\
WantedBy=timers.target\n",
        minutes = interval_minutes(cfg)
    )
}

pub fn wrapper_text() -> String {
    format!(
        "#!/bin/sh\n\
# Tunnel command wrapper. Installed by install.sh.\n\
export TUNNEL_ETC=\"${{TUNNEL_ETC:-{etc}}}\"\n\
export TUNNEL_STATE=\"${{TUNNEL_STATE:-{state}}}\"\n\
export TUNNEL_LOG=\"${{TUNNEL_LOG:-{logs}}}\"\n\
export TUNNEL_OPT=\"${{TUNNEL_OPT:-{opt}}}\"\n\
exec \"{bin}\" \"$@\"\n",
        etc = util::etc_dir().display(),
        state = util::state_dir().display(),
        logs = util::log_dir().display(),
        opt = util::opt_dir().display(),
        bin = util::opt_dir().join("bin").join("tunnel").display()
    )
}

fn write_file(path: &Path, text: &str, mode: u32) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("cannot create {}: {}", parent.display(), e))?;
    }
    fs::write(path, text).map_err(|e| format!("cannot write {}: {}", path.display(), e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|e| format!("cannot chmod {}: {}", path.display(), e))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(())
}

pub fn write_files(cfg: &Config) -> Result<(), String> {
    write_file(&unit_path(), &unit_text(cfg), 0o644)?;
    write_file(&tune_service_path(), &tune_service_text(), 0o644)?;
    write_file(&tune_timer_path(), &tune_timer_text(cfg), 0o644)?;
    write_file(&wrapper_path(), &wrapper_text(), 0o755)?;
    Ok(())
}

fn systemctl(args: &[&str]) -> Result<(), String> {
    let (code, _out, err) = util::run_cmd("systemctl", args);
    if code == 0 {
        Ok(())
    } else {
        Err(format!("systemctl {} failed: {}", args.join(" "), err.trim()))
    }
}

fn daemon_reload() -> Result<(), String> {
    systemctl(&["daemon-reload"])
}

fn start_timer(cfg: &Config) -> Result<(), String> {
    if cfg.tuning.enabled {
        let _ = systemctl(&["enable", "tunnel-tune.timer"]);
        systemctl(&["restart", "tunnel-tune.timer"])
    } else {
        let _ = systemctl(&["disable", "--now", "tunnel-tune.timer"]);
        Ok(())
    }
}

/// Write the files and restart the service and the tuning timer.
pub fn apply(cfg: &Config) -> Result<(), String> {
    write_files(cfg)?;
    daemon_reload()?;
    systemctl(&["restart", "tunnel"])?;
    let timer = start_timer(cfg);
    if let Err(e) = timer {
        logger::warn(&format!("tuning timer: {}", e));
    }
    Ok(())
}

pub fn install(cfg: &Config) -> Result<bool, String> {
    if !available() {
        logger::warn("systemd is not running. Service files were not installed.");
        let _ = write_files(cfg);
        return Ok(false);
    }
    write_files(cfg)?;
    daemon_reload()?;
    systemctl(&["enable", "tunnel"])?;
    systemctl(&["restart", "tunnel"])?;
    let timer = start_timer(cfg);
    if let Err(e) = timer {
        logger::warn(&format!("tuning timer: {}", e));
    }
    Ok(true)
}

pub fn refresh_timer(cfg: &Config) -> Result<(), String> {
    if !available() {
        return Ok(());
    }
    write_files(cfg)?;
    daemon_reload()?;
    let _ = start_timer(cfg);
    Ok(())
}

pub fn start() -> bool {
    available() && systemctl(&["start", "tunnel"]).is_ok()
}

pub fn stop() -> bool {
    available() && systemctl(&["stop", "tunnel"]).is_ok()
}

pub fn restart() -> bool {
    available() && systemctl(&["restart", "tunnel"]).is_ok()
}

pub fn enable() -> bool {
    available() && systemctl(&["enable", "tunnel"]).is_ok()
}

pub fn disable() -> bool {
    available() && systemctl(&["disable", "tunnel"]).is_ok()
}

pub fn status() -> serde_json::Value {
    if !available() {
        return serde_json::json!({
            "available": false,
            "active": false,
            "enabled": false,
            "state": "unavailable",
        });
    }
    let (_, active, _) = util::run_cmd("systemctl", &["is-active", "tunnel"]);
    let (_, enabled, _) = util::run_cmd("systemctl", &["is-enabled", "tunnel"]);
    let active = active.trim().to_string();
    let enabled = enabled.trim().to_string();
    serde_json::json!({
        "available": true,
        "active": active == "active",
        "enabled": enabled == "enabled",
        "state": if active.is_empty() { "unknown" } else { active.as_str() },
    })
}

pub fn uninstall(keep_code: bool) -> Vec<String> {
    let mut removed = Vec::new();
    if available() {
        let _ = systemctl(&["disable", "--now", "tunnel-tune.timer"]);
        let _ = systemctl(&["disable", "--now", "tunnel"]);
    }
    for path in [
        unit_path(),
        tune_service_path(),
        tune_timer_path(),
        wrapper_path(),
    ] {
        if path.exists() {
            if fs::remove_file(&path).is_ok() {
                removed.push(path.display().to_string());
            }
        }
    }
    if available() {
        let _ = daemon_reload();
        let _ = systemctl(&["reset-failed", "tunnel"]);
    }
    for path in [PathBuf::from(tune::SYSCTL_FILE), PathBuf::from(tune::MODULES_FILE)] {
        if path.exists() {
            if fs::remove_file(&path).is_ok() {
                removed.push(path.display().to_string());
            }
        }
    }
    let _ = util::run_cmd("sysctl", &["--system"]);
    let mut folders = vec![util::state_dir()];
    if !keep_code {
        folders.extend([util::opt_dir(), util::etc_dir(), util::log_dir()]);
    }
    for folder in folders {
        if folder.exists() {
            let _ = fs::remove_dir_all(&folder);
            removed.push(folder.display().to_string());
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(role: &str) -> Config {
        let mut cfg = Config::default();
        cfg.role = role.into();
        cfg.token = "tok".into();
        cfg
    }

    #[test]
    fn unit_for_iran_runs_the_binary_in_run_mode() {
        let text = unit_text(&cfg("iran"));
        assert!(text.contains("ExecStart="), "{}", text);
        assert!(text.contains("tunnel run"), "{}", text);
        assert!(text.contains("(entry)"), "{}", text);
        assert!(text.contains("LimitNOFILE=1048576"), "{}", text);
        assert!(text.contains("Restart=always"), "{}", text);
        assert!(text.contains("RestartSec=3"), "{}", text);
        assert!(text.contains("After=network-online.target"), "{}", text);
        assert!(text.contains("WantedBy=multi-user.target"), "{}", text);
    }

    #[test]
    fn unit_for_foreign_is_the_panel() {
        let text = unit_text(&cfg("foreign"));
        assert!(text.contains("(panel)"), "{}", text);
    }

    #[test]
    fn wrapper_sets_environment_and_execs() {
        let text = wrapper_text();
        assert!(text.starts_with("#!/bin/sh"), "{}", text);
        assert!(text.contains("TUNNEL_ETC="), "{}", text);
        assert!(text.contains("TUNNEL_OPT="), "{}", text);
        assert!(text.contains("exec \""), "{}", text);
        assert!(text.contains("tunnel\" \"$@\""), "{}", text);
    }

    #[test]
    fn timer_uses_interval_with_minimum() {
        let mut cfg = cfg("foreign");
        cfg.tuning.interval_min = 15;
        assert!(tune_timer_text(&cfg).contains("OnUnitActiveSec=15min"));
        cfg.tuning.interval_min = 2;
        assert!(tune_timer_text(&cfg).contains("OnUnitActiveSec=5min"));
    }

    #[test]
    fn tune_service_runs_tune_apply_quiet() {
        let text = tune_service_text();
        assert!(text.contains("tune --apply --quiet"), "{}", text);
        assert!(text.contains("Type=oneshot"), "{}", text);
    }
}
