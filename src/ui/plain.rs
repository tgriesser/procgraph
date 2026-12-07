//! Line-oriented output (`name │ line`) for CI, pipes and `--ui plain`.

use crate::engine::{Command, Engine, Event, RunStatus};
use crate::logs::{LogLine, Stream};
use crate::plan::Plan;
use crate::ui::TASK_PALETTE;
use anyhow::Result;
use std::io::{IsTerminal, Write};
use std::sync::Arc;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::broadcast;

pub async fn run(
    engine: Engine,
    rx: broadcast::Receiver<Event>,
    web_url: Option<String>,
) -> Result<i32> {
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    run_to(engine, rx, web_url, std::io::stdout(), color).await
}

/// [`run`], writing to `out`. `rx` must be subscribed before this is called.
pub async fn run_to(
    engine: Engine,
    mut rx: broadcast::Receiver<Event>,
    web_url: Option<String>,
    out: impl Write,
    color: bool,
) -> Result<i32> {
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut p = Printer::new(engine.plan(), out, color);
    if let Some(url) = web_url {
        p.say(format_args!("procgraph dashboard: {url}"));
    }

    // The engine runs on other threads and may have started before `rx` subscribed, so
    // catch up from the log store and the current status; `seq` skips lines seen twice.
    let mut seen = 0;
    for line in engine.logs().tail(None, usize::MAX) {
        seen = line.seq;
        p.line(&line);
    }
    let mut stopped = p.status(&engine, &engine.run_status());

    while !stopped {
        tokio::select! {
            ev = rx.recv() => match ev {
                Ok(Event::Log { line }) if line.seq > seen => p.line(&line),
                Ok(Event::Log { .. } | Event::Task { .. }) => {}
                Ok(Event::Plan { summary }) => {
                    p.set_plan(engine.plan());
                    p.say(format_args!("procgraph: config reloaded ({})", summary.short()));
                }
                Ok(Event::Run { status }) => stopped = p.status(&engine, &status),
                Err(broadcast::error::RecvError::Lagged(n)) => eprintln!("procgraph: output fell behind; dropped {n} events"),
                Err(broadcast::error::RecvError::Closed) => break,
            },
            _ = interrupt.recv() => engine.send(Command::Shutdown),
            _ = terminate.recv() => engine.send(Command::Shutdown),
        }
    }
    Ok(match p.finished {
        Some(false) => 1,
        _ => 0,
    })
}

struct Printer<W> {
    out: W,
    color: bool,
    plan: Arc<Plan>,
    width: usize,
    announced_ready: bool,
    finished: Option<bool>,
}

impl<W: Write> Printer<W> {
    fn new(plan: Arc<Plan>, out: W, color: bool) -> Self {
        Printer {
            out,
            color,
            width: name_width(&plan),
            plan,
            announced_ready: false,
            finished: None,
        }
    }

    fn set_plan(&mut self, plan: Arc<Plan>) {
        self.width = name_width(&plan);
        self.plan = plan;
    }

    fn say(&mut self, msg: std::fmt::Arguments) {
        let _ = writeln!(self.out, "{msg}");
    }

    /// Returns whether the run has stopped.
    fn status(&mut self, engine: &Engine, status: &RunStatus) -> bool {
        if status.ready && !self.announced_ready {
            self.announced_ready = true;
            if let Some(msg) = self.plan.ready_message.clone() {
                let (on, off) = if self.color {
                    ("\x1b[1;32m", "\x1b[0m")
                } else {
                    ("", "")
                };
                self.say(format_args!("\n{on}  ✓ {msg}{off}\n"));
            }
        }
        if let (Some(ok), None) = (status.finished, self.finished) {
            self.finished = Some(ok);
            engine.send(Command::Shutdown);
        }
        status.stopped
    }

    fn line(&mut self, line: &LogLine) {
        let name = self
            .plan
            .tasks
            .get(line.task)
            .map_or("?", |t| t.name.as_str());
        let width = self.width;
        let _ = if self.color {
            let c = TASK_PALETTE[line.task % TASK_PALETTE.len()];
            let (dim, reset) = match line.stream {
                Stream::System => ("\x1b[2m", "\x1b[0m"),
                _ => ("", ""),
            };
            writeln!(
                self.out,
                "\x1b[{c}m{name:>width$}\x1b[0m \x1b[2m│\x1b[0m {dim}{}{reset}",
                line.text
            )
        } else {
            writeln!(
                self.out,
                "{name:>width$} │ {}",
                crate::logs::strip_ansi(&line.text)
            )
        };
    }
}

fn name_width(plan: &Plan) -> usize {
    plan.tasks.iter().map(|t| t.name.len()).max().unwrap_or(0)
}
