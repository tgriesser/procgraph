use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const YAML: &str = r#"
tasks:
  build: { cmd: "echo built" }
  test: { cmd: "echo tested", depends_on: build }
  server: { kind: service, ready_on: listening, cmd: "echo listening; sleep 60", depends_on: build }
  broken: { cmd: "echo boom >&2; exit 3" }
profiles:
  ci:
    description: Like CI, without caches
    env: { CI: "1" }
  bare: {}
targets:
  default:
    tasks: [test]
    ready_message: All good
  dev:
    description: Local development
    tasks: [server]
  fail: [broken]
"#;

fn project(yaml: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::write(base.join("procgraph.yaml"), yaml).unwrap();
    (dir, base)
}

fn procgraph(cwd: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_procgraph"));
    cmd.current_dir(cwd)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null());
    cmd
}

fn run(cwd: &Path, args: &[&str]) -> (i32, String, String) {
    let Output {
        status,
        stdout,
        stderr,
    } = procgraph(cwd).args(args).output().unwrap();
    (
        status.code().expect("killed by a signal"),
        String::from_utf8(stdout).unwrap(),
        String::from_utf8(stderr).unwrap(),
    )
}

#[test]
fn run_plain_exits_zero_when_everything_succeeds() {
    let (_dir, base) = project(YAML);
    let (code, out, err) = run(&base, &["run", "--ui", "plain"]);
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(out.contains("build │ built"), "{out}");
    assert!(out.contains(" test │ tested"), "{out}");
    assert!(out.contains("✓ All good"), "{out}");
    let built = out.find("built").unwrap();
    assert!(built < out.find("tested").unwrap(), "{out}");
}

#[test]
fn run_plain_exits_one_when_a_task_fails() {
    let (_dir, base) = project(YAML);
    let (code, out, err) = run(&base, &["run", "fail", "--ui", "plain"]);
    assert_eq!(code, 1, "{out}\n{err}");
    assert!(out.contains("broken │ boom"), "{out}");
}

#[test]
fn run_finds_the_config_from_a_subdirectory() {
    let (_dir, base) = project(YAML);
    let sub = base.join("a/b");
    std::fs::create_dir_all(&sub).unwrap();
    let (code, out, err) = run(&sub, &["run", "build", "--ui", "plain"]);
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(out.contains("build │ built"), "{out}");
}

#[test]
fn errors_exit_two() {
    let dir = tempfile::tempdir().unwrap();
    let (code, _, err) = run(dir.path(), &["list"]);
    assert_eq!(code, 2);
    assert!(
        err.contains("no procgraph.yaml found") && err.contains("use -c"),
        "{err}"
    );

    let (_dir, base) = project(YAML);
    let (code, _, err) = run(&base, &["run", "nope", "--ui", "plain"]);
    assert_eq!(code, 2);
    assert!(
        err.starts_with("procgraph: ") && err.contains("nope"),
        "{err}"
    );

    let (code, _, err) = run(&base, &["run", "--set", "=x"]);
    assert_eq!(code, 2);
    assert!(err.contains("expected KEY=VALUE"), "{err}");
}

#[test]
fn ui_web_serves_the_dashboard_headless() {
    let (_dir, base) = project(YAML);
    let (code, out, err) = run(
        &base,
        &["run", "build", "--ui", "web", "--port", "0", "--no-launch"],
    );
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(
        out.starts_with("procgraph dashboard: http://127.0.0.1:"),
        "{out}"
    );
    assert!(out.contains("build │ built"), "{out}");
}

#[test]
fn interrupt_stops_services_and_exits_cleanly() {
    let (_dir, base) = project(YAML);
    let mut child = procgraph(&base)
        .args(["run", "dev", "--ui", "plain"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    lines
        .by_ref()
        .map(Result::unwrap)
        .find(|l| l.contains("server │ listening"))
        .expect("server never started");
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(child.id() as i32),
        nix::sys::signal::Signal::SIGINT,
    )
    .unwrap();
    let rest: Vec<String> = lines.map(Result::unwrap).collect();
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(0), "{rest:#?}");
    assert!(rest.iter().any(|l| l.contains("server │")), "{rest:#?}");
}

#[test]
fn list_shows_targets_tasks_and_profiles() {
    let (_dir, base) = project(YAML);
    let (code, out, err) = run(&base, &["list"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Targets:"), "{out}");
    assert!(out.contains("dev      server  Local development"), "{out}");
    assert!(out.contains("Tasks:"), "{out}");
    assert!(out.contains("server  service  ← build"), "{out}");
    assert!(
        out.contains("Profiles:\n  ci    Like CI, without caches\n  bare\n"),
        "{out}"
    );
}

#[test]
fn graph_prints_layers_or_dot() {
    let (_dir, base) = project(YAML);
    let (code, out, err) = run(&base, &["graph", "dev", "--profile", "ci"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("(profile ci)"), "{out}");
    let l0 = out.find("layer 0").unwrap();
    let l1 = out.find("layer 1").unwrap();
    let server = out.find("server  ← build  [service]").expect(&out);
    assert!(l0 < out.find("    build").unwrap() && l1 < server, "{out}");

    let (code, out, _) = run(&base, &["graph", "dev", "--dot"]);
    assert_eq!(code, 0);
    assert!(out.starts_with("digraph procgraph {"), "{out}");
    assert!(out.contains("\"build\" -> \"server\";"), "{out}");
    assert!(
        out.contains("\"server\" [label=\"server\", peripheries=2];"),
        "{out}"
    );
}

#[test]
fn validate_reports_ok_or_problems() {
    let (_dir, base) = project(YAML);
    let (code, out, _) = run(&base, &["validate"]);
    assert_eq!(code, 0);
    assert!(out.contains("OK: 4 tasks, 3 targets, 2 profiles"), "{out}");

    let (_dir, base) = project(
        r#"
tasks:
  a: { cmd: "true" }
  b: { cmd: "true", when: { profile: x } }
profiles: { x: {} }
targets:
  one: { tasks: [a], profile: x }
  two: { tasks: [b], profile: nope }
"#,
    );
    let (code, _, err) = run(&base, &["validate"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("✗ target `two`"), "{err}");

    let (_dir, base) = project("tasks:\n  a: { cmd: \"true\", depends_on: missing }\n");
    let (code, _, err) = run(&base, &["validate"]);
    assert_eq!(code, 2);
    assert!(err.contains("missing"), "{err}");
}

#[test]
fn explicit_config_path() {
    let (_dir, base) = project(YAML);
    let other = tempfile::tempdir().unwrap();
    let cfg = base.join("procgraph.yaml");
    let (code, out, err) = run(
        other.path(),
        &["-c", cfg.to_str().unwrap(), "run", "build", "--ui", "plain"],
    );
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("built"), "{out}");
}
