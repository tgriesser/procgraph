use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const PER_TASK_CAPACITY: usize = 10_000;
const ALL_CAPACITY: usize = 20_000;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Stream {
    Stdout,
    Stderr,
    /// Lines written by procgraph itself (started, exited, restarting, file changed…).
    System,
}

#[derive(Debug, Clone, Serialize)]
pub struct LogLine {
    pub seq: u64,
    pub task: usize,
    /// Milliseconds since the Unix epoch.
    pub ts: u64,
    pub stream: Stream,
    pub text: Arc<str>,
}

/// Bounded per-task scrollback plus an interleaved view of every task.
pub struct LogStore {
    inner: Mutex<Inner>,
}

struct Inner {
    seq: u64,
    per_task: Vec<VecDeque<LogLine>>,
    all: VecDeque<LogLine>,
}

impl LogStore {
    pub fn new(tasks: usize) -> Self {
        LogStore {
            inner: Mutex::new(Inner {
                seq: 0,
                per_task: (0..tasks).map(|_| VecDeque::new()).collect(),
                all: VecDeque::new(),
            }),
        }
    }

    pub fn push(&self, task: usize, stream: Stream, text: &str) -> LogLine {
        let mut inner = self.inner.lock().unwrap();
        inner.seq += 1;
        let line = LogLine {
            seq: inner.seq,
            task,
            ts: now_ms(),
            stream,
            text: Arc::from(text),
        };
        let Some(q) = inner.per_task.get_mut(task) else {
            return line;
        };
        if q.len() == PER_TASK_CAPACITY {
            q.pop_front();
        }
        q.push_back(line.clone());
        if inner.all.len() == ALL_CAPACITY {
            inner.all.pop_front();
        }
        inner.all.push_back(line.clone());
        line
    }

    /// The last `n` lines of one task, or of all tasks interleaved when `task` is `None`.
    pub fn tail(&self, task: Option<usize>, n: usize) -> Vec<LogLine> {
        let inner = self.inner.lock().unwrap();
        let Some(q) = inner.queue(task) else {
            return Vec::new();
        };
        q.iter().skip(q.len().saturating_sub(n)).cloned().collect()
    }

    /// Up to `n` lines ending `skip_from_end` lines before the newest, filtered by `filter`.
    pub fn window(
        &self,
        task: Option<usize>,
        n: usize,
        skip_from_end: usize,
        filter: &dyn Fn(&LogLine) -> bool,
    ) -> (Vec<LogLine>, usize) {
        let inner = self.inner.lock().unwrap();
        let Some(q) = inner.queue(task) else {
            return (Vec::new(), 0);
        };
        let matching: Vec<&LogLine> = q.iter().filter(|l| filter(l)).collect();
        let total = matching.len();
        let end = total.saturating_sub(skip_from_end);
        let start = end.saturating_sub(n);
        (
            matching[start..end].iter().map(|l| (*l).clone()).collect(),
            total,
        )
    }

    /// How many lines matching `filter` have a seq of at least `seq`.
    pub fn count_since(
        &self,
        task: Option<usize>,
        seq: u64,
        filter: &dyn Fn(&LogLine) -> bool,
    ) -> usize {
        let inner = self.inner.lock().unwrap();
        inner.queue(task).map_or(0, |q| {
            q.iter()
                .rev()
                .take_while(|l| l.seq >= seq)
                .filter(|l| filter(l))
                .count()
        })
    }

    pub fn clear(&self, task: Option<usize>) {
        let mut inner = self.inner.lock().unwrap();
        match task {
            Some(t) => {
                if let Some(q) = inner.per_task.get_mut(t) {
                    q.clear();
                }
                inner.all.retain(|l| l.task != t);
            }
            None => {
                inner.per_task.iter_mut().for_each(VecDeque::clear);
                inner.all.clear();
            }
        }
    }

    pub fn len(&self, task: Option<usize>) -> usize {
        let inner = self.inner.lock().unwrap();
        inner.queue(task).map_or(0, VecDeque::len)
    }

    /// Re-keys logs after a reload: `map[old]` is the task's new id, or `None` if it was
    /// removed (its lines are dropped).
    pub fn remap(&self, map: &[Option<usize>], tasks: usize) {
        let mut inner = self.inner.lock().unwrap();
        let old = std::mem::take(&mut inner.per_task);
        inner.per_task = (0..tasks).map(|_| VecDeque::new()).collect();
        for (o, mut q) in old.into_iter().enumerate() {
            if let Some(Some(n)) = map.get(o) {
                q.iter_mut().for_each(|l| l.task = *n);
                inner.per_task[*n] = q;
            }
        }
        inner.all.retain_mut(|l| match map.get(l.task) {
            Some(Some(n)) => {
                l.task = *n;
                true
            }
            _ => false,
        });
    }

    pub fn is_empty(&self, task: Option<usize>) -> bool {
        self.len(task) == 0
    }
}

impl Inner {
    fn queue(&self, task: Option<usize>) -> Option<&VecDeque<LogLine>> {
        match task {
            Some(t) => self.per_task.get(t),
            None => Some(&self.all),
        }
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn strip_ansi(text: &str) -> String {
    String::from_utf8_lossy(&strip_ansi_escapes::strip(text)).into_owned()
}
