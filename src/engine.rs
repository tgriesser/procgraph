//! The supervisor: owns every child process and drives each task through its state machine.
//! UIs talk to it only through [`Command`]s, [`Event`]s and the shared snapshot.

use crate::config::{Kind, RestartPolicy};
use crate::logs::{LogLine, LogStore, Stream, now_ms, strip_ansi};
use crate::plan::Plan;
use crate::watch;
use anyhow::Result;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use serde::{Deserialize, Serialize};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::{broadcast, mpsc, watch as tokio_watch};

const BACKOFF_INITIAL: Duration = Duration::from_millis(500);
const BACKOFF_MAX: Duration = Duration::from_secs(10);
/// A service that stayed up this long gets its backoff reset when it crashes.
const BACKOFF_RESET_AFTER: Duration = Duration::from_secs(10);
const EVENT_CAPACITY: usize = 16_384;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    /// In the plan but not requested (e.g. only needed for `retry.before`).
    Idle,
    /// Requested; waiting for dependencies.
    Waiting,
    /// A dependency failed or was stopped.
    Blocked,
    /// `when` didn't hold.
    Skipped,
    /// Started; for services, not yet ready.
    Running,
    Ready,
    Succeeded,
    Failed,
    /// Waiting out a backoff/retry delay.
    Restarting,
    Stopping,
    Stopped,
}

impl TaskState {
    pub fn satisfied(self) -> bool {
        matches!(self, Self::Ready | Self::Succeeded | Self::Skipped)
    }
    pub fn blocks_dependents(self) -> bool {
        matches!(self, Self::Failed | Self::Blocked | Self::Stopped)
    }
    pub fn settled(self) -> bool {
        matches!(
            self,
            Self::Idle
                | Self::Skipped
                | Self::Succeeded
                | Self::Failed
                | Self::Blocked
                | Self::Stopped
        )
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Waiting => "waiting",
            Self::Blocked => "blocked",
            Self::Skipped => "skipped",
            Self::Running => "running",
            Self::Ready => "ready",
            Self::Succeeded => "done",
            Self::Failed => "failed",
            Self::Restarting => "restarting",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TaskStatus {
    pub state: TaskState,
    pub pid: Option<u32>,
    pub runs: u32,
    pub restarts: u32,
    pub exit_code: Option<i32>,
    pub started_at: Option<u64>,
    pub ready_at: Option<u64>,
    pub ended_at: Option<u64>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq, Default)]
pub struct RunStatus {
    /// Every root task of the selection is satisfied.
    pub ready: bool,
    /// Set once nothing is left to run and nothing is being watched: `Some(success)`.
    pub finished: Option<bool>,
    pub shutting_down: bool,
    /// All processes have exited after a shutdown.
    pub stopped: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Task { id: usize, status: TaskStatus },
    Log { line: LogLine },
    Run { status: RunStatus },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "action", content = "task", rename_all = "snake_case")]
pub enum Command {
    Start(usize),
    Stop(usize),
    Restart(usize),
    /// Restart a task and every task that (transitively) depends on it.
    RestartTree(usize),
    /// Graceful shutdown; a second one forces it.
    Shutdown,
    ForceShutdown,
}

pub struct Shared {
    pub plan: Arc<Plan>,
    pub logs: LogStore,
    status: RwLock<Vec<TaskStatus>>,
    run: RwLock<RunStatus>,
    events: broadcast::Sender<Event>,
}

/// Cheap to clone; every clone talks to the same supervisor.
#[derive(Clone)]
pub struct Engine {
    shared: Arc<Shared>,
    cmd: mpsc::UnboundedSender<Command>,
    stopped: tokio_watch::Receiver<bool>,
}

impl Engine {
    /// Starts the supervisor on the current tokio runtime. Tasks begin running immediately.
    pub fn start(plan: Plan) -> Result<Engine> {
        let plan = Arc::new(plan);
        let n = plan.tasks.len();
        let rt: Vec<Rt> = plan.tasks.iter().map(Rt::new).collect();
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let shared = Arc::new(Shared {
            plan: plan.clone(),
            logs: LogStore::new(n),
            status: RwLock::new(rt.iter().map(|r| r.status.clone()).collect()),
            run: RwLock::new(RunStatus::default()),
            events,
        });
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (int_tx, int_rx) = mpsc::unbounded_channel();
        let (watch_tx, watch_rx) = mpsc::unbounded_channel();
        let watcher = watch::start(&plan, watch_tx)?;
        let (stopped_tx, stopped_rx) = tokio_watch::channel(false);
        let sup = Supervisor {
            published: rt.iter().map(|r| r.status.clone()).collect(),
            shared: shared.clone(),
            rt,
            tx: int_tx,
            shutting_down: false,
            run_status: RunStatus::default(),
            shutdown_pgids: Vec::new(),
        };
        tokio::spawn(sup.run(cmd_rx, int_rx, watch_rx, watcher, stopped_tx));
        Ok(Engine {
            shared,
            cmd: cmd_tx,
            stopped: stopped_rx,
        })
    }

    pub fn plan(&self) -> &Plan {
        &self.shared.plan
    }
    pub fn plan_arc(&self) -> Arc<Plan> {
        self.shared.plan.clone()
    }
    pub fn logs(&self) -> &LogStore {
        &self.shared.logs
    }
    pub fn statuses(&self) -> Vec<TaskStatus> {
        self.shared.status.read().unwrap().clone()
    }
    pub fn status(&self, id: usize) -> TaskStatus {
        self.shared.status.read().unwrap()[id].clone()
    }
    pub fn run_status(&self) -> RunStatus {
        self.shared.run.read().unwrap().clone()
    }
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.shared.events.subscribe()
    }
    pub fn send(&self, cmd: Command) {
        let _ = self.cmd.send(cmd);
    }
    pub fn is_stopped(&self) -> bool {
        *self.stopped.borrow()
    }
    /// Resolves once shutdown has completed and every process has exited.
    pub async fn wait_stopped(&self) {
        let mut rx = self.stopped.clone();
        let _ = rx.wait_for(|s| *s).await;
    }
}

enum After {
    Stopped,
    /// Go back to `Waiting`; starts again once dependencies are satisfied.
    Requeue,
    Failed(String),
}

enum Internal {
    Line {
        task: usize,
        run: u64,
        stream: Stream,
        text: String,
    },
    Exit {
        task: usize,
        run: u64,
        code: Option<i32>,
        signal: Option<i32>,
    },
    Escalate {
        task: usize,
        run: u64,
        pgid: i32,
    },
    ReadyTimeout {
        task: usize,
        run: u64,
    },
    Respawn {
        task: usize,
        run: u64,
    },
}

struct Rt {
    status: TaskStatus,
    run: u64,
    pgid: Option<i32>,
    after: Option<After>,
    wanted: bool,
    user_stopped: bool,
    backoff: Duration,
    attempts_left: u32,
    /// Waiting for this `retry.before` task to succeed before running again.
    retry_after: Option<usize>,
}

impl Rt {
    fn new(spec: &crate::plan::TaskSpec) -> Rt {
        let (state, wanted, message) = match (&spec.skip, spec.autostart) {
            (Some(reason), _) => (TaskState::Skipped, false, Some(reason.clone())),
            (None, true) => (TaskState::Waiting, true, None),
            (None, false) => (TaskState::Idle, false, None),
        };
        Rt {
            status: TaskStatus {
                state,
                pid: None,
                runs: 0,
                restarts: 0,
                exit_code: None,
                started_at: None,
                ready_at: None,
                ended_at: None,
                message,
            },
            run: 0,
            pgid: None,
            after: None,
            wanted,
            user_stopped: false,
            backoff: BACKOFF_INITIAL,
            attempts_left: spec.retry.as_ref().map_or(0, |r| r.attempts),
            retry_after: None,
        }
    }

    fn set(&mut self, state: TaskState, message: Option<String>) {
        self.status.state = state;
        self.status.message = message;
    }
}

struct Supervisor {
    shared: Arc<Shared>,
    rt: Vec<Rt>,
    published: Vec<TaskStatus>,
    tx: mpsc::UnboundedSender<Internal>,
    shutting_down: bool,
    run_status: RunStatus,
    shutdown_pgids: Vec<i32>,
}

impl Supervisor {
    async fn run(
        mut self,
        mut cmd_rx: mpsc::UnboundedReceiver<Command>,
        mut int_rx: mpsc::UnboundedReceiver<Internal>,
        mut watch_rx: mpsc::UnboundedReceiver<(usize, PathBuf)>,
        watcher: Option<watch::WatchHandle>,
        stopped_tx: tokio_watch::Sender<bool>,
    ) {
        let mut cmd_open = true;
        self.schedule();
        self.publish();
        loop {
            if self.shutting_down && self.rt.iter().all(|r| r.pgid.is_none()) {
                break;
            }
            tokio::select! {
                cmd = cmd_rx.recv(), if cmd_open => match cmd {
                    Some(cmd) => self.on_command(cmd),
                    None => {
                        cmd_open = false;
                        if !self.shutting_down {
                            self.on_command(Command::Shutdown);
                        }
                    }
                },
                Some(ev) = int_rx.recv() => self.on_internal(ev),
                Some((task, path)) = watch_rx.recv() => self.on_watch(task, path),
            }
            self.schedule();
            self.publish();
        }
        drop(watcher);
        reap(&self.shutdown_pgids).await;
        self.run_status.stopped = true;
        self.publish();
        let _ = stopped_tx.send(true);
    }

    fn plan(&self) -> &Plan {
        &self.shared.plan
    }

    fn sys(&self, task: usize, msg: impl AsRef<str>) {
        let line = self.shared.logs.push(task, Stream::System, msg.as_ref());
        let _ = self.shared.events.send(Event::Log { line });
    }

    fn on_command(&mut self, cmd: Command) {
        let n = self.rt.len();
        match cmd {
            Command::Start(i)
            | Command::Stop(i)
            | Command::Restart(i)
            | Command::RestartTree(i)
                if i >= n => {}
            _ if self.shutting_down
                && !matches!(cmd, Command::Shutdown | Command::ForceShutdown) => {}
            Command::Start(i) => self.start(i),
            Command::Stop(i) => {
                let rt = &mut self.rt[i];
                rt.user_stopped = true;
                rt.retry_after = None;
                if rt.pgid.is_some() {
                    self.sys(i, "stopping");
                    self.begin_stop(i, After::Stopped);
                } else if matches!(
                    rt.status.state,
                    TaskState::Waiting | TaskState::Blocked | TaskState::Restarting
                ) {
                    rt.set(TaskState::Stopped, None);
                }
            }
            Command::Restart(i) => self.restart(i),
            Command::RestartTree(i) => {
                self.restart(i);
                for d in self.plan().dependents_of(i) {
                    if !self.rt[d].wanted {
                        continue;
                    }
                    if self.rt[d].pgid.is_some() {
                        self.sys(
                            d,
                            format!(
                                "restarting because `{}` restarted",
                                self.plan().tasks[i].name
                            ),
                        );
                        self.begin_stop(d, After::Requeue);
                    } else if self.rt[d].status.state.settled() {
                        self.rt[d].set(TaskState::Waiting, None);
                    }
                }
            }
            Command::Shutdown if self.shutting_down => self.on_command(Command::ForceShutdown),
            Command::Shutdown => {
                self.shutting_down = true;
                self.run_status.shutting_down = true;
                for rt in &mut self.rt {
                    rt.retry_after = None;
                    if matches!(
                        rt.status.state,
                        TaskState::Waiting | TaskState::Blocked | TaskState::Restarting
                    ) {
                        rt.set(TaskState::Stopped, None);
                    }
                }
            }
            Command::ForceShutdown => {
                self.shutting_down = true;
                self.run_status.shutting_down = true;
                for i in 0..n {
                    if let Some(pg) = self.rt[i].pgid {
                        self.sys(i, "force killing");
                        signal_group(pg, Signal::SIGKILL);
                        self.rt[i].after = Some(After::Stopped);
                        self.shutdown_pgids.push(pg);
                    }
                }
            }
        }
    }

    fn start(&mut self, i: usize) {
        if self.rt[i].pgid.is_some() || self.plan().tasks[i].skip.is_some() {
            return;
        }
        self.want(i);
        let attempts = self.plan().tasks[i]
            .retry
            .as_ref()
            .map_or(0, |r| r.attempts);
        let rt = &mut self.rt[i];
        rt.attempts_left = attempts;
        rt.backoff = BACKOFF_INITIAL;
        rt.retry_after = None;
        if rt.status.state.settled() || rt.status.state == TaskState::Restarting {
            rt.set(TaskState::Waiting, None);
        }
    }

    fn restart(&mut self, i: usize) {
        if self.rt[i].pgid.is_some() {
            let attempts = self.plan().tasks[i]
                .retry
                .as_ref()
                .map_or(0, |r| r.attempts);
            self.rt[i].attempts_left = attempts;
            self.rt[i].user_stopped = false;
            self.sys(i, "restarting");
            self.begin_stop(i, After::Requeue);
        } else {
            self.start(i);
        }
    }

    /// Marks a task and everything it depends on as requested.
    fn want(&mut self, i: usize) {
        let mut stack = vec![i];
        while let Some(n) = stack.pop() {
            if self.plan().tasks[n].skip.is_some() {
                continue;
            }
            let rt = &mut self.rt[n];
            rt.user_stopped = false;
            let newly = !rt.wanted;
            rt.wanted = true;
            if rt.status.state == TaskState::Idle
                || (n != i && rt.status.state == TaskState::Stopped)
            {
                rt.set(TaskState::Waiting, None);
            }
            if newly || n == i {
                stack.extend(self.shared.plan.tasks[n].deps.iter().copied());
            }
        }
    }

    fn on_watch(&mut self, i: usize, path: PathBuf) {
        let rt = &self.rt[i];
        if self.shutting_down || !rt.wanted || rt.user_stopped {
            return;
        }
        let shown = path
            .strip_prefix(&self.plan().tasks[i].cwd)
            .unwrap_or(&path)
            .display()
            .to_string();
        match rt.status.state {
            TaskState::Running | TaskState::Ready => {
                self.sys(i, format!("change detected: {shown}; restarting"));
                self.begin_stop(i, After::Requeue);
            }
            TaskState::Succeeded | TaskState::Failed => {
                self.sys(i, format!("change detected: {shown}; re-running"));
                let attempts = self.plan().tasks[i]
                    .retry
                    .as_ref()
                    .map_or(0, |r| r.attempts);
                self.rt[i].attempts_left = attempts;
                self.rt[i].set(TaskState::Waiting, None);
            }
            _ => {}
        }
    }

    fn on_internal(&mut self, ev: Internal) {
        match ev {
            Internal::Line {
                task,
                run,
                stream,
                text,
            } => {
                let line = self.shared.logs.push(task, stream, &text);
                let _ = self.shared.events.send(Event::Log { line });
                let spec = &self.shared.plan.tasks[task];
                let rt = &self.rt[task];
                if run != rt.run || rt.after.is_some() {
                    return;
                }
                let state = rt.status.state;
                if !matches!(state, TaskState::Running | TaskState::Ready)
                    || (spec.ready_re.is_none() && spec.fail_re.is_none())
                {
                    return;
                }
                let plain = strip_ansi(&text);
                if let Some(re) = &spec.fail_re
                    && re.is_match(&plain)
                {
                    self.sys(task, "output matched fail_on; stopping");
                    self.begin_stop(task, After::Failed("output matched fail_on".into()));
                } else if state == TaskState::Running
                    && spec.ready_re.as_ref().is_some_and(|re| re.is_match(&plain))
                {
                    self.mark_ready(task);
                }
            }
            Internal::Exit {
                task,
                run,
                code,
                signal,
            } => self.on_exit(task, run, code, signal),
            Internal::Escalate { task, run, pgid } => {
                if killpg(Pid::from_raw(pgid), None).is_ok() {
                    signal_group(pgid, Signal::SIGKILL);
                    if self.rt[task].run == run {
                        let t = self.plan().tasks[task].stop_timeout;
                        self.sys(task, format!("did not stop within {}; killed", fmt_dur(t)));
                    }
                }
            }
            Internal::ReadyTimeout { task, run } => {
                let rt = &self.rt[task];
                if rt.run == run && rt.status.state == TaskState::Running && rt.after.is_none() {
                    let t = self.plan().tasks[task].ready_timeout.unwrap_or_default();
                    let msg = format!("not ready after {}", fmt_dur(t));
                    self.sys(task, format!("{msg}; stopping"));
                    self.begin_stop(task, After::Failed(msg));
                }
            }
            Internal::Respawn { task, run } => {
                let rt = &mut self.rt[task];
                if rt.run == run && rt.status.state == TaskState::Restarting {
                    rt.set(TaskState::Waiting, None);
                }
            }
        }
    }

    fn on_exit(&mut self, i: usize, run: u64, code: Option<i32>, signal: Option<i32>) {
        if self.rt[i].run != run {
            return;
        }
        let spec = self.shared.plan.tasks[i].clone();
        let now = now_ms();
        let rt = &mut self.rt[i];
        rt.pgid = None;
        rt.status.pid = None;
        rt.status.exit_code = code;
        rt.status.ended_at = Some(now);
        let uptime = Duration::from_millis(now.saturating_sub(rt.status.started_at.unwrap_or(now)));
        let desc = match (code, signal) {
            (Some(c), _) => format!("exited with code {c}"),
            (None, Some(s)) => format!("killed by {}", signal_name(s)),
            _ => "exited".to_string(),
        };

        if let Some(after) = rt.after.take() {
            match after {
                After::Stopped => {
                    rt.set(TaskState::Stopped, None);
                    self.sys(i, format!("stopped ({desc})"));
                }
                After::Requeue if self.shutting_down => rt.set(TaskState::Stopped, None),
                After::Requeue => rt.set(TaskState::Waiting, None),
                After::Failed(msg) => {
                    rt.set(TaskState::Failed, Some(msg.clone()));
                    self.sys(i, format!("✗ {msg}"));
                }
            }
            return;
        }
        if self.shutting_down {
            rt.set(TaskState::Stopped, None);
            self.sys(i, desc);
            return;
        }

        let ok = code == Some(0);
        match spec.kind {
            Kind::Oneshot if ok => {
                rt.set(TaskState::Succeeded, None);
                self.sys(i, format!("✓ done in {}", fmt_dur(uptime)));
            }
            Kind::Oneshot if rt.attempts_left > 0 => {
                rt.attempts_left -= 1;
                let retry = spec.retry.as_ref().unwrap();
                if let Some(b) = retry.before {
                    let before = self.plan().tasks[b].name.clone();
                    let rt = &mut self.rt[i];
                    rt.retry_after = Some(b);
                    rt.set(
                        TaskState::Waiting,
                        Some(format!("retrying after `{before}`")),
                    );
                    self.sys(i, format!("{desc}; running `{before}` before retrying"));
                    self.want(b);
                    if self.rt[b].status.state.settled() {
                        self.rt[b].set(TaskState::Waiting, None);
                    }
                } else {
                    rt.set(TaskState::Restarting, Some(desc.clone()));
                    self.sys(i, format!("{desc}; retrying in {}", fmt_dur(retry.delay)));
                    self.timer(retry.delay, Internal::Respawn { task: i, run });
                }
            }
            Kind::Oneshot => {
                rt.set(TaskState::Failed, Some(desc.clone()));
                self.sys(i, format!("✗ {desc}"));
            }
            Kind::Service => {
                let restart = match spec.restart {
                    RestartPolicy::Always => true,
                    RestartPolicy::OnFailure => !ok,
                    RestartPolicy::Never => false,
                };
                let before_ready = rt.status.ready_at.is_none() && spec.ready_re.is_some();
                if restart {
                    if uptime >= BACKOFF_RESET_AFTER {
                        rt.backoff = BACKOFF_INITIAL;
                    }
                    let delay = rt.backoff;
                    rt.backoff = (rt.backoff * 2).min(BACKOFF_MAX);
                    rt.status.restarts += 1;
                    rt.set(TaskState::Restarting, Some(desc.clone()));
                    self.sys(i, format!("{desc}; restarting in {}", fmt_dur(delay)));
                    self.timer(delay, Internal::Respawn { task: i, run });
                } else if ok {
                    rt.set(TaskState::Succeeded, None);
                    self.sys(i, desc);
                } else {
                    let msg = if before_ready {
                        format!("{desc} before becoming ready")
                    } else {
                        desc
                    };
                    rt.set(TaskState::Failed, Some(msg.clone()));
                    self.sys(i, format!("✗ {msg}"));
                }
            }
        }
    }

    fn mark_ready(&mut self, i: usize) {
        let now = now_ms();
        let rt = &mut self.rt[i];
        rt.status.ready_at = Some(now);
        rt.set(TaskState::Ready, None);
        let took = Duration::from_millis(now.saturating_sub(rt.status.started_at.unwrap_or(now)));
        self.sys(i, format!("✓ ready in {}", fmt_dur(took)));
    }

    fn begin_stop(&mut self, i: usize, after: After) {
        let rt = &mut self.rt[i];
        let Some(pg) = rt.pgid else {
            match after {
                After::Stopped => rt.set(TaskState::Stopped, None),
                After::Requeue => rt.set(TaskState::Waiting, None),
                After::Failed(m) => rt.set(TaskState::Failed, Some(m)),
            }
            return;
        };
        let already = rt.after.is_some();
        // An explicit stop wins over a pending requeue.
        if !already || matches!(after, After::Stopped) {
            rt.after = Some(after);
        }
        if already {
            return;
        }
        rt.status.state = TaskState::Stopping;
        let run = rt.run;
        signal_group(pg, Signal::SIGTERM);
        if self.shutting_down {
            self.shutdown_pgids.push(pg);
        }
        let timeout = self.plan().tasks[i].stop_timeout;
        self.timer(
            timeout,
            Internal::Escalate {
                task: i,
                run,
                pgid: pg,
            },
        );
    }

    fn timer(&self, after: Duration, ev: Internal) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            let _ = tx.send(ev);
        });
    }

    fn schedule(&mut self) {
        let n = self.rt.len();
        if self.shutting_down {
            // Stop dependents before the things they depend on.
            for i in 0..n {
                if self.rt[i].pgid.is_some()
                    && self.rt[i].after.is_none()
                    && !self.plan().tasks[i]
                        .dependents
                        .iter()
                        .any(|&d| self.rt[d].pgid.is_some())
                {
                    self.begin_stop(i, After::Stopped);
                }
            }
            return;
        }
        loop {
            let mut changed = false;
            for i in 0..n {
                if !self.rt[i].wanted {
                    continue;
                }
                let plan = self.shared.plan.clone();
                let deps = &plan.tasks[i].deps;
                match self.rt[i].status.state {
                    TaskState::Waiting => {
                        if let Some(b) = self.rt[i].retry_after {
                            let bs = self.rt[b].status.state;
                            if bs == TaskState::Succeeded || bs == TaskState::Skipped {
                                self.rt[i].retry_after = None;
                                self.spawn(i);
                                changed = true;
                            } else if bs.blocks_dependents() {
                                self.rt[i].retry_after = None;
                                let msg = format!("`{}` failed", plan.tasks[b].name);
                                self.rt[i].set(TaskState::Failed, Some(msg.clone()));
                                self.sys(i, format!("✗ {msg}"));
                                changed = true;
                            }
                            continue;
                        }
                        if let Some(&d) = deps
                            .iter()
                            .find(|&&d| self.rt[d].status.state.blocks_dependents())
                        {
                            let msg = format!(
                                "`{}` {}",
                                plan.tasks[d].name,
                                self.rt[d].status.state.label()
                            );
                            self.rt[i].set(TaskState::Blocked, Some(msg));
                            changed = true;
                        } else if deps.iter().all(|&d| self.rt[d].status.state.satisfied()) {
                            self.spawn(i);
                            changed = true;
                        }
                    }
                    TaskState::Blocked
                        if !deps
                            .iter()
                            .any(|&d| self.rt[d].status.state.blocks_dependents()) =>
                    {
                        self.rt[i].set(TaskState::Waiting, None);
                        changed = true;
                    }
                    _ => {}
                }
            }
            if !changed {
                break;
            }
        }
    }

    fn spawn(&mut self, i: usize) {
        let plan = self.shared.plan.clone();
        let spec = &plan.tasks[i];
        let settings = &plan.settings;
        let rt = &mut self.rt[i];
        rt.run += 1;
        let run = rt.run;

        let mut cmd = tokio::process::Command::new(&settings.shell[0]);
        cmd.args(&settings.shell[1..])
            .arg(&spec.cmd)
            .current_dir(&spec.cwd)
            .envs(&spec.env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        if settings.force_color && std::env::var_os("NO_COLOR").is_none() {
            for key in ["FORCE_COLOR", "CLICOLOR_FORCE"] {
                if !spec.env.contains_key(key) && std::env::var_os(key).is_none() {
                    cmd.env(key, "1");
                }
            }
        }

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                let msg = format!("failed to start: {e} (cwd {})", spec.cwd.display());
                rt.set(TaskState::Failed, Some(msg.clone()));
                self.sys(i, format!("✗ {msg}"));
                return;
            }
        };
        let pid = child.id().unwrap_or_default();
        rt.pgid = Some(pid as i32);
        rt.status.pid = Some(pid);
        rt.status.runs += 1;
        rt.status.started_at = Some(now_ms());
        rt.status.ready_at = None;
        rt.status.ended_at = None;
        rt.status.exit_code = None;
        rt.set(TaskState::Running, None);

        let tx = self.tx.clone();
        let out = tokio::spawn(pump(
            child.stdout.take().unwrap(),
            tx.clone(),
            i,
            run,
            Stream::Stdout,
        ));
        let err = tokio::spawn(pump(
            child.stderr.take().unwrap(),
            tx.clone(),
            i,
            run,
            Stream::Stderr,
        ));
        tokio::spawn(async move {
            let status = child.wait().await;
            // Let buffered output land before the exit; a lingering grandchild may hold the
            // pipes open, so don't wait forever.
            let _ = tokio::time::timeout(Duration::from_millis(250), async {
                let _ = out.await;
                let _ = err.await;
            })
            .await;
            let (code, signal) = match status {
                Ok(s) => (s.code(), s.signal()),
                Err(_) => (None, None),
            };
            let _ = tx.send(Internal::Exit {
                task: i,
                run,
                code,
                signal,
            });
        });

        let cwd_note = if spec.cwd != plan.base_dir {
            format!(
                "  (in {})",
                spec.cwd
                    .strip_prefix(&plan.base_dir)
                    .unwrap_or(&spec.cwd)
                    .display()
            )
        } else {
            String::new()
        };
        let mut lines = spec.cmd.trim().lines();
        let first = lines.next().unwrap_or_default();
        let more = match lines.count() {
            0 => String::new(),
            1 => " … (+1 line)".to_string(),
            n => format!(" … (+{n} lines)"),
        };
        self.sys(i, format!("$ {first}{more}{cwd_note}"));
        if spec.kind == Kind::Service && spec.ready_re.is_none() {
            self.mark_ready(i);
        }
        if let Some(t) = spec.ready_timeout
            && spec.ready_re.is_some()
        {
            self.timer(t, Internal::ReadyTimeout { task: i, run });
        }
    }

    fn publish(&mut self) {
        for (i, rt) in self.rt.iter().enumerate() {
            if rt.status != self.published[i] {
                self.published[i] = rt.status.clone();
                self.shared.status.write().unwrap()[i] = rt.status.clone();
                let _ = self.shared.events.send(Event::Task {
                    id: i,
                    status: rt.status.clone(),
                });
            }
        }
        let plan = &self.shared.plan;
        self.run_status.ready = !plan.roots.is_empty()
            && plan
                .roots
                .iter()
                .all(|&r| self.rt[r].status.state.satisfied());
        if self.run_status.finished.is_none() && !self.shutting_down {
            let active = self
                .rt
                .iter()
                .any(|r| r.wanted && !r.status.state.settled());
            let watching = plan
                .tasks
                .iter()
                .zip(&self.rt)
                .any(|(t, r)| t.watch.is_some() && r.wanted && !r.user_stopped);
            if !active && !watching {
                let ok = !self.rt.iter().any(|r| {
                    r.wanted && matches!(r.status.state, TaskState::Failed | TaskState::Blocked)
                });
                self.run_status.finished = Some(ok);
            }
        }
        let mut shared_run = self.shared.run.write().unwrap();
        if *shared_run != self.run_status {
            *shared_run = self.run_status.clone();
            let _ = self.shared.events.send(Event::Run {
                status: self.run_status.clone(),
            });
        }
    }
}

async fn pump(
    reader: impl AsyncRead + Unpin,
    tx: mpsc::UnboundedSender<Internal>,
    task: usize,
    run: u64,
    stream: Stream,
) {
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                while matches!(buf.last(), Some(b'\n' | b'\r')) {
                    buf.pop();
                }
                let text = String::from_utf8_lossy(&buf);
                // Progress bars redraw with `\r`; keep only the final state of the line.
                let text = text.rsplit('\r').next().unwrap_or_default().to_string();
                if tx
                    .send(Internal::Line {
                        task,
                        run,
                        stream,
                        text,
                    })
                    .is_err()
                {
                    break;
                }
            }
        }
    }
}

fn signal_group(pgid: i32, sig: Signal) {
    let _ = killpg(Pid::from_raw(pgid), sig);
}

/// After shutdown, make sure nothing from the groups we signalled is left behind (e.g. a
/// grandchild that ignored SIGTERM after its parent exited).
async fn reap(pgids: &[i32]) {
    let alive = |pg: &i32| killpg(Pid::from_raw(*pg), None).is_ok();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while pgids.iter().any(alive) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for pg in pgids.iter().filter(|pg| alive(pg)) {
        signal_group(*pg, Signal::SIGKILL);
    }
}

fn signal_name(sig: i32) -> String {
    Signal::try_from(sig)
        .map(|s| s.as_str().to_string())
        .unwrap_or_else(|_| format!("signal {sig}"))
}

pub fn fmt_dur(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", d.as_secs_f64())
    } else {
        let s = d.as_secs();
        if s < 3600 {
            format!("{}m{:02}s", s / 60, s % 60)
        } else {
            format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
        }
    }
}
