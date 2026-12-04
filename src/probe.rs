//! `ready_when` checks: a TCP connect, an HTTP GET, or a shell command.

use crate::plan::Probe;
use indexmap::IndexMap;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const HTTP_TIMEOUT: Duration = Duration::from_secs(3);
const CMD_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BODY: usize = 1 << 20;

pub async fn check(
    probe: &Probe,
    shell: &[String],
    cwd: &Path,
    env: &IndexMap<String, String>,
) -> bool {
    match probe {
        Probe::Tcp(addr) => matches!(
            timeout(CONNECT_TIMEOUT, TcpStream::connect(addr.as_str())).await,
            Ok(Ok(_))
        ),
        Probe::Http(url) => timeout(HTTP_TIMEOUT, http_ok(url)).await.unwrap_or(false),
        Probe::Cmd(cmd) => {
            let child = tokio::process::Command::new(&shell[0])
                .args(&shell[1..])
                .arg(cmd)
                .current_dir(cwd)
                .envs(env)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .status();
            matches!(timeout(CMD_TIMEOUT, child).await, Ok(Ok(s)) if s.success())
        }
    }
}

/// A plain-HTTP GET that succeeds on a 2xx or 3xx status. Enough for local health checks
/// without pulling in an HTTP client.
async fn http_ok(url: &str) -> bool {
    let Some((host, path)) = split_url(url) else {
        return false;
    };
    let Some(mut stream) = send_get(&host, &path).await else {
        return false;
    };
    let mut head = [0u8; 32];
    let mut n = 0;
    while n < 12 {
        match stream.read(&mut head[n..]).await {
            Ok(0) | Err(_) => return false,
            Ok(read) => n += read,
        }
    }
    // "HTTP/1.1 200 ..."
    let status = std::str::from_utf8(&head[9..12])
        .ok()
        .and_then(|s| s.parse::<u16>().ok());
    matches!(status, Some(200..=399))
}

/// A plain-HTTP GET of `path` from `host` (`host:port`): the status and body. Reads up to
/// `Content-Length` (some servers, like Node's inspector, keep the connection open) or until
/// the server closes it, capped at 1 MiB; callers bound the time.
pub async fn http_get(host: &str, path: &str) -> Option<(u16, String)> {
    let mut stream = send_get(host, path).await?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = stream.read(&mut chunk).await.ok()?;
        buf.extend_from_slice(&chunk[..n]);
        if n == 0 || buf.len() > MAX_BODY || body_complete(&buf) {
            break;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let status = text.get(9..12)?.parse().ok()?;
    let (_, body) = text.split_once("\r\n\r\n")?;
    Some((status, body.to_string()))
}

fn body_complete(response: &[u8]) -> bool {
    let Some(end) = response.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&response[..end]).to_ascii_lowercase();
    head.lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse::<usize>().ok())
        .is_some_and(|len| response.len() >= end + 4 + len)
}

async fn send_get(host: &str, path: &str) -> Option<TcpStream> {
    let mut stream = timeout(CONNECT_TIMEOUT, TcpStream::connect(host))
        .await
        .ok()?
        .ok()?;
    let req = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.ok()?;
    Some(stream)
}

/// `http://host[:port]/path` -> (`host:port`, `/path`).
fn split_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return None;
    }
    let host = if authority.contains(':') {
        authority.to_string()
    } else {
        format!("{authority}:80")
    };
    Some((host, path.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            split_url("http://localhost:9100/health"),
            Some(("localhost:9100".into(), "/health".into()))
        );
        assert_eq!(
            split_url("http://example.test"),
            Some(("example.test:80".into(), "/".into()))
        );
        assert_eq!(split_url("https://x"), None);
    }
}
