//! Tunnel protocol v3: handshake, pairing data and session metadata.
//!
//! The relay opens one or more connections (`pool`) over IPv6 TCP or
//! WebSocket (`ws`). The entry server auto-detects the transport on the same
//! tunnel port. Every connection has the JSON handshake
//! (`hello` / `welcome`, one line each) and then multiplexed binary frames
//! (see `mux.rs`). Protocol v2 clients are still accepted (single TCP
//! connection, no pool).

use serde::{Deserialize, Serialize};
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const MAX_LINE: usize = 16 * 1024;
pub const PROTOCOL_VERSION: u32 = 3;
/// Oldest protocol the entry server still accepts.
pub const MIN_PROTOCOL_VERSION: u32 = 2;
pub const FEATURES: [&str; 5] = ["mux-v2", "udp-datagram", "reconnect", "pool", "ws"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Control {
    /// Relay -> entry: first message on the connection.
    Hello {
        token: String,
        role: String,
        version: String,
        proto: u32,
        /// Same value on every connection of one relay pool.
        #[serde(default)]
        pool_id: String,
        /// Connection number inside the pool (0-based).
        #[serde(default)]
        index: u32,
        /// Number of connections the relay keeps open.
        #[serde(default)]
        pool: u32,
        /// Transport the relay uses: tcp or ws.
        #[serde(default)]
        transport: String,
    },
    /// Entry -> relay: authentication accepted.
    Welcome {
        version: String,
        proto: u32,
        udp_packet_size: u16,
        features: Vec<String>,
    },
    /// Entry -> relay: a problem (bad token, old protocol, ...).
    Error { error: String },
}

/// Relay -> entry: publish a public port (one proxy).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegisterMeta {
    pub name: String,
    pub proto: String,
    pub local_port: u16,
    pub remote_port: u16,
}

/// Entry -> relay: answer to Register.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegisteredReply {
    pub name: String,
    pub ok: bool,
}

/// Entry -> relay: metadata of an OPEN frame (one user TCP connection or one
/// UDP session). `resume` is true when an existing UDP session is re-attached
/// after a short reconnect.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OpenMeta {
    pub kind: String,
    pub proxy: String,
    pub local_port: u16,
    pub remote_port: u16,
    #[serde(default)]
    pub resume: bool,
}

/// Compare two secrets without an early exit on the first different byte.
pub fn token_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Read one line byte by byte. This never reads past '\n', so the same stream
/// can be used for binary frames right after the call.
pub async fn read_line_raw<S: AsyncRead + Unpin>(stream: &mut S, limit: usize) -> io::Result<Option<String>> {
    let mut buf: Vec<u8> = Vec::with_capacity(128);
    let mut byte = [0u8; 1];
    loop {
        let n = stream.read(&mut byte).await?;
        if n == 0 {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if byte[0] == b'\n' {
            break;
        }
        if byte[0] != b'\r' {
            buf.push(byte[0]);
            if buf.len() > limit {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
            }
        }
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "line is not UTF-8"))
}

pub async fn write_json_line<W: AsyncWrite + Unpin, T: Serialize>(writer: &mut W, value: &T) -> io::Result<()> {
    let mut text = serde_json::to_string(value)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    text.push('\n');
    writer.write_all(text.as_bytes()).await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn control_messages_roundtrip() {
        let messages = vec![
            Control::Hello {
                token: "t".into(),
                role: "relay".into(),
                version: "1.0.0".into(),
                proto: PROTOCOL_VERSION,
                pool_id: String::new(),
                index: 0,
                pool: 1,
                transport: "tcp".into(),
            },
            Control::Welcome {
                version: "1.0.0".into(),
                proto: PROTOCOL_VERSION,
                udp_packet_size: 1500,
                features: FEATURES.iter().map(|s| s.to_string()).collect(),
            },
            Control::Error { error: "bad token".into() },
        ];
        for message in messages {
            let mut buf = Vec::new();
            write_json_line(&mut buf, &message).await.unwrap();
            let line = String::from_utf8(buf).unwrap();
            assert!(line.ends_with('\n'));
            let back: Control = serde_json::from_str(line.trim()).unwrap();
            assert_eq!(back, message);
        }
    }

    #[test]
    fn handshake_json_has_expected_tags() {
        let hello = Control::Hello {
            token: "abc".into(),
            role: "relay".into(),
            version: "1.0.0".into(),
            proto: 3,
            pool_id: String::new(),
            index: 0,
            pool: 1,
            transport: "tcp".into(),
        };
        let text = serde_json::to_string(&hello).unwrap();
        assert!(text.contains("\"type\":\"hello\""), "{}", text);
        assert!(text.contains("\"proto\":3"), "{}", text);
    }

    #[test]
    fn old_hello_without_pool_fields_is_accepted() {
        let old = r#"{"type":"hello","token":"t","role":"relay","version":"1.0.0","proto":2}"#;
        let hello: Control = serde_json::from_str(old).unwrap();
        match hello {
            Control::Hello { proto, pool, pool_id, .. } => {
                assert_eq!(proto, 2);
                assert_eq!(pool, 0);
                assert!(pool_id.is_empty());
            }
            _ => panic!("not a hello"),
        }
    }

    #[test]
    fn metadata_roundtrip() {
        let register = RegisterMeta {
            name: "vless-443-tcp".into(),
            proto: "tcp".into(),
            local_port: 443,
            remote_port: 443,
        };
        let text = serde_json::to_string(&register).unwrap();
        assert_eq!(serde_json::from_str::<RegisterMeta>(&text).unwrap(), register);

        let open = OpenMeta {
            kind: "udp".into(),
            proxy: "vless-443-udp".into(),
            local_port: 443,
            remote_port: 443,
            resume: true,
        };
        let text = serde_json::to_string(&open).unwrap();
        assert_eq!(serde_json::from_str::<OpenMeta>(&text).unwrap(), open);
        // Old metadata without "resume" is still accepted.
        let plain = r#"{"kind":"tcp","proxy":"a-tcp","local_port":80,"remote_port":80}"#;
        let back: OpenMeta = serde_json::from_str(plain).unwrap();
        assert!(!back.resume);

        let reply = RegisteredReply { name: "a-tcp".into(), ok: true };
        let text = serde_json::to_string(&reply).unwrap();
        assert_eq!(serde_json::from_str::<RegisteredReply>(&text).unwrap(), reply);
    }

    #[tokio::test]
    async fn raw_line_does_not_eat_following_bytes() {
        let data = b"{\"type\":\"hello\"}\nFRAMEBYTES";
        let mut cursor = std::io::Cursor::new(&data[..]);
        let line = read_line_raw(&mut cursor, MAX_LINE).await.unwrap().unwrap();
        assert_eq!(line, "{\"type\":\"hello\"}");
        let mut rest = Vec::new();
        cursor.read_to_end(&mut rest).await.unwrap();
        assert_eq!(&rest, b"FRAMEBYTES");
    }

    #[tokio::test]
    async fn raw_line_handles_crlf_and_eof() {
        let mut cursor = std::io::Cursor::new(&b"hello\r\n"[..]);
        assert_eq!(read_line_raw(&mut cursor, MAX_LINE).await.unwrap().unwrap(), "hello");
        let mut empty = std::io::Cursor::new(&b""[..]);
        assert!(read_line_raw(&mut empty, MAX_LINE).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn raw_line_limit() {
        let data = b"abcdefghij\n";
        let mut cursor = std::io::Cursor::new(&data[..]);
        assert!(read_line_raw(&mut cursor, 4).await.is_err());
    }

    #[test]
    fn token_compare() {
        assert!(token_eq("secret", "secret"));
        assert!(!token_eq("secret", "secreX"));
        assert!(!token_eq("secret", "secre"));
        assert!(token_eq("", ""));
    }
}
