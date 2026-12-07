//! TUI state and key handling, kept free of terminal I/O so it can be tested directly.

use crate::engine::{Command, RunStatus, TaskState, TaskStatus};
use crate::logs::LogStore;
use crate::metrics::History;
use crate::plan::Plan;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::time::{Duration, Instant};

const FLASH_FOR: Duration = Duration::from_secs(5);

/// Everything the view needs from the engine for one frame.
pub struct Snapshot<'a> {
    pub plan: &'a Plan,
    pub statuses: &'a [TaskStatus],
    pub run: &'a RunStatus,
    pub logs: &'a LogStore,
    /// CPU and memory history; `None` hides the usage columns.
    pub metrics: Option<&'a History>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overlay {
    None,
    Help,
    Info,
    Graph,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Send(Command),
    ClearLogs(Option<usize>),
    /// Re-read the config file and apply it to the run.
    Reload,
    /// Open the web dashboard in a browser, starting it first if needed.
    OpenWeb,
    Quit,
}

pub struct App {
    /// Task ids in display order.
    pub order: Vec<usize>,
    /// Index into `order`.
    pub selected: usize,
    /// Show every task's output interleaved instead of the selected task's.
    pub all: bool,
    /// Lines scrolled up from the newest; 0 follows new output.
    pub scroll: usize,
    pub search: Option<String>,
    /// Text being typed after `/`.
    pub input: Option<String>,
    pub overlay: Overlay,
    pub quitting: bool,
    pub web_url: Option<String>,
    /// Height of the log pane at the last draw, for page scrolling.
    pub page: usize,
    /// A transient status message for the footer, e.g. the result of a reload.
    pub flash: Option<(String, bool, Instant)>,
}

impl App {
    pub fn new(plan: &Plan, web_url: Option<String>) -> App {
        App {
            order: plan.display_order(),
            selected: 0,
            all: false,
            scroll: 0,
            search: None,
            input: None,
            overlay: Overlay::None,
            quitting: false,
            web_url,
            page: 20,
            flash: None,
        }
    }

    /// Keeps the selection on the same task (by name) after the plan was replaced.
    pub fn on_reload(&mut self, old: &Plan, new: &Plan) {
        let name = self
            .selected_task()
            .and_then(|id| old.tasks.get(id))
            .map(|t| t.name.clone());
        self.order = new.display_order();
        self.selected = name
            .and_then(|n| new.task_by_name(&n))
            .and_then(|t| self.order.iter().position(|&id| id == t.id))
            .unwrap_or(0)
            .min(self.order.len().saturating_sub(1));
    }

    pub fn flash(&mut self, msg: String, error: bool) {
        self.flash = Some((msg, error, Instant::now()));
    }

    pub fn current_flash(&self) -> Option<(&str, bool)> {
        self.flash
            .as_ref()
            .filter(|(_, _, at)| at.elapsed() < FLASH_FOR)
            .map(|(m, e, _)| (m.as_str(), *e))
    }

    pub fn selected_task(&self) -> Option<usize> {
        self.order.get(self.selected).copied()
    }

    /// Task whose logs are shown, or `None` for the interleaved view.
    pub fn log_task(&self) -> Option<usize> {
        if self.all { None } else { self.selected_task() }
    }

    pub fn on_key(&mut self, key: KeyEvent, snap: &Snapshot) -> Option<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            return self.quit();
        }
        if ctrl && key.code == KeyCode::Char('r') && self.input.is_none() {
            return Some(Action::Reload);
        }
        if let Some(input) = &mut self.input {
            match key.code {
                KeyCode::Enter => {
                    let text = std::mem::take(input);
                    self.search = (!text.is_empty()).then_some(text);
                    self.input = None;
                    self.scroll = 0;
                }
                KeyCode::Esc => self.input = None,
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char(c) => input.push(c),
                _ => {}
            }
            return None;
        }
        if self.overlay != Overlay::None {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => self.overlay = Overlay::None,
                KeyCode::Char('?') => self.toggle(Overlay::Help),
                KeyCode::Char('i') => self.toggle(Overlay::Info),
                KeyCode::Char('d') => self.toggle(Overlay::Graph),
                KeyCode::Down | KeyCode::Char('j') => self.select(1),
                KeyCode::Up | KeyCode::Char('k') => self.select(-1),
                _ => {}
            }
            return None;
        }
        let task = self.selected_task();
        match key.code {
            KeyCode::Char('q') => return self.quit(),
            KeyCode::Down | KeyCode::Char('j') => self.select(1),
            KeyCode::Up | KeyCode::Char('k') => self.select(-1),
            KeyCode::Char('d') if ctrl => self.scroll_by(-(self.page as isize / 2)),
            KeyCode::Char('u') if ctrl => self.scroll_by(self.page as isize / 2),
            KeyCode::PageUp => self.scroll_by(self.page as isize),
            KeyCode::PageDown => self.scroll_by(-(self.page as isize)),
            KeyCode::Home => self.scroll = usize::MAX / 2,
            KeyCode::End | KeyCode::Char('f') => self.scroll = 0,
            KeyCode::Char('a') | KeyCode::Tab => {
                self.all = !self.all;
                self.scroll = 0;
            }
            KeyCode::Char('/') => self.input = Some(self.search.clone().unwrap_or_default()),
            KeyCode::Esc => {
                self.search = None;
                self.scroll = 0;
            }
            KeyCode::Char('r') => return task.map(|t| Action::Send(Command::Restart(t))),
            KeyCode::Char('R') => return task.map(|t| Action::Send(Command::RestartTree(t))),
            KeyCode::Char('s') => {
                let task = task?;
                let alive = matches!(
                    snap.statuses[task].state,
                    TaskState::Running
                        | TaskState::Ready
                        | TaskState::Waiting
                        | TaskState::Restarting
                );
                return Some(Action::Send(if alive {
                    Command::Stop(task)
                } else {
                    Command::Start(task)
                }));
            }
            KeyCode::Char('c') => {
                self.scroll = 0;
                return Some(Action::ClearLogs(self.log_task()));
            }
            KeyCode::Char('?') => self.toggle(Overlay::Help),
            KeyCode::Char('i') | KeyCode::Enter => self.toggle(Overlay::Info),
            KeyCode::Char('d') => self.toggle(Overlay::Graph),
            KeyCode::Char('w') => return Some(Action::OpenWeb),
            _ => {}
        }
        None
    }

    fn quit(&mut self) -> Option<Action> {
        self.quitting = true;
        Some(Action::Quit)
    }

    fn toggle(&mut self, overlay: Overlay) {
        self.overlay = if self.overlay == overlay {
            Overlay::None
        } else {
            overlay
        };
    }

    fn select(&mut self, delta: isize) {
        if self.order.is_empty() {
            return;
        }
        let n = self.order.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(n) as usize;
        self.scroll = 0;
        self.all = false;
    }

    fn scroll_by(&mut self, delta: isize) {
        self.scroll = (self.scroll as isize + delta).max(0) as usize;
    }
}
