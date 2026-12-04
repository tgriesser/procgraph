//! Finds the TCP ports each task's processes are listening on, so the UIs can link to them.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::process::Stdio;
use std::time::Duration;
use tokio::time::timeout;

const SCAN_TIMEOUT: Duration = Duration::from_secs(5);

/// Listening ports by process group. `None` means ports can't be scanned on this machine
/// (no `lsof`), so callers can stop asking.
pub async fn scan(pgids: &[i32]) -> Option<HashMap<i32, Vec<u16>>> {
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
}
