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
use std::time::Duration;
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
    pub times: VecDeque<u64>,
    /// Keyed by task name, so a series survives a reload that renumbers tasks.
    pub tasks: IndexMap<String, VecDeque<Option<Usage>>>,
}

impl Default for History {
    fn default() -> Self {
        History {
            interval_ms: INTERVAL.as_millis() as u64,
            capacity: HISTORY,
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
        let Ok(mut sys) = System::new() else {
            return;
        };
        let mut tick = tokio::time::interval(INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // CPU usage is a delta between refreshes, so the first one only primes it.
        let mut primed = false;
        loop {
            tick.tick().await;
            let Some(tasks) = source() else { break };
            let Ok((s, usage)) = tokio::task::spawn_blocking(move || {
                let usage = sample(&mut sys, &tasks);
                (sys, usage)
            })
            .await
            else {
                break;
            };
            sys = s;
            if !primed {
                primed = true;
                continue;
            }
            let sample = Sample {
                t: now_ms(),
                tasks: usage,
            };
            self.history.lock().unwrap().push(sample.t, &sample.tasks);
            let _ = self.samples.send(sample);
        }
    }
}

fn sample(sys: &mut System, tasks: &[(String, Option<u32>)]) -> IndexMap<String, Usage> {
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cpu()
            .with_memory()
            .without_tasks(),
    );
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
        u.cpu += process.cpu_usage();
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
