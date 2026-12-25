//! Configuration model, tunnels, validation and pairing codes.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::util;

pub const DEFAULT_TUNNEL_PORT: u16 = 7000;
pub const ADMIN_PORT_IRAN: u16 = 7500;
pub const ADMIN_PORT_FOREIGN: u16 = 7400;
pub const MAX_TUNNELS: usize = 5000;
pub const PROTOS: [&str; 3] = ["tcp", "udp", "both"];
pub const TRANSPORTS: [&str; 2] = ["tcp", "ws"];
pub const MAX_POOL: u32 = 8;
pub const PAIR_PREFIX: &str = "tunnel://";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Tunnel {
    pub name: String,
    pub local_port: u16,
    pub remote_port: u16,
    pub proto: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Tuning {
    pub enabled: bool,
    pub bbr: bool,
    pub mtu_auto: bool,
    pub interval_min: u32,
    pub probe_target: String,
    pub mtu_min: u16,
    pub mtu_max: u16,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            enabled: true,
            bbr: true,
            mtu_auto: true,
            interval_min: 60,
            probe_target: String::new(),
            mtu_min: 1280,
            mtu_max: 1500,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    /// "iran" (entry, users connect here) or "foreign" (panel server).
    pub role: String,
    pub tunnel_port: u16,
    /// Address frps-like entry listens on for the tunnel ("::" = IPv4 + IPv6).
    pub bind_addr: String,
    /// Public IPv6 address of the Iran server (used in pairing codes).
    pub public_addr: String,
    /// IPv6 address of the Iran server (used by the foreign server).
    pub foreign_addr: String,
    /// Admin API port on 127.0.0.1. 0 = default for the role.
    pub api_port: u16,
    pub token: String,
    pub udp_packet_size: u16,
    /// Transport between the servers: ws (default) or tcp.
    pub transport: String,
    /// Number of parallel connections between the servers (1-8, default 2).
    pub pool: u32,
    pub tunnels: Vec<Tunnel>,
    pub tuning: Tuning,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: 1,
            role: String::new(),
            tunnel_port: DEFAULT_TUNNEL_PORT,
            bind_addr: "::".into(),
            public_addr: String::new(),
            foreign_addr: String::new(),
            api_port: 0,
            token: String::new(),
            udp_packet_size: 1500,
            transport: "ws".into(),
            pool: 2,
            tunnels: Vec::new(),
            tuning: Tuning::default(),
        }
    }
}

/// One proxy the relay registers: one per protocol for each tunnel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProxyDef {
    pub name: String,
    pub proto: &'static str,
    pub local_port: u16,
    pub remote_port: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchKind {
    Added,
    Updated,
    Unchanged,
    Failed,
}

/// Result for one port of a comma-separated port list (`--ports` or menu option 2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchOutcome {
    pub port: u16,
    pub kind: BatchKind,
    pub name: String,
    pub proto: String,
    pub message: String,
}

/// Parse a comma-separated (or space-separated) port list. Duplicates are removed.
pub fn parse_ports(input: &str) -> Result<Vec<u16>, String> {
    let mut out: Vec<u16> = Vec::new();
    for raw in input.split(|c: char| c == ',' || c.is_whitespace()) {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        let port: u16 = token.parse().map_err(|_| {
            format!(
                "'{}' is not a valid port. Use numbers 1-65535 separated by commas.",
                token
            )
        })?;
        if port == 0 {
            return Err("ports must be in range 1-65535".into());
        }
        if !out.contains(&port) {
            out.push(port);
        }
    }
    if out.is_empty() {
        return Err(
            "no ports given. Enter one port or a comma-separated list, for example: 443,8443,2053"
                .into(),
        );
    }
    Ok(out)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PairData {
    pub v: u32,
    pub kind: String,
    pub addr: String,
    pub port: u16,
    pub token: String,
    #[serde(default)]
    pub built: String,
    #[serde(default)]
    pub created: String,
}

pub fn is_valid_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 32 {
        return false;
    }
    let bytes = name.as_bytes();
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

pub fn slug(text: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in text.trim().to_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            out.push(ch);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

pub fn role_normalize(value: &str) -> Option<&'static str> {
    match value.trim().to_lowercase().as_str() {
        "iran" | "entry" => Some("iran"),
        "foreign" | "relay" | "panel" => Some("foreign"),
        _ => None,
    }
}

pub fn tunnel_protos(tunnel: &Tunnel) -> Vec<&'static str> {
    match tunnel.proto.as_str() {
        "both" => vec!["tcp", "udp"],
        "tcp" => vec!["tcp"],
        "udp" => vec!["udp"],
        _ => vec![],
    }
}

impl Config {
    pub fn path() -> PathBuf {
        util::etc_dir().join("config.toml")
    }

    pub fn load() -> Config {
        Self::load_from(&Self::path())
    }

    pub fn load_from(path: &Path) -> Config {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| toml::from_str::<Config>(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::path())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        util::ensure_dirs();
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        util::write_private(path, &text).map_err(|e| format!("cannot write {}: {}", path.display(), e))
    }

    pub fn api_port(&self) -> u16 {
        if self.api_port != 0 {
            self.api_port
        } else if self.role == "iran" {
            ADMIN_PORT_IRAN
        } else {
            ADMIN_PORT_FOREIGN
        }
    }

    pub fn set_public_addr(&mut self, value: &str) -> Result<(), String> {
        self.public_addr = util::parse_ipv6(value, "public IPv6 address")?.to_string();
        Ok(())
    }

    pub fn set_foreign_addr(&mut self, value: &str) -> Result<(), String> {
        self.foreign_addr = util::parse_ipv6(value, "Iran server IPv6 address")?.to_string();
        Ok(())
    }

    pub fn find_tunnel(&self, name: &str) -> Option<&Tunnel> {
        self.tunnels.iter().find(|t| t.name == name)
    }

    fn check_tunnel(
        &self,
        name: &str,
        local: u16,
        remote: u16,
        proto: &str,
        ignore: Option<&str>,
    ) -> Result<(), String> {
        if !PROTOS.contains(&proto) {
            return Err(format!("proto must be one of: {}", PROTOS.join(", ")));
        }
        if !is_valid_name(name) {
            return Err(format!(
                "tunnel name '{}' is not valid. Use 1-32 characters: a-z, 0-9 and '-'.",
                name
            ));
        }
        if local == 0 || remote == 0 {
            return Err("ports must be in range 1-65535".into());
        }
        if remote == self.tunnel_port {
            return Err(format!("public port {} is used by the tunnel port", remote));
        }
        if remote == self.api_port() {
            return Err(format!("public port {} is used by the API port", remote));
        }
        let mut count = 0;
        for item in &self.tunnels {
            if Some(item.name.as_str()) == ignore {
                continue;
            }
            count += 1;
            if item.name == name {
                return Err(format!("a tunnel named '{}' already exists", name));
            }
            let overlaps = item.proto == proto || item.proto == "both" || proto == "both";
            if overlaps && item.remote_port == remote {
                return Err(format!(
                    "public port {} is already used by tunnel '{}' ({})",
                    remote, item.name, item.proto
                ));
            }
        }
        if count >= MAX_TUNNELS {
            return Err(format!("too many tunnels. The limit is {}.", MAX_TUNNELS));
        }
        Ok(())
    }

    fn prepare_tunnel(
        &self,
        local: u16,
        remote: Option<u16>,
        proto: &str,
        name: Option<&str>,
    ) -> Result<Tunnel, String> {
        let remote = remote.unwrap_or(local);
        let proto = proto.to_lowercase();
        let raw_name = match name {
            Some(value) => slug(value),
            None => format!("vpn-{}", remote),
        };
        let name = if raw_name.is_empty() {
            format!("vpn-{}", remote)
        } else {
            raw_name
        };
        self.check_tunnel(&name, local, remote, &proto, None)?;
        Ok(Tunnel {
            name,
            local_port: local,
            remote_port: remote,
            proto,
        })
    }

    fn sort_tunnels(&mut self) {
        self.tunnels
            .sort_by(|a, b| (a.remote_port, &a.name).cmp(&(b.remote_port, &b.name)));
    }

    pub fn add_tunnel(
        &mut self,
        local: u16,
        remote: Option<u16>,
        proto: &str,
        name: Option<&str>,
    ) -> Result<Tunnel, String> {
        let tunnel = self.prepare_tunnel(local, remote, proto, name)?;
        self.tunnels.push(tunnel.clone());
        self.sort_tunnels();
        Ok(tunnel)
    }

    /// Add many ports at once. Each port is a separate tunnel named `vpn-<port>`
    /// with the same port on both servers. If a tunnel already exists for that
    /// port with the other protocol, it becomes `both`; otherwise it is left
    /// unchanged. Conflicting ports are reported and skipped.
    pub fn add_batch(&mut self, ports: &[u16], proto: &str) -> Result<Vec<BatchOutcome>, String> {
        let proto = proto.to_lowercase();
        if !PROTOS.contains(&proto.as_str()) {
            return Err(format!("proto must be one of: {}", PROTOS.join(", ")));
        }
        let mut outcomes = Vec::with_capacity(ports.len());
        let mut changed = false;
        for &port in ports {
            let existing = self
                .tunnels
                .iter()
                .find(|t| t.remote_port == port && t.local_port == port)
                .cloned();
            if let Some(old) = existing {
                if old.proto == "both" || old.proto == proto {
                    outcomes.push(BatchOutcome {
                        port,
                        kind: BatchKind::Unchanged,
                        name: old.name,
                        proto: old.proto,
                        message: String::new(),
                    });
                    continue;
                }
                match self.edit_tunnel(&old.name, None, None, None, Some("both")) {
                    Ok(tunnel) => {
                        changed = true;
                        outcomes.push(BatchOutcome {
                            port,
                            kind: BatchKind::Updated,
                            name: tunnel.name,
                            proto: tunnel.proto,
                            message: String::new(),
                        });
                    }
                    Err(e) => outcomes.push(BatchOutcome {
                        port,
                        kind: BatchKind::Failed,
                        name: old.name,
                        proto: old.proto,
                        message: e,
                    }),
                }
                continue;
            }
            match self.prepare_tunnel(port, Some(port), &proto, None) {
                Ok(tunnel) => {
                    self.tunnels.push(tunnel.clone());
                    changed = true;
                    outcomes.push(BatchOutcome {
                        port,
                        kind: BatchKind::Added,
                        name: tunnel.name,
                        proto: tunnel.proto,
                        message: String::new(),
                    });
                }
                Err(e) => outcomes.push(BatchOutcome {
                    port,
                    kind: BatchKind::Failed,
                    name: format!("vpn-{}", port),
                    proto: proto.clone(),
                    message: e,
                }),
            }
        }
        if changed {
            self.sort_tunnels();
        }
        Ok(outcomes)
    }

    pub fn edit_tunnel(
        &mut self,
        name: &str,
        new_name: Option<&str>,
        local: Option<u16>,
        remote: Option<u16>,
        proto: Option<&str>,
    ) -> Result<Tunnel, String> {
        let old = self
            .find_tunnel(name)
            .cloned()
            .ok_or_else(|| format!("tunnel '{}' does not exist", name))?;
        let target = match new_name {
            Some(value) if !slug(value).is_empty() => slug(value),
            _ => old.name.clone(),
        };
        let local = local.unwrap_or(old.local_port);
        let remote = remote.unwrap_or(old.remote_port);
        let proto = proto.unwrap_or(&old.proto).to_lowercase();
        self.check_tunnel(&target, local, remote, &proto, Some(&old.name))?;
        let tunnel = Tunnel {
            name: target,
            local_port: local,
            remote_port: remote,
            proto,
        };
        self.tunnels.retain(|t| t.name != old.name);
        self.tunnels.push(tunnel.clone());
        self.sort_tunnels();
        Ok(tunnel)
    }

    pub fn delete_tunnel(&mut self, name: &str) -> Result<(), String> {
        if self.find_tunnel(name).is_none() {
            return Err(format!("tunnel '{}' does not exist", name));
        }
        self.tunnels.retain(|t| t.name != name);
        Ok(())
    }

    pub fn expected_proxies(&self) -> Vec<ProxyDef> {
        let mut out = Vec::new();
        for tunnel in &self.tunnels {
            for proto in tunnel_protos(tunnel) {
                out.push(ProxyDef {
                    name: format!("{}-{}", tunnel.name, proto),
                    proto,
                    local_port: tunnel.local_port,
                    remote_port: tunnel.remote_port,
                });
            }
        }
        out
    }

    pub fn validate(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if !self.role.is_empty() && self.role != "iran" && self.role != "foreign" {
            problems.push("role must be iran or foreign".to_string());
        }
        if self.tunnel_port == 0 {
            problems.push("tunnel port is out of range".to_string());
        }
        if !(64..=65507).contains(&self.udp_packet_size) {
            problems.push("udp packet size must be 64-65507".to_string());
        }
        if !TRANSPORTS.contains(&self.transport.as_str()) {
            problems.push("transport must be tcp or ws".to_string());
        }
        if self.pool == 0 || self.pool > MAX_POOL {
            problems.push(format!("pool must be 1-{}", MAX_POOL));
        }
        if self.token.is_empty() {
            problems.push("no token configured".to_string());
        }
        if self.role == "iran" {
            if let Err(e) = util::parse_ipv6(&self.public_addr, "public IPv6 address") {
                problems.push(e);
            }
            if self.bind_addr.parse::<std::net::IpAddr>().is_err() {
                problems.push(format!("bind address is not valid: {}", self.bind_addr));
            }
        }
        if self.role == "foreign" {
            if let Err(e) = util::parse_ipv6(&self.foreign_addr, "Iran server IPv6 address") {
                problems.push(e);
            }
        }
        if self.tunnels.len() > MAX_TUNNELS {
            problems.push("too many tunnels".to_string());
        }
        let mut names = std::collections::HashSet::new();
        let mut used: std::collections::HashMap<(u16, &'static str), String> =
            std::collections::HashMap::new();
        let reserved = [self.tunnel_port, self.api_port()];
        for item in &self.tunnels {
            if !is_valid_name(&item.name) {
                problems.push(format!("tunnel name is not valid: {}", item.name));
            }
            if !names.insert(item.name.clone()) {
                problems.push(format!("duplicate tunnel name: {}", item.name));
            }
            if !PROTOS.contains(&item.proto.as_str()) {
                problems.push(format!("tunnel {} has a bad proto: {}", item.name, item.proto));
            }
            if item.local_port == 0 || item.remote_port == 0 {
                problems.push(format!("tunnel {} has a port out of range", item.name));
            }
            if reserved.contains(&item.remote_port) {
                problems.push(format!(
                    "public port {} is used by Tunnel itself",
                    item.remote_port
                ));
            }
            for proto in tunnel_protos(item) {
                let key = (item.remote_port, proto);
                if let Some(other) = used.get(&key) {
                    problems.push(format!(
                        "public port {}/{} is used by tunnel {} and {}",
                        item.remote_port, proto, other, item.name
                    ));
                }
                used.insert(key, item.name.clone());
            }
        }
        problems
    }

    pub fn make_pair(&self) -> Result<String, String> {
        if self.role != "iran" {
            return Err("pairing codes come from the Iran server".into());
        }
        let addr = util::parse_ipv6(&self.public_addr, "public IPv6 address")?.to_string();
        if self.token.is_empty() {
            return Err("the token is missing. Run setup again.".into());
        }
        let data = PairData {
            v: 1,
            kind: "tunnel".into(),
            addr,
            port: self.tunnel_port,
            token: self.token.clone(),
            built: env!("CARGO_PKG_VERSION").into(),
            created: util::now_iso(),
        };
        let raw = serde_json::to_vec(&data).map_err(|e| e.to_string())?;
        Ok(format!(
            "{}{}",
            PAIR_PREFIX,
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
        ))
    }

    pub fn apply_pair(&mut self, data: &PairData) -> Result<(), String> {
        let addr = util::parse_ipv6(&data.addr, "Iran server IPv6 address")?;
        self.foreign_addr = addr.to_string();
        self.tunnel_port = data.port;
        self.token = data.token.clone();
        Ok(())
    }
}

pub fn read_pair(text: &str) -> Result<PairData, String> {
    let mut raw = text.trim();
    if let Some(rest) = raw.strip_prefix(PAIR_PREFIX) {
        raw = rest.trim();
    }
    let raw = raw.trim_matches(|c| c == '"' || c == '\'');
    if raw.is_empty() {
        return Err("the pairing code is empty".into());
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw)
        .map_err(|_| "the pairing code is not valid. Copy it again from the Iran server.".to_string())?;
    let data: PairData = serde_json::from_slice(&bytes)
        .map_err(|_| "the pairing code is not valid. Copy it again from the Iran server.".to_string())?;
    if data.kind != "tunnel" || data.v != 1 {
        return Err("the pairing code has an unknown format".into());
    }
    util::parse_ipv6(&data.addr, "pairing code IPv6 address")?;
    if data.port == 0 {
        return Err("the pairing code has a bad tunnel port".into());
    }
    if data.token.is_empty() {
        return Err("the pairing code is incomplete".into());
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(role: &str) -> Config {
        let mut cfg = Config::default();
        cfg.role = role.into();
        cfg.token = "abc123".into();
        if role == "iran" {
            cfg.public_addr = "2001:db8::1".into();
        } else {
            cfg.foreign_addr = "2001:db8::1".into();
        }
        cfg
    }

    #[test]
    fn defaults_are_valid_after_address() {
        assert_eq!(sample("iran").validate(), Vec::<String>::new());
        assert_eq!(sample("foreign").validate(), Vec::<String>::new());
    }

    #[test]
    fn transport_and_pool_validation() {
        let mut cfg = sample("foreign");
        for t in ["tcp", "ws"] {
            cfg.transport = t.into();
            assert_eq!(cfg.validate(), Vec::<String>::new());
        }
        cfg.transport = "kcp".into();
        assert!(cfg.validate().join(" ").contains("transport"));
        cfg.transport = "tcp".into();
        cfg.pool = 4;
        assert_eq!(cfg.validate(), Vec::<String>::new());
        cfg.pool = 0;
        assert!(cfg.validate().join(" ").contains("pool"));
        cfg.pool = 9;
        assert!(cfg.validate().join(" ").contains("pool"));
    }

    #[test]
    fn old_config_without_transport_fields_loads_with_defaults() {
        let old = "version = 1\nrole = \"foreign\"\ntunnel_port = 7000\ntoken = \"x\"\n";
        let cfg: Config = toml::from_str(old).unwrap();
        assert_eq!(cfg.transport, "ws");
        assert_eq!(cfg.pool, 2);
    }

    #[test]
    fn ipv6_is_required() {
        let mut cfg = sample("foreign");
        assert!(cfg.set_foreign_addr("203.0.113.5").is_err());
        assert!(cfg.set_foreign_addr("vpn.example.com").is_err());
        assert!(cfg.set_foreign_addr("").is_err());
        cfg.set_foreign_addr("[2001:db8::2]").unwrap();
        assert_eq!(cfg.foreign_addr, "2001:db8::2");
    }

    #[test]
    fn add_tunnel_tcp_and_udp_same_port() {
        let mut cfg = sample("foreign");
        cfg.add_tunnel(443, Some(443), "tcp", Some("vless-443")).unwrap();
        cfg.add_tunnel(443, Some(443), "udp", Some("vless-udp")).unwrap();
        assert_eq!(cfg.tunnels.len(), 2);
        assert_eq!(cfg.validate(), Vec::<String>::new());
    }

    #[test]
    fn add_tunnel_both_blocks_overlap() {
        let mut cfg = sample("foreign");
        let tunnel = cfg.add_tunnel(443, Some(443), "both", Some("vless-443")).unwrap();
        assert_eq!(tunnel.name, "vless-443");
        let names: Vec<String> = cfg.expected_proxies().into_iter().map(|p| p.name).collect();
        assert_eq!(names, vec!["vless-443-tcp", "vless-443-udp"]);
        assert!(cfg.add_tunnel(8443, Some(443), "tcp", Some("other")).is_err());
        assert!(cfg.add_tunnel(8443, Some(443), "udp", Some("other")).is_err());
        assert!(cfg.add_tunnel(8443, Some(443), "both", Some("other")).is_err());
    }

    #[test]
    fn add_tunnel_udp_only() {
        let mut cfg = sample("foreign");
        let tunnel = cfg.add_tunnel(8443, None, "udp", Some("hysteria")).unwrap();
        assert_eq!(tunnel.remote_port, 8443);
        let proxies = cfg.expected_proxies();
        assert_eq!(proxies.len(), 1);
        assert_eq!(proxies[0].name, "hysteria-udp");
        assert_eq!(proxies[0].proto, "udp");
    }

    #[test]
    fn add_tunnel_default_and_slugified_names() {
        let mut cfg = sample("foreign");
        cfg.add_tunnel(8443, Some(8443), "both", None).unwrap();
        cfg.add_tunnel(443, Some(443), "both", Some("Vless 443 !")).unwrap();
        let names: Vec<&str> = cfg.tunnels.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["vless-443", "vpn-8443"]);
    }

    #[test]
    fn add_tunnel_reserved_ports() {
        let mut cfg = sample("foreign");
        assert!(cfg.add_tunnel(443, Some(7000), "both", Some("bad")).is_err());
        assert!(cfg.add_tunnel(443, Some(cfg.api_port()), "both", Some("bad")).is_err());
    }

    #[test]
    fn add_tunnel_bad_values() {
        let mut cfg = sample("foreign");
        assert!(cfg.add_tunnel(443, Some(443), "sctp", Some("x")).is_err());
        assert!(cfg.add_tunnel(443, Some(443), "both", Some(&"a".repeat(40))).is_err());
        assert!(cfg.add_tunnel(0, Some(443), "both", Some("x")).is_err());
    }

    #[test]
    fn many_tunnels_without_fixed_limit() {
        let mut cfg = sample("foreign");
        for index in 0..300u16 {
            let port = 1000 + index;
            cfg.add_tunnel(port, Some(port), "both", Some(&format!("in-{}", port)))
                .unwrap();
        }
        assert_eq!(cfg.tunnels.len(), 300);
        assert_eq!(cfg.expected_proxies().len(), 600);
        assert_eq!(cfg.validate(), Vec::<String>::new());
    }

    #[test]
    fn parse_ports_list() {
        assert_eq!(parse_ports("443, 8443,2053").unwrap(), vec![443, 8443, 2053]);
        assert_eq!(parse_ports("443 8443 443").unwrap(), vec![443, 8443]);
        assert_eq!(parse_ports("443,").unwrap(), vec![443]);
        assert!(parse_ports("").is_err());
        assert!(parse_ports("443,abc").is_err());
        assert!(parse_ports("0").is_err());
        assert!(parse_ports("70000").is_err());
    }

    #[test]
    fn add_batch_same_port_and_merge_protocols() {
        let mut cfg = sample("foreign");
        let tcp = cfg.add_batch(&[443, 8443, 2053], "tcp").unwrap();
        assert_eq!(tcp.iter().filter(|o| o.kind == BatchKind::Added).count(), 3);
        for tunnel in &cfg.tunnels {
            assert_eq!(tunnel.local_port, tunnel.remote_port);
            assert_eq!(tunnel.name, format!("vpn-{}", tunnel.remote_port));
            assert_eq!(tunnel.proto, "tcp");
        }
        assert_eq!(cfg.validate(), Vec::<String>::new());
        let udp = cfg.add_batch(&[443, 8443], "udp").unwrap();
        assert_eq!(udp.iter().filter(|o| o.kind == BatchKind::Updated).count(), 2);
        assert_eq!(cfg.find_tunnel("vpn-443").unwrap().proto, "both");
        assert_eq!(cfg.find_tunnel("vpn-8443").unwrap().proto, "both");
        assert_eq!(cfg.find_tunnel("vpn-2053").unwrap().proto, "tcp");
        let both = cfg.add_batch(&[8443, 2083], "both").unwrap();
        assert_eq!(both.iter().filter(|o| o.kind == BatchKind::Unchanged).count(), 1);
        assert_eq!(both.iter().filter(|o| o.kind == BatchKind::Added).count(), 1);
        assert_eq!(cfg.find_tunnel("vpn-2083").unwrap().proto, "both");
        assert_eq!(cfg.tunnels.len(), 4);
        assert_eq!(cfg.expected_proxies().len(), 7);
        assert_eq!(cfg.validate(), Vec::<String>::new());
        assert!(cfg.add_batch(&[443], "sctp").is_err());
    }

    #[test]
    fn add_batch_reports_conflicts_and_keeps_the_rest() {
        let mut cfg = sample("foreign");
        let api = cfg.api_port();
        let outcomes = cfg.add_batch(&[443, 7000, api, 8443], "both").unwrap();
        assert_eq!(outcomes.iter().filter(|o| o.kind == BatchKind::Added).count(), 2);
        assert_eq!(outcomes.iter().filter(|o| o.kind == BatchKind::Failed).count(), 2);
        assert!(cfg.find_tunnel("vpn-443").is_some());
        assert!(cfg.find_tunnel("vpn-8443").is_some());
        assert!(cfg.find_tunnel("vpn-7000").is_none());

        // An existing tunnel on the port with another name gets the new protocol.
        let mut cfg = sample("foreign");
        cfg.add_tunnel(443, Some(443), "tcp", Some("vless")).unwrap();
        let outcomes = cfg.add_batch(&[443], "udp").unwrap();
        assert_eq!(outcomes[0].kind, BatchKind::Updated);
        assert_eq!(outcomes[0].name, "vless");
        assert_eq!(cfg.find_tunnel("vless").unwrap().proto, "both");
        assert_eq!(cfg.tunnels.len(), 1);

        // The same name on other ports is a conflict, not a silent overwrite.
        let mut cfg = sample("foreign");
        cfg.add_tunnel(5000, Some(5000), "tcp", Some("vpn-443")).unwrap();
        let outcomes = cfg.add_batch(&[443], "both").unwrap();
        assert_eq!(outcomes[0].kind, BatchKind::Failed);
        assert!(outcomes[0].message.contains("already exists"), "{}", outcomes[0].message);
        assert!(cfg.find_tunnel("vpn-443").is_some());
    }

    #[test]
    fn edit_tunnel_port_proto_and_name() {
        let mut cfg = sample("foreign");
        cfg.add_tunnel(443, Some(443), "both", Some("vless")).unwrap();
        let edited = cfg
            .edit_tunnel("vless", Some("reality"), Some(8443), Some(2053), Some("udp"))
            .unwrap();
        assert_eq!(edited.name, "reality");
        assert_eq!(edited.local_port, 8443);
        assert_eq!(edited.remote_port, 2053);
        assert_eq!(edited.proto, "udp");
        assert_eq!(cfg.tunnels.len(), 1);
    }

    #[test]
    fn edit_tunnel_keeps_values_and_checks_conflicts() {
        let mut cfg = sample("foreign");
        cfg.add_tunnel(443, Some(443), "both", Some("vless")).unwrap();
        cfg.add_tunnel(8443, Some(8443), "tcp", Some("vmess")).unwrap();
        let edited = cfg.edit_tunnel("vless", None, None, Some(2053), None).unwrap();
        assert_eq!(edited.local_port, 443);
        assert_eq!(edited.proto, "both");
        assert!(cfg.edit_tunnel("nope", None, None, Some(1234), None).is_err());
        assert!(cfg.edit_tunnel("vless", None, None, Some(8443), None).is_err());
        assert!(cfg.edit_tunnel("vless", Some("vmess"), None, None, None).is_err());
        assert!(cfg.edit_tunnel("vless", Some("vless"), Some(443), Some(443), Some("both")).is_ok());
    }

    #[test]
    fn delete_tunnel() {
        let mut cfg = sample("foreign");
        cfg.add_tunnel(443, Some(443), "both", Some("vless")).unwrap();
        cfg.delete_tunnel("vless").unwrap();
        assert!(cfg.tunnels.is_empty());
        assert!(cfg.delete_tunnel("vless").is_err());
    }

    #[test]
    fn validate_catches_bad_config() {
        let mut cfg = sample("foreign");
        cfg.foreign_addr = "203.0.113.1".into();
        cfg.token.clear();
        cfg.tunnel_port = 0;
        cfg.api_port = 7500;
        cfg.tunnels = vec![Tunnel {
            name: "Bad Name".into(),
            local_port: 1,
            remote_port: 7500,
            proto: "icmp".into(),
        }];
        let text = cfg.validate().join(" | ");
        assert!(text.contains("IPv6"), "{}", text);
        assert!(text.contains("no token"), "{}", text);
        assert!(text.contains("tunnel port"), "{}", text);
        assert!(text.contains("name is not valid"), "{}", text);
        assert!(text.contains("bad proto"), "{}", text);
        assert!(text.contains("used by Tunnel"), "{}", text);
    }

    #[test]
    fn validate_catches_duplicate_ports() {
        let mut cfg = sample("foreign");
        cfg.tunnels = vec![
            Tunnel {
                name: "a".into(),
                local_port: 443,
                remote_port: 443,
                proto: "both".into(),
            },
            Tunnel {
                name: "b".into(),
                local_port: 443,
                remote_port: 443,
                proto: "both".into(),
            },
        ];
        let text = cfg.validate().join(" | ");
        assert!(text.contains("443/tcp"), "{}", text);
        assert!(text.contains("443/udp"), "{}", text);
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!("tunnel-cfg-test-{}", std::process::id()));
        let path = dir.join("config.toml");
        let mut cfg = sample("foreign");
        cfg.add_tunnel(443, Some(443), "both", Some("vless")).unwrap();
        cfg.save_to(&path).unwrap();
        let loaded = Config::load_from(&path);
        assert_eq!(loaded.role, "foreign");
        assert_eq!(loaded.tunnels, cfg.tunnels);
        assert_eq!(loaded.token, "abc123");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pair_roundtrip() {
        let cfg = sample("iran");
        let code = cfg.make_pair().unwrap();
        assert!(code.starts_with("tunnel://"));
        let data = read_pair(&code).unwrap();
        let mut target = Config::default();
        target.apply_pair(&data).unwrap();
        assert_eq!(target.foreign_addr, "2001:db8::1");
        assert_eq!(target.token, "abc123");
        assert_eq!(target.tunnel_port, 7000);
    }

    #[test]
    fn pair_needs_iran_role() {
        assert!(sample("foreign").make_pair().is_err());
    }

    #[test]
    fn read_pair_rejects_bad_input() {
        for text in ["", "tunnel://%%%", "tb://abc", "tunnel://e30"] {
            assert!(read_pair(text).is_err(), "{}", text);
        }
        let data = PairData {
            v: 1,
            kind: "tunnel".into(),
            addr: "203.0.113.9".into(),
            port: 7000,
            token: "x".into(),
            built: String::new(),
            created: String::new(),
        };
        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&data).unwrap());
        assert!(read_pair(&format!("tunnel://{}", raw)).is_err());
    }

    #[test]
    fn name_rules() {
        assert!(is_valid_name("vless-443"));
        assert!(is_valid_name("a"));
        assert!(!is_valid_name(""));
        assert!(!is_valid_name("Bad"));
        assert!(!is_valid_name("-x"));
        assert!(!is_valid_name(&"a".repeat(33)));
        assert_eq!(slug("Vless 443 !"), "vless-443");
    }
}
