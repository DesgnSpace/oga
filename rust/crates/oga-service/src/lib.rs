//! Task dispatch, lifecycle orchestration, and task actions.

use oga_domain::{Profile, Task, TaskAttempt, TaskScope, TaskState};
use oga_store::{Store, StoreError};
use serde::Serialize;
use thiserror::Error;

mod acp_question;
mod acp_run;
pub mod archive;
pub mod authorization;
pub mod cancel;
pub mod complete;
pub mod deliveries;
pub mod dependencies;
pub mod dispatch;
pub mod edit;
pub mod follow_ups;
pub mod handoff;
pub mod handoff_brief;
pub mod holds;
pub mod lifecycle;
pub mod memory;
pub mod prompt;
pub mod reconcile;
pub mod reply;
pub mod resume;
pub mod schedule;
mod shell_scope;
pub mod steer;
pub mod transport;
pub mod waiting;

const MAX_ATTEMPTS: usize = 10;

/// Errors returned when a task action cannot be applied to the current row.
#[derive(Debug, Error)]
pub enum ContinuationError {
    #[error("task action refused: {0}")]
    Refusal(String),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Worktree(#[from] oga_worktree::WorktreeError),
    #[error(transparent)]
    Provider(#[from] oga_providers::ProviderError),
}

impl From<holds::HoldError> for ContinuationError {
    fn from(error: holds::HoldError) -> Self {
        match error {
            holds::HoldError::Store(error) => Self::Store(error),
        }
    }
}

impl ContinuationError {
    pub fn message(&self) -> String {
        match self {
            Self::Refusal(reason) => format!("Error: {reason}"),
            _ => format!("Error: {self}"),
        }
    }
}

pub(crate) fn require_task(store: &Store, task_id: &str) -> Result<Task, ContinuationError> {
    lifecycle::load_task(store, task_id)?
        .ok_or_else(|| ContinuationError::Refusal(format!("unknown task: {task_id}")))
}

pub(crate) fn require_profile(
    store: &Store,
    profile_id: &str,
) -> Result<Profile, ContinuationError> {
    store
        .repositories()
        .profiles()
        .get(profile_id)?
        .ok_or_else(|| ContinuationError::Refusal(format!("unknown profile: {profile_id}")))
}

pub(crate) fn require_existing_worktree(task: &Task) -> Result<(), ContinuationError> {
    if let Some(worktree) = task
        .worktree
        .as_ref()
        .filter(|worktree| !worktree.deferred())
    {
        oga_worktree::require_worktree_paths(worktree)?;
    }
    Ok(())
}

/// A scope entry names a place inside the task's folder. One that points
/// elsewhere would match nothing, so the worker would still have to ask.
pub(crate) fn require_scope_inside(scope: Option<&TaskScope>) -> Result<(), String> {
    let Some(scope) = scope else {
        return Ok(());
    };
    let points_elsewhere = |entry: &str| {
        let entry = entry.trim();
        entry.starts_with(['/', '~']) || entry.split(['/', '\\']).any(|part| part == "..")
    };
    match scope
        .read
        .iter()
        .chain(&scope.write)
        .find(|entry| points_elsewhere(entry))
    {
        Some(entry) => Err(format!(
            "scope cannot hold \"{entry}\": its paths are relative to the task's folder and stay inside it, such as \"src/**\". Leave it out; the worker asks before it reaches outside the folder"
        )),
        None => Ok(()),
    }
}

pub(crate) fn validate_model(model: &str) -> Result<String, ContinuationError> {
    let model = model.trim();
    if model.is_empty() {
        return Err(ContinuationError::Refusal("model must not be empty".into()));
    }
    if model.len() > 200 {
        return Err(ContinuationError::Refusal(
            "model exceeds 200 characters".into(),
        ));
    }
    Ok(model.to_owned())
}

pub(crate) fn encode_store<T: Serialize>(value: &T) -> Result<String, StoreError> {
    serde_json::to_string(value)
        .map_err(|error| StoreError::Refusal(format!("invalid JSON: {error}")))
}

pub(crate) fn close_attempt(task: &Task, ended_at: &str, always_close: bool) -> Vec<TaskAttempt> {
    if !always_close && task.output.is_empty() && task.error.is_none() && task.question.is_none() {
        return task.attempts.clone();
    }
    let mut attempts = task.attempts.clone();
    while attempts.len() >= MAX_ATTEMPTS {
        attempts.remove(0);
    }
    attempts.push(TaskAttempt {
        output: task.output.clone(),
        error: task.error.clone(),
        question: task.question.clone(),
        completion: task.completion.clone(),
        ended_at: ended_at.to_owned(),
        profile_id: Some(task.profile_id.clone()),
        model: Some(task.model.clone()),
        session_id: task.session_id.clone(),
        shipped_prompt: task.shipped_prompt.clone(),
    });
    attempts
}

pub use oga_runner::worker_path::warm_login_path;

pub(crate) fn continuation_prompt(task: &str, instruction: &str) -> String {
    format!(
        "# Continuation instruction\n{instruction}\n\nContinue the original task below without repeating completed work.\n\n{task}"
    )
}

/// The prompt that continues a task in its existing provider session.
pub(crate) fn resume_prompt(
    previous_state: TaskState,
    instruction: &str,
    ran_before: bool,
) -> String {
    let context = if previous_state == TaskState::Completed {
        "Your earlier run on this task finished. This is a follow-up in that same session: keep what you already read and decided, and do the work above without re-deriving the project from scratch.".to_owned()
    } else if previous_state == TaskState::Pending && ran_before {
        "Your earlier run on this task stopped, and the task waited to start again. Continue the existing provider session without repeating completed work.".to_owned()
    } else if previous_state == TaskState::Pending {
        "The task never ran; it was waiting and now starts in its existing provider session."
            .to_owned()
    } else {
        format!(
            "The previous Oga run ended in state `{}`. Continue the existing provider session without repeating completed work.",
            previous_state.as_str()
        )
    };
    let heading = if previous_state == TaskState::Completed {
        "# Follow-up instruction"
    } else {
        "# Resume instruction"
    };
    format!("{heading}\n{instruction}\n\n{context}")
}

pub use archive::{
    ArchiveRequest, ArchiveResult, CheckoutKept, CheckoutSweep, WorktreeRemoveRequest, archive,
    remove_project_worktrees, remove_worktree, sweep_checkouts,
};
pub use cancel::{CancelRequest, cancel};
pub use complete::{CompletionAssertion, assert_completion, force_complete};
pub use deliveries::{
    DeliveryInbox, DeliveryService, Rebaselined, advance_cursor, baseline_consumer, get_cursor,
    mark_deliveries_pending, read_inbox, register_consumer, remember_consumer_scope,
    retire_sent_deliveries,
};
pub use dependencies::{
    DependencyBlocker, add_dependencies, dependencies_of, dependency_closure, dependency_hold,
    dependents_of, restore_dependency_hold, unsettled_blockers,
};
pub use dispatch::{
    DelegateRequest, DispatchError, DispatchPlan, DispatchRequest, DispatchResult, Dispatcher,
    TaskService,
};
pub use edit::{EditRequest, edit};
pub use follow_ups::{
    FollowUpFeed, FollowUpQueue, FollowUpService, QueuedFollowUp, clear_follow_ups,
    count_follow_ups, feed_follow_up, list_follow_ups, queue_follow_up, remove_follow_up_at,
    take_next_follow_up, take_next_instruction,
};
pub use handoff::{HandoffRequest, handoff};
pub use handoff_brief::{
    DIGEST_CAP, FreshSessionCause, HandoffBrief, HandoffBriefOptions, VERBATIM_CAP, handoff_brief,
};
pub use holds::{
    AlwaysAvailable, Availability, Clock, FixedClock, HOLD_EXPIRY, HoldError, HoldProbe,
    HoldService, HoldSweep, HoldSweepReport, MAX_RECHECK, MIN_RECHECK, arm_hold, drop_hold,
    due_holds, get_hold, touch_hold,
};
pub use lifecycle::{ActiveRuns, LifecycleError, RunOutcome, run_task, run_task_with_prompt};
pub use prompt::{
    WorkerOutcome, WorkerPromptInput, assemble_worker_message, classify_failure,
    interpret_worker_outcome, render_template,
};
pub use reply::{Replied, ReplyRequest, reply};
pub use resume::{ResumeRequest, resume};
pub use schedule::{StartAt, parse_start_at};
pub use steer::{SteerOutcome, SteerRequest, steer};
pub use transport::{
    EffectiveTransport, TRANSPORT_SETTINGS_KEY, effective_transport, set_transport_preference,
    transport_preference,
};
