//! Resume and fresh-session reseed transitions.

use oga_domain::{HoldArgs, HoldVerb, Profile, Task, TaskHold, TaskScope, TaskState};
use oga_store::append_event;
use serde_json::json;

use crate::{
    ContinuationError, close_attempt,
    dispatch::Dispatcher,
    encode_store,
    handoff_brief::{FreshSessionCause, HandoffBriefOptions, handoff_brief},
    holds,
    lifecycle::now_iso,
    require_existing_worktree, require_profile, require_scope_inside, require_task, resume_prompt,
    schedule::{StartAt, parse_start_at},
    validate_model, waiting,
};

/// What a rearmed task is told when it was rearmed without an instruction.
const REARM_INSTRUCTION: &str = "The tasks this one waits on ran again. Redo your brief from the current state of the work: check what is there now, and finish what is missing or out of date.";

#[derive(Debug, Clone, Default)]
pub struct ResumeRequest {
    pub task_id: String,
    pub instruction: Option<String>,
    pub scope: Option<TaskScope>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub timeout_ms: Option<u64>,
    pub start_at: Option<String>,
}

impl ResumeRequest {
    pub fn new(task_id: impl Into<String>) -> Self {
        Self {
            task_id: task_id.into(),
            ..Self::default()
        }
    }

    pub fn instruction(mut self, instruction: impl Into<String>) -> Self {
        self.instruction = Some(instruction.into());
        self
    }

    pub fn scope(mut self, scope: TaskScope) -> Self {
        self.scope = Some(scope);
        self
    }

    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    pub fn effort(mut self, effort: impl Into<String>) -> Self {
        self.effort = Some(effort.into());
        self
    }

    pub fn timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }

    pub fn start_at(mut self, start_at: impl Into<String>) -> Self {
        self.start_at = Some(start_at.into());
        self
    }
}

pub async fn resume(
    dispatcher: &Dispatcher,
    request: ResumeRequest,
) -> Result<Task, ContinuationError> {
    let old = require_task(dispatcher.store(), &request.task_id)?;
    require_scope_inside(request.scope.as_ref()).map_err(ContinuationError::Refusal)?;
    if !matches!(
        old.state,
        TaskState::Failed
            | TaskState::Cancelled
            | TaskState::Blocked
            | TaskState::Completed
            | TaskState::Pending
    ) {
        return Err(ContinuationError::Refusal(format!(
            "task cannot be resumed from state {}: {}",
            old.state.as_str(),
            old.id
        )));
    }
    let instruction = request
        .instruction
        .as_deref()
        .map(str::trim)
        .filter(|instruction| !instruction.is_empty())
        .map(str::to_owned);
    // Starting a held resume early runs the instruction it was held with.
    let instruction = match instruction {
        None if old.state == TaskState::Pending => {
            holds::get_hold(dispatcher.store(), &old.id)?.and_then(|hold| hold.args.instruction)
        }
        instruction => instruction,
    };
    if old.state == TaskState::Completed && instruction.is_none() {
        return Err(ContinuationError::Refusal(format!(
            "task cannot be resumed without an instruction: {}",
            old.id
        )));
    }
    let (profile, session, recreated_worktree) =
        prepare_reopen(dispatcher, &old, old.archived_at.is_some()).await?;
    let model = request
        .model
        .as_deref()
        .map(validate_model)
        .transpose()?
        .unwrap_or_else(|| old.model.clone());
    if let Some(timeout_ms) = request.timeout_ms
        && !(1..=86_400_000).contains(&timeout_ms)
    {
        return Err(ContinuationError::Refusal(
            "timeoutMs must be an integer between 1 and 86400000".into(),
        ));
    }
    let effort = request
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|effort| !effort.is_empty())
        .map(str::to_owned)
        .or_else(|| old.effort.clone());
    if let Some(start_at) = request.start_at.as_deref() {
        // A held resume replays its instruction and nothing else, so settings
        // stated now would be dropped the moment the hold releases.
        let dropped: Vec<&str> = [
            request.model.is_some().then_some("model"),
            request.effort.is_some().then_some("effort"),
            request.timeout_ms.is_some().then_some("timeoutMs"),
            request.scope.is_some().then_some("scope"),
        ]
        .into_iter()
        .flatten()
        .collect();
        if !dropped.is_empty() {
            return Err(ContinuationError::Refusal(format!(
                "a scheduled resume carries only its instruction: {} — {} would be lost when it starts; resume without startAt to change them",
                old.id,
                dropped.join(" and ")
            )));
        }
        return hold_until(dispatcher, &old, instruction, start_at);
    }
    let previous_state = old.state;
    let scope_updated = request.scope.is_some();
    let scope = request.scope.unwrap_or_else(|| old.scope.clone());
    reopen(
        dispatcher,
        old,
        Reopen {
            profile,
            session,
            instruction,
            scope,
            scope_updated,
            model,
            model_updated: request.model.is_some(),
            effort,
            effort_updated: request.effort.is_some(),
            timeout_ms: request.timeout_ms,
            previous_state,
            allow_running: false,
            recreated_worktree,
        },
    )
    .await
}

/// Starts the next instruction queued behind a task whose clean run ended,
/// reopening its provider session or rebuilding the brief when none was
/// captured.
pub(crate) async fn continue_follow_up(
    dispatcher: &Dispatcher,
    task_id: &str,
    instruction: String,
) -> Result<Task, ContinuationError> {
    let old = require_task(dispatcher.store(), task_id)?;
    if old.state != TaskState::Running {
        return Err(ContinuationError::Refusal(format!(
            "task {} is not waiting to continue; it is {}",
            old.id,
            old.state.as_str()
        )));
    }
    let (profile, session, recreated_worktree) =
        prepare_reopen(dispatcher, &old, old.archived_at.is_some()).await?;
    let model = old.model.clone();
    let effort = old.effort.clone();
    let scope = old.scope.clone();
    reopen(
        dispatcher,
        old,
        Reopen {
            profile,
            session,
            instruction: Some(instruction),
            scope,
            scope_updated: false,
            model,
            model_updated: false,
            effort,
            effort_updated: false,
            timeout_ms: None,
            previous_state: TaskState::Completed,
            allow_running: true,
            recreated_worktree,
        },
    )
    .await
}

/// Starts a rearmed task whose prerequisites all completed again: it continues
/// its session with the instruction given at rearm time. Claiming the hold is
/// the release, so a task two settles both find ready starts once. A run that
/// cannot start lands the task blocked with the reason.
pub(crate) async fn resume_rearmed(
    dispatcher: &Dispatcher,
    hold: &TaskHold,
) -> Result<Option<Task>, ContinuationError> {
    let Some(rearm) = &hold.args.rearm else {
        return Ok(None);
    };
    if !holds::claim_hold(dispatcher.store(), hold, &now_iso())? {
        return Ok(None);
    }
    let old = require_task(dispatcher.store(), &hold.task_id)?;
    let started = async {
        let (profile, session, recreated_worktree) = prepare_reopen(dispatcher, &old, true).await?;
        let instruction = hold
            .args
            .instruction
            .clone()
            .unwrap_or_else(|| REARM_INSTRUCTION.to_owned());
        reopen(
            dispatcher,
            old.clone(),
            Reopen {
                profile,
                session,
                instruction: Some(instruction),
                scope: old.scope.clone(),
                scope_updated: false,
                model: old.model.clone(),
                model_updated: false,
                effort: old.effort.clone(),
                effort_updated: false,
                timeout_ms: None,
                previous_state: rearm.previous_state,
                allow_running: false,
                recreated_worktree,
            },
        )
        .await
    }
    .await;
    match started {
        Ok(task) => Ok(Some(task)),
        Err(error) => {
            let reason = format!("rearmed run could not start: {}", error.message());
            holds::block_held_task(dispatcher.store(), &old, &reason, false, &now_iso())?;
            dispatcher.settle_dependents(&require_task(dispatcher.store(), &old.id)?);
            Err(error)
        }
    }
}

/// The profile and session a reopen runs on, and whether its checkout had to
/// be recreated. A follow-up and a resume share every check here.
async fn prepare_reopen(
    dispatcher: &Dispatcher,
    old: &Task,
    recreate_missing_worktree: bool,
) -> Result<(Profile, Option<String>, bool), ContinuationError> {
    let mut recreated_worktree = false;
    if let Some(worktree) = old
        .worktree
        .as_ref()
        .filter(|worktree| !worktree.deferred())
    {
        if !std::path::Path::new(&worktree.path).join(".git").exists() {
            if recreate_missing_worktree {
                oga_worktree::recreate_task_worktree(worktree).await?;
                recreated_worktree = true;
            } else {
                require_existing_worktree(old)?;
            }
        } else {
            require_existing_worktree(old)?;
        }
    }
    let profile = require_profile(dispatcher.store(), &old.profile_id)?;
    let session = old.continuable_session().map(str::to_owned);
    if session.is_some() && profile.command.is_some() {
        return Err(ContinuationError::Refusal(format!(
            "profile {} runs a custom command; provider sessions are never captured, so it cannot be continued",
            profile.id
        )));
    }
    Ok((profile, session, recreated_worktree))
}

struct Reopen {
    profile: Profile,
    session: Option<String>,
    instruction: Option<String>,
    scope: TaskScope,
    scope_updated: bool,
    model: String,
    model_updated: bool,
    effort: Option<String>,
    effort_updated: bool,
    timeout_ms: Option<u64>,
    previous_state: TaskState,
    allow_running: bool,
    recreated_worktree: bool,
}

/// Moves a task out of its ending and launches it with the given instruction.
async fn reopen(
    dispatcher: &Dispatcher,
    old: Task,
    request: Reopen,
) -> Result<Task, ContinuationError> {
    let Reopen {
        profile,
        session,
        instruction,
        scope,
        scope_updated,
        model,
        model_updated,
        effort,
        effort_updated,
        timeout_ms,
        previous_state,
        allow_running,
        recreated_worktree,
    } = request;
    let now = now_iso();
    let attempts = close_attempt(&old, &now, false);
    let attempts_json = encode_store(&attempts)?;
    let scope_json = encode_store(&scope)?;
    let was_archived = old.archived_at.is_some();
    let launch_instruction = instruction
        .clone()
        .unwrap_or_else(|| crate::dispatch::CONTINUE_INSTRUCTION.to_owned());
    let states = if allow_running {
        "'failed','cancelled','blocked','completed','pending','running'"
    } else {
        "'failed','cancelled','blocked','completed','pending'"
    };
    dispatcher.store().transaction(|tx| {
        let changed = tx.execute(
            &format!(
                "UPDATE tasks SET state='queued',output='',error=NULL,question=NULL,completion_json=NULL,attempts_json=?,timeout_ms=COALESCE(?,timeout_ms),scope_json=?,model=?,effort=?,archived_at=NULL,updated_at=? WHERE id=? AND state IN ({states})"
            ),
            rusqlite::params![
                attempts_json,
                timeout_ms,
                scope_json,
                model,
                effort,
                now,
                old.id,
            ],
        )?;
        if changed != 1 {
            return Err(oga_store::StoreError::Refusal(format!(
                "task cannot be resumed: {}",
                old.id
            )));
        }
        if old.state == TaskState::Pending
            && tx.execute("DELETE FROM task_holds WHERE task_id=?", [old.id.as_str()])? == 1
        {
            append_event(
                tx,
                &old.id,
                "hold_released",
                TaskState::Pending,
                &json!({"forced": true}),
                &now,
                None,
            )?;
        }
        if was_archived {
            append_event(
                tx,
                &old.id,
                "unarchived",
                TaskState::Queued,
                &json!({"reason": "resumed"}),
                &now,
                None,
            )?;
        }
        if recreated_worktree {
            append_event(
                tx,
                &old.id,
                "worktree_recreated",
                TaskState::Queued,
                &json!({
                    "worktree": old.worktree.as_ref().map(|value| value.path.clone()),
                    "branch": old.worktree.as_ref().map(|value| value.branch.clone()),
                }),
                &now,
                None,
            )?;
        }
        let mut resumed_payload = json!({
            "previousState": old.state,
            "attempt": attempts.len(),
        });
        if scope_updated {
            resumed_payload["scopeUpdated"] = json!(true);
        }
        if model_updated {
            resumed_payload["model"] = json!(model);
        }
        if effort_updated {
            resumed_payload["effort"] = json!(effort);
        }
        if let Some(instruction) = &instruction {
            resumed_payload["instruction"] = json!(instruction);
        }
        append_event(
            tx,
            &old.id,
            "resumed",
            TaskState::Queued,
            &resumed_payload,
            &now,
            None,
        )?;
        Ok(())
    })?;
    let task = require_task(dispatcher.store(), &old.id)?;
    // The row has left its ending, so the dependents that ending dropped go
    // back to waiting. After the transition, never before: a dependent restored
    // while this task still read `failed` would be dropped again.
    dispatcher.restore_dropped_dependents(&task);
    // No session to reopen: a short "continue" instruction gives the worker
    // nothing to work from, so the full brief — the original task plus a
    // summary of the prior run — is rebuilt and shipped instead.
    let prompt = if session.is_none() {
        let events = dispatcher.store().repositories().events().list(&old.id)?;
        let fresh = handoff_brief(
            &Task {
                state: old.state,
                output: old.output.clone(),
                error: old.error.clone(),
                question: old.question.clone(),
                completion: old.completion.clone(),
                ..task.clone()
            },
            &events,
            profile.provider,
            &HandoffBriefOptions {
                same_account: true,
                instruction: Some(instruction.clone().unwrap_or_default()),
                fresh_session_cause: Some(
                    if previous_state == oga_domain::TaskState::Pending
                        || old
                            .completion
                            .as_ref()
                            .and_then(|completion| completion.dependency_blocked)
                            .unwrap_or(false)
                    {
                        FreshSessionCause::NotStarted
                    } else {
                        FreshSessionCause::SessionNotCaptured
                    },
                ),
            },
        );
        let fallback_now = now_iso();
        dispatcher.store().transaction(|tx| {
            append_event(
                tx,
                &task.id,
                "resume_fallback",
                task.state,
                &json!({
                    "reason": "session_not_captured",
                    "tier": fresh.tier,
                    "chars": fresh.chars,
                }),
                &fallback_now,
                None,
            )?;
            Ok(())
        })?;
        fresh.prompt
    } else {
        resume_prompt(
            previous_state,
            &launch_instruction,
            old.shipped_prompt.is_some(),
        )
    };
    dispatcher.launch_continuation(
        task.clone(),
        profile,
        crate::prompt::WorkerPromptInput {
            task: prompt,
            ..crate::prompt::WorkerPromptInput::default()
        },
        session,
    );
    Ok(task)
}

/// Parks the resume behind a hold instead of running it. `rate_limit` keys the
/// release on the account rather than the clock alone — the reset time is only
/// the first place to look, and the sweep will not start a run into an account
/// still reporting no usage.
fn hold_until(
    dispatcher: &Dispatcher,
    old: &Task,
    instruction: Option<String>,
    start_at: &str,
) -> Result<Task, ContinuationError> {
    let now_ms = oga_routing::now_ms();
    let start_at = parse_start_at(start_at, now_ms).map_err(ContinuationError::Refusal)?;
    let (until, await_profile, note) = match start_at {
        StartAt::At(instant) => {
            let note = waiting::scheduled_start_note(&instant);
            (instant, None, note)
        }
        StartAt::WhenUsageResets => {
            let next = waiting::rate_limit_next_try(dispatcher.store(), old, now_ms);
            let note = waiting::rate_limit_wait_note(&next);
            (next.at, Some(old.profile_id.clone()), note)
        }
    };
    let scheduled = await_profile.is_none();
    let now = now_iso();
    let hold = TaskHold {
        task_id: old.id.clone(),
        verb: HoldVerb::Resume,
        args: HoldArgs {
            instruction,
            scheduled: scheduled.then_some(true),
            ..HoldArgs::default()
        },
        start_at: Some(until.clone()),
        await_model: await_profile.as_ref().map(|_| old.model.clone()),
        await_profile,
        expires_at: holds::expiry_after(&until, now_ms),
        next_check_at: until,
        probe_count: 0,
        note,
        created_at: now.clone(),
        updated_at: now,
    };
    if !holds::arm_hold(dispatcher.store(), &hold, old)? {
        return Err(ContinuationError::Refusal(format!(
            "task changed while its resume was being scheduled: {}. Check it, then resume it again",
            old.id
        )));
    }
    require_task(dispatcher.store(), &old.id)
}
