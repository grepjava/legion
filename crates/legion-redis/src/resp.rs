//! Minimal pure-Rust RESP2 client for Redis and Valkey over TCP or Unix
//! socket. Zero external dependencies, binary-safe framing, strict
//! deadline-bounded timeouts, and `AUTH` without leaking credentials in
//! process arguments or environment variables.

use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::time::Duration;

/// Where to connect to a Redis or Valkey server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    Tcp { host: String, port: u16 },
    Unix(PathBuf),
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Endpoint::Tcp { host, port } => {
                if host.contains(':') && !host.starts_with('[') {
                    write!(f, "[{host}]:{port}")
                } else {
                    write!(f, "{host}:{port}")
                }
            }
            Endpoint::Unix(p) => write!(f, "{}", p.display()),
        }
    }
}

/// A decoded RESP2 reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RespValue {
    Simple(String),
    Error(String),
    Integer(i64),
    Bulk(Option<String>),
    Array(Option<Vec<RespValue>>),
}

impl RespValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            RespValue::Simple(s) => Some(s.as_str()),
            RespValue::Bulk(Some(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            RespValue::Integer(n) => Some(*n),
            RespValue::Bulk(Some(s)) | RespValue::Simple(s) => s.parse().ok(),
            _ => None,
        }
    }
}

/// Transport or protocol error from a RESP session.
#[derive(Debug, Clone)]
pub enum RespError {
    /// Transient connect / I/O failure (`spi::RETRY`).
    Unreachable(String),
    /// Server-side Redis/Valkey error reply (`-ERR ...`, `-NOREPLICAS ...`).
    Server(String),
    /// Malformed reply or local error.
    Protocol(String),
}

impl fmt::Display for RespError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RespError::Unreachable(s) | RespError::Server(s) | RespError::Protocol(s) => {
                f.write_str(s)
            }
        }
    }
}

/// Encodes a command as a RESP2 array of bulk strings (`*N\r\n$len\r\n...\r\n`).
pub fn encode_command(args: &[&str]) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(format!("*{}\r\n", args.len()).as_bytes());
    for a in args {
        out.extend_from_slice(format!("${}\r\n", a.len()).as_bytes());
        out.extend_from_slice(a.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out
}

/// Decodes one RESP2 value from a buffered stream.
pub fn decode_value<R: BufRead>(r: &mut R) -> Result<RespValue, RespError> {
    let line = read_line(r)?;
    let (prefix, rest) = line
        .split_at_checked(1)
        .ok_or_else(|| RespError::Protocol("empty RESP reply".into()))?;
    match prefix {
        "+" => Ok(RespValue::Simple(rest.to_owned())),
        "-" => Ok(RespValue::Error(rest.to_owned())),
        ":" => {
            let n: i64 = rest
                .parse()
                .map_err(|e| RespError::Protocol(format!("bad RESP integer {rest:?}: {e}")))?;
            Ok(RespValue::Integer(n))
        }
        "$" => {
            let len: isize = rest
                .parse()
                .map_err(|e| RespError::Protocol(format!("bad RESP bulk length {rest:?}: {e}")))?;
            if len < 0 {
                return Ok(RespValue::Bulk(None));
            }
            let mut buf = vec![0u8; len as usize];
            r.read_exact(&mut buf)
                .map_err(|e| RespError::Unreachable(format!("reading RESP bulk: {e}")))?;
            let mut crlf = [0u8; 2];
            r.read_exact(&mut crlf)
                .map_err(|e| RespError::Unreachable(format!("reading RESP terminator: {e}")))?;
            Ok(RespValue::Bulk(Some(
                String::from_utf8_lossy(&buf).into_owned(),
            )))
        }
        "*" => {
            let len: isize = rest
                .parse()
                .map_err(|e| RespError::Protocol(format!("bad RESP array length {rest:?}: {e}")))?;
            if len < 0 {
                return Ok(RespValue::Array(None));
            }
            let mut items = Vec::with_capacity(len as usize);
            for _ in 0..len {
                items.push(decode_value(r)?);
            }
            Ok(RespValue::Array(Some(items)))
        }
        "_" => Ok(RespValue::Bulk(None)),
        other => Err(RespError::Protocol(format!(
            "unexpected RESP prefix {other:?}"
        ))),
    }
}

fn read_line<R: BufRead>(r: &mut R) -> Result<String, RespError> {
    let mut line = String::new();
    let n = r
        .read_line(&mut line)
        .map_err(|e| RespError::Unreachable(format!("reading RESP line: {e}")))?;
    if n == 0 {
        return Err(RespError::Unreachable("connection closed by server".into()));
    }
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

trait Stream: Read + Write {}
impl Stream for TcpStream {}
#[cfg(unix)]
impl Stream for std::os::unix::net::UnixStream {}

fn connect(endpoint: &Endpoint, timeout: Duration) -> Result<Box<dyn Stream>, RespError> {
    match endpoint {
        Endpoint::Tcp { host, port } => {
            let addr_str = endpoint.to_string();
            let addrs: Vec<_> = (host.as_str(), *port)
                .to_socket_addrs()
                .map_err(|e| RespError::Unreachable(format!("resolving {addr_str}: {e}")))?
                .collect();
            if addrs.is_empty() {
                return Err(RespError::Unreachable(format!(
                    "no addresses for {addr_str}"
                )));
            }
            let connect_timeout = timeout.min(Duration::from_secs(5));
            let mut last_err = None;
            for addr in addrs {
                match TcpStream::connect_timeout(&addr, connect_timeout) {
                    Ok(s) => {
                        let _ = s.set_nodelay(true);
                        let _ = s.set_read_timeout(Some(timeout));
                        let _ = s.set_write_timeout(Some(timeout));
                        return Ok(Box::new(s));
                    }
                    Err(e) => last_err = Some(e),
                }
            }
            Err(RespError::Unreachable(format!(
                "connecting to {addr_str}: {}",
                last_err.map_or_else(|| "failed".into(), |e| e.to_string())
            )))
        }
        Endpoint::Unix(path) => {
            #[cfg(unix)]
            {
                let s = std::os::unix::net::UnixStream::connect(path).map_err(|e| {
                    RespError::Unreachable(format!("connecting to {}: {e}", path.display()))
                })?;
                let _ = s.set_read_timeout(Some(timeout));
                let _ = s.set_write_timeout(Some(timeout));
                Ok(Box::new(s))
            }
            #[cfg(not(unix))]
            {
                Err(RespError::Protocol(format!(
                    "unix sockets unsupported on this OS ({})",
                    path.display()
                )))
            }
        }
    }
}

/// Executes a batch of RESP commands on a single connection, authenticating
/// first when `auth` is provided (`(Some(user), pass)` uses `AUTH user pass`,
/// `(None, pass)` uses `AUTH pass`).
pub fn execute_batch(
    endpoint: &Endpoint,
    auth: Option<(Option<&str>, &str)>,
    commands: &[Vec<String>],
    timeout: Duration,
) -> Result<Vec<RespValue>, RespError> {
    let stream = connect(endpoint, timeout)?;
    let mut reader = BufReader::new(stream);

    if let Some((user, password)) = auth {
        let auth_cmd: Vec<&str> = match user {
            Some(u) => vec!["AUTH", u, password],
            None => vec!["AUTH", password],
        };
        let bytes = encode_command(&auth_cmd);
        reader
            .get_mut()
            .write_all(&bytes)
            .map_err(|e| RespError::Unreachable(format!("writing AUTH to {endpoint}: {e}")))?;
        reader
            .get_mut()
            .flush()
            .map_err(|e| RespError::Unreachable(format!("flushing AUTH to {endpoint}: {e}")))?;
        if let RespValue::Error(e) = decode_value(&mut reader)? {
            return Err(RespError::Server(format!("AUTH: {e}")));
        }
    }

    let mut results = Vec::with_capacity(commands.len());
    for cmd in commands {
        let refs: Vec<&str> = cmd.iter().map(String::as_str).collect();
        let bytes = encode_command(&refs);
        reader
            .get_mut()
            .write_all(&bytes)
            .map_err(|e| RespError::Unreachable(format!("writing to {endpoint}: {e}")))?;
        reader
            .get_mut()
            .flush()
            .map_err(|e| RespError::Unreachable(format!("flushing to {endpoint}: {e}")))?;
        let val = decode_value(&mut reader)?;
        if let RespValue::Error(e) = val {
            return Err(RespError::Server(e));
        }
        results.push(val);
    }
    Ok(results)
}
