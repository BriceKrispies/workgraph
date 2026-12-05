//! Check selection: which enabled configurations apply to a task (by scope), which checks they
//! carry, and which of those a tier keeps. Port of `applicable_configs`, `applicable_checks`,
//! `checks_for_tier` and `parse_tier` in `verification/configs.py`.

use std::collections::BTreeMap;

use wg_model::entity::VerificationConfig;
use wg_types::{Id, WgError};

use crate::config::{CheckSpec, CheckTier};

/// The facts about a task that decide which scopes apply to it. The shell reads them from the
/// slice; the core does no lookups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskScope {
    pub workspace_id: Id,
    pub task_id: Id,
    pub project_ids: Vec<Id>,
    pub repository_ids: Vec<Id>,
}

/// One check together with the configuration it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct ApplicableCheck {
    pub config_id: Id,
    pub config_name: String,
    pub scope_type: String,
    pub scope_id: Id,
    pub spec: CheckSpec,
}

/// Whether a configuration's scope covers the task: the workspace, the task itself, one of its
/// projects, or one of its repositories.
fn in_scope(config: &VerificationConfig, scope: &TaskScope) -> bool {
    match config.scope_type.as_str() {
        "workspace" => config.scope_id == scope.workspace_id,
        "task" => config.scope_id == scope.task_id,
        "project" => scope.project_ids.contains(&config.scope_id),
        "repository" => scope.repository_ids.contains(&config.scope_id),
        _ => false,
    }
}

/// The scope a stack's verification selects checks with: the parent task's projects and
/// repositories, plus the stack's own repositories. The stack's repositories count even when the
/// parent task is linked to none, so a repository-scoped check applies to the stack that verifies
/// that repository (WG-6230 selected no check for nyn before this).
pub fn stack_scope(
    workspace_id: Id,
    parent_task_id: Id,
    project_ids: Vec<Id>,
    parent_repository_ids: &[Id],
    stack_repository_ids: &[Id],
) -> TaskScope {
    let mut repository_ids: Vec<Id> = parent_repository_ids
        .iter()
        .chain(stack_repository_ids)
        .copied()
        .collect();
    repository_ids.sort();
    repository_ids.dedup();
    TaskScope {
        workspace_id,
        task_id: parent_task_id,
        project_ids,
        repository_ids,
    }
}

/// Whether the enabled configurations give a repository a full check, by the selection a stack of
/// only that repository makes (see [`stack_scope`]). A check covers the repository when it has no
/// repository of its own or names the repository by name or id. The doctor reports a repository
/// as covered exactly when this holds.
pub fn repository_has_full_check(
    configs: &[VerificationConfig],
    workspace_id: Id,
    repository_id: Id,
    repository_name: &str,
) -> Result<bool, WgError> {
    let scope = stack_scope(workspace_id, Id::nil(), Vec::new(), &[], &[repository_id]);
    let repository_text = repository_id.to_string();
    Ok(applicable_checks(configs, &scope)?.iter().any(|check| {
        check.spec.tier == CheckTier::Full
            && check
                .spec
                .repository
                .as_ref()
                .is_none_or(|wanted| wanted == repository_name || *wanted == repository_text)
    }))
}

/// The enabled configurations of the task's workspace whose scope covers the task, ordered by
/// scope type and then name (the order the Python query returns).
pub fn applicable_configs<'a>(
    configs: &'a [VerificationConfig],
    scope: &TaskScope,
) -> Vec<&'a VerificationConfig> {
    configs
        .iter()
        .filter(|config| {
            config.workspace_id == scope.workspace_id && config.enabled && in_scope(config, scope)
        })
        .map(|config| {
            (
                (config.scope_type.clone(), config.name.clone(), config.id),
                config,
            )
        })
        .collect::<BTreeMap<_, _>>()
        .into_values()
        .collect()
}

/// Every check of every applicable configuration, in configuration order then check order. A
/// repository-scoped check without its own `repository` runs in that repository.
pub fn applicable_checks(
    configs: &[VerificationConfig],
    scope: &TaskScope,
) -> Result<Vec<ApplicableCheck>, WgError> {
    applicable_configs(configs, scope)
        .into_iter()
        .flat_map(|config| {
            config
                .checks
                .iter()
                .map(move |raw| applicable_check(config, raw))
        })
        .collect()
}

/// One stored check of a configuration, validated and placed in its scope.
fn applicable_check(
    config: &VerificationConfig,
    raw: &wg_model::entity::JsonObject,
) -> Result<ApplicableCheck, WgError> {
    let spec = CheckSpec::from_json(raw)?;
    let repository = match spec.repository {
        None if config.scope_type == "repository" => Some(config.scope_id.to_string()),
        other => other,
    };
    Ok(ApplicableCheck {
        config_id: config.id,
        config_name: config.name.clone(),
        scope_type: config.scope_type.clone(),
        scope_id: config.scope_id,
        spec: CheckSpec { repository, ..spec },
    })
}

/// The checks of one tier, in order; `None` keeps every check.
pub fn checks_for_tier(
    checks: &[ApplicableCheck],
    tier: Option<CheckTier>,
) -> Vec<&ApplicableCheck> {
    checks
        .iter()
        .filter(|check| tier.is_none_or(|wanted| check.spec.tier == wanted))
        .collect()
}

/// Validates a tier from a CLI, API or job boundary; `None` selects every tier.
pub fn parse_tier(value: Option<&str>) -> Result<Option<CheckTier>, WgError> {
    match value {
        None => Ok(None),
        Some(text) => CheckTier::parse(text).map(Some).ok_or_else(|| {
            WgError::validation(format!(
                "unknown check tier '{text}'; expected one of: fast, full"
            ))
        }),
    }
}
