//! The YAML schema, exactly as written by users. [`crate::plan`] turns it into a runnable plan.

use anyhow::{Context, Result, bail};
use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const FILE_NAMES: &[&str] = &["procgraph.yaml", "procgraph.yml"];

#[derive(Debug)]
pub struct Config {
    pub path: PathBuf,
    pub base_dir: PathBuf,
    pub raw: RawConfig,
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let path = std::fs::canonicalize(path)?;
        let base_dir = path.parent().unwrap().to_path_buf();
        Self::from_str(&text, path, base_dir)
    }

    pub fn from_str(text: &str, path: PathBuf, base_dir: PathBuf) -> Result<Config> {
        let parsing = || format!("parsing {}", path.display());
        // Deserializing into maps keeps the last of duplicate keys; `Value` rejects them.
        yaml_serde::from_str::<yaml_serde::Value>(text).with_context(parsing)?;
        let raw: RawConfig = yaml_serde::from_str(text).with_context(parsing)?;
        if let Some(v) = raw.version
            && v != 1
        {
            bail!("unsupported config version {v} (expected 1)");
        }
        Ok(Config {
            path,
            base_dir,
            raw,
        })
    }

    /// Finds `procgraph.yaml` in `start` or the nearest ancestor that has one.
    pub fn discover(start: &Path) -> Result<PathBuf> {
        for dir in start.ancestors() {
            for name in FILE_NAMES {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
        bail!(
            "no {} found in {} or any parent directory (use -c to point at one)",
            FILE_NAMES[0],
            start.display()
        )
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RawConfig {
    pub version: Option<u32>,
    #[serde(default)]
    pub settings: RawSettings,
    #[serde(default, deserialize_with = "env_map")]
    pub env: IndexMap<String, String>,
    #[serde(default)]
    pub env_file: OneOrMany<EnvFile>,
    #[serde(default)]
    pub profiles: IndexMap<String, RawProfile>,
    pub tasks: IndexMap<String, RawTask>,
    #[serde(default)]
    pub targets: IndexMap<String, RawTarget>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RawSettings {
    /// Command prefix used to run `cmd`, e.g. `[bash, -lc]`.
    pub shell: Option<Vec<String>>,
    /// Sets FORCE_COLOR / CLICOLOR_FORCE for children (whose output is piped). Default: true.
    pub force_color: Option<bool>,
    pub stop_timeout: Option<DurationSpec>,
    pub port: Option<u16>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RawProfile {
    pub description: Option<String>,
    #[serde(default, deserialize_with = "env_map")]
    pub env: IndexMap<String, String>,
    #[serde(default)]
    pub env_file: OneOrMany<EnvFile>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum RawTarget {
    List(Vec<String>),
    Full(RawTargetFull),
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RawTargetFull {
    pub description: Option<String>,
    /// Tasks, task groups or other targets. Their dependencies are pulled in automatically.
    pub tasks: Vec<String>,
    pub profile: Option<String>,
    #[serde(default, deserialize_with = "env_map")]
    pub env: IndexMap<String, String>,
    #[serde(default)]
    pub env_file: OneOrMany<EnvFile>,
    pub ready_message: Option<String>,
}

impl RawTarget {
    pub fn full(&self) -> std::borrow::Cow<'_, RawTargetFull> {
        match self {
            RawTarget::Full(f) => std::borrow::Cow::Borrowed(f),
            RawTarget::List(tasks) => std::borrow::Cow::Owned(RawTargetFull {
                tasks: tasks.clone(),
                ..Default::default()
            }),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawTask {
    /// Optional only for wait-only tasks that just have `ready_when`.
    pub cmd: Option<String>,
    pub description: Option<String>,
    /// Name template for matrix instances, e.g. `build:${pkg}`.
    pub name: Option<String>,
    pub cwd: Option<String>,
    #[serde(default, deserialize_with = "env_map")]
    pub env: IndexMap<String, String>,
    #[serde(default)]
    pub env_file: OneOrMany<EnvFile>,
    #[serde(default)]
    pub kind: Kind,
    #[serde(default)]
    pub depends_on: OneOrMany<String>,
    pub ready_on: Option<String>,
    pub ready_when: Option<RawProbe>,
    pub fail_on: Option<String>,
    pub ready_timeout: Option<DurationSpec>,
    #[serde(default)]
    pub restart: RestartPolicy,
    pub watch: Option<RawWatch>,
    pub when: Option<RawWhen>,
    pub retry: Option<RawRetry>,
    pub matrix: Option<IndexMap<String, Vec<String>>>,
    pub stop_timeout: Option<DurationSpec>,
    /// Run in a pseudo-terminal, for programs that behave differently when not on a terminal.
    #[serde(default)]
    pub tty: bool,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Runs to completion; satisfied when it exits 0.
    #[default]
    Oneshot,
    /// Long-lived; satisfied once `ready_on` matches (or as soon as it spawns, without one).
    Service,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RestartPolicy {
    #[default]
    Never,
    OnFailure,
    Always,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum RawWatch {
    Paths(OneOrMany<String>),
    Full {
        paths: OneOrMany<String>,
        #[serde(default)]
        ignore: OneOrMany<String>,
        debounce: Option<DurationSpec>,
    },
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RawWhen {
    #[serde(default)]
    pub env_set: OneOrMany<String>,
    #[serde(default)]
    pub env_unset: OneOrMany<String>,
    #[serde(default, deserialize_with = "env_map")]
    pub env: IndexMap<String, String>,
    #[serde(default)]
    pub file_exists: OneOrMany<String>,
    #[serde(default)]
    pub profile: OneOrMany<String>,
}

/// A readiness check that procgraph polls, for things that don't announce readiness in their
/// output (a database port, a health endpoint).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawProbe {
    /// `host:port`, or just `port` for 127.0.0.1.
    #[serde(default, deserialize_with = "port_or_string")]
    pub tcp: Option<String>,
    /// An `http://` URL that must answer with a 2xx or 3xx status.
    pub http: Option<String>,
    /// A shell command that must exit 0.
    pub cmd: Option<String>,
    /// Time between attempts (default 500ms).
    pub interval: Option<DurationSpec>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawRetry {
    #[serde(default = "one")]
    pub attempts: u32,
    /// A task to run (successfully) before each retry, e.g. recreating a database.
    pub before: Option<String>,
    pub delay: Option<DurationSpec>,
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum EnvFile {
    Path(String),
    Full {
        path: String,
        #[serde(default = "yes")]
        required: bool,
    },
}

fn yes() -> bool {
    true
}

impl EnvFile {
    pub fn path(&self) -> &str {
        match self {
            EnvFile::Path(p) | EnvFile::Full { path: p, .. } => p,
        }
    }
    pub fn required(&self) -> bool {
        match self {
            EnvFile::Path(_) => true,
            EnvFile::Full { required, .. } => *required,
        }
    }
}

/// Accepts either a single value or a list.
#[derive(Debug, Clone)]
pub struct OneOrMany<T>(pub Vec<T>);

impl<T> Default for OneOrMany<T> {
    fn default() -> Self {
        OneOrMany(Vec::new())
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for OneOrMany<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Inner<T> {
            Many(Vec<T>),
            One(T),
        }
        Ok(match Inner::deserialize(d)? {
            Inner::Many(v) => OneOrMany(v),
            Inner::One(v) => OneOrMany(vec![v]),
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DurationSpec(pub Duration);

impl<'de> Deserialize<'de> for DurationSpec {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Inner {
            Millis(u64),
            Text(String),
        }
        match Inner::deserialize(d)? {
            Inner::Millis(ms) => Ok(DurationSpec(Duration::from_millis(ms))),
            Inner::Text(s) => parse_duration(&s)
                .map(DurationSpec)
                .map_err(serde::de::Error::custom),
        }
    }
}

/// `250ms`, `5s`, `1.5s`, `2m`, `1h`, or a bare number of milliseconds.
pub fn parse_duration(s: &str) -> Result<Duration> {
    let s = s.trim();
    let split = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let n: f64 = num
        .parse()
        .with_context(|| format!("invalid duration {s:?}"))?;
    let secs = match unit.trim() {
        "ms" | "" => n / 1000.0,
        "s" => n,
        "m" => n * 60.0,
        "h" => n * 3600.0,
        other => bail!("invalid duration unit {other:?} in {s:?} (use ms, s, m or h)"),
    };
    Ok(Duration::from_secs_f64(secs))
}

/// Env maps may contain numbers and booleans (`PORT: 3000`, `DEBUG: true`); keep them as strings.
fn env_map<'de, D: Deserializer<'de>>(d: D) -> Result<IndexMap<String, String>, D::Error> {
    let raw = IndexMap::<String, yaml_serde::Value>::deserialize(d)?;
    raw.into_iter()
        .map(|(k, v)| {
            let s = match v {
                yaml_serde::Value::String(s) => s,
                yaml_serde::Value::Number(n) => n.to_string(),
                yaml_serde::Value::Bool(b) => b.to_string(),
                yaml_serde::Value::Null => String::new(),
                _ => {
                    return Err(serde::de::Error::custom(format!(
                        "env var {k} must be a string, number or boolean"
                    )));
                }
            };
            Ok((k, s))
        })
        .collect()
}

/// Lets `tcp: 3306` be written as a number.
fn port_or_string<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    match Option::<yaml_serde::Value>::deserialize(d)? {
        None | Some(yaml_serde::Value::Null) => Ok(None),
        Some(yaml_serde::Value::String(s)) => Ok(Some(s)),
        Some(yaml_serde::Value::Number(n)) => Ok(Some(n.to_string())),
        Some(_) => Err(serde::de::Error::custom(
            "ready_when.tcp must be a port or host:port",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("250ms").unwrap(), Duration::from_millis(250));
        assert_eq!(parse_duration("1.5s").unwrap(), Duration::from_millis(1500));
        assert_eq!(parse_duration("2m").unwrap(), Duration::from_secs(120));
        assert_eq!(parse_duration("40").unwrap(), Duration::from_millis(40));
        assert!(parse_duration("5 days").is_err());
    }

    #[test]
    fn parses_shorthands() {
        let cfg = Config::from_str(
            r#"
env: { PORT: 3000, DEBUG: true }
tasks:
  a: { cmd: "true", depends_on: b, watch: "src/**" }
  b: { cmd: "true", kind: service, restart: on-failure, ready_timeout: 2s }
targets:
  quick: [a]
"#,
            "x.yaml".into(),
            ".".into(),
        )
        .unwrap();
        assert_eq!(cfg.raw.env["PORT"], "3000");
        assert_eq!(cfg.raw.env["DEBUG"], "true");
        assert_eq!(cfg.raw.tasks["a"].depends_on.0, vec!["b"]);
        assert!(matches!(cfg.raw.tasks["a"].watch, Some(RawWatch::Paths(_))));
        assert_eq!(cfg.raw.tasks["b"].restart, RestartPolicy::OnFailure);
        assert_eq!(cfg.raw.targets["quick"].full().tasks, vec!["a"]);
    }

    #[test]
    fn rejects_unknown_fields() {
        let err = Config::from_str(
            "tasks:\n  a: { cmd: x, dependson: [b] }\n",
            "x.yaml".into(),
            ".".into(),
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("dependson"), "{err:#}");
    }
}
