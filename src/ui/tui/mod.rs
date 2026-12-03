//! Terminal UI: task list on the left, logs on the right.

mod app;
mod view;

pub use app::{Action, App, Overlay, Snapshot};
pub use view::draw;

use crate::engine::{Command, Engine, Event};
use crate::plan::Plan;
use crate::reload::ConfigSource;
use crate::ui::web::{Launcher, open_browser};
use anyhow::Result;
use crossterm::event::{Event as TermEvent, EventStream, KeyEventKind};
use futures::StreamExt;
use std::sync::Arc;
use std::time::Duration;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::broadcast;

pub async fn run(
    engine: Engine,
    mut rx: broadcast::Receiver<Event>,
    web_url: Option<String>,
    launcher: Arc<Launcher>,
    source: Option<ConfigSource>,
) -> Result<i32> {
    let mut terminal = ratatui::init();
    let mut plan = engine.plan();
    let mut app = App::new(&plan, web_url);
    let (reload_tx, mut reload_rx) = tokio::sync::mpsc::unbounded_channel();
    let (web_tx, mut web_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut keys = EventStream::new();
    let mut terminate = signal(SignalKind::terminate())?;
    let mut frame_tick = tokio::time::interval(Duration::from_millis(50));
    let mut clock = tokio::time::interval(Duration::from_secs(1));
    let mut dirty = true;
    let mut pending = false;

    let result: Result<()> = loop {
        if dirty {
            let view = engine.view();
            sync_plan(&mut app, &mut plan, &view.plan);
            let history = engine.metrics().history();
            let snap = Snapshot {
                plan: &view.plan,
                statuses: &view.statuses,
                run: &view.run,
                logs: engine.logs(),
                metrics: Some(&history),
            };
            if let Err(e) = terminal.draw(|f| draw(f, &mut app, &snap)) {
                break Err(e.into());
            }
            dirty = false;
        }
        tokio::select! {
            key = keys.next() => match key {
                Some(Ok(TermEvent::Key(k))) if k.kind != KeyEventKind::Release => {
                    let view = engine.view();
                    sync_plan(&mut app, &mut plan, &view.plan);
                    let snap = Snapshot { plan: &view.plan, statuses: &view.statuses, run: &view.run, logs: engine.logs(), metrics: None };
                    match app.on_key(k, &snap) {
                        Some(Action::Send(cmd)) => engine.send(cmd),
                        Some(Action::ClearLogs(task)) => engine.logs().clear(task),
                        Some(Action::Reload) => match &source {
                            Some(source) => {
                                app.flash("reloading config…".into(), false);
                                let (source, engine, tx) = (source.clone(), engine.clone(), reload_tx.clone());
                                tokio::spawn(async move {
                                    let _ = tx.send(source.reload(&engine).await);
                                });
                            }
                            None => app.flash("reload isn't available here".into(), true),
                        },
                        Some(Action::OpenWeb) => {
                            if app.web_url.is_none() {
                                app.flash("starting the dashboard…".into(), false);
                            }
                            let (launcher, tx) = (launcher.clone(), web_tx.clone());
                            tokio::spawn(async move {
                                let _ = tx.send(launcher.url().await);
                            });
                        }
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
            Some(result) = web_rx.recv() => {
                match result {
                    Ok(url) => {
                        open_browser(&url);
                        app.flash(format!("opened {url}"), false);
                        app.web_url = Some(url);
                    }
                    Err(e) => app.flash(format!("couldn't start the dashboard: {e:#}"), true),
                }
                dirty = true;
            }
            Some(result) = reload_rx.recv() => {
                if let Err(e) = result {
                    app.flash(format!("reload failed: {e:#}"), true);
                }
                dirty = true;
            }
            ev = rx.recv() => match ev {
                Ok(Event::Run { status }) if status.stopped => break Ok(()),
                Ok(Event::Plan { summary }) => {
                    app.flash(format!("config reloaded: {}", summary.short()), false);
                    dirty = true;
                }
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

/// The app keeps task ids in its state; remap them whenever the engine's plan was swapped.
fn sync_plan(app: &mut App, current: &mut Arc<Plan>, latest: &Arc<Plan>) {
    if !Arc::ptr_eq(current, latest) {
        app.on_reload(current, latest);
        *current = latest.clone();
    }
}
