//! Small helpers: paths, commands, network probes, time formatting.

use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv6Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn env_dir(name: &str, default: &str) -> PathBuf {
    PathBuf::from(std::env::var(name).unwrap_or_else(|_| default.to_string()))
}

pub fn etc_dir() -> PathBuf {
    env_dir("TUNNEL_ETC", "/etc/tunnel")
}

pub fn state_dir() -> PathBuf {
    env_dir("TUNNEL_STATE", "/var/lib/tunnel")
}

pub fn log_dir() -> PathBuf {
    env_dir("TUNNEL_LOG", "/var/log/tunnel")
}

pub fn opt_dir() -> PathBuf {
    env_dir("TUNNEL_OPT", "/opt/tunnel")
}

pub fn ensure_dirs() {
    for dir in [etc_dir(), state_dir(), log_dir()] {
        let _ = fs::create_dir_all(dir);
    }
}

pub fn is_root() -> bool {
    #[cfg(unix)]
    {
        match Command::new("id").arg("-u").output() {
            Ok(out) => String::from_utf8_lossy(&out.stdout).trim() == "0",
            Err(_) => false,
        }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Run a command and return (exit code, stdout, stderr).
pub fn run_cmd(program: &str, args: &[&str]) -> (i32, String, String) {
    match Command::new(program).args(args).output() {
        Ok(out) => (
            out.status.code().unwrap_or(1),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        ),
        Err(e) => (127, String::new(), format!("cannot run {}: {}", program, e)),
    }
}

pub fn hostport(addr: &str, port: u16) -> String {
    if addr.contains(':') && !addr.starts_with('[') {
        format!("[{}]:{}", addr, port)
    } else {
        format!("{}:{}", addr, port)
    }
}

pub fn parse_ipv6(value: &str, label: &str) -> Result<Ipv6Addr, String> {
    let text = value.trim().trim_matches(|c| c == '[' || c == ']');
    text.parse::<Ipv6Addr>().map_err(|_| {
        format!(
            "{} must be an IPv6 address, for example 2001:db8::1 (got: {})",
            label, value
        )
    })
}

pub fn tcp_open(port: u16, timeout: Duration) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, timeout).is_ok()
}

/// GET a JSON document from the local admin API (plain HTTP on loopback).
pub fn http_get_json(port: u16, path: &str) -> Option<serde_json::Value> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(800)).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_millis(1500)))
        .ok()?;
    write!(
        stream,
        "GET {} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        path
    )
    .ok()?;
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                data.extend_from_slice(&chunk[..n]);
                if data.len() > 1_000_000 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&data);
    let body = text.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
    serde_json::from_str(body).ok()
}

pub fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub fn rand_hex(bytes: usize) -> String {
    use rand::RngCore;
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Current UTC time as YYYY-MM-DDTHH:MM:SSZ, without extra crates.
pub fn now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_time(secs)
}

pub fn format_time(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let (hour, minute, second) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        y, m, d, hour, minute, second
    )
}

/// Local IPv6 address the kernel uses for outbound traffic (Linux).
pub fn detect_ipv6() -> String {
    let (code, out, _) = run_cmd("ip", &["-6", "route", "get", "2606:4700:4700::1111"]);
    if code != 0 {
        return String::new();
    }
    out.split_whitespace()
        .position(|part| part == "src")
        .and_then(|index| out.split_whitespace().nth(index + 1))
        .map(|value| value.to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_utc_time() {
        assert_eq!(format_time(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_time(1_700_000_000), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn parses_ipv6_only() {
        assert_eq!(parse_ipv6("2001:db8::1", "x").unwrap().to_string(), "2001:db8::1");
        assert_eq!(parse_ipv6("[2001:db8::2]", "x").unwrap().to_string(), "2001:db8::2");
        assert!(parse_ipv6("203.0.113.5", "x").is_err());
        assert!(parse_ipv6("vpn.example.com", "x").is_err());
        assert!(parse_ipv6("", "x").is_err());
    }

    #[test]
    fn formats_host_port() {
        assert_eq!(hostport("2001:db8::1", 7000), "[2001:db8::1]:7000");
        assert_eq!(hostport("127.0.0.1", 80), "127.0.0.1:80");
    }

    #[test]
    fn random_hex_has_expected_size() {
        let token = rand_hex(24);
        assert_eq!(token.len(), 48);
        assert_ne!(token, rand_hex(24));
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
