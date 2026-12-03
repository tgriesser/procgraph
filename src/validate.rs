//! Whole-config checks shared by `procgraph validate` and the editor.

use crate::config::Config;
use crate::plan::{self, Plan, Selection, expand_instances};
use regex::Regex;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Problem {
    pub message: String,
    /// Which selection hit it, e.g. "target `dev`" or "profile `ci`".
    pub scope: Option<String>,
    /// The task key (as written in the YAML) the problem is about.
    pub task: Option<String>,
    /// 1-based position, when known (YAML syntax and schema errors).
    pub line: Option<usize>,
    pub column: Option<usize>,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(s) = &self.scope {
            write!(f, "{s}: ")?;
        }
        f.write_str(&self.message)
    }
}

pub struct Validation {
    pub config: Option<Config>,
    /// Every task in the config, when it resolves.
    pub all: Option<Plan>,
    pub problems: Vec<Problem>,
}

/// Parses `text` and checks every task, profile and target.
pub fn validate_text(text: &str, path: &Path) -> Validation {
    let base = path.parent().unwrap_or(path).to_path_buf();
    match Config::from_str(text, path.to_path_buf(), base) {
        Ok(cfg) => {
            let (all, problems) = validate_config(&cfg);
            Validation {
                config: Some(cfg),
                all,
                problems,
            }
        }
        Err(e) => Validation {
            config: None,
            all: None,
            problems: vec![parse_problem(&e)],
        },
    }
}

pub fn validate_config(cfg: &Config) -> (Option<Plan>, Vec<Problem>) {
    let keys = instance_keys(cfg);
    let all = Selection {
        all: true,
        ..Default::default()
    };
    let plan = match plan::resolve(cfg, &all) {
        Ok(p) => p,
        Err(e) => return (None, vec![problem(&keys, None, &e)]),
    };
    let mut problems = Vec::new();
    let mut seen = HashSet::new();
    let mut check = |scope: String, sel: Selection| {
        if let Err(e) = plan::resolve(cfg, &sel) {
            let p = problem(&keys, Some(scope), &e);
            if seen.insert(p.message.clone()) {
                problems.push(p);
            }
        }
    };
    for profile in cfg.raw.profiles.keys() {
        let sel = Selection {
            profile: Some(profile.clone()),
            ..all.clone()
        };
        check(format!("profile `{profile}`"), sel);
    }
    for target in cfg.raw.targets.keys() {
        let sel = Selection {
            names: vec![target.clone()],
            ..Default::default()
        };
        check(format!("target `{target}`"), sel);
    }
    (Some(plan), problems)
}

/// Resolves a selection for display, reporting failure as a problem.
pub fn resolve_problem(cfg: &Config, sel: &Selection) -> Result<Plan, Problem> {
    plan::resolve(cfg, sel).map_err(|e| problem(&instance_keys(cfg), None, &e))
}

pub fn parse_problem(e: &anyhow::Error) -> Problem {
    let loc = e
        .chain()
        .find_map(|c| c.downcast_ref::<yaml_serde::Error>())
        .and_then(|y| y.location());
    static AT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r" at line \d+ column \d+$").unwrap());
    // The outer context only repeats the file name, and the position is reported separately.
    let message = match e.chain().nth(1) {
        Some(inner) if e.to_string().starts_with("parsing ") => inner.to_string(),
        _ => format!("{e:#}"),
    };
    let message = match loc {
        Some(_) => AT.replace(&message, "").into_owned(),
        None => message,
    };
    Problem {
        message,
        scope: None,
        task: None,
        line: loc.as_ref().map(|l| l.line()),
        column: loc.as_ref().map(|l| l.column()),
    }
}

fn problem(keys: &HashMap<String, String>, scope: Option<String>, e: &anyhow::Error) -> Problem {
    static TASK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:in task |in |task )`([^`]+)`").unwrap());
    let message = format!("{e:#}");
    let task = TASK
        .captures(&message)
        .map(|c| c[1].to_string())
        .map(|name| keys.get(&name).cloned().unwrap_or(name));
    Problem {
        message,
        scope,
        task,
        line: None,
        column: None,
    }
}

/// Instance name -> the task key that produced it (they differ for `matrix` tasks).
fn instance_keys(cfg: &Config) -> HashMap<String, String> {
    expand_instances(cfg)
        .map(|insts| {
            insts
                .into_iter()
                .filter_map(|i| i.group.map(|g| (i.name, g.to_string())))
                .collect()
        })
        .unwrap_or_default()
}
