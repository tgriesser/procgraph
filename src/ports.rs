//! Finds the TCP ports each task's processes are listening on, so the UIs can link to them, and
//! recognizes debugger ports (Node's `--inspect`, Chrome's `--remote-debugging-port`).

use crate::probe::http_get;
use serde::Serialize;
use std::collections::HashMap;
use std::io::ErrorKind;
use std::process::Stdio;
use std::time::Duration;
use tokio::time::timeout;

const SCAN_TIMEOUT: Duration = Duration::from_secs(5);
const HTTP_TIMEOUT: Duration = Duration::from_secs(2);
/// Chrome's hosted DevTools frontend, pinned to a Chrome 158 build. Pages can't open
/// `devtools://` URLs, but they can open this, and it speaks the same protocol.
const HOSTED_DEVTOOLS: &str = "https://chrome-devtools-frontend.appspot.com/serve_rev/@5ff9b21a37fbc784561076fb23670ae4694bb605";

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct Port {
    pub number: u16,
    /// Answers the DevTools protocol's `/json/version`.
    pub debugger: bool,
}

/// Remembers which ports are debuggers, so each one is asked only once per process group.
#[derive(Default)]
pub struct Scanner {
    debuggers: HashMap<(i32, u16), bool>,
}

impl Scanner {
    /// Listening ports by process group. `None` means ports can't be scanned on this machine
    /// (no `lsof`), so callers can stop asking.
    pub async fn scan(&mut self, pgids: &[i32]) -> Option<HashMap<i32, Vec<Port>>> {
        let found = listening(pgids).await?;
        let fresh: Vec<(i32, u16)> = found
            .iter()
            .flat_map(|(&pg, ports)| ports.iter().map(move |&p| (pg, p)))
            .filter(|key| !self.debuggers.contains_key(key))
            .collect();
        let checks = futures::future::join_all(fresh.iter().map(|&(_, p)| is_debugger(p))).await;
        self.debuggers.extend(fresh.into_iter().zip(checks));
        self.debuggers
            .retain(|(pg, p), _| found.get(pg).is_some_and(|ports| ports.contains(p)));
        Some(
            found
                .into_iter()
                .map(|(pg, ports)| {
                    let ports = ports
                        .into_iter()
                        .map(|number| Port {
                            number,
                            debugger: self.debuggers[&(pg, number)],
                        })
                        .collect();
                    (pg, ports)
                })
                .collect(),
        )
    }
}

async fn listening(pgids: &[i32]) -> Option<HashMap<i32, Vec<u16>>> {
    if pgids.is_empty() {
        return Some(HashMap::new());
    }
    let groups = pgids
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let output = tokio::process::Command::new("lsof")
        // -a ANDs the process-group and socket selections; -F prints parseable fields.
        .args([
            "-nP",
            "-w",
            "-a",
            "-g",
            &groups,
            "-iTCP",
            "-sTCP:LISTEN",
            "-Fgn",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    match timeout(SCAN_TIMEOUT, output).await {
        Ok(Ok(out)) => Some(parse_lsof(&String::from_utf8_lossy(&out.stdout))),
        Ok(Err(e)) if e.kind() == ErrorKind::NotFound => None,
        _ => Some(HashMap::new()),
    }
}

/// Parses `lsof -Fgn` output: a `g<pgid>` line per process, then `n<addr>:<port>` per socket.
fn parse_lsof(text: &str) -> HashMap<i32, Vec<u16>> {
    let mut out: HashMap<i32, Vec<u16>> = HashMap::new();
    let mut pgid = None;
    for line in text.lines() {
        match line.split_at_checked(1) {
            Some(("p", _)) => pgid = None,
            Some(("g", g)) => pgid = g.parse().ok(),
            Some(("n", addr)) => {
                let port = addr.rsplit_once(':').and_then(|(_, p)| p.parse().ok());
                if let (Some(pg), Some(port)) = (pgid, port) {
                    out.entry(pg).or_default().push(port);
                }
            }
            _ => {}
        }
    }
    for ports in out.values_mut() {
        ports.sort_unstable();
        ports.dedup();
    }
    out
}

/// GETs a DevTools-protocol JSON endpoint, returning the address that answered. Node builds
/// its `ws=` links from the request's Host, and DevTools can't always reach `localhost`, so
/// the address is a literal IP.
async fn get_json(port: u16, path: &str) -> Option<(String, serde_json::Value)> {
    for host in [format!("127.0.0.1:{port}"), format!("[::1]:{port}")] {
        if let Ok(Some((200, body))) = timeout(HTTP_TIMEOUT, http_get(&host, path)).await {
            return Some((host, serde_json::from_str(&body).ok()?));
        }
    }
    None
}

async fn is_debugger(port: u16) -> bool {
    get_json(port, "/json/version")
        .await
        .is_some_and(|(_, v)| v.get("Protocol-Version").is_some())
}

/// Ways to open DevTools on a debugger port's first target.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct DevTools {
    /// Openable from a web page: the hosted frontend, or one the debuggee serves itself.
    pub frontend: String,
    /// The browser's built-in frontend; has to be pasted into the address bar.
    pub native: String,
}

/// Asks the debugger on `port` for its current target. Node makes a new one on every restart.
pub async fn devtools(port: u16) -> Option<DevTools> {
    let (host, list) = get_json(port, "/json/list").await?;
    let url = list
        .as_array()?
        .iter()
        .find_map(|t| t.get("devtoolsFrontendUrl")?.as_str())?;
    Some(frontend_urls(&host, url))
}

fn frontend_urls(host: &str, url: &str) -> DevTools {
    let frontend = match url.strip_prefix("devtools://devtools/bundled/") {
        Some(rest) => format!("{HOSTED_DEVTOOLS}/{rest}"),
        // Chrome serves its own frontend at a path relative to the debugging port.
        None if url.starts_with('/') => format!("http://{host}{url}"),
        None => url.to_string(),
    };
    let native = if url.starts_with('/') {
        frontend.clone()
    } else {
        url.to_string()
    };
    DevTools { frontend, native }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lsof_fields() {
        let text = "p100\ng100\nf11\nn*:5001\nf12\nn[::1]:7800\nf13\nn*:5001\n\
                    p101\ng100\nf3\nn127.0.0.1:3000\np200\ng200\nf9\nn*:80\n";
        let got = parse_lsof(text);
        assert_eq!(got[&100], vec![3000, 5001, 7800]);
        assert_eq!(got[&200], vec![80]);
        assert_eq!(got.len(), 2);
    }

    #[test]
    fn devtools_urls() {
        let node = "devtools://devtools/bundled/js_app.html?experiments=true&v8only=true&ws=127.0.0.1:7400/abc";
        assert_eq!(
            frontend_urls("127.0.0.1:7400", node),
            DevTools {
                frontend: format!(
                    "{HOSTED_DEVTOOLS}/js_app.html?experiments=true&v8only=true&ws=127.0.0.1:7400/abc"
                ),
                native: node.into(),
            }
        );
        let chrome = "/devtools/inspector.html?ws=127.0.0.1:9222/devtools/page/X";
        let local =
            "http://127.0.0.1:9222/devtools/inspector.html?ws=127.0.0.1:9222/devtools/page/X";
        assert_eq!(
            frontend_urls("127.0.0.1:9222", chrome),
            DevTools {
                frontend: local.into(),
                native: local.into(),
            }
        );
    }
}
