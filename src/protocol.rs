//! Wire protocol between the Iran entry server and the foreign relay.
//!
//! The control connection carries newline-delimited JSON messages. Each user
//! TCP connection or UDP flow gets its own data connection to the entry server:
//! the data connection starts with one JSON line (DataHello) and then carries
//! raw bytes (TCP) or length-prefixed datagrams (UDP).

use serde::{Deserialize, Serialize};
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

pub const MAX_LINE: usize = 16 * 1024;
pub const MAX_DATAGRAM: usize = 65535;
/// How often the control connections send a keepalive, and how long a silent
/// control connection may stay open.
pub const HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(10);
pub const HEARTBEAT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(35);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Control {
    /// Relay -> entry: first message on the control connection.
    Hello {
        token: String,
        role: String,
        version: String,
    },
    /// Entry -> relay: authentication accepted.
    Welcome {
        version: String,
        udp_packet_size: u16,
    },
    /// Entry -> relay: a problem (bad token, etc).
    Error { error: String },
    /// Relay -> entry: publish a public port.
    Register {
        name: String,
        proto: String,
        remote_port: u16,
        local_port: u16,
    },
    /// Entry -> relay: answer to Register.
    Registered { name: String, ok: bool },
    /// Entry -> relay: a user arrived; open a data connection for this id.
    Open {
        id: u64,
        proxy: String,
        kind: String,
        local_port: u16,
        remote_port: u16,
    },
    /// Relay -> entry: the panel port could not be reached.
    OpenFailed { id: u64, error: String },
    /// Keepalive in both directions (no answer needed).
    Keepalive,
}

/// First line on every data connection (relay -> entry).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DataHello {
    #[serde(rename = "type")]
    pub kind: String,
    pub token: String,
    pub id: u64,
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
/// can be used for raw data right after the call.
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

/// Write one UDP datagram frame: 2-byte big-endian length + payload.
pub async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, data: &[u8]) -> io::Result<()> {
    if data.len() > MAX_DATAGRAM {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "datagram too large"));
    }
    writer.write_all(&(data.len() as u16).to_be_bytes()).await?;
    writer.write_all(data).await?;
    writer.flush().await
}

/// Read one UDP datagram frame. None means the stream ended cleanly.
pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0u8; 2];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u16::from_be_bytes(header) as usize;
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(Some(buf))
}

#[cfg(test)]
pub fn parse_control(line: &str) -> Option<Control> {
    serde_json::from_str::<Control>(line).ok()
}

pub fn buffered<S: AsyncRead + Unpin>(stream: S) -> BufReader<S> {
    BufReader::with_capacity(8 * 1024, stream)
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
            },
            Control::Register {
                name: "vless-443-tcp".into(),
                proto: "tcp".into(),
                remote_port: 443,
                local_port: 8443,
            },
            Control::Registered {
                name: "vless-443-tcp".into(),
                ok: true,
            },
            Control::Open {
                id: 7,
                proxy: "vless-443-tcp".into(),
                kind: "tcp".into(),
                local_port: 443,
                remote_port: 443,
            },
            Control::OpenFailed {
                id: 7,
                error: "no panel".into(),
            },
        ];
        for message in messages {
            let mut buf = Vec::new();
            write_json_line(&mut buf, &message).await.unwrap();
            let line = String::from_utf8(buf).unwrap();
            assert!(line.ends_with('\n'));
            assert_eq!(parse_control(line.trim()).unwrap(), message);
        }
    }

    #[tokio::test]
    async fn raw_line_does_not_eat_following_bytes() {
        let data = b"{\"type\":\"data\"}\nRAWBYTES";
        let mut cursor = std::io::Cursor::new(&data[..]);
        let line = read_line_raw(&mut cursor, MAX_LINE).await.unwrap().unwrap();
        assert_eq!(line, "{\"type\":\"data\"}");
        let mut rest = Vec::new();
        cursor.read_to_end(&mut rest).await.unwrap();
        assert_eq!(&rest, b"RAWBYTES");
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

    #[tokio::test]
    async fn frames_roundtrip() {
        let mut buf = Vec::new();
        write_frame(&mut buf, b"ping").await.unwrap();
        write_frame(&mut buf, b"").await.unwrap();
        write_frame(&mut buf, &vec![7u8; 1400]).await.unwrap();
        let mut cursor = std::io::Cursor::new(buf);
        assert_eq!(read_frame(&mut cursor).await.unwrap().unwrap(), b"ping");
        assert_eq!(read_frame(&mut cursor).await.unwrap().unwrap(), b"");
        assert_eq!(read_frame(&mut cursor).await.unwrap().unwrap().len(), 1400);
        assert!(read_frame(&mut cursor).await.unwrap().is_none());
    }

    #[test]
    fn token_compare() {
        assert!(token_eq("secret", "secret"));
        assert!(!token_eq("secret", "secreX"));
        assert!(!token_eq("secret", "secre"));
        assert!(token_eq("", ""));
    }

    #[test]
    fn data_hello_json() {
        let hello = DataHello {
            kind: "data".into(),
            token: "abc".into(),
            id: 42,
        };
        let text = serde_json::to_string(&hello).unwrap();
        assert!(text.contains("\"type\":\"data\""));
        let back: DataHello = serde_json::from_str(&text).unwrap();
        assert_eq!(back.id, 42);
    }
}
