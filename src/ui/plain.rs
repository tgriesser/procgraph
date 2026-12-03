//! Line-oriented output (`name │ line`) for CI, pipes and `--ui plain`.

use crate::engine::{Command, Engine, Event};
use crate::logs::{LogLine, Stream};
use crate::plan::Plan;
use crate::ui::TASK_PALETTE;
use anyhow::Result;
use std::io::{IsTerminal, Write};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::broadcast;

pub async fn run(
    engine: Engine,
    mut rx: broadcast::Receiver<Event>,
    web_url: Option<String>,
) -> Result<i32> {
    let mut plan = engine.plan();
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let name_width = |p: &Plan| p.tasks.iter().map(|t| t.name.len()).max().unwrap_or(0);
    let mut width = name_width(&plan);
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut finished = None;
    let mut announced_ready = false;

    if let Some(url) = web_url {
        println!("procgraph dashboard: {url}");
    }

    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Ok(Event::Log { line }) => {
                    let name = plan.tasks.get(line.task).map_or("?", |t| t.name.as_str());
                    print_line(&line, name, width, color);
                }
                Ok(Event::Plan { summary }) => {
                    plan = engine.plan();
                    width = name_width(&plan);
                    println!("procgraph: config reloaded ({})", summary.short());
                }
                Ok(Event::Run { status }) => {
                    if status.ready && !announced_ready {
                        announced_ready = true;
                        if let Some(msg) = &plan.ready_message {
                            let (on, off) = if color { ("\x1b[1;32m", "\x1b[0m") } else { ("", "") };
                            println!("\n{on}  ✓ {msg}{off}\n");
                        }
                    }
                    if let (Some(ok), None) = (status.finished, finished) {
                        finished = Some(ok);
                        engine.send(Command::Shutdown);
                    }
                    if status.stopped {
                        break;
                    }
                }
                Ok(Event::Task { .. }) => {}
                Err(broadcast::error::RecvError::Lagged(n)) => eprintln!("procgraph: output fell behind; dropped {n} events"),
                Err(broadcast::error::RecvError::Closed) => break,
            },
            _ = interrupt.recv() => engine.send(Command::Shutdown),
            _ = terminate.recv() => engine.send(Command::Shutdown),
        }
    }
    Ok(match finished {
        Some(false) => 1,
        _ => 0,
    })
}

fn print_line(line: &LogLine, name: &str, width: usize, color: bool) {
    let mut out = std::io::stdout().lock();
    if color {
        let c = TASK_PALETTE[line.task % TASK_PALETTE.len()];
        let (dim, reset) = match line.stream {
            Stream::System => ("\x1b[2m", "\x1b[0m"),
            _ => ("", ""),
        };
        let _ = writeln!(
            out,
            "\x1b[{c}m{name:>width$}\x1b[0m \x1b[2m│\x1b[0m {dim}{}{reset}",
            line.text
        );
    } else {
        let _ = writeln!(
            out,
            "{name:>width$} │ {}",
            crate::logs::strip_ansi(&line.text)
        );
    }
}
