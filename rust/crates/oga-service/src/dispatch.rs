//! Delegate planning, task creation, dependency holds, and worker launch.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use oga_domain::{
    CompletionCode, HoldArgs, HoldVerb, MemoryEntry, OnBlockerFailure, ScopeGrant,
    SelectionDecision, Task, TaskCompletion, TaskHold, TaskKind, TaskScope, TaskState,
    TaskWorktree, Transport, WorktreeOption,
};
use oga_providers::AcpAdapters;
use oga_runner::ProviderRunner;
use oga_store::{Store, StoreError, append_event};
use oga_worktree::{
    PlannedWorktree, current_branch, joined_worktree_of, plan_released_checkout,
    plan_task_worktree_at, plan_task_worktree_on_release_at, prepare_task_worktree, project_cwd,
    worktree_request, worktrees_root,
};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::json;
use thiserror::Error;
use tokio::time::sleep;
use uuid::Uuid;

use crate::{
    ContinuationError,
    archive::{self, ArchiveRequest, ArchiveResult, WorktreeRemoveRequest},
    authorization,
    cancel::{self, CancelRequest},
    complete::{self, CompletionAssertion},
    dependencies::{self, DependencyBlocker, MAX_PREREQUISITES},
    edit::{self, EditRequest},
    handoff::{self, HandoffRequest},
    holds::{self, HoldSweep, HoldSweepReport},
    lifecycle::{self, ActiveRuns, RunOptions},
    prompt::{self, WorkerPromptInput},
    reconcile,
    reply::{self, Replied, ReplyRequest},
    resume::{self, ResumeRequest},
    schedule::{StartAt, parse_start_at},
    steer::{self, SteerOutcome, SteerRequest},
    waiting,
};

const DEPENDENCY_EXPIRY_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
/// First retry for a parked network failure; later retries back off.
const NETWORK_FIRST_CHECK_MS: i64 = 30 * 1_000;
/// The fallback instruction for a released resume hold.
pub(crate) const CONTINUE_INSTRUCTION: &str =
    "Continue the original task from where the previous run stopped.";
/// A tick this far behind the wake interval is a suspend, not slow scheduling.
const WAKE_GAP_TOLERANCE: Duration = Duration::from_secs(60);

/// Errors raised before or while a task is dispatched.
#[derive(Debug, Error)]
pub enum DispatchError {
    #[error("dispatch refused: {0}")]
    Refusal(String),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Worktree(#[from] oga_worktree::WorktreeError),
    #[error(transparent)]
    Lifecycle(#[from] lifecycle::LifecycleError),
}

#[derive(Debug, Clone)]
pub struct DispatchRequest {
    pub profile_id: String,
    pub model: Option<String>,
    pub prompt: String,
    pub cwd: PathBuf,
    pub scope: TaskScope,
    pub grant_id: Option<String>,
    pub remember_scope: bool,
    /// Whether the worker may hand work onward to tasks of its own.
    pub can_delegate: bool,
    pub timeout: Option<Duration>,
    pub parent_task_id: Option<String>,
    pub orchestrator_id: Option<String>,
    pub kind: TaskKind,
    pub effort: Option<String>,
    pub tldr: Option<String>,
    pub title: Option<String>,
    pub worktree: Option<WorktreeOption>,
    pub depends_on: Vec<String>,
    pub on_blocker_failure: OnBlockerFailure,
    pub selection: Option<SelectionDecision>,
    pub memories: Vec<MemoryEntry>,
    pub caller_id: Option<String>,
    /// The caller's own start time, unparsed. Absent means start now.
    pub start_at: Option<String>,
    /// Paths handed to the worker alongside the prompt.
    pub attachments: Vec<String>,
}

impl DispatchRequest {
    pub fn new(
        profile_id: impl Into<String>,
        prompt: impl Into<String>,
        cwd: impl Into<PathBuf>,
    ) -> Self {
        Self {
            profile_id: profile_id.into(),
            model: None,
            prompt: prompt.into(),
            cwd: cwd.into(),
            scope: TaskScope {
                read: vec!["**".into()],
                write: vec!["**".into()],
            },
            grant_id: None,
            remember_scope: false,
            can_delegate: false,
            timeout: None,
            parent_task_id: None,
            orchestrator_id: None,
            kind: TaskKind::Delegated,
            effort: None,
            tldr: None,
            title: None,
            worktree: None,
            depends_on: Vec::new(),
            on_blocker_failure: OnBlockerFailure::Hold,
            selection: None,
            memories: Vec::new(),
            caller_id: None,
            start_at: None,
            attachments: Vec::new(),
        }
    }

    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    pub fn scope(mut self, scope: TaskScope) -> Self {
        self.scope = scope;
        self.remember_scope = true;
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub fn depends_on(mut self, ids: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.depends_on = ids.into_iter().map(Into::into).collect();
        self
    }

    pub fn worktree(mut self, worktree: WorktreeOption) -> Self {
        self.worktree = Some(worktree);
        self
    }

    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn tldr(mut self, tldr: impl Into<String>) -> Self {
        self.tldr = Some(tldr.into());
        self
    }

    pub fn start_at(mut self, start_at: impl Into<String>) -> Self {
        self.start_at = Some(start_at.into());
        self
    }
}

pub type DelegateRequest = DispatchRequest;

#[derive(Debug, Clone)]
pub struct DispatchPlan {
    pub task: Task,
    pub profile: oga_domain::Profile,
    pub prompt: WorkerPromptInput,
    pub task_selection: Option<oga_domain::TaskSelection>,
    pub caller_id: Option<String>,
    pub dependencies: Vec<String>,
    pub on_blocker_failure: OnBlockerFailure,
    pub hold: Option<oga_domain::TaskHold>,
    pub launch: bool,
    pub checkout_preparation: Option<PlannedWorktree>,
    pub checkout_ready_state: Option<TaskState>,
    pub joined_task_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DispatchResult {
    pub task: Task,
    pub launched: bool,
}

#[derive(Clone)]
pub struct Dispatcher {
    store: Arc<Store>,
    runner: ProviderRunner,
    active: ActiveRuns,
    acp: AcpAdapters,
    worktrees_root: PathBuf,
}

pub type TaskService = Dispatcher;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParkOutcome {
    Waiting,
    /// The task was handed off, resumed or archived before the wait was armed.
    MovedOn,
    NotParked,
}

impl Dispatcher {
    pub fn new(store: Arc<Store>, runner: ProviderRunner) -> Self {
        Self {
            store,
            runner,
            active: ActiveRuns::default(),
            acp: AcpAdapters::builtin(),
            worktrees_root: worktrees_root(),
        }
    }

    pub fn with_worktrees_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.worktrees_root = root.into();
        self
    }

    pub fn with_acp_adapters(mut self, adapters: AcpAdapters) -> Self {
        self.acp = adapters;
        self
    }

    pub fn acp_adapters(&self) -> &AcpAdapters {
        &self.acp
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    pub fn worktrees_root(&self) -> &Path {
        &self.worktrees_root
    }

    pub(crate) fn active_runs(&self) -> ActiveRuns {
        self.active.clone()
    }

    /// A fresh session needs the attribution line, and so does a session last
    /// run on another model: its first prompt names that model.
    pub(crate) fn launch_continuation(
        &self,
        task: Task,
        profile: oga_domain::Profile,
        mut prompt: WorkerPromptInput,
        session_id: Option<String>,
    ) {
        if prompt.attribution.is_none()
            && (session_id.is_none() || self.last_run_model(&task.id) != Some(task.model.clone()))
        {
            prompt.attribution = prompt::attribution_for_task(&self.store, &task, profile.provider);
        }
        self.launch_task(task, profile, prompt, session_id);
    }

    fn last_run_model(&self, task_id: &str) -> Option<String> {
        self.store
            .with_connection(|connection| {
                Ok(connection
                    .query_row(
                        "SELECT json_extract(payload,'$.model') FROM task_events WHERE task_id=? AND event_type='worker_spawned' ORDER BY id DESC LIMIT 1",
                        [task_id],
                        |row| row.get::<_, Option<String>>(0),
                    )
                    .optional()?
                    .flatten())
            })
            .ok()
            .flatten()
    }

    /// Starts a task that already ran once and then waited: in its session
    /// when it has one, so the replies and instructions that session holds
    /// carry on, or else from a brief rebuilt with all of them.
    fn launch_again(&self, task: Task, profile: oga_domain::Profile, instruction: Option<String>) {
        let session_id = task
            .continuable_session()
            .filter(|_| profile.command.is_none())
            .map(str::to_owned);
        let prompt = match &session_id {
            Some(_) => crate::resume_prompt(
                TaskState::Pending,
                instruction.as_deref().unwrap_or(CONTINUE_INSTRUCTION),
                true,
            ),
            None => {
                let events = self
                    .store
                    .repositories()
                    .events()
                    .list(&task.id)
                    .unwrap_or_default();
                crate::handoff_brief::handoff_brief(
                    &Task {
                        state: TaskState::Pending,
                        ..task.clone()
                    },
                    &events,
                    profile.provider,
                    &crate::handoff_brief::HandoffBriefOptions {
                        instruction,
                        same_account: true,
                        fresh_session_cause: Some(
                            crate::handoff_brief::FreshSessionCause::SessionNotCaptured,
                        ),
                    },
                )
                .prompt
            }
        };
        self.launch_continuation(
            task,
            profile,
            WorkerPromptInput {
                task: prompt,
                ..WorkerPromptInput::default()
            },
            session_id,
        );
    }

    pub async fn reply(&self, request: ReplyRequest) -> Result<Replied, ContinuationError> {
        reply::reply(self, request).await
    }

    pub async fn resume(&self, request: ResumeRequest) -> Result<Task, ContinuationError> {
        resume::resume(self, request).await
    }

    pub async fn steer(&self, request: SteerRequest) -> Result<SteerOutcome, ContinuationError> {
        steer::steer(self, request).await
    }

    pub async fn handoff(&self, request: HandoffRequest) -> Result<Task, ContinuationError> {
        handoff::handoff(self, request).await
    }

    pub async fn edit(&self, request: EditRequest) -> Result<Task, ContinuationError> {
        edit::edit(self, request).await
    }

    pub async fn cancel(&self, request: CancelRequest) -> Result<Task, ContinuationError> {
        cancel::cancel(self, request).await
    }

    pub async fn archive(
        &self,
        request: ArchiveRequest,
    ) -> Result<ArchiveResult, ContinuationError> {
        archive::archive(self, request).await
    }

    pub async fn remove_worktree(
        &self,
        request: WorktreeRemoveRequest,
    ) -> Result<oga_domain::WorktreeDeleteEntry, ContinuationError> {
        archive::remove_worktree(self, request).await
    }

    pub async fn remove_project_worktrees(
        &self,
        project: impl Into<String>,
        delete_branch: bool,
    ) -> Result<oga_domain::WorktreeDeleteBatchResult, ContinuationError> {
        archive::remove_project_worktrees(self, project, delete_branch).await
    }

    pub fn assert_completion(
        &self,
        assertion: CompletionAssertion,
    ) -> Result<Task, ContinuationError> {
        complete::assert_completion(self, assertion)
    }

    pub fn force_complete(
        &self,
        assertion: CompletionAssertion,
    ) -> Result<Task, ContinuationError> {
        complete::force_complete(self, assertion)
    }

    pub async fn plan(&self, request: DispatchRequest) -> Result<DispatchPlan, DispatchError> {
        validate_request(&request)?;
        let workspace = fs::canonicalize(&request.cwd).map_err(|error| {
            DispatchError::Refusal(format!(
                "cannot resolve cwd {}: {error}",
                request.cwd.display()
            ))
        })?;
        let profile = self
            .store
            .repositories()
            .profiles()
            .get(&request.profile_id)?
            .ok_or_else(|| {
                DispatchError::Refusal(format!("unknown profile: {}", request.profile_id))
            })?;
        if !profile.enabled {
            return Err(DispatchError::Refusal(format!(
                "profile disabled: {}",
                request.profile_id
            )));
        }
        let model = request
            .model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .unwrap_or(profile.default_model.as_str())
            .to_owned();
        if model.len() > 200 {
            return Err(DispatchError::Refusal(
                "model exceeds 200 characters".into(),
            ));
        }
        authorization::check_model_enabled(
            &self.store,
            &workspace.to_string_lossy(),
            &profile.id,
            &model,
        )
        .map_err(DispatchError::Refusal)?;
        let parent = if let Some(parent_id) = request.parent_task_id.as_deref() {
            let parent = lifecycle::load_task(&self.store, parent_id)?.ok_or_else(|| {
                DispatchError::Refusal(format!("unknown parent task: {parent_id}"))
            })?;
            if parent.kind == Some(TaskKind::Orchestrator) {
                return Err(DispatchError::Refusal(format!(
                    "parent must name a delegated task: {parent_id}"
                )));
            }
            Some(parent)
        } else {
            None
        };

        let task_id = Uuid::new_v4().to_string();
        let grant_id = if request.remember_scope && request.grant_id.is_none() {
            let id = Uuid::new_v4().to_string();
            let now = lifecycle::now_iso();
            self.store.repositories().grants().upsert(&ScopeGrant {
                id: id.clone(),
                cwd: workspace.to_string_lossy().into_owned(),
                profile_id: profile.id.clone(),
                scope: request.scope.clone(),
                created_at: now.clone(),
                last_used_at: now,
                use_count: 1,
            })?;
            Some(id)
        } else {
            request.grant_id.clone()
        };
        let mut dependency_plan = self.plan_dependencies(&task_id, &request)?;
        if let Some(start_at) = request.start_at.as_deref() {
            dependency_plan = schedule_plan(dependency_plan, &task_id, start_at)?;
        }
        // A waiting task starts from what its prerequisites leave behind.
        let release_after = (!request.depends_on.is_empty()
            && dependency_plan.state != TaskState::Queued)
            .then_some(request.depends_on.as_slice());
        let (task_cwd, worktree, checkout_preparation, branch, joined_task_id) = self
            .resolve_worktree(
                &workspace,
                &task_id,
                request.worktree.as_ref(),
                request.title.as_deref(),
                release_after,
            )
            .await?;
        let now = lifecycle::now_iso();
        let DependencyPlan {
            state,
            completion,
            hold,
        } = dependency_plan;
        let task_selection = request
            .selection
            .clone()
            .map(|selection| oga_domain::TaskSelection {
                record: selection.record,
                chosen: oga_domain::ChosenRoute {
                    profile_id: profile.id.clone(),
                    model: model.clone(),
                    effort: request.effort.clone(),
                },
            });
        let checkout_ready_state = checkout_preparation.as_ref().map(|_| state);
        let task = Task {
            id: task_id,
            kind: Some(request.kind),
            profile_id: profile.id.clone(),
            model,
            prompt: request.prompt.clone(),
            shipped_prompt: None,
            cwd: task_cwd.to_string_lossy().into_owned(),
            branch,
            worktree,
            worktree_label: None,
            state: if checkout_ready_state.is_some() {
                TaskState::PreparingCheckout
            } else {
                state
            },
            created_at: now.clone(),
            updated_at: now,
            duration_ms: 0,
            running_since: None,
            output: String::new(),
            error: completion.as_ref().and_then(|value| value.reason.clone()),
            question: None,
            parent_task_id: parent.map(|value| value.id),
            orchestrator_id: request.orchestrator_id.clone(),
            scope: request.scope.clone(),
            grant_id,
            can_delegate: request.can_delegate,
            timeout_ms: request.timeout.map(|value| value.as_millis() as u64),
            effort: request.effort.clone(),
            effort_actual: None,
            tldr: request.tldr.clone(),
            title: request.title.clone(),
            session_id: None,
            transport: None,
            completion,
            attempts: Vec::new(),
            cost_usd: None,
            cost_usd_estimated: false,
            turns: None,
            archived_at: None,
            queued_follow_ups: None,
            queued_follow_up_items: None,
            hold: None,
            attachments: request.attachments.clone(),
            depends_on: Vec::new(),
            prerequisites: Vec::new(),
            on_blocker_failure: None,
        };
        let prompt = WorkerPromptInput {
            task: request.prompt,
            memories: crate::memory::Memory::project(&self.store, &workspace.to_string_lossy())?
                .effective(request.memories)?,
            attribution: prompt::attribution_for(
                &self.store,
                &workspace,
                profile.provider.as_str(),
                &task.model,
                request.effort.as_deref(),
            ),
        };
        let hold = hold.map(|mut hold| {
            hold.task_id = task.id.clone();
            hold
        });
        Ok(DispatchPlan {
            task,
            profile,
            prompt,
            task_selection,
            caller_id: request.caller_id,
            dependencies: request.depends_on,
            on_blocker_failure: request.on_blocker_failure,
            hold,
            launch: checkout_ready_state.is_none() && state == TaskState::Queued,
            checkout_preparation,
            checkout_ready_state,
            joined_task_id,
        })
    }

    pub async fn dispatch(
        &self,
        request: DispatchRequest,
    ) -> Result<DispatchResult, DispatchError> {
        let plan = self.plan(request).await?;
        let task_id = plan.task.id.clone();
        let store = Arc::clone(&self.store);
        let plan = tokio::task::spawn_blocking(move || persist_plan(&store, plan))
            .await
            .map_err(|error| DispatchError::Refusal(format!("dispatch stopped: {error}")))??;
        let launched = plan.launch;
        if let Some(preparation) = plan.checkout_preparation.clone() {
            let ready = plan
                .checkout_ready_state
                .expect("checkout preparation has a ready state");
            self.prepare_checkout(plan.task, ready, plan.profile, plan.prompt, preparation);
        } else if launched {
            self.launch(plan);
        }
        let task = lifecycle::load_task(&self.store, &task_id)?.ok_or_else(|| {
            DispatchError::Refusal(format!("task disappeared after dispatch: {task_id}"))
        })?;
        Ok(DispatchResult { task, launched })
    }

    /// Make the task's checkout, then move it on to `ready`, launching it
    /// when that is `queued`.
    fn prepare_checkout(
        &self,
        task: Task,
        ready: TaskState,
        profile: oga_domain::Profile,
        prompt: WorkerPromptInput,
        preparation: PlannedWorktree,
    ) {
        let dispatcher = self.clone();
        tokio::spawn(async move {
            match prepare_task_worktree(&preparation).await {
                Ok(()) => {
                    dispatcher
                        .finish_checkout_preparation(
                            &task.id,
                            ready,
                            &preparation.created.worktree,
                            profile,
                            prompt,
                        )
                        .await
                }
                Err(error) => {
                    dispatcher.fail_checkout_preparation(&task.id, error).await;
                    if let Ok(task) = dispatcher.task(&task.id) {
                        dispatcher.settle_dependents(&task);
                    }
                }
            }
        });
    }

    /// A released task whose checkout waited for its prerequisites: resolve
    /// the base now, then make the checkout and start. A base that still does
    /// not exist blocks the task instead.
    fn prepare_released_checkout(
        &self,
        task: Task,
        worktree: TaskWorktree,
        profile: oga_domain::Profile,
        prompt: WorkerPromptInput,
    ) {
        let dispatcher = self.clone();
        // Reconcile treats an unsupervised `queued` row as interrupted, and
        // resolving the base can take as long as a fetch.
        self.active.mark_starting(&task.id);
        tokio::spawn(async move {
            let from_prerequisite = match dependencies::dependencies_of(&dispatcher.store, &task.id)
            {
                Ok(prerequisites) => prerequisites.iter().any(|prerequisite| {
                    prerequisite
                        .worktree
                        .as_ref()
                        .is_some_and(|theirs| worktree.from.as_ref() == Some(&theirs.branch))
                }),
                Err(error) => {
                    eprintln!("reading prerequisites of {} failed: {error}", task.id);
                    false
                }
            };
            let planned = plan_released_checkout(&worktree, from_prerequisite).await;
            let preparation = match planned {
                Ok(preparation) => preparation,
                Err(error) => {
                    dispatcher.active.clear_starting(&task.id);
                    let _ = lifecycle::block_queued_task(
                        &dispatcher.store,
                        &task.id,
                        &format!("could not start: {error}"),
                    );
                    if let Ok(task) = dispatcher.task(&task.id) {
                        dispatcher.settle_dependents(&task);
                    }
                    return;
                }
            };
            let now = lifecycle::now_iso();
            let claimed = dispatcher.store.transaction(|tx| {
                let changed = tx.execute(
                    "UPDATE tasks SET state='preparing_checkout',checkout_state='queued',updated_at=? WHERE id=? AND state='queued' AND archived_at IS NULL",
                    params![now, task.id],
                )?;
                if changed == 1 {
                    append_event(
                        tx,
                        &task.id,
                        "preparing_checkout",
                        TaskState::PreparingCheckout,
                        &json!({"from": worktree.from, "base": preparation.created.worktree.base}),
                        &now,
                        None,
                    )?;
                }
                Ok(changed == 1)
            });
            dispatcher.active.clear_starting(&task.id);
            if matches!(claimed, Ok(true)) {
                dispatcher.prepare_checkout(task, TaskState::Queued, profile, prompt, preparation);
            }
        });
    }

    pub async fn dispatch_and_wait(&self, request: DispatchRequest) -> Result<Task, DispatchError> {
        let result = self.dispatch(request).await?;
        if !result.launched && result.task.state != TaskState::PreparingCheckout {
            return self.task(&result.task.id);
        }
        loop {
            let task = self.task(&result.task.id)?;
            if !result.launched && matches!(task.state, TaskState::Pending | TaskState::Blocked) {
                return Ok(task);
            }
            if task.state.settled() {
                return Ok(task);
            }
            sleep(Duration::from_millis(5)).await;
        }
    }

    pub fn task(&self, id: &str) -> Result<Task, DispatchError> {
        lifecycle::load_task(&self.store, id)?
            .ok_or_else(|| DispatchError::Refusal(format!("unknown task: {id}")))
    }

    fn launch(&self, plan: DispatchPlan) {
        self.launch_task(plan.task, plan.profile, plan.prompt, None);
    }

    async fn finish_checkout_preparation(
        &self,
        task_id: &str,
        ready: TaskState,
        worktree: &TaskWorktree,
        profile: oga_domain::Profile,
        prompt: WorkerPromptInput,
    ) {
        let now = lifecycle::now_iso();
        let changed = self.store.transaction(|tx| {
            let changed = tx.execute(
                "UPDATE tasks SET state=?,checkout_state=NULL,worktree_base=?,updated_at=? WHERE id=? AND state='preparing_checkout' AND archived_at IS NULL",
                params![ready.as_str(), worktree.base, now, task_id],
            )?;
            if changed == 1 {
                append_event(
                    tx,
                    task_id,
                    "checkout_prepared",
                    ready,
                    &json!({"base": worktree.base}),
                    &now,
                    None,
                )?;
            }
            Ok(changed)
        });
        let Ok(changed) = changed else {
            return;
        };
        if changed == 1 {
            if ready == TaskState::Queued
                && let Ok(task) = self.task(task_id)
            {
                self.launch_task(task, profile, prompt, None);
            }
            return;
        }
        if let Ok(task) = self.task(task_id)
            && task.state != TaskState::RemovingCheckout
        {
            let _ = cleanup_preparing_checkout(&task).await;
        }
    }

    async fn fail_checkout_preparation(&self, task_id: &str, error: oga_worktree::WorktreeError) {
        let task = match self.task(task_id) {
            Ok(task) => task,
            Err(_) => return,
        };
        if task.state == TaskState::RemovingCheckout {
            return;
        }
        let cleanup = cleanup_preparing_checkout(&task).await;
        let mut message = format!("could not prepare checkout: {error}");
        if let Err(cleanup_error) = cleanup {
            message.push_str(&format!("; could not clean it up: {cleanup_error}"));
        }
        let now = lifecycle::now_iso();
        let _ = self.store.transaction(|tx| {
            let changed = tx.execute(
                "UPDATE tasks SET state='failed',checkout_state=NULL,error=?,updated_at=? WHERE id=? AND state='preparing_checkout'",
                params![message, now, task_id],
            )?;
            if changed == 1 {
                append_event(
                    tx,
                    task_id,
                    "checkout_preparation_failed",
                    TaskState::Failed,
                    &json!({"error": message}),
                    &now,
                    None,
                )?;
            }
            Ok(())
        });
    }

    /// Detach one run. The dependents its ending releases each get their own.
    fn launch_task(
        &self,
        task: Task,
        profile: oga_domain::Profile,
        prompt: WorkerPromptInput,
        session_id: Option<String>,
    ) {
        if let Some(worktree) = task.worktree.clone().filter(TaskWorktree::deferred) {
            self.prepare_released_checkout(task, worktree, profile, prompt);
            return;
        }
        let dispatcher = self.clone();
        let task_id = task.id.clone();
        let task_updated_at = task.updated_at.clone();
        self.active.mark_starting(&task_id);
        tokio::spawn(async move {
            let result = lifecycle::run_task_with_session_and_active(
                dispatcher.store.clone(),
                dispatcher.runner.clone(),
                task,
                profile,
                prompt,
                RunOptions {
                    session_id,
                    active: dispatcher.active.clone(),
                    acp: dispatcher.acp.clone(),
                },
            )
            .await;
            dispatcher.active.clear_starting(&task_id);
            match result {
                Ok(outcome) => {
                    dispatcher.launch_released_dependents(&outcome.task);
                    if !dispatcher.park_unattended_failure(&outcome.task).await {
                        dispatcher.drain_follow_ups(&outcome.task);
                    }
                }
                Err(error) => {
                    let _ = lifecycle::fail_unstarted_task(
                        &dispatcher.store,
                        &task_id,
                        &task_updated_at,
                        &error.to_string(),
                    );
                    if let Ok(Some(task)) = lifecycle::load_task(&dispatcher.store, &task_id) {
                        dispatcher.drain_follow_ups(&task);
                        dispatcher.settle_dependents(&task);
                    }
                }
            }
        });
    }

    async fn park_unattended_failure(&self, task: &Task) -> bool {
        if task.state != TaskState::Failed {
            return false;
        }
        if self.restart_without_rejected_session(task).await {
            return true;
        }
        match task.completion.as_ref().map(|completion| completion.code) {
            Some(CompletionCode::RateLimit) => self.park_rate_limited(task).await,
            Some(CompletionCode::Network) => self.park_disconnected(task),
            _ => false,
        }
    }

    async fn restart_without_rejected_session(&self, task: &Task) -> bool {
        // An ACP task forgets a conversation its agent cannot reopen when the
        // run settles, and waits for a person to resume it.
        if task.session_id.is_none()
            || task
                .transport
                .as_ref()
                .is_some_and(|transport| transport.kind == Transport::Acp)
        {
            return false;
        }
        let rejected = [
            task.error.as_deref(),
            task.completion
                .as_ref()
                .and_then(|completion| completion.reason.as_deref()),
        ]
        .into_iter()
        .flatten()
        .any(crate::prompt::session_rejected);
        if !rejected {
            return false;
        }
        let now = lifecycle::now_iso();
        let cleared = self.store.transaction(|tx| {
            tx.execute(
                "UPDATE tasks SET session_id=NULL,updated_at=? WHERE id=?",
                rusqlite::params![now, task.id],
            )?;
            append_event(
                tx,
                &task.id,
                "session_rejected",
                task.state,
                &json!({"sessionId": task.session_id, "profile": task.profile_id}),
                &now,
                None,
            )?;
            Ok(())
        });
        if let Err(error) = cleared {
            eprintln!("clearing rejected session of {} failed: {error}", task.id);
            return false;
        }
        match crate::resume::resume(self, crate::resume::ResumeRequest::new(&task.id)).await {
            Ok(_) => true,
            Err(error) => {
                eprintln!("restarting {} without its session failed: {error}", task.id);
                false
            }
        }
    }

    fn park_failed_run(&self, task: &Task, hold: &oga_domain::TaskHold) -> ParkOutcome {
        match holds::arm_hold(&self.store, hold, task) {
            Ok(true) => ParkOutcome::Waiting,
            Ok(false) => ParkOutcome::MovedOn,
            Err(error) => {
                eprintln!("parking {} failed: {error}", task.id);
                ParkOutcome::NotParked
            }
        }
    }

    async fn park_rate_limited(&self, task: &Task) -> bool {
        let settings = waiting::wait_settings(&self.store);
        if settings.move_on_rate_limit && self.move_to_free_worker(task).await {
            return true;
        }
        let next = waiting::rate_limit_next_try(&self.store, task, oga_routing::now_ms());
        let note = waiting::rate_limit_wait_note(&next);
        let start_at = next.at;
        let now = lifecycle::now_iso();
        let hold = oga_domain::TaskHold {
            task_id: task.id.clone(),
            verb: HoldVerb::Resume,
            args: HoldArgs::default(),
            start_at: Some(start_at.clone()),
            await_profile: Some(task.profile_id.clone()),
            await_model: Some(task.model.clone()),
            expires_at: holds::expiry_after(&start_at, oga_routing::now_ms()),
            next_check_at: start_at,
            probe_count: 0,
            note,
            created_at: now.clone(),
            updated_at: now,
        };
        self.park_failed_run(task, &hold) != ParkOutcome::NotParked
    }

    fn park_disconnected(&self, task: &Task) -> bool {
        let settings = waiting::wait_settings(&self.store);
        let spent = self.network_parks(&task.id);
        if spent >= settings.network_max_attempts {
            let _ = self.append_event(
                &task.id,
                "network_retry_exhausted",
                task.state,
                json!({"attempts": spent}),
            );
            return false;
        }
        let now = lifecycle::now_iso();
        let original_error = task
            .error
            .clone()
            .or_else(|| {
                task.completion
                    .as_ref()
                    .and_then(|completion| completion.reason.clone())
            })
            .unwrap_or_else(|| "network error".into());
        let next_check_at = oga_routing::format_rfc3339_ms(
            oga_routing::now_ms().saturating_add(NETWORK_FIRST_CHECK_MS),
        );
        let expires_at = oga_routing::format_rfc3339_ms(
            oga_routing::now_ms()
                .saturating_add((settings.network_max_wait_minutes as i64).saturating_mul(60_000)),
        );
        let hold = oga_domain::TaskHold {
            task_id: task.id.clone(),
            verb: HoldVerb::Resume,
            args: HoldArgs {
                network: Some(oga_domain::NetworkHoldArgs {
                    attempt: spent,
                    max_attempts: settings.network_max_attempts,
                    original_error: Some(original_error.clone()),
                }),
                ..HoldArgs::default()
            },
            start_at: None,
            await_profile: None,
            await_model: None,
            next_check_at: next_check_at.clone(),
            expires_at: expires_at.clone(),
            probe_count: 0,
            note: waiting::NETWORK_WAIT_NOTE.into(),
            created_at: now.clone(),
            updated_at: now,
        };
        match self.park_failed_run(task, &hold) {
            ParkOutcome::Waiting => {}
            ParkOutcome::MovedOn => return true,
            ParkOutcome::NotParked => return false,
        }
        let _ = self.append_event(
            &task.id,
            "network_retry_scheduled",
            TaskState::Pending,
            json!({
                "originalError": original_error,
                "nextCheckAt": next_check_at,
                "expiresAt": expires_at,
                "maxAttempts": settings.network_max_attempts,
            }),
        );
        true
    }

    fn network_parks(&self, task_id: &str) -> u32 {
        self.store
            .repositories()
            .events()
            .list(task_id)
            .map(|events| {
                events
                    .iter()
                    .filter(|event| event.kind == "network_retry_scheduled")
                    .count() as u32
            })
            .unwrap_or(0)
    }

    async fn move_to_free_worker(&self, task: &Task) -> bool {
        let probe = waiting::StoreProbe::new(self.store.clone());
        let Some((profile_id, model)) = waiting::alternative_worker(&self.store, task, &probe)
        else {
            return false;
        };
        handoff::move_failed_task(self, task, profile_id, model)
            .await
            .is_ok()
    }

    fn append_event(
        &self,
        task_id: &str,
        kind: &str,
        state: TaskState,
        payload: serde_json::Value,
    ) -> Result<(), StoreError> {
        let now = lifecycle::now_iso();
        self.store.transaction(|tx| {
            append_event(tx, task_id, kind, state, &payload, &now, None)?;
            Ok(())
        })
    }

    pub(crate) fn drain_follow_ups(&self, task: &Task) {
        let task_id = task.id.clone();
        let state = task.state;
        if state == TaskState::Running {
            self.start_continuation(task);
            return;
        }
        let now = lifecycle::now_iso();
        let feed = match crate::follow_ups::feed_follow_up(&self.store, &task_id, state, &now) {
            Ok(feed) => feed,
            Err(error) => {
                eprintln!("follow-up drain failed for {}: {error}", task.id);
                return;
            }
        };
        if let Some(instruction) = feed.instruction {
            let dispatcher = self.clone();
            tokio::spawn(async move {
                let request = crate::resume::ResumeRequest::new(task_id.clone())
                    .instruction(instruction.clone());
                if let Err(error) = dispatcher.resume(request).await {
                    dispatcher.pause_follow_ups(
                        &task_id,
                        &instruction,
                        oga_domain::TaskState::Completed,
                        &error.to_string(),
                    );
                }
            });
        }
    }

    /// Starts the next queued instruction for a task whose clean run ended.
    fn start_continuation(&self, task: &Task) {
        let task_id = task.id.clone();
        let now = lifecycle::now_iso();
        let instruction = match crate::follow_ups::take_continuation(&self.store, &task_id, &now) {
            Ok(Some(instruction)) => instruction,
            Ok(None) => return,
            Err(error) => {
                eprintln!("follow-up drain failed for {}: {error}", task.id);
                return;
            }
        };
        let dispatcher = self.clone();
        tokio::spawn(async move {
            if let Err(error) =
                crate::resume::continue_follow_up(&dispatcher, &task_id, instruction.clone()).await
            {
                dispatcher.pause_follow_ups(
                    &task_id,
                    &instruction,
                    oga_domain::TaskState::Running,
                    &error.to_string(),
                );
            }
        });
    }

    /// Records that a queued instruction could not start, leaving the rest of
    /// the queue in place.
    fn pause_follow_ups(&self, task_id: &str, instruction: &str, state: TaskState, error: &str) {
        let now = lifecycle::now_iso();
        let _ = self.store.transaction(|tx| {
            let waiting: i64 = tx.query_row(
                "SELECT COUNT(*) FROM task_follow_ups WHERE task_id=?",
                [task_id],
                |row| row.get(0),
            )?;
            append_event(
                tx,
                task_id,
                "follow_ups_paused",
                state,
                &serde_json::json!({
                    "instruction": instruction,
                    "waiting": waiting,
                    "error": error,
                }),
                &now,
                None,
            )?;
            Ok(())
        });
        eprintln!("follow-up resume failed for {task_id}: {error}");
    }

    /// Drops a task's queued follow-ups. A task left running only by its queue
    /// settles once the queue is empty, releasing the dependents it held.
    pub fn clear_follow_ups(&self, task_id: &str, reason: &str) -> Result<Task, DispatchError> {
        let task = self.task(task_id)?;
        let cleared = crate::follow_ups::clear_follow_ups(
            &self.store,
            task_id,
            task.state,
            reason,
            &lifecycle::now_iso(),
        )?;
        if cleared > 0
            && task.state == TaskState::Running
            && self.active_runs().get(task_id).is_none()
            && !self.active_runs().is_starting(task_id)
        {
            let completed = lifecycle::complete_held_run(&self.store, task_id)?;
            self.settle_dependents(&completed);
        }
        self.task(task_id)
    }

    pub fn reconcile(
        &self,
        trigger: reconcile::ReconcileTrigger,
    ) -> Result<reconcile::ReconcileReport, DispatchError> {
        Ok(reconcile::reconcile(
            &self.store,
            trigger,
            &self.active,
            &reconcile::SystemProbe,
        )?)
    }

    pub fn start_wake_watch(&self, interval: Duration) -> tokio::task::JoinHandle<()> {
        let dispatcher = self.clone();
        tokio::spawn(async move {
            loop {
                let before = SystemTime::now();
                sleep(interval).await;
                let slept = SystemTime::now()
                    .duration_since(before)
                    .unwrap_or(Duration::ZERO);
                if slept < interval + WAKE_GAP_TOLERANCE {
                    continue;
                }
                match dispatcher.reconcile(reconcile::ReconcileTrigger::Wake) {
                    Ok(report) if report.touched() > 0 => eprintln!(
                        "recovered {} interrupted runs after a {}s gap",
                        report.touched(),
                        slept.as_secs()
                    ),
                    Ok(_) => {}
                    Err(error) => eprintln!("wake recovery failed: {error}"),
                }
            }
        })
    }

    /// One pass of the hold sweep, launching every task it releases. A hold is
    /// the broker's only timer — a scheduled start, a network park, a
    /// prerequisite still to re-check — so without a pass on a schedule none of
    /// them ever come due.
    pub fn sweep_holds(&self) -> Result<HoldSweepReport, DispatchError> {
        let report = HoldSweep::new(self.store.clone())
            .sweep_with(&waiting::StoreProbe::new(self.store.clone()))
            .map_err(|error| DispatchError::Refusal(error.to_string()))?;
        for hold in &report.rearmed {
            self.resume_rearmed(hold.clone());
        }
        for hold in &report.released {
            let Some(task) = lifecycle::load_task(&self.store, &hold.task_id)? else {
                continue;
            };
            match self.store.repositories().profiles().get(&task.profile_id) {
                Ok(Some(profile)) if task.shipped_prompt.is_some() => {
                    self.launch_again(task, profile, hold.args.instruction.clone());
                }
                Ok(Some(profile)) => {
                    let prompt = WorkerPromptInput {
                        task: task.prompt.clone(),
                        attribution: prompt::attribution_for_task(
                            &self.store,
                            &task,
                            profile.provider,
                        ),
                        ..WorkerPromptInput::default()
                    };
                    self.launch_task(task, profile, prompt, None);
                }
                _ => {
                    let _ = lifecycle::block_queued_task(
                        &self.store,
                        &hold.task_id,
                        "unknown profile for held task",
                    );
                }
            }
        }
        Ok(report)
    }

    /// Run the hold sweep for as long as the broker is up. The first pass runs
    /// straight away: a hold is persisted state and a timer is not, so a hold
    /// that came due while the broker was down has nothing else to catch it.
    pub fn start_hold_sweep(&self, interval: Duration) -> tokio::task::JoinHandle<()> {
        let dispatcher = self.clone();
        tokio::spawn(async move {
            loop {
                // A pass probes accounts and the network, so it runs off the
                // async runtime rather than stalling it for its timeouts.
                let pass = dispatcher.clone();
                match tokio::task::spawn_blocking(move || pass.sweep_holds()).await {
                    Ok(Err(error)) => eprintln!("hold sweep failed: {error}"),
                    Err(error) => eprintln!("hold sweep failed: {error}"),
                    Ok(Ok(_)) => {}
                }
                sleep(interval).await;
            }
        })
    }

    /// A task that leaves a blocking end — resumed, handed off — was the reason
    /// its dependents were dropped, so they go back to waiting.
    pub(crate) fn restore_dropped_dependents(&self, task: &Task) {
        if let Err(error) = lifecycle::restore_dependency_blocked_dependents(&self.store, task) {
            eprintln!("restoring dependents of {} failed: {error}", task.id);
        }
    }

    /// The dependency trigger for a settle written straight to the store rather
    /// than reached through a run: an asserted completion, a cancel. Dependents
    /// an earlier ending dropped go back to waiting, and the ones now clear to
    /// start are launched.
    pub(crate) fn settle_dependents(&self, blocker: &Task) {
        if let Err(error) = lifecycle::restore_dependency_blocked_dependents(&self.store, blocker) {
            eprintln!("restoring dependents of {} failed: {error}", blocker.id);
        }
        self.launch_released_dependents(blocker);
    }

    /// Launch every dependent the blocker's ending lets start, side by side.
    fn launch_released_dependents(&self, blocker: &Task) {
        let released = match lifecycle::release_dependents(&self.store, blocker) {
            Ok(released) => released,
            Err(error) => {
                eprintln!("releasing dependents of {} failed: {error}", blocker.id);
                return;
            }
        };
        for queued in released.waiting {
            self.launch_waiting(queued);
        }
        for hold in released.rearmed {
            self.resume_rearmed(hold);
        }
    }

    pub(crate) fn resume_rearmed(&self, hold: TaskHold) {
        let dispatcher = self.clone();
        tokio::spawn(async move {
            if let Err(error) = crate::resume::resume_rearmed(&dispatcher, &hold).await {
                eprintln!("resuming rearmed task {} failed: {error}", hold.task_id);
            }
        });
    }

    /// Start a queued task released by its prerequisites: from its brief as it
    /// now reads, or where it stopped when it already ran.
    pub(crate) fn launch_waiting(&self, queued: Task) {
        match self.store.repositories().profiles().get(&queued.profile_id) {
            Ok(Some(profile)) if queued.shipped_prompt.is_some() => {
                self.launch_again(queued, profile, None);
            }
            Ok(Some(profile)) => {
                let prompt = WorkerPromptInput {
                    task: queued.prompt.clone(),
                    attribution: prompt::attribution_for_task(
                        &self.store,
                        &queued,
                        profile.provider,
                    ),
                    ..WorkerPromptInput::default()
                };
                self.launch_task(queued, profile, prompt, None);
            }
            _ => {
                let _ = lifecycle::block_queued_task(
                    &self.store,
                    &queued.id,
                    "unknown profile for dependent task",
                );
            }
        }
    }

    async fn resolve_worktree(
        &self,
        workspace: &Path,
        task_id: &str,
        option: Option<&WorktreeOption>,
        title: Option<&str>,
        release_after: Option<&[String]>,
    ) -> Result<
        (
            PathBuf,
            Option<TaskWorktree>,
            Option<PlannedWorktree>,
            Option<String>,
            Option<String>,
        ),
        DispatchError,
    > {
        let Some(request) = worktree_request(option) else {
            return Ok((
                workspace.to_path_buf(),
                None,
                None,
                current_branch(workspace).await?,
                None,
            ));
        };
        if let Some(join_id) = request.join.as_deref() {
            if request.branch.is_some() || request.from.is_some() || request.link.is_some() {
                return Err(DispatchError::Refusal(
                    "worktree.join cannot be combined with worktree.branch, worktree.from or worktree.link".into(),
                ));
            }
            let joined = lifecycle::load_task(&self.store, join_id)?
                .ok_or_else(|| DispatchError::Refusal(format!("unknown task: {join_id}")))?;
            if joined.archived_at.is_some() {
                return Err(DispatchError::Refusal(format!(
                    "worktree.join cannot use archived task: {join_id}"
                )));
            }
            let worktree = joined_worktree_of(&joined)?;
            if project_cwd(&joined) != workspace {
                return Err(DispatchError::Refusal(format!(
                    "worktree.join runs in the checkout's own project: {}",
                    worktree.origin_cwd
                )));
            }
            return Ok((
                PathBuf::from(&joined.cwd),
                Some(worktree.clone()),
                None,
                Some(worktree.branch),
                Some(join_id.to_owned()),
            ));
        }
        if let Some(prerequisite_ids) = release_after {
            let mut prerequisite_branches = Vec::new();
            for id in prerequisite_ids {
                if let Some(worktree) =
                    lifecycle::load_task(&self.store, id)?.and_then(|task| task.worktree)
                {
                    prerequisite_branches.push(worktree.branch);
                }
            }
            let created = plan_task_worktree_on_release_at(
                &self.worktrees_root,
                workspace,
                task_id,
                &request,
                title,
                &prerequisite_branches,
            )
            .await?;
            let branch = created.worktree.branch.clone();
            return Ok((
                created.cwd,
                Some(created.worktree),
                None,
                Some(branch),
                None,
            ));
        }
        let planned =
            plan_task_worktree_at(&self.worktrees_root, workspace, task_id, &request, title)
                .await?;
        let branch = planned.created.worktree.branch.clone();
        Ok((
            planned.created.cwd.clone(),
            Some(planned.created.worktree.clone()),
            Some(planned),
            Some(branch),
            None,
        ))
    }

    fn plan_dependencies(
        &self,
        task_id: &str,
        request: &DispatchRequest,
    ) -> Result<DependencyPlan, DispatchError> {
        let mut dependencies = request.depends_on.clone();
        dependencies.sort();
        dependencies.dedup();
        if dependencies.len() > MAX_PREREQUISITES {
            return Err(DispatchError::Refusal(format!(
                "too many prerequisites: {} > {MAX_PREREQUISITES}",
                dependencies.len()
            )));
        }
        if dependencies.iter().any(|id| id == task_id) {
            return Err(DispatchError::Refusal(format!(
                "task cannot depend on itself: {task_id}"
            )));
        }
        let blockers = dependencies
            .iter()
            .map(|id| {
                lifecycle::load_task(&self.store, id)
                    .map_err(DispatchError::from)
                    .and_then(|task| {
                        task.ok_or_else(|| {
                            DispatchError::Refusal(format!("unknown prerequisite task: {id}"))
                        })
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if self.dependency_would_cycle(task_id, &dependencies)? {
            return Err(DispatchError::Refusal(format!(
                "dependency cycle involving {task_id}"
            )));
        }
        if dependencies.is_empty() {
            return Ok(DependencyPlan::ready());
        }
        let prerequisites = blockers
            .iter()
            .map(DependencyBlocker::of)
            .collect::<Vec<_>>();
        if dependencies::prerequisites_met(request.on_blocker_failure, &prerequisites) {
            return Ok(DependencyPlan::ready());
        }
        if let Some(blocker) = blockers
            .iter()
            .find(|task| DependencyBlocker::of(task).stops_dependents(request.on_blocker_failure))
        {
            let reason = format!(
                "did not start: {} ended {}",
                blocker.title.as_deref().unwrap_or(&blocker.id),
                blocker.state.as_str()
            );
            return Ok(DependencyPlan {
                state: TaskState::Blocked,
                completion: Some(TaskCompletion {
                    blocked: true,
                    code: CompletionCode::Cancelled,
                    reason: Some(reason),
                    dependency_blocked: Some(true),
                    ..prompt::empty_completion()
                }),
                hold: None,
            });
        }
        let now = lifecycle::now_iso();
        Ok(DependencyPlan {
            state: TaskState::Pending,
            completion: None,
            hold: Some(oga_domain::TaskHold {
                task_id: task_id.into(),
                verb: HoldVerb::Delegate,
                args: HoldArgs {
                    on_blocker_failure: Some(request.on_blocker_failure),
                    ..HoldArgs::default()
                },
                start_at: None,
                await_profile: None,
                await_model: None,
                next_check_at: now.clone(),
                expires_at: oga_routing::format_rfc3339_ms(
                    oga_routing::now_ms().saturating_add(DEPENDENCY_EXPIRY_MS),
                ),
                probe_count: 0,
                note: dependency_note(&blockers, request.on_blocker_failure),
                created_at: now.clone(),
                updated_at: now,
            }),
        })
    }

    fn dependency_would_cycle(
        &self,
        task_id: &str,
        dependencies: &[String],
    ) -> Result<bool, DispatchError> {
        self.store
            .with_connection(|connection| {
                let mut queue = dependencies.to_vec();
                let mut visited = std::collections::HashSet::new();
                while let Some(node) = queue.pop() {
                    if node == task_id {
                        return Ok(true);
                    }
                    if !visited.insert(node.clone()) {
                        continue;
                    }
                    let mut statement = connection
                        .prepare("SELECT blocker_id FROM task_dependencies WHERE task_id = ?")?;
                    let next = statement
                        .query_map([node], |row| row.get::<_, String>(0))?
                        .collect::<Result<Vec<_>, _>>()?;
                    queue.extend(next);
                }
                Ok(false)
            })
            .map_err(DispatchError::from)
    }
}

fn dependency_note(blockers: &[Task], on_blocker_failure: OnBlockerFailure) -> String {
    let waiting_on = blockers
        .iter()
        .find(|task| task.state != TaskState::Completed)
        .map(|task| task.title.as_deref().unwrap_or(&task.id))
        .unwrap_or("prerequisite tasks");
    let suffix = match on_blocker_failure {
        OnBlockerFailure::Run => "; will start even if one fails",
        OnBlockerFailure::Hold => "",
    };
    format!("waiting for {waiting_on} to finish{suffix}")
}

#[derive(Debug)]
struct DependencyPlan {
    state: TaskState,
    completion: Option<TaskCompletion>,
    hold: Option<oga_domain::TaskHold>,
}

impl DependencyPlan {
    fn ready() -> Self {
        Self {
            state: TaskState::Queued,
            completion: None,
            hold: None,
        }
    }
}

/// Folds a caller's start time into the plan. A task already waiting on a
/// prerequisite keeps that wait and gains a floor under it; one that would
/// otherwise start now waits on the clock alone.
fn schedule_plan(
    plan: DependencyPlan,
    task_id: &str,
    start_at: &str,
) -> Result<DependencyPlan, DispatchError> {
    let now_ms = oga_routing::now_ms();
    let until = match parse_start_at(start_at, now_ms).map_err(DispatchError::Refusal)? {
        StartAt::At(instant) => instant,
        StartAt::WhenUsageResets => {
            return Err(DispatchError::Refusal(
                "startAt \"rate_limit\" continues a run that already hit one; a new task takes an ISO timestamp or a duration like \"30m\"".into(),
            ));
        }
    };
    if plan.state == TaskState::Blocked {
        return Ok(plan);
    }
    let note = waiting::scheduled_start_note(&until);
    let expires_at = holds::expiry_after(&until, now_ms);
    let now = lifecycle::now_iso();
    let hold = match plan.hold {
        Some(hold) => oga_domain::TaskHold {
            note: format!("{}; {note}", hold.note),
            start_at: Some(until.clone()),
            expires_at,
            next_check_at: until,
            ..hold
        },
        None => oga_domain::TaskHold {
            task_id: task_id.into(),
            verb: HoldVerb::Delegate,
            args: HoldArgs {
                scheduled: Some(true),
                ..HoldArgs::default()
            },
            start_at: Some(until.clone()),
            await_profile: None,
            await_model: None,
            next_check_at: until,
            expires_at,
            probe_count: 0,
            note,
            created_at: now.clone(),
            updated_at: now,
        },
    };
    Ok(DependencyPlan {
        state: TaskState::Pending,
        completion: plan.completion,
        hold: Some(hold),
    })
}

async fn cleanup_preparing_checkout(task: &Task) -> Result<(), oga_worktree::WorktreeError> {
    let Some(worktree) = &task.worktree else {
        return Ok(());
    };
    let created = Path::new(&worktree.path).exists();
    oga_worktree::remove_task_worktree(worktree).await?;
    if created {
        let _ = oga_worktree::remove_task_branch(worktree).await?;
    }
    Ok(())
}

fn validate_request(request: &DispatchRequest) -> Result<(), DispatchError> {
    if request.profile_id.trim().is_empty() {
        return Err(DispatchError::Refusal("profile is required".into()));
    }
    if request.prompt.trim().is_empty() {
        return Err(DispatchError::Refusal("prompt must not be empty".into()));
    }
    if !request.cwd.is_absolute() {
        return Err(DispatchError::Refusal(
            "cwd must be an absolute path".into(),
        ));
    }
    if !request.cwd.is_dir() {
        return Err(DispatchError::Refusal("cwd does not exist".into()));
    }
    if request.timeout.is_some_and(|timeout| timeout.is_zero()) {
        return Err(DispatchError::Refusal(
            "timeout must be greater than zero".into(),
        ));
    }
    // A saved scope was accepted when it was given, and nobody is there to correct it.
    let newly_given = request.grant_id.is_none().then_some(&request.scope);
    crate::require_scope_inside(newly_given).map_err(DispatchError::Refusal)?;
    Ok(())
}

/// A prerequisite that finishes while this dependent is planned finds nothing to
/// release, so a dependent whose prerequisites are already met is written queued.
fn persist_plan(store: &Store, mut plan: DispatchPlan) -> Result<DispatchPlan, DispatchError> {
    let task = &plan.task;
    let scope = encode(&task.scope)?;
    let completion = task.completion.as_ref().map(encode).transpose()?;
    let attempts = encode(&task.attempts)?;
    let selection = plan.task_selection.as_ref().map(encode).transpose()?;
    let attachments = (!task.attachments.is_empty())
        .then(|| encode(&task.attachments))
        .transpose()?;
    let links = task
        .worktree
        .as_ref()
        .and_then(|worktree| worktree.links.as_ref())
        .filter(|links| !links.is_empty())
        .map(encode)
        .transpose()?;
    let released = store.transaction(|tx| {
        if let Some(joined_task_id) = &plan.joined_task_id {
            let archived_at = tx.query_row(
                "SELECT archived_at FROM tasks WHERE id=?",
                [joined_task_id],
                |row| row.get::<_, Option<String>>(0),
            )?;
            if archived_at.is_some() {
                return Err(StoreError::Refusal(format!(
                    "worktree.join cannot use archived task: {joined_task_id}"
                )));
            }
        }
        let released = waits_only_on_prerequisites(&plan) && prerequisites_already_met(tx, &plan)?;
        let state = if released { TaskState::Queued } else { task.state };
        tx.execute(
            "INSERT INTO tasks(id,kind,profile_id,model,prompt,cwd,branch,origin_cwd,worktree_path,worktree_branch,worktree_links_json,state,output,error,question,parent_task_id,orchestrator_id,caller_id,scope_json,grant_id,allow_questions,can_delegate,timeout_ms,effort,tldr,title,session_id,shipped_prompt,completion_json,attempts_json,cost_usd,turns,archived_at,created_at,updated_at,selection_json,attachments_json,checkout_state,worktree_from,worktree_base) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                task.id,
                kind_string(task.kind.unwrap_or(TaskKind::Delegated)),
                task.profile_id,
                task.model,
                task.prompt,
                task.cwd,
                task.branch,
                task.worktree.as_ref().map(|worktree| worktree.origin_cwd.as_str()),
                task.worktree.as_ref().map(|worktree| worktree.path.as_str()),
                task.worktree.as_ref().map(|worktree| worktree.branch.as_str()),
                links,
                state.as_str(),
                task.output,
                task.error,
                task.question,
                task.parent_task_id,
                task.orchestrator_id,
                plan.caller_id.as_deref(),
                scope,
                task.grant_id,
                1_i64,
                i64::from(task.can_delegate),
                task.timeout_ms,
                task.effort,
                task.tldr,
                task.title,
                task.session_id,
                task.shipped_prompt,
                completion,
                attempts,
                task.cost_usd,
                task.turns,
                task.archived_at,
                task.created_at,
                task.updated_at,
                selection,
                attachments,
                plan.checkout_ready_state.map(TaskState::as_str),
                task.worktree.as_ref().and_then(|worktree| worktree.from.as_deref()),
                task.worktree.as_ref().and_then(|worktree| worktree.base.as_deref()),
            ],
        )?;
        for blocker in &plan.dependencies {
            tx.execute(
                "INSERT INTO task_dependencies(task_id,blocker_id,created_at) VALUES(?,?,?)",
                params![task.id, blocker, task.created_at],
            )?;
        }
        if plan.on_blocker_failure == OnBlockerFailure::Run {
            tx.execute(
                "UPDATE tasks SET on_blocker_failure='run' WHERE id=?",
                [task.id.as_str()],
            )?;
        }
        append_event(tx, &task.id, "created", state, &json!({}), &task.created_at, None)?;
        if let Some(hold) = plan.hold.as_ref().filter(|_| !released) {
            let args = serde_json::to_string(&hold.args)
                .map_err(|error| StoreError::Refusal(format!("invalid hold JSON: {error}")))?;
            tx.execute(
                "INSERT INTO task_holds(task_id,verb,args_json,start_at,await_profile,await_model,next_check_at,expires_at,probe_count,note,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
                params![
                    hold.task_id,
                    hold_verb_string(hold.verb),
                    args,
                    hold.start_at,
                    hold.await_profile,
                    hold.await_model,
                    hold.next_check_at,
                    hold.expires_at,
                    hold.probe_count,
                    hold.note,
                    hold.created_at,
                    hold.updated_at,
                ],
            )?;
            append_event(
                tx,
                &task.id,
                "hold_armed",
                TaskState::Pending,
                &json!({"note": hold.note}),
                &hold.created_at,
                None,
            )?;
        }
        if task.state == TaskState::Blocked && let Some(completion) = &task.completion {
            append_event(
                tx,
                &task.id,
                "blocked",
                TaskState::Blocked,
                &json!({"error": task.error, "completion": completion}),
                &task.updated_at,
                None,
            )?;
        }
        Ok(released)
    })?;
    if released {
        plan.task.state = TaskState::Queued;
        plan.hold = None;
        plan.launch = true;
    }
    Ok(plan)
}

/// A pending task held only for its prerequisites, with no start time of its own.
fn waits_only_on_prerequisites(plan: &DispatchPlan) -> bool {
    plan.task.state == TaskState::Pending
        && plan
            .hold
            .as_ref()
            .is_some_and(|hold| hold.verb == HoldVerb::Delegate && hold.start_at.is_none())
}

fn prerequisites_already_met(
    tx: &rusqlite::Transaction<'_>,
    plan: &DispatchPlan,
) -> Result<bool, StoreError> {
    let policy = plan.on_blocker_failure;
    let prerequisites = plan
        .dependencies
        .iter()
        .map(|id| {
            let (state, started) = tx.query_row(
                "SELECT state,shipped_prompt IS NOT NULL FROM tasks WHERE id=?",
                [id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
            )?;
            Ok(DependencyBlocker {
                id: id.clone(),
                state: serde_json::from_str(&format!("\"{state}\""))
                    .map_err(|error| StoreError::Refusal(format!("invalid task state: {error}")))?,
                started,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    Ok(dependencies::prerequisites_met(policy, &prerequisites))
}

fn kind_string(kind: TaskKind) -> &'static str {
    match kind {
        TaskKind::Delegated => "delegated",
        TaskKind::Orchestrator => "orchestrator",
    }
}

fn hold_verb_string(verb: HoldVerb) -> &'static str {
    match verb {
        HoldVerb::Resume => "resume",
        HoldVerb::Delegate => "delegate",
    }
}

fn encode<T: Serialize>(value: &T) -> Result<String, DispatchError> {
    serde_json::to_string(value)
        .map_err(|error| DispatchError::Refusal(format!("invalid task JSON: {error}")))
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, sync::Arc};

    use oga_domain::{Profile, Provider};
    use oga_store::Store;
    use tempfile::tempdir;

    use super::*;

    fn profile(command: Vec<String>) -> Profile {
        Profile {
            id: "fake".into(),
            label: "Fake".into(),
            provider: Provider::Claude,
            default_model: "fake-model".into(),
            enabled: true,
            env: BTreeMap::new(),
            capabilities: vec![],
            command: Some(command),
        }
    }

    /// Write the switch the user would flip in Settings.
    fn switch(store: &Store, model: &str, on: bool) {
        store
            .repositories()
            .settings()
            .put(
                &oga_config::canonical_cwd(oga_config::global_cwd())
                    .display()
                    .to_string(),
                oga_config::MODEL_SETTINGS_KEY,
                &serde_json::json!({ "profiles": { "fake": { "modelEnabled": { model: on } } } })
                    .to_string(),
                "2026-01-01T00:00:00Z",
            )
            .expect("model setting");
    }

    fn service() -> (tempfile::TempDir, Dispatcher) {
        let (directory, dispatcher) = service_with_nothing_on();
        switch(&dispatcher.store, "fake-model", true);
        (directory, dispatcher)
    }

    fn service_with_nothing_on() -> (tempfile::TempDir, Dispatcher) {
        let directory = tempdir().expect("temporary directory");
        let store = Arc::new(Store::open_writable(directory.path().join("oga.db")).expect("store"));
        store
            .repositories()
            .profiles()
            .insert(
                &profile(vec![
                    "sh".into(),
                    "-c".into(),
                    "sleep 0.05; printf 'finished\\nOGA_RESULT: completed\\n'".into(),
                ]),
                "2026-01-01T00:00:00Z",
            )
            .expect("profile");
        (directory, Dispatcher::new(store, ProviderRunner::default()))
    }

    #[tokio::test]
    async fn a_model_nobody_turned_on_never_runs() {
        let (directory, dispatcher) = service_with_nothing_on();
        let refusal = dispatcher
            .dispatch(DispatchRequest::new(
                "fake",
                "do the thing",
                directory.path(),
            ))
            .await
            .expect_err("dispatch refused");

        assert!(
            refusal
                .to_string()
                .contains("fake-model is not turned on for fake"),
            "{refusal}"
        );
        assert!(refusal.to_string().contains("Open Settings"), "{refusal}");
        // A refusal, not a task that quietly went somewhere else.
        let tasks: i64 = dispatcher
            .store
            .with_connection(|connection| {
                Ok(connection.query_row("SELECT COUNT(*) FROM tasks", [], |row| row.get(0))?)
            })
            .expect("task count");
        assert_eq!(tasks, 0);
    }

    #[tokio::test]
    async fn switching_a_model_off_again_stops_the_next_dispatch() {
        let (directory, dispatcher) = service();
        dispatcher
            .dispatch(DispatchRequest::new("fake", "first", directory.path()))
            .await
            .expect("dispatched while on");

        switch(&dispatcher.store, "fake-model", false);
        let refusal = dispatcher
            .dispatch(DispatchRequest::new("fake", "second", directory.path()))
            .await
            .expect_err("dispatch refused");

        assert!(
            refusal
                .to_string()
                .contains("fake-model is not turned on for fake"),
            "{refusal}"
        );
    }

    #[tokio::test]
    async fn dispatch_creates_and_runs_a_task() {
        let (directory, dispatcher) = service();
        let task = dispatcher
            .dispatch_and_wait(
                DispatchRequest::new("fake", "do the thing", directory.path())
                    .title("A task")
                    .tldr("Do the thing"),
            )
            .await
            .expect("task completed");
        assert_eq!(task.state, TaskState::Completed);
        assert_eq!(task.output, "finished");
        assert_eq!(task.title.as_deref(), Some("A task"));
        assert_eq!(task.tldr.as_deref(), Some("Do the thing"));
        assert!(task.shipped_prompt.as_deref().is_some_and(|prompt| {
            prompt.contains("do the thing")
                && !prompt.contains("If the requested work is fully done")
        }));
        assert_eq!(
            task.completion.expect("completion").code,
            CompletionCode::Completed
        );
    }

    #[tokio::test]
    async fn dispatch_releases_a_dependent_after_completion() {
        let (directory, dispatcher) = service();
        let blocker = dispatcher
            .dispatch(DispatchRequest::new(
                "fake",
                "finish first",
                directory.path(),
            ))
            .await
            .expect("blocker dispatched");
        let dependent = dispatcher
            .dispatch(
                DispatchRequest::new("fake", "finish second", directory.path())
                    .depends_on([blocker.task.id.clone()]),
            )
            .await
            .expect("dependent dispatched");
        assert!(!dependent.launched);

        for _ in 0..100 {
            let task = dispatcher.task(&dependent.task.id).expect("dependent task");
            if task.state.settled() {
                assert_eq!(task.state, TaskState::Completed);
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("dependent task did not settle");
    }

    /// Dispatches one task against a worker whose only behaviour is to die
    /// with `message`, and waits for the broker to park it.
    async fn park_a_failing_run(
        message: &str,
    ) -> (tempfile::TempDir, Dispatcher, oga_domain::TaskHold, Task) {
        let (directory, dispatcher) = service_with_nothing_on();
        dispatcher
            .store
            .repositories()
            .profiles()
            .insert(
                &Profile {
                    id: "limited".into(),
                    label: "Limited".into(),
                    provider: Provider::Claude,
                    default_model: "limited-model".into(),
                    enabled: true,
                    env: BTreeMap::new(),
                    capabilities: vec![],
                    command: Some(vec![
                        "sh".into(),
                        "-c".into(),
                        format!("printf '{message}\\n' 1>&2; exit 1"),
                    ]),
                },
                "2026-01-01T00:00:00Z",
            )
            .expect("profile");
        dispatcher
            .store
            .repositories()
            .settings()
            .put(
                &oga_config::canonical_cwd(oga_config::global_cwd())
                    .display()
                    .to_string(),
                oga_config::MODEL_SETTINGS_KEY,
                &serde_json::json!({
                    "profiles": { "limited": { "modelEnabled": { "limited-model": true } } }
                })
                .to_string(),
                "2026-01-01T00:00:00Z",
            )
            .expect("model setting");

        let dispatched = dispatcher
            .dispatch(DispatchRequest::new(
                "limited",
                "do the thing",
                directory.path(),
            ))
            .await
            .expect("dispatched");
        assert!(dispatched.launched);

        for _ in 0..400 {
            let task = dispatcher.task(&dispatched.task.id).expect("task");
            if task.state == TaskState::Pending {
                let hold = crate::holds::get_hold(&dispatcher.store, &task.id)
                    .expect("hold lookup")
                    .expect("hold armed");
                return (directory, dispatcher, hold, task);
            }
            assert_ne!(
                task.state,
                TaskState::Failed,
                "task died instead of waiting"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("task never parked on a hold");
    }

    #[tokio::test]
    async fn a_rate_limited_run_gets_a_hold_instead_of_dying() {
        let (_directory, _dispatcher, hold, task) =
            park_a_failing_run("rate limit reached \u{b7} resets in 30 minutes").await;
        assert_eq!(hold.verb, HoldVerb::Resume);
        assert_eq!(hold.await_profile.as_deref(), Some("limited"));
        assert_eq!(hold.await_model.as_deref(), Some("limited-model"));
        assert!(
            hold.note.starts_with("Waiting for usage to reset"),
            "unexpected wait reason: {}",
            hold.note
        );
        assert_eq!(
            task.completion.expect("completion").code,
            CompletionCode::RateLimit
        );
    }

    #[tokio::test]
    async fn a_wait_for_a_weekly_reset_names_the_day_it_resumes() {
        let reset = chrono::Utc::now() + chrono::Duration::days(3);
        for resets in [
            format!("resets {} at 11pm (UTC)", reset.format("%b %-d")),
            "resets in 3 days".to_owned(),
        ] {
            let (_directory, _dispatcher, hold, _task) =
                park_a_failing_run(&format!("rate limit reached \u{b7} {resets}")).await;
            let resumes = hold
                .start_at
                .as_deref()
                .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                .expect("resume time");
            assert_eq!(
                resumes.with_timezone(&chrono::Utc).date_naive(),
                reset.date_naive(),
                "{resets}"
            );
            let day = resumes.with_timezone(&chrono::Local).format("%a %H:%M");
            assert_eq!(
                hold.note,
                format!("Waiting for usage to reset \u{b7} resumes {day}")
            );
        }
    }

    #[tokio::test]
    async fn a_scheduled_task_waits_for_its_start_time_and_then_runs() {
        let (directory, dispatcher) = service();
        let dispatched = dispatcher
            .dispatch(
                DispatchRequest::new("fake", "do the thing later", directory.path()).start_at("4h"),
            )
            .await
            .expect("dispatched");
        assert!(!dispatched.launched);
        assert_eq!(dispatched.task.state, TaskState::Pending);
        let hold = crate::holds::get_hold(&dispatcher.store, &dispatched.task.id)
            .expect("hold lookup")
            .expect("hold armed");
        assert_eq!(hold.verb, HoldVerb::Delegate);
        assert_eq!(hold.args.scheduled, Some(true));
        assert!(hold.start_at.is_some());
        assert!(
            hold.note.starts_with("Starts "),
            "unexpected wait reason: {}",
            hold.note
        );
        assert_eq!(
            dispatcher
                .task(&dispatched.task.id)
                .expect("task")
                .hold
                .expect("hold view")
                .kind,
            oga_domain::HoldViewKind::Time
        );

        let clock = crate::holds::FixedClock::new(SystemTime::now());
        let sweep = HoldSweep::with_clock(dispatcher.store.clone(), clock.clone());
        assert!(
            sweep.sweep().expect("early sweep").released.is_empty(),
            "the start time has not come yet"
        );

        clock.advance(Duration::from_secs(4 * 60 * 60 + 1));
        let report = sweep.sweep().expect("release sweep");
        assert_eq!(
            report
                .released
                .iter()
                .map(|hold| hold.task_id.as_str())
                .collect::<Vec<_>>(),
            vec![dispatched.task.id.as_str()]
        );
        assert_eq!(
            dispatcher.task(&dispatched.task.id).expect("task").state,
            TaskState::Queued
        );
    }

    #[tokio::test]
    async fn resuming_a_scheduled_task_starts_it_without_waiting() {
        let (directory, dispatcher) = service();
        let dispatched = dispatcher
            .dispatch(
                DispatchRequest::new("fake", "do the thing later", directory.path()).start_at("2d"),
            )
            .await
            .expect("dispatched");
        assert_eq!(dispatched.task.state, TaskState::Pending);

        let task = dispatcher
            .resume(ResumeRequest::new(dispatched.task.id.clone()))
            .await
            .expect("resumed");
        assert_ne!(task.state, TaskState::Pending);
        assert!(
            crate::holds::get_hold(&dispatcher.store, &dispatched.task.id)
                .expect("hold lookup")
                .is_none(),
            "starting it now drops the wait"
        );
    }

    #[tokio::test]
    async fn a_start_time_that_has_passed_is_refused() {
        let (directory, dispatcher) = service();
        let refusal = dispatcher
            .dispatch(
                DispatchRequest::new("fake", "do the thing later", directory.path())
                    .start_at("2020-01-01T00:00:00.000Z"),
            )
            .await
            .expect_err("dispatch refused");
        assert!(refusal.to_string().contains("already past"), "{refusal}");
    }

    #[tokio::test]
    async fn a_run_the_network_killed_waits_for_the_connection() {
        let (_directory, dispatcher, hold, task) = park_a_failing_run("connection refused").await;
        assert_eq!(hold.verb, HoldVerb::Resume);
        assert_eq!(hold.note, "Waiting for network");
        let network = hold.args.network.expect("network bookkeeping");
        assert_eq!(network.attempt, 0);
        assert_eq!(
            network.original_error.as_deref(),
            Some("connection refused")
        );
        assert_eq!(
            task.completion.expect("completion").code,
            CompletionCode::Network
        );
        let events = dispatcher
            .store
            .repositories()
            .events()
            .list(&task.id)
            .expect("events");
        assert!(
            events
                .iter()
                .any(|event| event.kind == "network_retry_scheduled"),
            "the give-up budget is counted in the trace"
        );
    }

    /// The change lands after the run failed and before Oga moves the task, so
    /// Oga acts on the failure as it read it.
    #[tokio::test]
    async fn an_automatic_move_leaves_a_task_that_moved_on_alone() {
        let (_directory, dispatcher, _hold, parked) =
            park_a_failing_run("usage limit reached").await;
        let set = |columns: &str| {
            dispatcher
                .store
                .transaction(|tx| {
                    tx.execute("DELETE FROM task_holds WHERE task_id=?", [&parked.id])?;
                    tx.execute(
                        &format!("UPDATE tasks SET {columns} WHERE id=?"),
                        [&parked.id],
                    )?;
                    Ok(())
                })
                .expect("change");
        };
        switch(&dispatcher.store, "fake-model", true);
        let ending = serde_json::to_string(&parked.completion).expect("ending");
        let as_failed = format!(
            "state='failed',profile_id='limited',model='limited-model',archived_at=NULL,completion_json='{ending}'"
        );
        set(&as_failed);
        let failed = dispatcher.task(&parked.id).expect("failed task");

        for (change, columns) in [
            (
                "handed off by its owner",
                "state='queued',model='another-model',completion_json=NULL",
            ),
            (
                "handed off and already running",
                "state='running',model='another-model',completion_json=NULL",
            ),
            ("handed off and failed there", "model='another-model'"),
            (
                "resumed, then cancelled",
                "state='cancelled',completion_json=NULL",
            ),
            ("archived", "archived_at='2026-01-02T00:00:00.000Z'"),
        ] {
            set(&as_failed);
            set(columns);
            let moved_on = dispatcher.task(&parked.id).expect("changed task");

            assert!(!dispatcher.move_to_free_worker(&failed).await, "{change}");
            assert!(dispatcher.park_rate_limited(&failed).await, "{change}");

            assert_eq!(
                dispatcher.task(&parked.id).expect("task"),
                moved_on,
                "{change}"
            );
        }

        set(&as_failed);
        assert!(
            dispatcher.move_to_free_worker(&failed).await,
            "a task nobody touched still moves"
        );
        assert_eq!(
            dispatcher.task(&parked.id).expect("task").profile_id,
            "fake"
        );
    }

    #[tokio::test]
    async fn a_lost_connection_leaves_a_task_that_was_handed_off_alone() {
        let (_directory, dispatcher, _hold, parked) =
            park_a_failing_run("connection refused").await;
        let set = |columns: &str| {
            dispatcher
                .store
                .transaction(|tx| {
                    tx.execute("DELETE FROM task_holds WHERE task_id=?", [&parked.id])?;
                    tx.execute(
                        &format!("UPDATE tasks SET {columns} WHERE id=?"),
                        [&parked.id],
                    )?;
                    Ok(())
                })
                .expect("change");
        };
        set("state='failed'");
        let failed = dispatcher.task(&parked.id).expect("failed task");
        set("state='queued',model='another-model',completion_json=NULL");

        assert!(dispatcher.park_disconnected(&failed));

        assert_eq!(
            dispatcher.task(&parked.id).expect("task").state,
            TaskState::Queued
        );
        assert_eq!(dispatcher.network_parks(&parked.id), 1);
    }
}
