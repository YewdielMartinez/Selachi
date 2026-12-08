use std::path::{Path, PathBuf};

use crate::mcp::runs::{self, Spec, Started};
use crate::mcp::CallState;
use crate::output::{RunResult, RunStatus};
use crate::policy::Permission;
use crate::registry::Registry;
use crate::run::Harness;

use super::RoleRunner;

// ---------------------------------------------------------------------------
// The real runner
// ---------------------------------------------------------------------------

/// Runs roles as `selachi-agent run` child processes (one per role: each gets the environment of its
/// own run, so it cannot escalate when it delegates in turn).
pub struct ProcessRunner {
    data_dir: PathBuf,
    caller: crate::policy::Caller,
    config: crate::policy::DelegationConfig,
    registry: Registry,
}

impl ProcessRunner {
    pub fn new(h: &Harness) -> ProcessRunner {
        ProcessRunner {
            data_dir: h.data_dir().to_path_buf(),
            caller: h.caller().clone(),
            config: h.config().clone(),
            registry: h.registry().clone(),
        }
    }

    fn harness(&self) -> Result<Harness, String> {
        let b = Harness::builder()
            .data_dir(self.data_dir.clone())
            .caller(self.caller.clone());
        crate::fake::apply_env(b)?.build()
    }
}

impl RoleRunner for ProcessRunner {
    fn run(&self, spec: &Spec, state: &CallState, on_run_id: &dyn Fn(&str)) -> RunResult {
        match runs::start_with(spec, state, &self.registry, on_run_id) {
            Ok(Started::Finished(r)) => *r,
            Ok(Started::Background { run_id }) => RunResult {
                run_id: Some(run_id),
                ..RunResult::empty(RunStatus::Running)
            },
            Err(e) => RunResult {
                summary: e.clone(),
                reason: Some(e),
                ..RunResult::empty(RunStatus::Error)
            },
        }
    }

    fn diff(&self, run_id: &str) -> Result<String, String> {
        self.harness()?.diff(run_id)
    }

    fn touched_files(&self, cwd: &Path) -> Option<Vec<String>> {
        let repo = git_svc::Repo::discover(cwd).ok()??;
        let st = repo.status().ok()?;
        let mut files: Vec<String> = Vec::new();
        let mut add = |p: &Path| {
            let s = p.to_string_lossy().replace('\\', "/");
            if !files.contains(&s) {
                files.push(s);
            }
        };
        for c in st.staged.iter().chain(st.unstaged.iter()) {
            add(&c.path);
        }
        for p in st.untracked.iter().chain(st.conflicted.iter()) {
            add(p);
        }
        Some(files)
    }

    fn registry(&self) -> &Registry {
        &self.registry
    }

    fn caller_cap(&self) -> Permission {
        self.caller
            .permission
            .min(self.config.max_permission.min(Permission::AcceptEdits))
    }

    fn max_concurrent(&self) -> usize {
        self.config.slots()
    }

    fn profile_permission(&self, cwd: &Path, profile: &str) -> Option<Permission> {
        let h = self.harness().ok()?;
        h.library(Some(cwd))
            .find(profile)
            .ok()
            .and_then(|p| p.permission)
    }
}
