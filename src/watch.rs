//! Debounced file watching: maps filesystem events onto the tasks whose `watch` globs match.

use crate::plan::Plan;
use anyhow::{Context, Result};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until};

pub struct WatchHandle {
    _watcher: Arc<Mutex<RecommendedWatcher>>,
    task: JoinHandle<()>,
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A debounced batch of changes for one task.
#[derive(Debug, Clone)]
pub struct Hit {
    pub task: usize,
    /// The most recently changed path in the batch.
    pub path: PathBuf,
    /// When the newest change in the batch happened (ms since the epoch): the files'
    /// mtime/ctime, or for a path that's gone, when the event arrived (the deletion happened no
    /// later than that).
    pub changed_at: u64,
}

struct Entry {
    task: usize,
    include: GlobSet,
    ignore: GlobSet,
    debounce: Duration,
}

/// Starts watching for every task with a `watch` section. Sends `(task, changed path)` once
/// the task's debounce window has passed without further matching events.
pub fn start(plan: &Plan, out: mpsc::UnboundedSender<Hit>) -> Result<Option<WatchHandle>> {
    let mut entries = Vec::new();
    let mut roots = BTreeSet::new();
    for task in &plan.tasks {
        let (Some(w), None) = (&task.watch, &task.skip) else {
            continue;
        };
        let mut include = GlobSetBuilder::new();
        for p in &w.paths {
            add_glob(&mut include, p)?;
            roots.insert(base_of(p));
        }
        let mut ignore = GlobSetBuilder::new();
        for p in &w.ignore {
            add_glob(&mut ignore, p)?;
        }
        ignore.add(GlobBuilder::new("**/.git/**").build()?);
        entries.push(Entry {
            task: task.id,
            include: include.build()?,
            ignore: ignore.build()?,
            debounce: w.debounce,
        });
    }
    if entries.is_empty() {
        return Ok(None);
    }

    let (raw_tx, mut raw_rx) = mpsc::unbounded_channel();
    let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(ev) = res {
            let _ = raw_tx.send(ev);
        }
    })
    .context("starting file watcher")?;
    let watcher = Arc::new(Mutex::new(watcher));

    // Nested roots are covered by their recursive ancestor.
    let mut pending: Vec<PathBuf> = Vec::new();
    for root in roots {
        if !pending.iter().any(|p| root.starts_with(p)) {
            pending.push(root);
        }
    }
    try_watch(&watcher, &mut pending);

    let w = watcher.clone();
    let task = tokio::spawn(async move {
        let mut due: HashMap<usize, (Instant, Hit)> = HashMap::new();
        let mut retry = tokio::time::interval(Duration::from_secs(1));
        loop {
            let next = due.values().map(|(t, _)| *t).min();
            tokio::select! {
                ev = raw_rx.recv() => {
                    let Some(ev) = ev else { break };
                    if matches!(ev.kind, EventKind::Access(_)) {
                        continue;
                    }
                    for path in &ev.paths {
                        let mut stamp = None;
                        for e in &entries {
                            if e.include.is_match(path) && !e.ignore.is_match(path) {
                                let changed_at = *stamp.get_or_insert_with(|| changed_at(path));
                                let at = Instant::now() + e.debounce;
                                due.entry(e.task)
                                    .and_modify(|(t, hit)| {
                                        *t = at;
                                        if changed_at >= hit.changed_at {
                                            hit.path = path.clone();
                                        }
                                        hit.changed_at = hit.changed_at.max(changed_at);
                                    })
                                    .or_insert_with(|| {
                                        (at, Hit { task: e.task, path: path.clone(), changed_at })
                                    });
                            }
                        }
                    }
                }
                _ = sleep_until(next.unwrap_or_else(|| Instant::now() + Duration::from_secs(3600))), if next.is_some() => {
                    let now = Instant::now();
                    due.retain(|_, (at, hit)| {
                        if *at <= now {
                            let _ = out.send(hit.clone());
                            false
                        } else {
                            true
                        }
                    });
                }
                _ = retry.tick(), if !pending.is_empty() => try_watch(&w, &mut pending),
            }
        }
    });
    Ok(Some(WatchHandle {
        _watcher: watcher,
        task,
    }))
}

/// When `path` last changed: the later of its mtime and ctime. ctime can't be set back by tools
/// that preserve timestamps (`cp -p`, `rsync -a`), so copies of old files still count as new.
fn changed_at(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    match std::fs::symlink_metadata(path) {
        Ok(m) => {
            let ms = |secs: i64, nanos: i64| {
                (secs.max(0) as u64) * 1000 + (nanos.max(0) as u64) / 1_000_000
            };
            ms(m.mtime(), m.mtime_nsec()).max(ms(m.ctime(), m.ctime_nsec()))
        }
        Err(_) => crate::logs::now_ms(),
    }
}

/// Roots that don't exist yet (e.g. a build output directory) are retried until they do.
fn try_watch(watcher: &Mutex<RecommendedWatcher>, pending: &mut Vec<PathBuf>) {
    let mut w = watcher.lock().unwrap();
    pending.retain(|root| !(root.exists() && w.watch(root, RecursiveMode::Recursive).is_ok()));
}

fn add_glob(set: &mut GlobSetBuilder, pattern: &str) -> Result<()> {
    let build = |p: &str| {
        GlobBuilder::new(p)
            .literal_separator(true)
            .build()
            .with_context(|| format!("invalid glob {p:?}"))
    };
    set.add(build(pattern)?);
    if !has_meta(pattern) {
        set.add(build(&format!("{}/**", pattern.trim_end_matches('/')))?);
    }
    Ok(())
}

fn has_meta(s: &str) -> bool {
    s.contains(['*', '?', '[', '{'])
}

/// The longest leading directory of a glob that contains no glob syntax.
fn base_of(pattern: &str) -> PathBuf {
    let mut base = PathBuf::new();
    for c in Path::new(pattern).components() {
        if has_meta(&c.as_os_str().to_string_lossy()) {
            break;
        }
        base.push(c);
    }
    base
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bases() {
        assert_eq!(base_of("/a/b/**/*.ts"), PathBuf::from("/a/b"));
        assert_eq!(base_of("/a/b/c.txt"), PathBuf::from("/a/b/c.txt"));
        assert_eq!(base_of("/a/{x,y}/z"), PathBuf::from("/a"));
    }

    #[test]
    fn literal_dirs_match_contents() {
        let mut b = GlobSetBuilder::new();
        add_glob(&mut b, "/a/src").unwrap();
        add_glob(&mut b, "/a/lib/*.js").unwrap();
        let set = b.build().unwrap();
        assert!(set.is_match("/a/src/deep/file.rs"));
        assert!(set.is_match("/a/lib/x.js"));
        assert!(!set.is_match("/a/lib/nested/x.js"));
    }
}
