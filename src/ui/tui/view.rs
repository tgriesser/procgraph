use super::app::{App, Overlay, Snapshot};
use crate::config::Kind;
use crate::engine::{TaskState, TaskStatus, fmt_dur};
use crate::logs::{LogLine, Stream, now_ms};
use crate::metrics::Usage;
use crate::ui::{TASK_PALETTE, state_glyph};
use ansi_to_tui::IntoText;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, List, ListItem, ListState, Padding, Paragraph, Wrap,
};
use std::time::Duration;

pub fn state_color(state: TaskState) -> Color {
    match state {
        TaskState::Ready | TaskState::Succeeded => Color::Green,
        TaskState::Running => Color::Yellow,
        TaskState::Failed | TaskState::Blocked => Color::Red,
        TaskState::Restarting => Color::Magenta,
        TaskState::Stopping | TaskState::Stopped => Color::Gray,
        TaskState::Idle | TaskState::Waiting | TaskState::Skipped => Color::DarkGray,
    }
}

fn task_color(id: usize) -> Color {
    match TASK_PALETTE[id % TASK_PALETTE.len()] {
        36 => Color::Cyan,
        35 => Color::Magenta,
        33 => Color::Yellow,
        32 => Color::Green,
        34 => Color::Blue,
        _ => Color::LightRed,
    }
}

pub fn elapsed(status: &TaskStatus) -> Option<String> {
    let start = status.started_at?;
    let end = match status.state {
        TaskState::Running | TaskState::Ready | TaskState::Stopping => now_ms(),
        _ => status.ended_at?,
    };
    Some(fmt_dur(Duration::from_millis(end.saturating_sub(start))))
}

pub fn draw(frame: &mut Frame, app: &mut App, snap: &Snapshot) {
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    draw_header(frame, header, app, snap);

    let name_w = snap
        .plan
        .tasks
        .iter()
        .map(|t| t.name.chars().count())
        .max()
        .unwrap_or(4);
    let usage_w = if snap.metrics.is_some() { USAGE_W } else { 0 };
    let list_w = (name_w as u16 + 16 + usage_w).min(body.width / 2).max(20);
    let [left, right] =
        Layout::horizontal([Constraint::Length(list_w), Constraint::Min(10)]).areas(body);
    draw_tasks(frame, left, app, snap, name_w);
    draw_logs(frame, right, app, snap);
    draw_footer(frame, footer, app);

    match app.overlay {
        Overlay::None => {}
        Overlay::Help => draw_help(frame),
        Overlay::Info => draw_info(frame, app, snap),
        Overlay::Graph => draw_graph(frame, app, snap),
    }
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App, snap: &Snapshot) {
    let plan = snap.plan;
    let mut left = vec![
        Span::from(" procgraph ").bold().reversed(),
        Span::from(format!(" {}", plan.title)).bold(),
    ];
    if let Some(p) = &plan.profile {
        left.push(Span::from(format!("  profile {p}")).dark_gray());
    }
    let ready = snap.statuses.iter().filter(|s| s.state.satisfied()).count();
    let failed = snap
        .statuses
        .iter()
        .filter(|s| s.state == TaskState::Failed)
        .count();
    left.push(Span::from(format!("  {ready}/{} ok", snap.statuses.len())).dark_gray());
    if failed > 0 {
        left.push(Span::from(format!("  {failed} failed")).red().bold());
    }
    if let Some(h) = snap.metrics {
        let total =
            plan.tasks
                .iter()
                .filter_map(|t| h.latest(&t.name))
                .fold(Usage::default(), |a, u| Usage {
                    cpu: a.cpu + u.cpu,
                    rss: a.rss + u.rss,
                });
        left.push(
            Span::from(format!(
                "  cpu {}/{} · mem {}",
                fmt_cpu(total.cpu),
                fmt_cpu(h.cores as f32 * 100.0),
                fmt_bytes(total.rss)
            ))
            .dark_gray(),
        );
    }

    let mut right = Vec::new();
    let run = snap.run;
    if run.shutting_down {
        right.push(Span::from("stopping… ").yellow());
    } else if let Some(ok) = run.finished {
        right.push(if ok {
            Span::from("✓ all tasks finished ").green().bold()
        } else {
            Span::from("✗ finished with failures ").red().bold()
        });
    } else if run.ready {
        let msg = plan.ready_message.as_deref().unwrap_or("ready");
        right.push(Span::from(format!("✓ {msg} ")).green().bold());
    }
    if let Some(url) = &app.web_url {
        right.push(Span::from(format!(" {url} ")).cyan());
    }
    let [l, r] = Layout::horizontal([
        Constraint::Min(10),
        Constraint::Length(right.iter().map(|s| s.width() as u16).sum()),
    ])
    .areas(area);
    frame.render_widget(Line::from(left), l);
    frame.render_widget(Line::from(right).alignment(Alignment::Right), r);
}

fn draw_tasks(frame: &mut Frame, area: Rect, app: &App, snap: &Snapshot, name_w: usize) {
    let items: Vec<ListItem> = app
        .order
        .iter()
        .map(|&id| {
            let spec = &snap.plan.tasks[id];
            let st = &snap.statuses[id];
            let color = state_color(st.state);
            let mut spans = vec![
                Span::styled(
                    format!(" {} ", state_glyph(st.state)),
                    Style::new().fg(color),
                ),
                Span::from(format!("{:<name_w$}", spec.name)),
            ];
            if let Some(h) = snap.metrics {
                let text = match h.latest(&spec.name) {
                    Some(u) => format!(" {:>4} {:>5}", fmt_cpu(u.cpu), fmt_bytes(u.rss)),
                    None => " ".repeat(USAGE_W as usize),
                };
                spans.push(Span::styled(text, Style::new().fg(Color::Gray)));
            }
            let detail = match st.state {
                TaskState::Running | TaskState::Ready => elapsed(st).unwrap_or_default(),
                TaskState::Succeeded | TaskState::Failed => elapsed(st).unwrap_or_default(),
                other => other.label().to_string(),
            };
            spans.push(Span::styled(
                format!(" {detail:>7}"),
                Style::new().fg(Color::DarkGray),
            ));
            if st.restarts > 0 {
                spans.push(Span::styled(
                    format!(" ↻{}", st.restarts),
                    Style::new().fg(Color::Magenta),
                ));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();
    let block = Block::new()
        .borders(Borders::RIGHT)
        .border_type(BorderType::Plain)
        .border_style(Style::new().fg(Color::DarkGray));
    let list = List::new(items).block(block).highlight_style(
        Style::new()
            .bg(Color::Rgb(45, 50, 62))
            .add_modifier(Modifier::BOLD),
    );
    let mut state = ListState::default().with_selected((!app.all).then_some(app.selected));
    frame.render_stateful_widget(list, area, &mut state);
}

fn draw_logs(frame: &mut Frame, area: Rect, app: &mut App, snap: &Snapshot) {
    let plan = snap.plan;
    let task = app.log_task();
    let title = match task {
        Some(id) => {
            let st = &snap.statuses[id];
            let mut t = vec![
                Span::from(format!(" {} ", plan.tasks[id].name)).bold(),
                Span::styled(st.state.label(), Style::new().fg(state_color(st.state))),
            ];
            if let Some(pid) = st.pid {
                t.push(Span::from(format!(" · pid {pid}")).dark_gray());
            }
            for port in &st.ports {
                let debug = if port.debugger { " debugger" } else { "" };
                t.push(Span::from(format!(" · :{}{debug}", port.number)).cyan());
            }
            if st.runs > 1 {
                t.push(Span::from(format!(" · run {}", st.runs)).dark_gray());
            }
            if let Some(m) = &st.message {
                t.push(Span::from(format!(" · {m}")).dark_gray());
            }
            t.push(Span::from(" "));
            Line::from(t)
        }
        None => Line::from(" all tasks ").bold(),
    };
    let mut status = Vec::new();
    if let Some(s) = &app.search {
        status.push(Span::from(format!(" /{s} ")).yellow());
    }
    if app.scroll > 0 {
        status.push(Span::from(" scrolled · f to follow ").dark_gray());
    }
    let block = Block::new()
        .borders(Borders::BOTTOM)
        .padding(Padding::left(1))
        .border_style(Style::new().fg(Color::DarkGray))
        .title(title)
        .title_bottom(Line::from(status).alignment(Alignment::Right));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let height = inner.height as usize;
    app.page = height.max(1);

    let needle = app.search.as_deref().map(str::to_lowercase);
    let filter = |l: &LogLine| {
        needle
            .as_deref()
            .is_none_or(|n| crate::logs::strip_ansi(&l.text).to_lowercase().contains(n))
    };
    let (mut lines, total) = snap.logs.window(task, height, app.scroll, &filter);
    let max_scroll = total.saturating_sub(height);
    if app.scroll > max_scroll {
        app.scroll = max_scroll;
        lines = snap.logs.window(task, height, app.scroll, &filter).0;
    }

    let name_w = plan
        .tasks
        .iter()
        .map(|t| t.name.chars().count())
        .max()
        .unwrap_or(0);
    let text: Vec<Line> = lines
        .iter()
        .map(|l| {
            render_line(
                l,
                task.is_none()
                    .then(|| (plan.tasks[l.task].name.as_str(), name_w)),
            )
        })
        .collect();
    if text.is_empty() {
        let hint = match task {
            Some(id) if snap.statuses[id].state == TaskState::Waiting => {
                "waiting for dependencies…"
            }
            Some(id) if snap.statuses[id].state == TaskState::Skipped => "skipped",
            _ if app.search.is_some() => "no matching lines",
            _ => "no output yet",
        };
        frame.render_widget(Paragraph::new(hint).dark_gray(), inner);
        return;
    }
    let para = Paragraph::new(Text::from(text)).wrap(Wrap { trim: false });
    let rows = para.line_count(inner.width);
    let para = para.scroll(((rows.saturating_sub(height)) as u16, 0));
    frame.render_widget(para, inner);
}

fn render_line(line: &LogLine, prefix: Option<(&str, usize)>) -> Line<'static> {
    let mut spans = Vec::new();
    if let Some((name, w)) = prefix {
        spans.push(Span::styled(
            format!("{name:>w$} "),
            Style::new().fg(task_color(line.task)),
        ));
        spans.push(Span::styled("│ ", Style::new().fg(Color::DarkGray)));
    }
    match line.stream {
        Stream::System => spans.push(Span::styled(
            line.text.to_string(),
            Style::new()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::ITALIC),
        )),
        _ => {
            let parsed = line.text.as_bytes().into_text().ok();
            match parsed.and_then(|t| t.lines.into_iter().next()) {
                Some(l) => spans.extend(l.spans),
                None => spans.push(Span::raw(line.text.to_string())),
            }
        }
    }
    Line::from(spans)
}

fn draw_footer(frame: &mut Frame, area: Rect, app: &App) {
    let line = if let Some(input) = &app.input {
        Line::from(vec![
            Span::from(" /").yellow(),
            Span::from(input.clone()),
            Span::from("█").yellow(),
            Span::from("   enter apply · esc cancel").dark_gray(),
        ])
    } else if app.quitting {
        Line::from(" stopping processes… press q again to force").yellow()
    } else if let Some((msg, error)) = app.current_flash() {
        let line = Line::from(format!(" {msg}"));
        if error { line.red() } else { line.green() }
    } else {
        let keys = [
            ("↑↓", "select"),
            ("a", "all logs"),
            ("/", "search"),
            ("r", "restart"),
            ("R", "restart +deps"),
            ("s", "stop/start"),
            ("i", "info"),
            ("d", "graph"),
            ("w", "web"),
            ("?", "help"),
            ("q", "quit"),
        ];
        let mut spans = vec![Span::from(" ")];
        for (k, label) in keys {
            spans.push(Span::from(k).bold());
            spans.push(Span::from(format!(" {label}  ")).dark_gray());
        }
        Line::from(spans)
    };
    frame.render_widget(line, area);
}

fn popup(frame: &mut Frame, title: &str, width_pct: u16, height_pct: u16) -> Rect {
    let area = frame.area();
    let w = (area.width * width_pct / 100).max(40).min(area.width);
    let h = (area.height * height_pct / 100).max(10).min(area.height);
    let rect = Rect::new((area.width - w) / 2, (area.height - h) / 2, w, h);
    frame.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(Line::from(format!(" {title} ")).bold())
        .title_bottom(Line::from(" esc to close ").dark_gray());
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    inner
}

fn draw_help(frame: &mut Frame) {
    let rows = [
        ("↑/↓  j/k", "select a task"),
        ("a  tab", "toggle interleaved logs of all tasks"),
        ("/", "filter log lines (esc clears)"),
        ("PgUp/PgDn  ^u/^d", "scroll logs"),
        ("Home / End  f", "jump to top / follow"),
        ("r", "restart the task"),
        ("R", "restart the task and everything depending on it"),
        ("s", "stop or start the task"),
        ("c", "clear the visible logs"),
        ("i  enter", "task details: command, env, deps, watch"),
        ("d", "dependency graph"),
        ("w", "open the web dashboard (starts it if needed)"),
        ("^r", "reload the config file and apply changes"),
        ("q  ^c", "quit (stops all processes; twice forces)"),
    ];
    let inner = popup(frame, "keys", 60, 60);
    let lines: Vec<Line> = rows
        .iter()
        .map(|(k, v)| {
            Line::from(vec![
                Span::from(format!("{k:>18}  ")).bold(),
                Span::from(*v),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_info(frame: &mut Frame, app: &App, snap: &Snapshot) {
    let Some(id) = app.selected_task() else {
        return;
    };
    let plan = snap.plan;
    let t = &plan.tasks[id];
    let st = &snap.statuses[id];
    let names = |ids: &[usize]| {
        if ids.is_empty() {
            "—".to_string()
        } else {
            ids.iter()
                .map(|&d| plan.tasks[d].name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        }
    };
    let kv = |k: &str, v: String| {
        Line::from(vec![
            Span::from(format!("{k:>12}  ")).dark_gray(),
            Span::from(v),
        ])
    };
    let mut lines = vec![
        kv("task", t.name.clone()),
        kv(
            "state",
            format!("{} {}", state_glyph(st.state), st.state.label()),
        ),
    ];
    if let Some(d) = &t.description {
        lines.push(kv("description", d.clone()));
    }
    lines.push(kv(
        "kind",
        match t.kind {
            Kind::Oneshot => "oneshot".into(),
            Kind::Service => format!("service · restart {:?}", t.restart).to_lowercase(),
        },
    ));
    lines.push(kv("cwd", t.cwd.display().to_string()));
    if t.tty {
        lines.push(kv("terminal", "runs in a pseudo-terminal".to_string()));
    }
    lines.push(kv("depends on", names(&t.deps)));
    lines.push(kv("needed by", names(&t.dependents)));
    if let Some(r) = &t.ready_on {
        lines.push(kv("ready on", format!("/{r}/")));
    }
    if let Some(p) = &t.ready_when {
        lines.push(kv("ready when", format!("{} passes", p.check)));
    }
    if let Some(r) = &t.fail_on {
        lines.push(kv("fail on", format!("/{r}/")));
    }
    if let Some(w) = &t.watch {
        lines.push(kv(
            "watch",
            format!("{} (debounce {})", w.paths.join(", "), fmt_dur(w.debounce)),
        ));
    }
    if let Some(s) = &t.skip {
        lines.push(kv("skipped", s.clone()));
    }
    if let Some(m) = &st.message {
        lines.push(kv("message", m.clone()));
    }
    lines.push(kv(
        "runs",
        format!("{} (restarts {})", st.runs, st.restarts),
    ));
    let inner = popup(frame, &t.name, 80, 80);
    if let Some(series) = snap.metrics.and_then(|h| h.tasks.get(&t.name)) {
        let width = (inner.width as usize).saturating_sub(40).clamp(10, 120);
        let recent: Vec<Option<Usage>> = series.iter().rev().take(width).rev().copied().collect();
        let cpu: Vec<Option<f64>> = recent.iter().map(|u| u.map(|u| u.cpu as f64)).collect();
        let rss: Vec<Option<f64>> = recent.iter().map(|u| u.map(|u| u.rss as f64)).collect();
        let peak = |v: &[Option<f64>]| v.iter().flatten().copied().fold(0.0, f64::max);
        let (cpu_peak, rss_peak) = (peak(&cpu), peak(&rss));
        let now = recent.last().copied().flatten();
        let window = fmt_dur(Duration::from_secs(recent.len() as u64));
        lines.push(Line::from(vec![
            Span::from(format!("{:>12}  ", "cpu")).dark_gray(),
            Span::from(sparkline(&cpu, cpu_peak.max(100.0))).yellow(),
            Span::from(format!(
                "  {}  peak {} · last {window}",
                now.map_or("—".into(), |u| fmt_cpu(u.cpu)),
                fmt_cpu(cpu_peak as f32)
            )),
        ]));
        lines.push(Line::from(vec![
            Span::from(format!("{:>12}  ", "memory")).dark_gray(),
            Span::from(sparkline(&rss, rss_peak)).cyan(),
            Span::from(format!(
                "  {}  peak {}",
                now.map_or("—".into(), |u| fmt_bytes(u.rss)),
                fmt_bytes(rss_peak as u64)
            )),
        ]));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(" command").bold());
    if t.cmd.trim().is_empty() {
        lines.push(Line::from("   (none; only waits for its ready_when check)").dark_gray());
    }
    for l in t.cmd.trim_end().lines() {
        lines.push(Line::from(format!("   {l}")).cyan());
    }
    if !t.env.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(" env (from config)").bold());
        for (k, v) in &t.env {
            lines.push(Line::from(vec![
                Span::from(format!("   {k}=")).dark_gray(),
                Span::from(v.clone()),
            ]));
        }
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

/// Width of the cpu/memory columns in the task list.
const USAGE_W: u16 = 11;

fn fmt_cpu(cpu: f32) -> String {
    format!("{cpu:.0}%")
}

/// Same rules as `fmtBytes` in the web UI's usage.js.
fn fmt_bytes(b: u64) -> String {
    if b == 0 {
        return "0".into();
    }
    let kb = b as f64 / 1024.0;
    let (mb, gb) = (kb / 1024.0, kb / (1024.0 * 1024.0));
    if gb >= 9.95 {
        format!("{}G", gb.round())
    } else if mb >= 999.5 {
        format!("{:.1}G", (gb * 10.0).round() / 10.0)
    } else if kb >= 999.5 {
        format!("{}M", mb.round())
    } else {
        format!("{}K", kb.round())
    }
}

/// One block character per sample, scaled to `max`; gaps (no process) are blank.
fn sparkline(values: &[Option<f64>], max: f64) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    values
        .iter()
        .map(|v| match v {
            None => ' ',
            Some(_) if max <= 0.0 => BARS[0],
            Some(v) => BARS[((v / max) * 7.0).round().clamp(0.0, 7.0) as usize],
        })
        .collect()
}

fn draw_graph(frame: &mut Frame, app: &App, snap: &Snapshot) {
    let plan = snap.plan;
    let selected = app.selected_task();
    let mut lines = Vec::new();
    for (n, layer) in plan.layers.iter().enumerate() {
        let mut spans = vec![Span::from(format!(" {n:>2} ")).dark_gray()];
        for &id in layer {
            let st = snap.statuses[id].state;
            let mut style = Style::new().fg(state_color(st));
            if Some(id) == selected {
                style = style.add_modifier(Modifier::REVERSED);
            }
            spans.push(Span::styled(
                format!(" {} {} ", state_glyph(st), plan.tasks[id].name),
                style,
            ));
            spans.push(Span::from(" "));
        }
        lines.push(Line::from(spans));
    }
    if let Some(id) = selected {
        let t = &plan.tasks[id];
        let list = |ids: &[usize]| {
            ids.iter()
                .map(|&d| plan.tasks[d].name.clone())
                .collect::<Vec<_>>()
                .join(", ")
        };
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::from(format!(" {} ", t.name)).bold(),
            Span::from(format!(
                "← {}",
                if t.deps.is_empty() {
                    "nothing".into()
                } else {
                    list(&t.deps)
                }
            ))
            .dark_gray(),
        ]));
        if !t.dependents.is_empty() {
            lines.push(
                Line::from(format!(
                    " {} → {}",
                    " ".repeat(t.name.len()),
                    list(&t.dependents)
                ))
                .dark_gray(),
            );
        }
    }
    let inner = popup(
        frame,
        "dependency graph (layers run left to right, top to bottom)",
        85,
        70,
    );
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

#[cfg(test)]
mod tests {
    use super::fmt_bytes;

    #[test]
    fn fmt_bytes_picks_the_unit_after_rounding() {
        const MB: u64 = 1 << 20;
        const GB: u64 = 1 << 30;
        assert_eq!(fmt_bytes(0), "0");
        assert_eq!(fmt_bytes(999 * 1024), "999K");
        assert_eq!(fmt_bytes(MB - 1024), "1M");
        assert_eq!(fmt_bytes(999 * MB), "999M");
        assert_eq!(fmt_bytes(GB - 1), "1.0G");
        assert_eq!(fmt_bytes(GB + GB / 4), "1.3G");
        assert_eq!(fmt_bytes(10 * GB - 1), "10G");
        assert_eq!(fmt_bytes(1536 * GB), "1536G");
    }
}
