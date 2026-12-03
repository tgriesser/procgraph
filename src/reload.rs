//! Where a run's config came from, so it can be re-read and applied to the running engine.

use crate::config::Config;
use crate::engine::{Engine, ReloadSummary};
use crate::plan::{self, Plan, Selection};
use anyhow::Result;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct ConfigSource {
    pub path: PathBuf,
    /// The selection the run was started with; reloads resolve the new config the same way.
    pub selection: Selection,
}

impl ConfigSource {
    pub fn resolve_text(&self, text: &str) -> Result<Plan> {
        let base = self.path.parent().unwrap_or(&self.path).to_path_buf();
        let cfg = Config::from_str(text, self.path.clone(), base)?;
        plan::resolve(&cfg, &self.selection)
    }

    pub async fn reload(&self, engine: &Engine) -> Result<ReloadSummary> {
        let plan = plan::resolve(&Config::load(&self.path)?, &self.selection)?;
        engine.reload(plan).await
    }
}
