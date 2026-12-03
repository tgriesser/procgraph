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
    let Ok(Ok(mut stream)) = timeout(CONNECT_TIMEOUT, TcpStream::connect(host.as_str())).await
    else {
        return false;
    };
    let req = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).await.is_err() {
        return false;
    }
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
