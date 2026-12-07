//! Resolves a [`Config`] plus a selection (targets/tasks, profile, overrides) into a [`Plan`]:
//! a flat, validated, acyclic list of tasks with everything interpolated.

use crate::config::{Config, EnvFile, Kind, OneOrMany, RawTask, RawWhen, RestartPolicy};
use crate::interpolate::{Unknown, interpolate};
use crate::{dotenv, graph};
use anyhow::{Context, Result, anyhow, bail};
use indexmap::IndexMap;
use regex::Regex;
use serde::{Serialize, Serializer};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

const DEFAULT_STOP_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(300);
const DEFAULT_PROBE_INTERVAL: Duration = Duration::from_millis(500);
pub const DEFAULT_PORT: u16 = 4545;

#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub title: String,
    pub description: Option<String>,
    pub profile: Option<String>,
    pub ready_message: Option<String>,
    pub config_path: PathBuf,
    pub base_dir: PathBuf,
    pub roots: Vec<usize>,
    pub tasks: Vec<TaskSpec>,
    pub layers: Vec<Vec<usize>>,
    pub settings: Settings,
}

#[derive(Debug, Clone, Serialize)]
pub struct Settings {
    pub shell: Vec<String>,
    pub force_color: bool,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskSpec {
    pub id: usize,
    pub name: String,
    pub group: Option<String>,
    pub description: Option<String>,
    pub kind: Kind,
    pub cmd: String,
    pub cwd: PathBuf,
    /// Every variable the config defines for this task (global, profile, target, task, `--set`).
    /// Children inherit procgraph's own environment plus these.
    pub env: IndexMap<String, String>,
    pub deps: Vec<usize>,
    pub dependents: Vec<usize>,
    pub layer: usize,
    pub ready_on: Option<String>,
    pub fail_on: Option<String>,
    #[serde(skip)]
    pub ready_re: Option<Regex>,
    #[serde(skip)]
    pub fail_re: Option<Regex>,
    /// Polled readiness check; see [`crate::config::RawProbe`].
    pub ready_when: Option<ProbeSpec>,
    #[serde(serialize_with = "opt_ms")]
    pub ready_timeout: Option<Duration>,
    pub restart: RestartPolicy,
    pub watch: Option<WatchSpec>,
    /// Why the task is skipped (its `when` didn't hold). Skipped tasks count as satisfied.
    pub skip: Option<String>,
    pub retry: Option<RetrySpec>,
    #[serde(serialize_with = "ms")]
    pub stop_timeout: Duration,
    /// Run in a pseudo-terminal: stdin, stdout and stderr are its slave side.
    pub tty: bool,
    /// False for tasks that are only in the plan because something may need them on demand
    /// (e.g. a `retry.before` task). They stay idle until started.
    pub autostart: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct WatchSpec {
    /// Absolute glob patterns.
    pub paths: Vec<String>,
    pub ignore: Vec<String>,
    #[serde(serialize_with = "ms")]
    pub debounce: Duration,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Probe {
    Tcp(String),
    Http(String),
    Cmd(String),
}

impl std::fmt::Display for Probe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Probe::Tcp(a) => write!(f, "tcp {a}"),
            Probe::Http(u) => write!(f, "{u}"),
            Probe::Cmd(c) => write!(f, "`{}`", c.trim()),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProbeSpec {
    pub check: Probe,
    #[serde(serialize_with = "ms")]
    pub interval: Duration,
}

#[derive(Debug, Clone, Serialize)]
pub struct RetrySpec {
    pub attempts: u32,
    pub before: Option<usize>,
    #[serde(serialize_with = "ms")]
    pub delay: Duration,
}

#[derive(Debug, Clone, Default)]
pub struct Selection {
    /// Targets, tasks or task groups. Empty means the `default` target.
    pub names: Vec<String>,
    pub profile: Option<String>,
    /// `--set KEY=VALUE` overrides, applied after all config-defined env.
    pub overrides: Vec<(String, String)>,
    /// Include every task in the config (for `validate`/`list`).
    pub all: bool,
}

pub(crate) struct Instance<'a> {
    pub(crate) name: String,
    pub(crate) group: Option<&'a str>,
    raw: &'a RawTask,
    matrix: IndexMap<String, String>,
}

pub fn resolve(cfg: &Config, sel: &Selection) -> Result<Plan> {
    resolve_with_env(cfg, sel, &std::env::vars().collect())
}

pub fn resolve_with_env(
    cfg: &Config,
    sel: &Selection,
    process_env: &HashMap<String, String>,
) -> Result<Plan> {
    let raw = &cfg.raw;
    let instances = expand_instances(cfg)?;

    let mut index: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, inst) in instances.iter().enumerate() {
        if index.insert(&inst.name, vec![i]).is_some() {
            bail!("duplicate task name `{}`", inst.name);
        }
    }
    for (i, inst) in instances.iter().enumerate() {
        if let Some(group) = inst.group {
            let entry = index.entry(group).or_default();
            if entry.iter().any(|&j| instances[j].group != Some(group)) {
                bail!("task group `{group}` has the same name as a task");
            }
            if !entry.contains(&i) {
                entry.push(i);
            }
        }
    }
    for name in raw.targets.keys() {
        if index.contains_key(name.as_str()) {
            bail!("target `{name}` has the same name as a task");
        }
    }

    let lookup_names = |name: &str| -> Result<&Vec<usize>> {
        index.get(name).ok_or_else(|| {
            let mut known: Vec<&str> = index.keys().copied().collect();
            known.sort();
            anyhow!("unknown task `{name}` (known tasks: {})", known.join(", "))
        })
    };

    // Raw dependency edges for every instance (needed for closure before full resolution).
    let mut deps: Vec<Vec<usize>> = Vec::with_capacity(instances.len());
    let mut befores: Vec<Option<usize>> = Vec::with_capacity(instances.len());
    for (i, inst) in instances.iter().enumerate() {
        let mvars = |k: &str| inst.matrix.get(k).cloned();
        let mut d = Vec::new();
        for dep in &inst.raw.depends_on.0 {
            let dep = interpolate(dep, &mvars, Unknown::Keep)?;
            let ids =
                lookup_names(&dep).with_context(|| format!("in `{}`.depends_on", inst.name))?;
            for &id in ids {
                if id == i {
                    bail!("task `{}` depends on itself", inst.name);
                }
                if !d.contains(&id) {
                    d.push(id);
                }
            }
        }
        deps.push(d);
        let before = match inst.raw.retry.as_ref().and_then(|r| r.before.as_deref()) {
            None => None,
            Some(b) => {
                let ids =
                    lookup_names(b).with_context(|| format!("in `{}`.retry.before", inst.name))?;
                if ids.len() != 1 {
                    bail!(
                        "`{}`.retry.before must name a single task, not group `{b}`",
                        inst.name
                    );
                }
                Some(ids[0])
            }
        };
        befores.push(before);
    }

    // Selection → roots and target metadata.
    let mut roots = Vec::new();
    let mut targets_visited: Vec<&str> = Vec::new();
    let top_targets: Vec<&str>;
    let title;
    if sel.all {
        roots = (0..instances.len()).collect();
        top_targets = Vec::new();
        title = "all tasks".to_string();
    } else {
        let names: Vec<String> = if sel.names.is_empty() {
            if !raw.targets.contains_key("default") {
                let mut known: Vec<&String> = raw.targets.keys().collect();
                known.sort();
                bail!(
                    "no target given and no `default` target defined (targets: {})",
                    known
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            vec!["default".into()]
        } else {
            sel.names.clone()
        };
        let mut stack = Vec::new();
        for name in &names {
            select(
                cfg,
                name,
                &lookup_names,
                &mut roots,
                &mut targets_visited,
                &mut stack,
            )?;
        }
        top_targets = names
            .iter()
            .filter(|n| raw.targets.contains_key(n.as_str()))
            .map(|n| raw.targets.get_key_value(n.as_str()).unwrap().0.as_str())
            .collect();
        title = names.join(", ");
    }
    let mut seen = HashSet::new();
    roots.retain(|r| seen.insert(*r));

    // Profile: explicit flag, else the selected targets' profile, else the outermost nested one.
    let mut profile = sel.profile.clone();
    if profile.is_none() {
        let top: Vec<String> = top_targets
            .iter()
            .filter_map(|t| raw.targets[*t].full().profile.clone())
            .collect();
        if let Some(first) = top.first() {
            if let Some(other) = top.iter().find(|p| *p != first) {
                bail!(
                    "selected targets use different profiles (`{first}` and `{other}`); pass --profile"
                );
            }
            profile = Some(first.clone());
        } else {
            profile = targets_visited
                .iter()
                .rev()
                .find_map(|t| raw.targets[*t].full().profile.clone());
        }
    }
    let profile_raw = match &profile {
        Some(p) => Some(raw.profiles.get(p).ok_or_else(|| {
            anyhow!(
                "unknown profile `{p}` (profiles: {})",
                raw.profiles.keys().cloned().collect::<Vec<_>>().join(", ")
            )
        })?),
        None => None,
    };

    // Which instances make it into the plan.
    let in_closure = graph::closure(&roots, &deps);
    let mut included = in_closure.clone();
    loop {
        let extra: Vec<usize> = (0..instances.len())
            .filter(|&i| included[i])
            .filter_map(|i| befores[i])
            .filter(|&b| !included[b])
            .collect();
        if extra.is_empty() {
            break;
        }
        for (i, inc) in graph::closure(&extra, &deps).into_iter().enumerate() {
            included[i] |= inc;
        }
    }

    // Global env layering.
    let mut overlay: IndexMap<String, String> = IndexMap::new();
    let base = &cfg.base_dir;
    apply_env_files(&raw.env_file, base, &mut overlay, process_env)?;
    apply_env(&raw.env, &mut overlay, process_env)?;
    if let Some(p) = profile_raw {
        apply_env_files(&p.env_file, base, &mut overlay, process_env)?;
        apply_env(&p.env, &mut overlay, process_env)?;
    }
    let mut ordered_targets: Vec<&str> = targets_visited.iter().rev().copied().collect();
    ordered_targets.dedup();
    for t in &ordered_targets {
        let t = raw.targets[*t].full();
        apply_env_files(&t.env_file, base, &mut overlay, process_env)?;
        apply_env(&t.env, &mut overlay, process_env)?;
    }
    for (k, v) in &sel.overrides {
        overlay.insert(k.clone(), v.clone());
    }

    let ready_message = top_targets
        .iter()
        .chain(targets_visited.iter())
        .find_map(|t| raw.targets[*t].full().ready_message.clone())
        .map(|m| {
            interpolate(
                &m,
                &|k| overlay.get(k).or_else(|| process_env.get(k)).cloned(),
                Unknown::Empty,
            )
        })
        .transpose()
        .context("in ready_message")?;
    let description = match top_targets.as_slice() {
        [one] => raw.targets[*one].full().description.clone(),
        _ => None,
    };

    let settings = Settings {
        shell: raw
            .settings
            .shell
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| vec!["sh".into(), "-c".into()]),
        force_color: raw.settings.force_color.unwrap_or(true),
        port: raw.settings.port.unwrap_or(DEFAULT_PORT),
    };
    let default_stop = raw
        .settings
        .stop_timeout
        .map(|d| d.0)
        .unwrap_or(DEFAULT_STOP_TIMEOUT);

    // Full resolution of the included instances, re-indexed densely in config order.
    let new_id: Vec<Option<usize>> = {
        let mut next = 0;
        included
            .iter()
            .map(|&inc| {
                inc.then(|| {
                    next += 1;
                    next - 1
                })
            })
            .collect()
    };
    let mut tasks = Vec::new();
    for (i, inst) in instances.iter().enumerate() {
        let Some(id) = new_id[i] else { continue };
        let ctx = || format!("in task `{}`", inst.name);
        let spec = resolve_task(
            cfg,
            inst,
            id,
            &overlay,
            process_env,
            profile.as_deref(),
            default_stop,
        )
        .with_context(ctx)?;
        tasks.push(TaskSpec {
            deps: deps[i].iter().map(|&d| new_id[d].unwrap()).collect(),
            autostart: in_closure[i],
            retry: spec.retry.map(|mut r| {
                r.before = befores[i].map(|b| new_id[b].unwrap());
                r
            }),
            ..spec
        });
    }

    let dep_lists: Vec<Vec<usize>> = tasks.iter().map(|t| t.deps.clone()).collect();
    if let Some(cycle) = graph::find_cycle(&dep_lists) {
        let names: Vec<&str> = cycle.iter().map(|&i| tasks[i].name.as_str()).collect();
        bail!("dependency cycle: {}", names.join(" -> "));
    }
    let layer_of = graph::layers(&dep_lists);
    let mut layers = vec![Vec::new(); layer_of.iter().max().map_or(0, |m| m + 1)];
    for (i, &l) in layer_of.iter().enumerate() {
        tasks[i].layer = l;
        layers[l].push(i);
        for d in dep_lists[i].clone() {
            tasks[d].dependents.push(i);
        }
    }

    Ok(Plan {
        title,
        description,
        profile,
        ready_message,
        config_path: cfg.path.clone(),
        base_dir: cfg.base_dir.clone(),
        roots: roots.iter().map(|&r| new_id[r].unwrap()).collect(),
        tasks,
        layers,
        settings,
    })
}

fn select<'a>(
    cfg: &'a Config,
    name: &str,
    lookup: &dyn Fn(&str) -> Result<&'a Vec<usize>>,
    roots: &mut Vec<usize>,
    visited: &mut Vec<&'a str>,
    stack: &mut Vec<&'a str>,
) -> Result<()> {
    if let Some((key, target)) = cfg.raw.targets.get_key_value(name) {
        if stack.contains(&key.as_str()) {
            bail!("target `{name}` includes itself");
        }
        stack.push(key);
        for n in &target.full().tasks {
            select(cfg, n, lookup, roots, visited, stack)
                .with_context(|| format!("in target `{name}`"))?;
        }
        stack.pop();
        visited.push(key);
        Ok(())
    } else {
        let ids = lookup(name).map_err(|e| {
            if cfg.raw.targets.is_empty() {
                e
            } else {
                let mut t: Vec<&String> = cfg.raw.targets.keys().collect();
                t.sort();
                anyhow!(
                    "{e}; targets: {}",
                    t.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
                )
            }
        })?;
        roots.extend(ids);
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChoiceKind {
    Target,
    Group,
    Task,
}

/// Something `run` accepts by name, for the interactive picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub kind: ChoiceKind,
    pub name: String,
    pub detail: String,
}

/// Targets, then matrix groups, then individual tasks, each in config order.
pub fn choices(cfg: &Config) -> Result<Vec<Choice>> {
    let mut out: Vec<Choice> = cfg
        .raw
        .targets
        .iter()
        .map(|(name, t)| {
            let t = t.full();
            Choice {
                kind: ChoiceKind::Target,
                name: name.clone(),
                detail: t.description.clone().unwrap_or_else(|| t.tasks.join(", ")),
            }
        })
        .collect();
    let instances = expand_instances(cfg)?;
    for (key, raw) in &cfg.raw.tasks {
        if raw.matrix.is_none() {
            continue;
        }
        let members: Vec<&str> = instances
            .iter()
            .filter(|i| i.group == Some(key.as_str()))
            .map(|i| i.name.as_str())
            .collect();
        out.push(Choice {
            kind: ChoiceKind::Group,
            name: key.clone(),
            detail: raw
                .description
                .clone()
                .unwrap_or_else(|| members.join(", ")),
        });
    }
    out.extend(instances.iter().map(|i| {
        Choice {
            kind: ChoiceKind::Task,
            name: i.name.clone(),
            detail: i
                .raw
                .description
                .clone()
                .or_else(|| {
                    let cmd = i.raw.cmd.as_deref()?.trim();
                    let line = cmd.lines().next()?.trim();
                    interpolate(line, &|k| i.matrix.get(k).cloned(), Unknown::Keep).ok()
                })
                .unwrap_or_default(),
        }
    }));
    Ok(out)
}

pub(crate) fn expand_instances(cfg: &Config) -> Result<Vec<Instance<'_>>> {
    let mut out = Vec::new();
    for (key, raw) in &cfg.raw.tasks {
        let Some(matrix) = &raw.matrix else {
            if raw.name.is_some() {
                bail!("task `{key}`: `name` is only allowed together with `matrix`");
            }
            out.push(Instance {
                name: key.clone(),
                group: None,
                raw,
                matrix: IndexMap::new(),
            });
            continue;
        };
        let mut combos: Vec<IndexMap<String, String>> = vec![IndexMap::new()];
        for (var, values) in matrix {
            if values.is_empty() {
                bail!("task `{key}`: matrix `{var}` has no values");
            }
            combos = combos
                .into_iter()
                .flat_map(|c| {
                    values.iter().map(move |v| {
                        let mut c = c.clone();
                        c.insert(var.clone(), v.clone());
                        c
                    })
                })
                .collect();
        }
        for combo in combos {
            let name = match &raw.name {
                Some(template) => interpolate(template, &|k| combo.get(k).cloned(), Unknown::Empty)
                    .with_context(|| format!("task `{key}`.name"))?,
                None => {
                    let vals: Vec<&str> = combo.values().map(String::as_str).collect();
                    format!("{key}:{}", vals.join(":"))
                }
            };
            out.push(Instance {
                name,
                group: Some(key),
                raw,
                matrix: combo,
            });
        }
    }
    Ok(out)
}

fn resolve_task(
    cfg: &Config,
    inst: &Instance,
    id: usize,
    global: &IndexMap<String, String>,
    process_env: &HashMap<String, String>,
    profile: Option<&str>,
    default_stop: Duration,
) -> Result<TaskSpec> {
    let raw = inst.raw;
    let mut env = global.clone();
    let mut layered = process_env.clone();
    layered.extend(inst.matrix.iter().map(|(k, v)| (k.clone(), v.clone())));
    apply_env_files(&raw.env_file, &cfg.base_dir, &mut env, &layered)?;
    for (k, v) in &raw.env {
        let value = interpolate(
            v,
            &|n| lookup(n, &inst.matrix, &env, process_env),
            Unknown::Empty,
        )
        .with_context(|| format!("env {k}"))?;
        env.insert(k.clone(), value);
    }
    let vars = |n: &str| lookup(n, &inst.matrix, &env, process_env);
    let interp = |s: &str| interpolate(s, &vars, Unknown::Empty);

    let cwd = normalize(
        &cfg.base_dir
            .join(interp(raw.cwd.as_deref().unwrap_or("."))?),
    );
    let matrix_only = |s: &str| interpolate(s, &|k| inst.matrix.get(k).cloned(), Unknown::Keep);
    let cmd = matrix_only(raw.cmd.as_deref().unwrap_or(""))?;
    let ready_when = raw
        .ready_when
        .as_ref()
        .map(|p| -> Result<ProbeSpec> {
            let check = match (&p.tcp, &p.http, &p.cmd) {
                (Some(addr), None, None) => {
                    let addr = interp(addr)?;
                    Probe::Tcp(if addr.contains(':') {
                        addr
                    } else {
                        format!("127.0.0.1:{addr}")
                    })
                }
                (None, Some(url), None) => {
                    let url = interp(url)?;
                    if !url.starts_with("http://") {
                        bail!("ready_when.http must be an http:// URL, got {url:?}");
                    }
                    Probe::Http(url)
                }
                (None, None, Some(c)) => Probe::Cmd(matrix_only(c)?),
                _ => bail!("ready_when needs exactly one of `tcp`, `http` or `cmd`"),
            };
            Ok(ProbeSpec {
                check,
                interval: p.interval.map(|d| d.0).unwrap_or(DEFAULT_PROBE_INTERVAL),
            })
        })
        .transpose()?;
    if cmd.trim().is_empty() {
        if ready_when.is_none() {
            bail!("needs a `cmd` (or a `ready_when` check, for a task that only waits)");
        }
        if raw.kind == Kind::Service {
            bail!("a service needs a `cmd`");
        }
    }
    let regex = |what: &str, s: &Option<String>| -> Result<Option<Regex>> {
        s.as_deref()
            .map(|p| Regex::new(p).with_context(|| format!("invalid {what} regex {p:?}")))
            .transpose()
    };
    let globs = |list: &OneOrMany<String>| -> Result<Vec<String>> {
        list.0
            .iter()
            .map(|p| {
                Ok(normalize(&cwd.join(interp(p)?))
                    .to_string_lossy()
                    .into_owned())
            })
            .collect()
    };
    let watch = match &raw.watch {
        None => None,
        Some(crate::config::RawWatch::Paths(paths)) => Some(WatchSpec {
            paths: globs(paths)?,
            ignore: Vec::new(),
            debounce: DEFAULT_DEBOUNCE,
        }),
        Some(crate::config::RawWatch::Full {
            paths,
            ignore,
            debounce,
        }) => Some(WatchSpec {
            paths: globs(paths)?,
            ignore: globs(ignore)?,
            debounce: debounce.map(|d| d.0).unwrap_or(DEFAULT_DEBOUNCE),
        }),
    };
    if let Some(w) = &watch {
        for p in w.paths.iter().chain(&w.ignore) {
            globset::Glob::new(p).with_context(|| format!("invalid watch glob {p:?}"))?;
        }
    }
    let skip = match &raw.when {
        Some(when) => evaluate_when(when, &vars, &cwd, profile)?,
        None => None,
    };

    Ok(TaskSpec {
        id,
        name: inst.name.clone(),
        group: inst.group.map(str::to_string),
        description: raw.description.clone(),
        kind: raw.kind,
        cmd,
        cwd,
        env,
        deps: Vec::new(),
        dependents: Vec::new(),
        layer: 0,
        ready_re: regex("ready_on", &raw.ready_on)?,
        fail_re: regex("fail_on", &raw.fail_on)?,
        ready_on: raw.ready_on.clone(),
        fail_on: raw.fail_on.clone(),
        ready_when,
        ready_timeout: raw.ready_timeout.map(|d| d.0),
        restart: raw.restart,
        watch,
        skip,
        retry: raw.retry.as_ref().map(|r| RetrySpec {
            attempts: r.attempts,
            before: None,
            delay: r.delay.map(|d| d.0).unwrap_or(Duration::from_millis(500)),
        }),
        stop_timeout: raw.stop_timeout.map(|d| d.0).unwrap_or(default_stop),
        tty: raw.tty,
        autostart: true,
    })
}

fn lookup(
    name: &str,
    matrix: &IndexMap<String, String>,
    env: &IndexMap<String, String>,
    process_env: &HashMap<String, String>,
) -> Option<String> {
    matrix
        .get(name)
        .or_else(|| env.get(name))
        .or_else(|| process_env.get(name))
        .cloned()
}

/// Returns `Some(reason)` when the condition does not hold.
fn evaluate_when(
    when: &RawWhen,
    vars: &dyn Fn(&str) -> Option<String>,
    cwd: &Path,
    profile: Option<&str>,
) -> Result<Option<String>> {
    let set = |k: &str| vars(k).is_some_and(|v| !v.is_empty());
    for k in &when.env_set.0 {
        if !set(k) {
            return Ok(Some(format!("{k} is not set")));
        }
    }
    for k in &when.env_unset.0 {
        if set(k) {
            return Ok(Some(format!("{k} is set")));
        }
    }
    for (k, want) in &when.env {
        let got = vars(k).unwrap_or_default();
        if &got != want {
            return Ok(Some(format!("{k} is {got:?}, not {want:?}")));
        }
    }
    for f in &when.file_exists.0 {
        let path = cwd.join(interpolate(f, vars, Unknown::Empty)?);
        if !path.exists() {
            return Ok(Some(format!("{} does not exist", path.display())));
        }
    }
    if !when.profile.0.is_empty() && !profile.is_some_and(|p| when.profile.0.iter().any(|w| w == p))
    {
        return Ok(Some(format!(
            "profile is {}, not {}",
            profile.unwrap_or("(none)"),
            when.profile.0.join(" or ")
        )));
    }
    Ok(None)
}

fn apply_env_files(
    files: &OneOrMany<EnvFile>,
    base: &Path,
    overlay: &mut IndexMap<String, String>,
    process_env: &HashMap<String, String>,
) -> Result<()> {
    for f in &files.0 {
        let rel = interpolate(
            f.path(),
            &|k| overlay.get(k).or_else(|| process_env.get(k)).cloned(),
            Unknown::Empty,
        )?;
        let path = base.join(&rel);
        if path.is_file() {
            overlay.extend(dotenv::load(&path)?);
        } else if f.required() {
            bail!("env file {} not found", path.display());
        }
    }
    Ok(())
}

fn apply_env(
    env: &IndexMap<String, String>,
    overlay: &mut IndexMap<String, String>,
    process_env: &HashMap<String, String>,
) -> Result<()> {
    for (k, v) in env {
        let value = interpolate(
            v,
            &|n| overlay.get(n).or_else(|| process_env.get(n)).cloned(),
            Unknown::Empty,
        )
        .with_context(|| format!("env {k}"))?;
        overlay.insert(k.clone(), value);
    }
    Ok(())
}

/// Lexically resolves `.` and `..` without touching the filesystem.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn ms<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_u64(d.as_millis() as u64)
}

fn opt_ms<S: Serializer>(d: &Option<Duration>, s: S) -> Result<S::Ok, S::Error> {
    match d {
        Some(d) => ms(d, s),
        None => s.serialize_none(),
    }
}

impl Plan {
    pub fn task_by_name(&self, name: &str) -> Option<&TaskSpec> {
        self.tasks.iter().find(|t| t.name == name)
    }

    /// Task ids ordered by layer, then config order. This is the display order.
    pub fn display_order(&self) -> Vec<usize> {
        self.layers.iter().flatten().copied().collect()
    }

    /// All transitive dependents of `id`, in display order.
    pub fn dependents_of(&self, id: usize) -> Vec<usize> {
        let mut seen = vec![false; self.tasks.len()];
        let mut stack = self.tasks[id].dependents.clone();
        while let Some(n) = stack.pop() {
            if !std::mem::replace(&mut seen[n], true) {
                stack.extend(&self.tasks[n].dependents);
            }
        }
        self.display_order()
            .into_iter()
            .filter(|&n| seen[n])
            .collect()
    }
}
