//! Reading, validating, saving and applying the config file for the editor.

use super::AppState;
use crate::engine::ReloadSummary;
use crate::plan::{Plan, Selection};
use crate::validate::{Problem, resolve_problem, validate_text};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

pub const TEMPLATE: &str = include_str!("assets/template.yaml");

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/config/validate", post(validate))
        .route("/api/reload", post(reload))
}

/// Identifies a version of the file's contents; `"absent"` when there is no file yet.
pub fn version_of(text: Option<&str>) -> String {
    match text {
        None => "absent".into(),
        Some(t) => {
            let mut h = std::hash::DefaultHasher::new();
            t.hash(&mut h);
            format!("{:016x}", h.finish())
        }
    }
}

fn read_current(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn io_error(e: std::io::Error, path: &Path) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": format!("{}: {e}", path.display()) })),
    )
        .into_response()
}

#[derive(Serialize)]
struct ConfigFile {
    path: String,
    exists: bool,
    text: String,
    version: String,
    /// A run is attached, so saved changes can be applied to it.
    live: bool,
    /// The targets/tasks the run was started with (empty: `default`).
    selection: Vec<String>,
    profile: Option<String>,
}

async fn get_config(State(state): State<AppState>) -> Response {
    let path = &state.source.path;
    let current = match read_current(path) {
        Ok(c) => c,
        Err(e) => return io_error(e, path),
    };
    Json(ConfigFile {
        path: path.display().to_string(),
        exists: current.is_some(),
        version: version_of(current.as_deref()),
        text: current.unwrap_or_else(|| TEMPLATE.to_string()),
        live: state.engine.is_some(),
        selection: state.source.selection.names.clone(),
        profile: state.source.selection.profile.clone(),
    })
    .into_response()
}

#[derive(Deserialize)]
struct ValidateRequest {
    text: String,
    /// Target (or task) to resolve for the preview; defaults to the run's selection.
    target: Option<String>,
    profile: Option<String>,
}

#[derive(Serialize)]
struct ValidateResponse {
    ok: bool,
    errors: Vec<Problem>,
    targets: Vec<String>,
    profiles: Vec<String>,
    /// Number of tasks once matrices are expanded.
    tasks: Option<usize>,
    /// The resolved preview selection, for the graph.
    plan: Option<Plan>,
}

async fn validate(State(state): State<AppState>, Json(req): Json<ValidateRequest>) -> Response {
    let source = state.source.clone();
    let res = tokio::task::spawn_blocking(move || {
        let v = validate_text(&req.text, &source.path);
        let mut errors = v.problems;
        let ok = errors.is_empty();
        let mut res = ValidateResponse {
            ok,
            errors: Vec::new(),
            targets: Vec::new(),
            profiles: Vec::new(),
            tasks: v.all.as_ref().map(|p| p.tasks.len()),
            plan: None,
        };
        if let Some(cfg) = &v.config {
            res.targets = cfg.raw.targets.keys().cloned().collect();
            res.profiles = cfg.raw.profiles.keys().cloned().collect();
            let names = match req.target.filter(|t| !t.is_empty()) {
                Some(t) => vec![t],
                None => source.selection.names.clone(),
            };
            let profile = req
                .profile
                .filter(|p| !p.is_empty())
                .or_else(|| source.selection.profile.clone());
            let sel = Selection {
                all: names.is_empty() && !cfg.raw.targets.contains_key("default"),
                names,
                profile,
                overrides: source.selection.overrides.clone(),
            };
            match resolve_problem(cfg, &sel) {
                Ok(plan) => res.plan = Some(plan),
                Err(p) => {
                    if !errors.iter().any(|e| e.message == p.message) {
                        res.ok = false;
                        errors.push(p);
                    }
                }
            }
        }
        res.errors = errors;
        res
    })
    .await;
    match res {
        Ok(res) => Json(res).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct SaveRequest {
    text: String,
    /// The version the edit started from; a mismatch means the file changed underneath.
    base_version: String,
    #[serde(default)]
    apply: bool,
    /// Save even though the config has problems (never applied).
    #[serde(default)]
    force: bool,
}

#[derive(Serialize)]
struct SaveResponse {
    version: String,
    applied: Option<ReloadSummary>,
    apply_error: Option<String>,
}

async fn put_config(State(state): State<AppState>, Json(req): Json<SaveRequest>) -> Response {
    let _guard = state.save_lock.lock().await;
    let path = &state.source.path;
    let current = match read_current(path) {
        Ok(c) => c,
        Err(e) => return io_error(e, path),
    };
    let version = version_of(current.as_deref());
    if version != req.base_version {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "the file changed on disk since it was loaded",
                "exists": current.is_some(),
                "text": current.unwrap_or_default(),
                "version": version,
            })),
        )
            .into_response();
    }
    let problems = validate_text(&req.text, path).problems;
    if !problems.is_empty() && !req.force {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "the config has problems", "errors": problems })),
        )
            .into_response();
    }
    if let Err(e) = write_atomic(path, &req.text) {
        return io_error(e, path);
    }
    let mut res = SaveResponse {
        version: version_of(Some(&req.text)),
        applied: None,
        apply_error: None,
    };
    if let (true, true, Some(engine)) = (req.apply, problems.is_empty(), &state.engine) {
        let applied = match state.source.resolve_text(&req.text) {
            Ok(plan) => engine.reload(plan).await,
            Err(e) => Err(e),
        };
        match applied {
            Ok(summary) => res.applied = Some(summary),
            Err(e) => res.apply_error = Some(format!("{e:#}")),
        }
    }
    Json(res).into_response()
}

async fn reload(State(state): State<AppState>) -> Response {
    let Some(engine) = &state.engine else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match state.source.reload(engine).await {
        Ok(summary) => Json(summary).into_response(),
        Err(e) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": format!("{e:#}") })),
        )
            .into_response(),
    }
}

/// Writes via a temp file and rename so a crash can't leave a half-written config. Keeps the
/// original's permissions and writes through symlinks.
pub fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let dir = target.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "procgraph.yaml".into());
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let original = std::fs::metadata(&target).ok().map(|m| m.permissions());
    match std::fs::remove_file(&tmp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let result = (|| {
        // `create_new` won't follow a link planted at the temp path, and starting from the
        // original's mode means a private config is never briefly readable by others.
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(original.as_ref().map_or(0o666, |p| p.mode()))
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        // The umask may have narrowed the mode above.
        if let Some(perms) = original {
            std::fs::set_permissions(&tmp, perms)?;
        }
        std::fs::rename(&tmp, &target)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_atomic_ignores_a_planted_temp_link_and_keeps_the_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("procgraph.yaml");
        let victim = dir.path().join("victim");
        std::fs::write(&path, "old").unwrap();
        std::fs::write(&victim, "untouched").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let tmp = dir
            .path()
            .join(format!(".procgraph.yaml.{}.tmp", std::process::id()));
        std::os::unix::fs::symlink(&victim, &tmp).unwrap();

        write_atomic(&path, "new").unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "untouched");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(!tmp.exists() && std::fs::symlink_metadata(&tmp).is_err());
    }
}
