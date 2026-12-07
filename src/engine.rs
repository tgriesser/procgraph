//! The supervisor: owns every child process and drives each task through its state machine.
//! UIs talk to it only through [`Command`]s, [`Event`]s and the shared snapshot.

use crate::config::{Kind, RestartPolicy};
use crate::logs::{LogLine, LogStore, Stream, now_ms, strip_ansi};
use crate::metrics::Metrics;
use crate::plan::Plan;
use crate::ports::{Port, Scanner};
use crate::watch;
use anyhow::Result;
use nix::pty::{Winsize, openpty};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::{broadcast, mpsc, oneshot, watch as tokio_watch};

const BACKOFF_INITIAL: Duration = Duration::from_millis(500);
const BACKOFF_MAX: Duration = Duration::from_secs(10);
/// A service that stayed up this long gets its backoff reset when it crashes.
const BACKOFF_RESET_AFTER: Duration = Duration::from_secs(10);
const EVENT_CAPACITY: usize = 16_384;
const PORT_SCAN_INTERVAL: Duration = Duration::from_secs(2);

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
    /// TCP ports the task's processes are listening on, refreshed every few seconds.
    pub ports: Vec<Port>,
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
    /// When this procgraph process started (epoch ms). A dashboard that reconnects and sees a
    /// different value is talking to a new run.
    pub started_at: u64,
    /// Every root task of the selection is satisfied.
    pub ready: bool,
    /// When `ready` last became true (epoch ms).
    pub ready_at: Option<u64>,
    /// Set once nothing is left to run and nothing is being watched: `Some(success)`.
    pub finished: Option<bool>,
    pub finished_at: Option<u64>,
    pub shutting_down: bool,
    /// All processes have exited after a shutdown.
    pub stopped: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Task {
        id: usize,
        status: TaskStatus,
    },
    Log {
        line: LogLine,
    },
    Run {
        status: RunStatus,
    },
    /// The plan was replaced by a reload; task ids may have changed.
    Plan {
        summary: ReloadSummary,
    },
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct ReloadSummary {
    pub generation: u64,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<String>,
}

impl ReloadSummary {
    pub fn short(&self) -> String {
        format!(
            "+{} −{} ~{}",
            self.added.len(),
            self.removed.len(),
            self.changed.len()
        )
    }
}

/// A consistent snapshot: `statuses` is indexed by `plan`'s task ids.
#[derive(Clone)]
pub struct View {
    pub plan: Arc<Plan>,
    pub statuses: Vec<TaskStatus>,
    pub run: RunStatus,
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

struct Shared {
    logs: LogStore,
    view: RwLock<View>,
    events: broadcast::Sender<Event>,
    metrics: Arc<Metrics>,
}

enum Control {
    Reload(Box<Plan>, oneshot::Sender<Result<ReloadSummary, String>>),
}

/// Cheap to clone; every clone talks to the same supervisor.
#[derive(Clone)]
pub struct Engine {
    shared: Arc<Shared>,
    cmd: mpsc::UnboundedSender<Command>,
    ctl: mpsc::UnboundedSender<Control>,
    stopped: tokio_watch::Receiver<bool>,
}

impl Engine {
    /// Starts the supervisor on the current tokio runtime. Tasks begin running immediately.
    pub fn start(plan: Plan) -> Result<Engine> {
        let plan = Arc::new(plan);
        let n = plan.tasks.len();
        let rt: Vec<Rt> = plan.tasks.iter().map(Rt::new).collect();
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let statuses: Vec<TaskStatus> = rt.iter().map(|r| r.status.clone()).collect();
        let run = RunStatus {
            started_at: now_ms(),
            ..RunStatus::default()
        };
        let shared = Arc::new(Shared {
            logs: LogStore::new(n),
            view: RwLock::new(View {
                plan: plan.clone(),
                statuses: statuses.clone(),
                run: run.clone(),
            }),
            events,
            metrics: Arc::default(),
        });
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ctl_tx, ctl_rx) = mpsc::unbounded_channel();
        let (int_tx, int_rx) = mpsc::unbounded_channel();
        let (watch_tx, watch_rx) = mpsc::unbounded_channel();
        let watcher = watch::start(&plan, watch_tx)?;
        let (stopped_tx, stopped_rx) = tokio_watch::channel(false);
        let (pgids_tx, pgids_rx) = tokio_watch::channel(Vec::new());
        tokio::spawn(poll_ports(pgids_rx, int_tx.clone()));
        let sup = Supervisor {
            plan,
            published: statuses,
            shared: shared.clone(),
            rt,
            tx: int_tx,
            pgids: pgids_tx,
            shutting_down: false,
            run_status: run,
            shutdown_pgids: Vec::new(),
            next_token: 0,
            owners: HashMap::new(),
            orphans: HashMap::new(),
            generation: 0,
        };
        tokio::spawn(sup.run(cmd_rx, ctl_rx, int_rx, watch_rx, watcher, stopped_tx));
        Ok(Engine {
            shared,
            cmd: cmd_tx,
            ctl: ctl_tx,
            stopped: stopped_rx,
        })
    }

    pub fn plan(&self) -> Arc<Plan> {
        self.shared.view.read().unwrap().plan.clone()
    }
    pub fn view(&self) -> View {
        self.shared.view.read().unwrap().clone()
    }
    pub fn logs(&self) -> &LogStore {
        &self.shared.logs
    }
    /// CPU and memory per task. Sampling starts on the first call, so a run nobody is
    /// watching doesn't pay for it.
    pub fn metrics(&self) -> &Metrics {
        let weak = Arc::downgrade(&self.shared);
        self.shared.metrics.start(Box::new(move || {
            let shared = weak.upgrade()?;
            let view = shared.view.read().unwrap();
            Some(
                view.plan
                    .tasks
                    .iter()
                    .zip(&view.statuses)
                    .map(|(t, s)| (t.name.clone(), s.pid))
                    .collect(),
            )
        }));
        &self.shared.metrics
    }
    pub fn statuses(&self) -> Vec<TaskStatus> {
        self.shared.view.read().unwrap().statuses.clone()
    }
    pub fn status(&self, id: usize) -> TaskStatus {
        self.shared.view.read().unwrap().statuses[id].clone()
    }
    pub fn run_status(&self) -> RunStatus {
        self.shared.view.read().unwrap().run.clone()
    }
    /// Swaps in a new plan. Tasks are matched by name: unchanged ones keep running, changed
    /// ones restart, new ones start (if `autostart`) and removed ones are stopped.
    pub async fn reload(&self, plan: Plan) -> Result<ReloadSummary> {
        let (tx, rx) = oneshot::channel();
        self.ctl
            .send(Control::Reload(Box::new(plan), tx))
            .map_err(|_| anyhow::anyhow!("procgraph has stopped"))?;
        rx.await
            .map_err(|_| anyhow::anyhow!("procgraph has stopped"))?
            .map_err(|e| anyhow::anyhow!(e))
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

/// Everything a child process or timer reports back carries the spawn `token` it belongs to,
/// which stays meaningful when a reload renumbers tasks.
enum Internal {
    Line {
        token: u64,
        stream: Stream,
        text: String,
    },
    Exit {
        token: u64,
        code: Option<i32>,
        signal: Option<i32>,
    },
    /// Both output pipes have closed; no more lines will arrive for this token.
    Closed {
        token: u64,
    },
    Escalate {
        token: u64,
        pgid: i32,
    },
    ReadyTimeout {
        token: u64,
    },
    Respawn {
        token: u64,
    },
    /// The task's `ready_when` check passed.
    ProbeOk {
        token: u64,
    },
    /// Listening ports by process group, from [`poll_ports`].
    Ports(HashMap<i32, Vec<Port>>),
}

/// Aborts a running `ready_when` poller when dropped.
struct ProbeGuard(tokio::task::AbortHandle);

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Rt {
    status: TaskStatus,
    /// Token of the most recent spawn; 0 before the first.
    run: u64,
    pgid: Option<i32>,
    after: Option<After>,
    wanted: bool,
    user_stopped: bool,
    backoff: Duration,
    attempts_left: u32,
    /// Waiting for this `retry.before` task to succeed before running again.
    retry_after: Option<usize>,
    probe: Option<ProbeGuard>,
    /// `ready_on` matched (or there is none).
    out_ready: bool,
    /// `ready_when` passed (or there is none).
    probe_ok: bool,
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
                ports: Vec::new(),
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
            probe: None,
            out_ready: false,
            probe_ok: false,
        }
    }

    fn set(&mut self, state: TaskState, message: Option<String>) {
        self.status.state = state;
        self.status.message = message;
    }
}

struct Supervisor {
    plan: Arc<Plan>,
    shared: Arc<Shared>,
    rt: Vec<Rt>,
    published: Vec<TaskStatus>,
    tx: mpsc::UnboundedSender<Internal>,
    /// Process groups of running tasks, for the port scanner.
    pgids: tokio_watch::Sender<Vec<i32>>,
    shutting_down: bool,
    run_status: RunStatus,
    shutdown_pgids: Vec<i32>,
    next_token: u64,
    /// Spawn token -> task, for tokens whose output may still arrive.
    owners: HashMap<u64, usize>,
    /// Processes of tasks a reload removed, by token -> process group. Tracked until they exit.
    orphans: HashMap<u64, i32>,
    generation: u64,
}

enum Wake {
    Cmd(Option<Command>),
    Ctl(Control),
    Internal(Internal),
    Watch(watch::Hit),
}

impl Supervisor {
    async fn run(
        mut self,
        mut cmd_rx: mpsc::UnboundedReceiver<Command>,
        mut ctl_rx: mpsc::UnboundedReceiver<Control>,
        mut int_rx: mpsc::UnboundedReceiver<Internal>,
        mut watch_rx: mpsc::UnboundedReceiver<watch::Hit>,
        mut watcher: Option<watch::WatchHandle>,
        stopped_tx: tokio_watch::Sender<bool>,
    ) {
        let mut cmd_open = true;
        self.schedule();
        self.publish();
        loop {
            if self.shutting_down
                && self.orphans.is_empty()
                && self.rt.iter().all(|r| r.pgid.is_none())
            {
                break;
            }
            let wake = tokio::select! {
                cmd = cmd_rx.recv(), if cmd_open => Wake::Cmd(cmd),
                Some(ctl) = ctl_rx.recv() => Wake::Ctl(ctl),
                Some(ev) = int_rx.recv() => Wake::Internal(ev),
                Some(hit) = watch_rx.recv() => Wake::Watch(hit),
            };
            match wake {
                Wake::Cmd(Some(cmd)) => self.on_command(cmd),
                Wake::Cmd(None) => {
                    cmd_open = false;
                    if !self.shutting_down {
                        self.on_command(Command::Shutdown);
                    }
                }
                Wake::Ctl(Control::Reload(plan, reply)) => {
                    let (tx, rx) = mpsc::unbounded_channel();
                    let result = match watch::start(&plan, tx) {
                        Err(e) => Err(format!("{e:#}")),
                        Ok(_) if self.shutting_down => Err("procgraph is shutting down".into()),
                        Ok(w) => {
                            // Replacing the channel discards events queued for the old plan.
                            watcher = w;
                            watch_rx = rx;
                            Ok(self.reload(*plan))
                        }
                    };
                    let _ = reply.send(result);
                }
                Wake::Internal(ev) => self.on_internal(ev),
                Wake::Watch(hit) => self.on_watch(hit),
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
        &self.plan
    }

    fn task_of_token(&self, token: u64) -> Option<usize> {
        self.rt.iter().position(|r| r.run == token)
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
                    TaskState::Waiting
                        | TaskState::Blocked
                        | TaskState::Restarting
                        | TaskState::Running
                ) {
                    rt.probe = None;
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
                self.shutdown_pgids.extend(self.orphans.values().copied());
                for rt in &mut self.rt {
                    rt.retry_after = None;
                    rt.probe = None;
                    let idle = matches!(
                        rt.status.state,
                        TaskState::Waiting | TaskState::Blocked | TaskState::Restarting
                    );
                    // Still polling `ready_when` with no process left to stop.
                    let probing = rt.status.state == TaskState::Running && rt.pgid.is_none();
                    if idle || probing {
                        rt.set(TaskState::Stopped, None);
                    }
                }
            }
            Command::ForceShutdown => {
                self.shutting_down = true;
                self.run_status.shutting_down = true;
                for &pg in self.orphans.values() {
                    signal_group(pg, Signal::SIGKILL);
                    self.shutdown_pgids.push(pg);
                }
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
        if rt.status.state.settled()
            || matches!(rt.status.state, TaskState::Restarting | TaskState::Running)
        {
            rt.probe = None;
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
                stack.extend(self.plan.tasks[n].deps.iter().copied());
            }
        }
    }

    fn on_watch(&mut self, hit: watch::Hit) {
        let (i, path) = (hit.task, hit.path);
        let rt = &self.rt[i];
        if self.shutting_down || !rt.wanted || rt.user_stopped {
            return;
        }
        // Every file in the batch is older than the current run, which already saw it. This
        // happens when the OS reports writes from just before the task (or watch) started.
        if rt
            .status
            .started_at
            .is_some_and(|started| hit.changed_at < started)
        {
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
                token,
                stream,
                text,
            } => {
                let Some(&task) = self.owners.get(&token) else {
                    return;
                };
                let line = self.shared.logs.push(task, stream, &text);
                let _ = self.shared.events.send(Event::Log { line });
                let spec = &self.plan.tasks[task];
                let rt = &self.rt[task];
                if token != rt.run || rt.after.is_some() {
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
                    self.rt[task].out_ready = true;
                    self.maybe_ready(task);
                }
            }
            Internal::Exit {
                token,
                code,
                signal,
            } => match self.owners.get(&token) {
                Some(&task) => self.on_exit(task, token, code, signal),
                None => {
                    self.orphans.remove(&token);
                }
            },
            Internal::Closed { token } => {
                self.owners.remove(&token);
            }
            Internal::Escalate { token, pgid } => {
                if killpg(Pid::from_raw(pgid), None).is_ok() {
                    signal_group(pgid, Signal::SIGKILL);
                    if let Some(task) = self.task_of_token(token) {
                        let t = self.plan().tasks[task].stop_timeout;
                        self.sys(task, format!("did not stop within {}; killed", fmt_dur(t)));
                    }
                }
            }
            Internal::ReadyTimeout { token } => {
                let Some(task) = self.task_of_token(token) else {
                    return;
                };
                let rt = &self.rt[task];
                if rt.status.state == TaskState::Running && rt.after.is_none() {
                    let t = self.plan().tasks[task].ready_timeout.unwrap_or_default();
                    let msg = format!("not ready after {}", fmt_dur(t));
                    self.sys(task, format!("{msg}; stopping"));
                    self.begin_stop(task, After::Failed(msg));
                }
            }
            Internal::ProbeOk { token } => {
                let Some(task) = self.task_of_token(token) else {
                    return;
                };
                let rt = &mut self.rt[task];
                if rt.status.state != TaskState::Running || rt.after.is_some() {
                    return;
                }
                rt.probe = None;
                rt.probe_ok = true;
                let spec = &self.plan.tasks[task];
                let check = spec.ready_when.as_ref().unwrap().check.to_string();
                let waiting_after_exit = rt.pgid.is_none();
                let kind = spec.kind;
                self.sys(task, format!("{check} is up"));
                if kind == Kind::Service {
                    self.maybe_ready(task);
                } else if waiting_after_exit {
                    let now = now_ms();
                    let rt = &mut self.rt[task];
                    let took = now.saturating_sub(rt.status.started_at.unwrap_or(now));
                    rt.status.ended_at = Some(now);
                    rt.set(TaskState::Succeeded, None);
                    self.sys(
                        task,
                        format!("✓ done in {}", fmt_dur(Duration::from_millis(took))),
                    );
                }
            }
            Internal::Ports(found) => {
                for rt in &mut self.rt {
                    if let Some(pg) = rt.pgid {
                        rt.status.ports = found.get(&pg).cloned().unwrap_or_default();
                    }
                }
            }
            Internal::Respawn { token } => {
                if let Some(task) = self.task_of_token(token) {
                    let rt = &mut self.rt[task];
                    if rt.status.state == TaskState::Restarting {
                        rt.set(TaskState::Waiting, None);
                    }
                }
            }
        }
    }

    fn on_exit(&mut self, i: usize, run: u64, code: Option<i32>, signal: Option<i32>) {
        if self.rt[i].run != run {
            return;
        }
        let spec = self.plan.tasks[i].clone();
        let now = now_ms();
        let rt = &mut self.rt[i];
        let probe = rt.probe.take();
        rt.pgid = None;
        rt.status.pid = None;
        rt.status.ports.clear();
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
            Kind::Oneshot if ok && !rt.probe_ok && probe.is_some() => {
                let check = spec.ready_when.as_ref().unwrap().check.to_string();
                rt.probe = probe;
                rt.set(TaskState::Running, Some(format!("waiting for {check}")));
                self.sys(i, format!("exited with code 0; waiting for {check}"));
            }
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
                    self.timer(retry.delay, Internal::Respawn { token: run });
                }
            }
            Kind::Oneshot => {
                rt.set(TaskState::Failed, Some(desc.clone()));
                self.sys(i, format!("✗ {desc}"));
            }
            Kind::Service => {
                // A service that quits before it's ready never did its job, whatever the code.
                let before_ready = rt.status.ready_at.is_none();
                let ok = ok && !before_ready;
                let restart = match spec.restart {
                    RestartPolicy::Always => true,
                    RestartPolicy::OnFailure => !ok,
                    RestartPolicy::Never => false,
                };
                if restart {
                    if uptime >= BACKOFF_RESET_AFTER {
                        rt.backoff = BACKOFF_INITIAL;
                    }
                    let delay = rt.backoff;
                    rt.backoff = (rt.backoff * 2).min(BACKOFF_MAX);
                    rt.status.restarts += 1;
                    rt.set(TaskState::Restarting, Some(desc.clone()));
                    self.sys(i, format!("{desc}; restarting in {}", fmt_dur(delay)));
                    self.timer(delay, Internal::Respawn { token: run });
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

    /// A service is ready once both its `ready_on` and `ready_when` conditions hold.
    fn maybe_ready(&mut self, i: usize) {
        let rt = &self.rt[i];
        if rt.status.state == TaskState::Running && rt.out_ready && rt.probe_ok {
            self.mark_ready(i);
        }
    }

    fn start_probe(&self, i: usize, token: u64) -> Option<ProbeGuard> {
        let spec = &self.plan.tasks[i];
        let probe = spec.ready_when.clone()?;
        let (tx, shell) = (self.tx.clone(), self.plan.settings.shell.clone());
        let (cwd, env) = (spec.cwd.clone(), spec.env.clone());
        let handle = tokio::spawn(async move {
            loop {
                if crate::probe::check(&probe.check, &shell, &cwd, &env).await {
                    let _ = tx.send(Internal::ProbeOk { token });
                    return;
                }
                tokio::time::sleep(probe.interval).await;
            }
        });
        Some(ProbeGuard(handle.abort_handle()))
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
            rt.probe = None;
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
                token: run,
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
                let plan = self.plan.clone();
                let deps = &plan.tasks[i].deps;
                match self.rt[i].status.state {
                    TaskState::Waiting if plan.tasks[i].skip.is_some() => {
                        let rt = &mut self.rt[i];
                        rt.wanted = false;
                        rt.set(TaskState::Skipped, plan.tasks[i].skip.clone());
                        changed = true;
                    }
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
        let plan = self.plan.clone();
        let spec = &plan.tasks[i];
        let settings = &plan.settings;
        self.next_token += 1;
        let run = self.next_token;
        let probe = self.start_probe(i, run);
        let rt = &mut self.rt[i];
        rt.run = run;
        rt.probe = probe;
        rt.probe_ok = spec.ready_when.is_none();
        rt.out_ready = spec.ready_re.is_none();

        if spec.cmd.trim().is_empty() {
            // A wait-only task: nothing to run, just the `ready_when` check.
            let check = spec.ready_when.as_ref().unwrap().check.to_string();
            rt.status.runs += 1;
            rt.status.started_at = Some(now_ms());
            rt.status.ended_at = None;
            rt.status.exit_code = None;
            rt.set(TaskState::Running, Some(format!("waiting for {check}")));
            self.sys(i, format!("waiting for {check}"));
            if let Some(t) = spec.ready_timeout {
                self.timer(t, Internal::ReadyTimeout { token: run });
            }
            return;
        }

        let mut cmd = tokio::process::Command::new(&settings.shell[0]);
        cmd.args(&settings.shell[1..])
            .arg(&spec.cmd)
            .current_dir(&spec.cwd)
            .envs(&spec.env);
        if settings.force_color && std::env::var_os("NO_COLOR").is_none() {
            for key in ["FORCE_COLOR", "CLICOLOR_FORCE"] {
                if !spec.env.contains_key(key) && std::env::var_os(key).is_none() {
                    cmd.env(key, "1");
                }
            }
        }
        let master = if spec.tty {
            match attach_pty(&mut cmd, &spec.env) {
                Ok(master) => Some(master),
                Err(e) => {
                    let msg = format!("failed to open a pseudo-terminal: {e}");
                    rt.set(TaskState::Failed, Some(msg.clone()));
                    self.sys(i, format!("✗ {msg}"));
                    return;
                }
            }
        } else {
            // stdin stays open (never written) until the child exits, as with Node's
            // child_process: some watchers (esbuild) stop when stdin closes.
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .process_group(0);
            None
        };

        let spawned = cmd.spawn();
        // The Command holds the pty's slave side; drop it so the master sees EOF once the
        // child (and anything it left behind) closes the terminal.
        drop(cmd);
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) => {
                let msg = format!("failed to start: {e} (cwd {})", spec.cwd.display());
                rt.set(TaskState::Failed, Some(msg.clone()));
                self.sys(i, format!("✗ {msg}"));
                return;
            }
        };
        let pid = child.id().unwrap_or_default();
        self.owners.insert(run, i);
        rt.pgid = Some(pid as i32);
        rt.status.pid = Some(pid);
        rt.status.runs += 1;
        rt.status.started_at = Some(now_ms());
        rt.status.ready_at = None;
        rt.status.ended_at = None;
        rt.status.exit_code = None;
        rt.set(TaskState::Running, None);

        let tx = self.tx.clone();
        let mut pumps = match master {
            Some(master) => vec![pump_pty(master, tx.clone(), run)],
            None => vec![
                tokio::spawn(pump(
                    child.stdout.take().unwrap(),
                    tx.clone(),
                    run,
                    Stream::Stdout,
                )),
                tokio::spawn(pump(
                    child.stderr.take().unwrap(),
                    tx.clone(),
                    run,
                    Stream::Stderr,
                )),
            ],
        };
        let stdin = child.stdin.take();
        tokio::spawn(async move {
            let status = child.wait().await;
            drop(stdin);
            // Let buffered output land before the exit; a lingering grandchild may hold the
            // pipes open, so don't wait forever.
            let _ = tokio::time::timeout(Duration::from_millis(250), async {
                for pump in &mut pumps {
                    let _ = pump.await;
                }
            })
            .await;
            let (code, signal) = match status {
                Ok(s) => (s.code(), s.signal()),
                Err(_) => (None, None),
            };
            let _ = tx.send(Internal::Exit {
                token: run,
                code,
                signal,
            });
            for pump in pumps {
                if !pump.is_finished() {
                    let _ = pump.await;
                }
            }
            let _ = tx.send(Internal::Closed { token: run });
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
        if spec.kind == Kind::Service {
            self.maybe_ready(i);
        }
        if let Some(t) = spec.ready_timeout
            && (spec.ready_re.is_some() || spec.ready_when.is_some())
        {
            self.timer(t, Internal::ReadyTimeout { token: run });
        }
    }

    fn publish(&mut self) {
        let pgids: Vec<i32> = self.rt.iter().filter_map(|r| r.pgid).collect();
        self.pgids.send_if_modified(|cur| {
            let changed = *cur != pgids;
            if changed {
                *cur = pgids;
            }
            changed
        });
        for (i, rt) in self.rt.iter().enumerate() {
            if rt.status != self.published[i] {
                self.published[i] = rt.status.clone();
                self.shared.view.write().unwrap().statuses[i] = rt.status.clone();
                let _ = self.shared.events.send(Event::Task {
                    id: i,
                    status: rt.status.clone(),
                });
            }
        }
        let plan = &self.plan;
        let ready = !plan.roots.is_empty()
            && plan
                .roots
                .iter()
                .all(|&r| self.rt[r].status.state.satisfied());
        if ready != self.run_status.ready {
            self.run_status.ready = ready;
            self.run_status.ready_at = ready.then(now_ms);
        }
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
                self.run_status.finished_at = Some(now_ms());
            }
        }
        let mut view = self.shared.view.write().unwrap();
        if view.run != self.run_status {
            view.run = self.run_status.clone();
            let _ = self.shared.events.send(Event::Run {
                status: self.run_status.clone(),
            });
        }
    }

    fn reload(&mut self, new: Plan) -> ReloadSummary {
        let old = std::mem::replace(&mut self.plan, Arc::new(new));
        let new = self.plan.clone();
        let by_name: HashMap<&str, usize> =
            old.tasks.iter().map(|t| (t.name.as_str(), t.id)).collect();
        let mut old_rt: Vec<Option<Rt>> =
            std::mem::take(&mut self.rt).into_iter().map(Some).collect();
        let mut map: Vec<Option<usize>> = vec![None; old.tasks.len()];
        self.generation += 1;
        let mut summary = ReloadSummary {
            generation: self.generation,
            ..Default::default()
        };
        let mut changed = Vec::new();
        for spec in &new.tasks {
            let rt = match by_name.get(spec.name.as_str()) {
                Some(&o) => {
                    map[o] = Some(spec.id);
                    if fingerprint(&old, o) != fingerprint(&new, spec.id) {
                        summary.changed.push(spec.name.clone());
                        changed.push(spec.id);
                    }
                    old_rt[o].take().unwrap()
                }
                None => {
                    summary.added.push(spec.name.clone());
                    Rt::new(spec)
                }
            };
            self.rt.push(rt);
        }
        for (o, rt) in old_rt.into_iter().enumerate() {
            let Some(rt) = rt else { continue };
            summary.removed.push(old.tasks[o].name.clone());
            if let Some(pg) = rt.pgid {
                if rt.after.is_none() {
                    signal_group(pg, Signal::SIGTERM);
                    self.timer(
                        old.tasks[o].stop_timeout,
                        Internal::Escalate {
                            token: rt.run,
                            pgid: pg,
                        },
                    );
                }
                self.orphans.insert(rt.run, pg);
            }
        }
        self.owners.retain(|_, t| match map[*t] {
            Some(n) => {
                *t = n;
                true
            }
            None => false,
        });
        for rt in &mut self.rt {
            rt.retry_after = rt.retry_after.and_then(|b| map[b]);
        }
        self.shared.logs.remap(&map, new.tasks.len());

        for i in changed {
            self.apply_change(i);
        }
        for spec in &new.tasks {
            let rt = &mut self.rt[spec.id];
            if spec.autostart && spec.skip.is_none() && !rt.wanted && !rt.user_stopped {
                rt.wanted = true;
                if rt.status.state == TaskState::Idle {
                    rt.set(TaskState::Waiting, None);
                }
            }
        }

        self.run_status.finished = None;
        self.run_status.finished_at = None;
        self.published = self.rt.iter().map(|r| r.status.clone()).collect();
        {
            let mut view = self.shared.view.write().unwrap();
            view.plan = new;
            view.statuses = self.published.clone();
        }
        let _ = self.shared.events.send(Event::Plan {
            summary: summary.clone(),
        });
        summary
    }

    fn apply_change(&mut self, i: usize) {
        let spec = self.plan.tasks[i].clone();
        let rt = &mut self.rt[i];
        rt.attempts_left = spec.retry.as_ref().map_or(0, |r| r.attempts);
        rt.backoff = BACKOFF_INITIAL;
        if rt.pgid.is_some() {
            self.sys(i, "definition changed; restarting");
            self.begin_stop(i, After::Requeue);
            return;
        }
        if rt.user_stopped {
            return;
        }
        if let Some(reason) = &spec.skip {
            rt.wanted = false;
            rt.retry_after = None;
            rt.set(TaskState::Skipped, Some(reason.clone()));
            return;
        }
        match rt.status.state {
            TaskState::Idle | TaskState::Skipped => {
                let fresh = Rt::new(&spec);
                rt.wanted = fresh.wanted;
                rt.set(fresh.status.state, None);
            }
            TaskState::Restarting | TaskState::Running => {
                rt.probe = None;
                rt.set(TaskState::Waiting, None);
            }
            s if s.settled() && rt.wanted => rt.set(TaskState::Waiting, None),
            _ => {}
        }
    }
}

/// What a task's definition looks like for change detection: its resolved spec, with
/// dependencies by name and without fields that don't affect how it runs.
fn fingerprint(plan: &Plan, i: usize) -> String {
    let t = &plan.tasks[i];
    let mut v = serde_json::to_value(t).unwrap_or_default();
    if let Some(o) = v.as_object_mut() {
        for k in [
            "id",
            "layer",
            "dependents",
            "autostart",
            "description",
            "group",
        ] {
            o.remove(k);
        }
        let names = |ids: &[usize]| -> Vec<String> {
            ids.iter().map(|&d| plan.tasks[d].name.clone()).collect()
        };
        o.insert("deps".into(), names(&t.deps).into());
        if let (Some(r), Some(b)) = (o.get_mut("retry"), t.retry.as_ref().and_then(|r| r.before)) {
            r["before"] = plan.tasks[b].name.clone().into();
        }
        o.insert("shell".into(), plan.settings.shell.clone().into());
        o.insert("force_color".into(), plan.settings.force_color.into());
    }
    v.to_string()
}

async fn pump(
    reader: impl AsyncRead + Unpin,
    tx: mpsc::UnboundedSender<Internal>,
    token: u64,
    stream: Stream,
) {
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if !send_line(&mut buf, &tx, token, stream) {
                    break;
                }
            }
        }
    }
}

/// Reads a pty master on its own thread: a blocking read is the portable way to wait on a
/// pty (macOS kqueue doesn't support them), and a detached thread can't hold up runtime
/// shutdown the way a `spawn_blocking` task would. The returned task finishes with it.
fn pump_pty(
    master: OwnedFd,
    tx: mpsc::UnboundedSender<Internal>,
    token: u64,
) -> tokio::task::JoinHandle<()> {
    let (done_tx, done_rx) = oneshot::channel::<()>();
    std::thread::spawn(move || {
        use std::io::BufRead;
        let mut reader = std::io::BufReader::new(std::fs::File::from(master));
        let mut buf = Vec::new();
        loop {
            buf.clear();
            // Once every slave fd is closed, reads fail with EIO (Linux) or return 0.
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if !send_line(&mut buf, &tx, token, Stream::Stdout) {
                        break;
                    }
                }
            }
        }
        let _ = done_tx.send(());
    });
    tokio::spawn(async move {
        let _ = done_rx.await;
    })
}

/// Sends one line of output; false once the supervisor is gone.
fn send_line(
    buf: &mut Vec<u8>,
    tx: &mpsc::UnboundedSender<Internal>,
    token: u64,
    stream: Stream,
) -> bool {
    while matches!(buf.last(), Some(b'\n' | b'\r')) {
        buf.pop();
    }
    let text = String::from_utf8_lossy(buf);
    // Progress bars redraw with `\r`; keep only the final state of the line.
    let text = text.rsplit('\r').next().unwrap_or_default().to_string();
    tx.send(Internal::Line {
        token,
        stream,
        text,
    })
    .is_ok()
}

const PTY_SIZE: Winsize = Winsize {
    ws_row: 40,
    ws_col: 120,
    ws_xpixel: 0,
    ws_ypixel: 0,
};

/// Wires `cmd` to a new pseudo-terminal and returns its master side. The child starts a new
/// session with the pty as its controlling terminal, so its pgid is still its pid.
fn attach_pty(
    cmd: &mut tokio::process::Command,
    env: &indexmap::IndexMap<String, String>,
) -> std::io::Result<OwnedFd> {
    let pty = openpty(&PTY_SIZE, None)?;
    cmd.stdin(Stdio::from(pty.slave.try_clone()?))
        .stdout(Stdio::from(pty.slave.try_clone()?))
        .stderr(Stdio::from(pty.slave));
    if !env.contains_key("TERM") && std::env::var_os("TERM").is_none() {
        cmd.env("TERM", "xterm-256color");
    }
    // SAFETY: only async-signal-safe calls (setsid, ioctl) between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            nix::unistd::setsid()?;
            if nix::libc::ioctl(0, nix::libc::TIOCSCTTY as _, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(pty.master)
}

/// Scans the running tasks' process groups for listening ports until the supervisor exits.
async fn poll_ports(
    mut pgids: tokio_watch::Receiver<Vec<i32>>,
    tx: mpsc::UnboundedSender<Internal>,
) {
    let mut scanner = Scanner::default();
    loop {
        let groups = pgids.borrow_and_update().clone();
        if groups.is_empty() {
            if pgids.changed().await.is_err() {
                return;
            }
            continue;
        }
        let Some(found) = scanner.scan(&groups).await else {
            return;
        };
        if tx.send(Internal::Ports(found)).is_err() {
            return;
        }
        tokio::time::sleep(PORT_SCAN_INTERVAL).await;
        if pgids.has_changed().is_err() {
            return;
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
