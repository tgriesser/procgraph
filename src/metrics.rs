//! CPU and memory sampling for each task's process tree.
//!
//! A task's leader is its process-group leader (`TaskStatus::pid`); everything it forks is
//! attributed to it by walking parent pids back to a leader. A process that daemonizes
//! (reparents to init) drops out of its task's numbers.

use crate::logs::now_ms;
use indexmap::IndexMap;
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::sync::broadcast;

pub const INTERVAL: Duration = Duration::from_secs(1);
/// Samples kept per task: ten minutes at [`INTERVAL`].
pub const HISTORY: usize = 600;

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Usage {
    /// Percent of one core, summed over the tree (can exceed 100).
    pub cpu: f32,
    /// Resident memory in bytes, summed over the tree.
    pub rss: u64,
}

/// Samples on a shared time axis: `times[i]` lines up with index `i` of every series. A `None`
/// means the task had no process at that moment.
#[derive(Debug, Clone, Serialize)]
pub struct History {
    pub interval_ms: u64,
    /// Samples kept before the oldest is dropped.
    pub capacity: usize,
    /// Logical CPUs on this machine: the most CPU% all tasks together can reach is 100× this.
    pub cores: usize,
    pub times: VecDeque<u64>,
    /// Keyed by task name, so a series survives a reload that renumbers tasks.
    pub tasks: IndexMap<String, VecDeque<Option<Usage>>>,
}

impl Default for History {
    fn default() -> Self {
        History {
            interval_ms: INTERVAL.as_millis() as u64,
            capacity: HISTORY,
            cores: std::thread::available_parallelism().map_or(1, |n| n.get()),
            times: VecDeque::new(),
            tasks: IndexMap::new(),
        }
    }
}

impl History {
    /// The task's usage at the newest sample.
    pub fn latest(&self, name: &str) -> Option<Usage> {
        *self.tasks.get(name)?.back()?
    }

    fn push(&mut self, t: u64, sample: &IndexMap<String, Usage>) {
        if self.times.len() == HISTORY {
            self.times.pop_front();
            for s in self.tasks.values_mut() {
                s.pop_front();
            }
        }
        self.times.push_back(t);
        let len = self.times.len();
        for name in sample.keys() {
            if !self.tasks.contains_key(name) {
                self.tasks
                    .insert(name.clone(), VecDeque::from(vec![None; len - 1]));
            }
        }
        for (name, s) in self.tasks.iter_mut() {
            s.push_back(sample.get(name).copied());
        }
        self.tasks.retain(|_, s| s.iter().any(Option::is_some));
    }
}

/// One sampling tick: usage for every task that had a live process.
#[derive(Debug, Clone, Serialize)]
pub struct Sample {
    pub t: u64,
    pub tasks: IndexMap<String, Usage>,
}

/// Returns each task's name and leader pid, or `None` once there's nothing left to sample for.
pub type Source = Box<dyn Fn() -> Option<Vec<(String, Option<u32>)>> + Send>;

pub struct Metrics {
    history: Mutex<History>,
    started: AtomicBool,
    samples: broadcast::Sender<Sample>,
}

impl Default for Metrics {
    fn default() -> Self {
        Metrics {
            history: Mutex::default(),
            started: AtomicBool::new(false),
            samples: broadcast::channel(16).0,
        }
    }
}

impl Metrics {
    /// Starts the sampler the first time it's called; later calls do nothing.
    pub fn start(self: &Arc<Self>, source: Source) {
        if !self.started.swap(true, Ordering::SeqCst) {
            tokio::spawn(self.clone().run(source));
        }
    }

    pub fn history(&self) -> History {
        self.history.lock().unwrap().clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Sample> {
        self.samples.subscribe()
    }

    async fn run(self: Arc<Self>, source: Source) {
        let Some(mut sampler) = Sampler::new() else {
            return;
        };
        let mut tick = tokio::time::interval(INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let Some(tasks) = source() else { break };
            let Ok((s, usage)) = tokio::task::spawn_blocking(move || {
                let usage = sampler.sample(&tasks);
                (sampler, usage)
            })
            .await
            else {
                break;
            };
            sampler = s;
            let Some(usage) = usage else { continue };
            let sample = Sample {
                t: now_ms(),
                tasks: usage,
            };
            self.history.lock().unwrap().push(sample.t, &sample.tasks);
            let _ = self.samples.send(sample);
        }
    }
}

/// CPU is computed here from each process's cumulative CPU time over the measured wall time,
/// not taken from `Process::cpu_usage`: on macOS that keeps its last nonzero value while a
/// process is idle, so idle processes kept reporting their last burst.
struct Sampler {
    sys: System,
    /// Cumulative CPU milliseconds per process at the last refresh.
    cpu_ms: HashMap<Pid, u64>,
    at: Option<Instant>,
}

impl Sampler {
    fn new() -> Option<Sampler> {
        Some(Sampler {
            sys: System::new().ok()?,
            cpu_ms: HashMap::new(),
            at: None,
        })
    }

    /// Usage per task with a live process; `None` on the first call, which only sets the
    /// baseline for CPU deltas.
    fn sample(&mut self, tasks: &[(String, Option<u32>)]) -> Option<IndexMap<String, Usage>> {
        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_cpu()
                .with_memory()
                .without_tasks(),
        );
        let now = Instant::now();
        let elapsed_ms = self
            .at
            .replace(now)
            .map(|at| (now - at).as_secs_f64() * 1000.0);
        let prev = std::mem::take(&mut self.cpu_ms);
        let mut cpu = HashMap::with_capacity(prev.len());
        for (&pid, process) in self.sys.processes() {
            let total = process.accumulated_cpu_time();
            self.cpu_ms.insert(pid, total);
            if let Some(elapsed_ms) = elapsed_ms {
                // Every process is refreshed each tick, so one we haven't seen started since
                // the last sample and all of its CPU time falls in this interval.
                let used = total.saturating_sub(prev.get(&pid).copied().unwrap_or(0));
                cpu.insert(pid, (used as f64 / elapsed_ms * 100.0) as f32);
            }
        }
        elapsed_ms?;
        Some(attribute(&self.sys, tasks, &cpu))
    }
}

fn attribute(
    sys: &System,
    tasks: &[(String, Option<u32>)],
    cpu: &HashMap<Pid, f32>,
) -> IndexMap<String, Usage> {
    let leaders: HashMap<Pid, usize> = tasks
        .iter()
        .enumerate()
        .filter_map(|(i, (_, pid))| Some((Pid::from_u32((*pid)?), i)))
        .filter(|(pid, _)| sys.process(*pid).is_some())
        .collect();
    let mut totals: Vec<Option<Usage>> = vec![None; tasks.len()];
    for &i in leaders.values() {
        totals[i] = Some(Usage::default());
    }
    let mut owners: HashMap<Pid, Option<usize>> = HashMap::new();
    for (&pid, process) in sys.processes() {
        let Some(i) = owner(sys, &leaders, &mut owners, pid) else {
            continue;
        };
        let u = totals[i].get_or_insert_default();
        u.cpu += cpu.get(&pid).copied().unwrap_or(0.0);
        u.rss += process.memory();
    }
    tasks
        .iter()
        .zip(totals)
        .filter_map(|((name, _), u)| Some((name.clone(), u?)))
        .collect()
}

/// The task whose leader `pid` descends from, memoizing every pid on the way up.
fn owner(
    sys: &System,
    leaders: &HashMap<Pid, usize>,
    memo: &mut HashMap<Pid, Option<usize>>,
    pid: Pid,
) -> Option<usize> {
    let mut chain = Vec::new();
    let mut cur = Some(pid);
    let found = loop {
        let Some(p) = cur else { break None };
        if let Some(&i) = leaders.get(&p) {
            break Some(i);
        }
        if let Some(&known) = memo.get(&p) {
            break known;
        }
        // Parent links can't loop in practice, but pid reuse mid-refresh could make them.
        if chain.len() > 512 {
            break None;
        }
        chain.push(p);
        cur = sys.process(p).and_then(|proc| proc.parent());
    };
    for p in chain {
        memo.insert(p, found);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(pairs: &[(&str, f32)]) -> IndexMap<String, Usage> {
        pairs
            .iter()
            .map(|(n, cpu)| (n.to_string(), Usage { cpu: *cpu, rss: 1 }))
            .collect()
    }

    #[test]
    fn history_aligns_series_and_drops_empty_ones() {
        let mut h = History::default();
        h.push(1, &sample(&[("a", 1.0)]));
        h.push(2, &sample(&[("a", 2.0), ("b", 3.0)]));
        h.push(3, &sample(&[("b", 4.0)]));
        assert_eq!(h.times, [1, 2, 3]);
        let cpu =
            |n: &str| -> Vec<Option<f32>> { h.tasks[n].iter().map(|u| u.map(|u| u.cpu)).collect() };
        assert_eq!(cpu("a"), [Some(1.0), Some(2.0), None]);
        assert_eq!(cpu("b"), [None, Some(3.0), Some(4.0)]);
        assert_eq!(h.latest("a"), None);
        assert_eq!(h.latest("b").unwrap().cpu, 4.0);

        for t in 4..4 + HISTORY as u64 {
            h.push(t, &sample(&[("b", 0.0)]));
        }
        assert_eq!(h.times.len(), HISTORY);
        assert!(!h.tasks.contains_key("a"));
        assert_eq!(h.tasks["b"].len(), HISTORY);
    }
}
