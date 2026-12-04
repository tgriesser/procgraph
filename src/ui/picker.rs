//! The chooser shown by `procgraph run` with no names on a terminal.

use crate::plan::{Choice, ChoiceKind};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::prelude::*;
use ratatui::widgets::{List, ListItem, ListState, Paragraph};
use ratatui::{Terminal, TerminalOptions, Viewport};

const MAX_ROWS: u16 = 15;

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Pick(String),
    Cancel,
}

pub struct Picker {
    choices: Vec<Choice>,
    query: String,
    /// Indices into `choices` that match `query`.
    matches: Vec<usize>,
    list: ListState,
    page: usize,
}

impl Picker {
    /// `preselect` names the choice highlighted at first, typically the `default` target.
    pub fn new(choices: Vec<Choice>, preselect: Option<&str>) -> Self {
        let matches = (0..choices.len()).collect();
        let first = preselect
            .and_then(|p| choices.iter().position(|c| c.name == p))
            .unwrap_or(0);
        let mut picker = Picker {
            choices,
            query: String::new(),
            matches,
            list: ListState::default(),
            page: 10,
        };
        if !picker.matches.is_empty() {
            picker.list.select(Some(first));
        }
        picker
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn selected(&self) -> Option<&Choice> {
        let i = *self.matches.get(self.list.selected()?)?;
        Some(&self.choices[i])
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Option<Outcome> {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Char('c') if ctrl => return Some(Outcome::Cancel),
            KeyCode::Esc if self.query.is_empty() => return Some(Outcome::Cancel),
            KeyCode::Esc => self.set_query(String::new()),
            KeyCode::Enter => return self.selected().map(|c| Outcome::Pick(c.name.clone())),
            KeyCode::Up => self.step(-1),
            KeyCode::Char('p') if ctrl => self.step(-1),
            KeyCode::Down | KeyCode::Tab => self.step(1),
            KeyCode::Char('n') if ctrl => self.step(1),
            KeyCode::PageUp => self.step(-(self.page as isize)),
            KeyCode::PageDown => self.step(self.page as isize),
            KeyCode::Home => self.step(isize::MIN / 2),
            KeyCode::End => self.step(isize::MAX / 2),
            KeyCode::Char('u') if ctrl => self.set_query(String::new()),
            KeyCode::Backspace => {
                let mut q = self.query.clone();
                q.pop();
                self.set_query(q);
            }
            KeyCode::Char(c) if !ctrl => {
                let mut q = self.query.clone();
                q.push(c);
                self.set_query(q);
            }
            _ => {}
        }
        None
    }

    fn step(&mut self, by: isize) {
        let Some(cur) = self.list.selected() else {
            return;
        };
        let last = self.matches.len() as isize - 1;
        self.list.select(Some(
            (cur as isize).saturating_add(by).clamp(0, last) as usize
        ));
    }

    fn set_query(&mut self, query: String) {
        let keep = self
            .list
            .selected()
            .and_then(|i| self.matches.get(i))
            .copied();
        let needle = query.to_lowercase();
        self.matches = (0..self.choices.len())
            .filter(|&i| self.choices[i].name.to_lowercase().contains(&needle))
            .collect();
        self.query = query;
        let at = keep
            .and_then(|k| self.matches.iter().position(|&m| m == k))
            .unwrap_or(0);
        *self.list.offset_mut() = 0;
        self.list.select((!self.matches.is_empty()).then_some(at));
    }

    /// Rows the picker wants: the prompt, up to `MAX_ROWS` choices, and the key help.
    pub fn height(&self) -> u16 {
        (self.choices.len() as u16).clamp(1, MAX_ROWS) + 2
    }

    pub fn draw(&mut self, f: &mut Frame) {
        let [prompt, body, help] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(f.area());
        self.page = (body.height as usize).saturating_sub(1).max(1);

        let dim = Style::new().fg(Color::DarkGray);
        let count = if self.query.is_empty() {
            String::new()
        } else {
            format!("  {}/{}", self.matches.len(), self.choices.len())
        };
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("Run ", Style::new().add_modifier(Modifier::BOLD)),
                Span::styled("› ", Style::new().fg(Color::Cyan)),
                Span::raw(&self.query),
                Span::styled(count, dim),
            ])),
            prompt,
        );
        let typed = Line::raw(format!("Run › {}", self.query)).width() as u16;
        f.set_cursor_position((prompt.x + typed.min(prompt.width), prompt.y));

        if self.matches.is_empty() {
            f.render_widget(
                Paragraph::new(Span::styled(
                    format!("  nothing matches {:?}", self.query),
                    dim,
                )),
                body,
            );
        } else {
            let name_w = self
                .matches
                .iter()
                .map(|&i| self.choices[i].name.chars().count())
                .max()
                .unwrap_or(0);
            let items: Vec<ListItem> = self
                .matches
                .iter()
                .map(|&i| {
                    let c = &self.choices[i];
                    let (kind, color) = match c.kind {
                        ChoiceKind::Target => ("target", Color::Cyan),
                        ChoiceKind::Group => ("group ", Color::Magenta),
                        ChoiceKind::Task => ("task  ", Color::Green),
                    };
                    ListItem::new(Line::from(vec![
                        Span::styled(format!("{kind}  "), Style::new().fg(color)),
                        Span::raw(format!("{:<name_w$}  ", c.name)),
                        Span::styled(c.detail.clone(), dim),
                    ]))
                })
                .collect();
            let list = List::new(items)
                .highlight_symbol("› ")
                .highlight_spacing(ratatui::widgets::HighlightSpacing::Always)
                .highlight_style(
                    Style::new()
                        .bg(Color::Rgb(45, 50, 62))
                        .add_modifier(Modifier::BOLD),
                );
            f.render_stateful_widget(list, body, &mut self.list);
        }

        f.render_widget(
            Paragraph::new(Span::styled(
                "↑/↓ move · type to filter · enter run · esc cancel",
                dim,
            )),
            help,
        );
    }
}

/// Shows the picker below the cursor and returns the chosen name, or `None` if cancelled.
/// The picker's lines are cleared afterwards, so whatever runs next starts on a clean line.
pub fn pick(choices: Vec<Choice>, preselect: Option<&str>) -> Result<Option<String>> {
    let mut picker = Picker::new(choices, preselect);
    let rows = crossterm::terminal::size().map_or(u16::MAX, |(_, h)| h.max(3));
    crossterm::terminal::enable_raw_mode()?;
    let _raw = RawModeGuard;
    let mut term = Terminal::with_options(
        CrosstermBackend::new(std::io::stdout()),
        TerminalOptions {
            viewport: Viewport::Inline(picker.height().min(rows)),
        },
    )?;
    let outcome = loop {
        term.draw(|f| picker.draw(f))?;
        match event::read()? {
            Event::Key(k) if k.kind != KeyEventKind::Release => {
                if let Some(o) = picker.on_key(k) {
                    break o;
                }
            }
            Event::Resize(..) => term.autoresize()?,
            _ => {}
        }
    };
    term.clear()?;
    let top = term.get_frame().area().as_position();
    term.set_cursor_position(top)?;
    term.show_cursor()?;
    Ok(match outcome {
        Outcome::Pick(name) => Some(name),
        Outcome::Cancel => None,
    })
}

struct RawModeGuard;

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
    }
}
