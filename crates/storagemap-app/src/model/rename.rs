//! The bulk rename dialog: a find/replace rule and its preview.

use std::path::PathBuf;

use storagemap_core::operations::{self, PlannedRename, RenameProblem, RenameRule};

pub struct RenameDialog {
    pub rule: RenameRule,
    /// The rule the preview was computed for.
    previewed: Option<RenameRule>,
    paths: Vec<PathBuf>,
    plan: Vec<PlannedRename>,
}

impl RenameDialog {
    pub fn new(paths: Vec<PathBuf>) -> Self {
        RenameDialog {
            rule: RenameRule::default(),
            previewed: None,
            paths,
            plan: Vec::new(),
        }
    }

    /// The plan for the current rule, computed again only when it changed.
    pub fn plan(&mut self) -> &[PlannedRename] {
        if self.previewed.as_ref() != Some(&self.rule) {
            self.plan = operations::plan_renames(&self.paths, &self.rule);
            self.previewed = Some(self.rule.clone());
        }
        &self.plan
    }

    /// The renames that can go ahead.
    pub fn runnable(&mut self) -> Vec<PlannedRename> {
        self.plan()
            .iter()
            .filter(|p| p.problem.is_none())
            .cloned()
            .collect()
    }
}

pub fn problem_id(problem: RenameProblem) -> &'static str {
    match problem {
        RenameProblem::Unchanged => "rename-unchanged",
        RenameProblem::Invalid => "rename-invalid",
        RenameProblem::Exists => "rename-exists",
        RenameProblem::Duplicate => "rename-duplicate",
    }
}
