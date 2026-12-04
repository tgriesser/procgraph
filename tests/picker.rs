use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use procgraph::plan::{Choice, ChoiceKind};
use procgraph::ui::picker::{Outcome, Picker};
use ratatui::{Terminal, backend::TestBackend};

fn choices() -> Vec<Choice> {
    let c = |kind, name: &str, detail: &str| Choice {
        kind,
        name: name.into(),
        detail: detail.into(),
    };
    vec![
        c(ChoiceKind::Target, "dev", "Local development"),
        c(ChoiceKind::Target, "default", "dev"),
        c(ChoiceKind::Group, "compile", "compile:api, compile:web"),
        c(ChoiceKind::Task, "compile:api", "tsc -p api"),
        c(ChoiceKind::Task, "compile:web", "tsc -p web"),
        c(ChoiceKind::Task, "api", "node api.js"),
    ]
}

fn key(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn typed(p: &mut Picker, s: &str) {
    for ch in s.chars() {
        assert_eq!(p.on_key(key(KeyCode::Char(ch))), None);
    }
}

fn selected(p: &Picker) -> Option<&str> {
    p.selected().map(|c| c.name.as_str())
}

fn render(p: &mut Picker, w: u16) -> String {
    let h = p.height();
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| p.draw(f)).unwrap();
    let buf = term.backend().buffer();
    (0..h)
        .map(|y| {
            let row: String = (0..w).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn starts_on_the_default_and_moves_with_arrows() {
    let mut p = Picker::new(choices(), Some("default"));
    assert_eq!(selected(&p), Some("default"));
    p.on_key(key(KeyCode::Up));
    p.on_key(key(KeyCode::Up));
    assert_eq!(selected(&p), Some("dev"), "stops at the top");
    p.on_key(key(KeyCode::Down));
    p.on_key(ctrl('n'));
    assert_eq!(selected(&p), Some("compile"));
    p.on_key(key(KeyCode::End));
    assert_eq!(selected(&p), Some("api"));
    p.on_key(key(KeyCode::Down));
    assert_eq!(selected(&p), Some("api"), "stops at the bottom");
    p.on_key(key(KeyCode::Home));
    assert_eq!(selected(&p), Some("dev"));
    assert_eq!(
        p.on_key(key(KeyCode::Enter)),
        Some(Outcome::Pick("dev".into()))
    );

    let p = Picker::new(choices(), None);
    assert_eq!(selected(&p), Some("dev"), "no default: the first choice");
}

#[test]
fn typing_filters_and_keeps_the_selection_when_it_still_matches() {
    let mut p = Picker::new(choices(), None);
    p.on_key(key(KeyCode::End));
    typed(&mut p, "AP");
    assert_eq!(selected(&p), Some("api"), "matching is case-insensitive");
    p.on_key(key(KeyCode::Up));
    assert_eq!(selected(&p), Some("compile:api"));
    typed(&mut p, "x");
    assert_eq!(selected(&p), None);
    assert_eq!(p.on_key(key(KeyCode::Enter)), None, "nothing to run");
    p.on_key(key(KeyCode::Backspace));
    assert_eq!(selected(&p), Some("compile:api"));
    p.on_key(ctrl('u'));
    assert_eq!(p.query(), "");
    assert_eq!(selected(&p), Some("compile:api"));
}

#[test]
fn escape_clears_the_filter_then_cancels() {
    let mut p = Picker::new(choices(), None);
    typed(&mut p, "web");
    assert_eq!(p.on_key(key(KeyCode::Esc)), None);
    assert_eq!(p.query(), "");
    assert_eq!(p.on_key(key(KeyCode::Esc)), Some(Outcome::Cancel));

    let mut p = Picker::new(choices(), None);
    typed(&mut p, "web");
    assert_eq!(p.on_key(ctrl('c')), Some(Outcome::Cancel));
}

#[test]
fn renders_kinds_names_and_details() {
    let mut p = Picker::new(choices(), Some("default"));
    let screen = render(&mut p, 60);
    assert_eq!(
        screen,
        "\
Run ›
  target  dev          Local development
› target  default      dev
  group   compile      compile:api, compile:web
  task    compile:api  tsc -p api
  task    compile:web  tsc -p web
  task    api          node api.js
↑/↓ move · type to filter · enter run · esc cancel"
    );

    typed(&mut p, "web");
    let screen = render(&mut p, 60);
    assert!(
        screen.starts_with("Run › web  1/6\n› task    compile:web  tsc -p web\n"),
        "{screen}"
    );

    typed(&mut p, "z");
    assert!(render(&mut p, 60).contains("nothing matches \"webz\""));
}
