//! Terminal UI: task list on the left, logs on the right.

mod app;
mod view;

pub use app::{Action, App, Overlay, Snapshot};
pub use view::draw;

use crate::engine::{Command, Engine, Event};
use anyhow::Result;
use crossterm::event::{Event as TermEvent, EventStream, KeyEventKind};
use futures::StreamExt;
use std::time::Duration;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::broadcast;

pub async fn run(
    engine: Engine,
    mut rx: broadcast::Receiver<Event>,
    web_url: Option<String>,
) -> Result<i32> {
    let mut terminal = ratatui::init();
    let mut app = App::new(engine.plan(), web_url);
    let mut keys = EventStream::new();
    let mut terminate = signal(SignalKind::terminate())?;
    let mut frame_tick = tokio::time::interval(Duration::from_millis(50));
    let mut clock = tokio::time::interval(Duration::from_secs(1));
    let mut dirty = true;
    let mut pending = false;

    let result: Result<()> = loop {
        if dirty {
            let statuses = engine.statuses();
            let run = engine.run_status();
            let snap = Snapshot {
                plan: engine.plan(),
                statuses: &statuses,
                run: &run,
                logs: engine.logs(),
            };
            if let Err(e) = terminal.draw(|f| draw(f, &mut app, &snap)) {
                break Err(e.into());
            }
            dirty = false;
        }
        tokio::select! {
            key = keys.next() => match key {
                Some(Ok(TermEvent::Key(k))) if k.kind != KeyEventKind::Release => {
                    let statuses = engine.statuses();
                    let run = engine.run_status();
                    let snap = Snapshot { plan: engine.plan(), statuses: &statuses, run: &run, logs: engine.logs() };
                    match app.on_key(k, &snap) {
                        Some(Action::Send(cmd)) => engine.send(cmd),
                        Some(Action::ClearLogs(task)) => engine.logs().clear(task),
                        Some(Action::Quit) => engine.send(Command::Shutdown),
                        None => {}
                    }
                    dirty = true;
                }
                Some(Ok(TermEvent::Resize(..))) => dirty = true,
                Some(Ok(_)) => {}
                Some(Err(e)) => break Err(e.into()),
                None => break Ok(()),
            },
            ev = rx.recv() => match ev {
                Ok(Event::Run { status }) if status.stopped => break Ok(()),
                Err(broadcast::error::RecvError::Closed) => break Ok(()),
                _ => pending = true,
            },
            _ = frame_tick.tick() => if pending {
                pending = false;
                dirty = true;
            },
            _ = clock.tick() => dirty = true,
            _ = terminate.recv() => engine.send(Command::Shutdown),
        }
    };

    ratatui::restore();
    if result.is_err() {
        engine.send(Command::Shutdown);
        engine.wait_stopped().await;
    }
    result?;
    Ok(match engine.run_status().finished {
        Some(false) => 1,
        _ => 0,
    })
}
