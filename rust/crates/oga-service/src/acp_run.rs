//! One run over ACP: open or restore the agent's session, send the prompt
//! once, and settle the task from the agent's answer.
//!
//! The prompt turn decides the task, not the process: an agent is a server and
//! may stay up after it answers, so the run ends it once the turn is over and
//! only then settles. A failure after the prompt was written is reported, never
//! run again, because the turn may already have happened.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use oga_acp::{
    AcpConfig, AcpError, AcpPolicy, AcpSession, AgentRelease, Decision, Launch, PolicyFuture,
    Refusal, SentPrompt, SessionSetting, SessionStart, Stage, Steered,
    schema::{
        AgentCapabilities, ContentBlock, HttpHeader, McpServer, McpServerHttp, PermissionOption,
        PermissionOptionKind, RequestPermissionRequest, SessionId, SessionNotification,
        SessionUpdate, StopReason, ToolKind,
    },
};
use oga_domain::{
    AcpAgentIdentity, AcpRestore, AcpSteering, CompletionCode, Profile, Provider, Task, TaskScope,
    TaskState, TaskTransport, TaskWorker, Transport, TransportReason,
};
use oga_events::ModelRecovery;
use oga_providers::{
    AcpAdapter, AcpLaunch, AcpVersions, NO_FINAL_MESSAGE, OPENCODE_ADAPTER, Usage,
    skill_directories,
};
use oga_runner::{ProviderRunner, RunRequest, Termination};
use oga_store::{Store, StoreError, append_event};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::{
    acp_question::{Answer, Questions, Step, TurnClock, Verdict, Waiting, permission_question},
    lifecycle::{
        ActiveRun, ActiveRuns, LifecycleError, MAX_ABORT_RETRIES, RunOutcome, Settlement,
        broker_base_url, completion, encode, iso_from_unix_millis, load_task, now_iso,
        record_profile_outcome, settle_task, worker_env,
    },
    prompt::{
        WorkerOutcome, classify_failure, interpret_worker_outcome, is_out_of_allowance,
        rate_limit_reset_at,
    },
    shell_scope::normalize,
    transport::{self, AcpStart},
};

/// The longest task timeout bounds a turn with no explicit timeout.
const LONGEST_TURN: Duration = Duration::from_secs(24 * 60 * 60);

/// The transport's own bound on a turn that may wait on a person, who has no
/// deadline to answer by.
const ANSWERED_TURN_BACKSTOP: Duration = Duration::from_secs(365 * 24 * 60 * 60);

pub(crate) enum AcpEnd {
    Settled(Box<RunOutcome>),
    /// ACP never became usable, no prompt was written, and this run may use
    /// the command line instead. Carries the decision to record first.
    FallBack(TaskTransport),
}

pub(crate) struct AcpTurn<'a> {
    pub(crate) store: &'a Arc<Store>,
    pub(crate) runner: &'a ProviderRunner,
    /// The claimed, running task.
    pub(crate) task: &'a Task,
    pub(crate) profile: &'a Profile,
    pub(crate) adapter: &'a AcpAdapter,
    pub(crate) start: AcpStart,
    /// Whether this run is one that may hand the work to the command line at
    /// all, before how far ACP got is weighed.
    pub(crate) may_fall_back: bool,
    pub(crate) prompt: &'a str,
    pub(crate) turn_id: i64,
    pub(crate) active: &'a ActiveRuns,
}

pub(crate) enum Delivered {
    /// The worker took it into the turn it is running.
    InTurn,
    /// It never reached the turn, in the agent's words or the client's.
    Missed(String),
}

pub(crate) struct AcpRun {
    session: AcpSession,
    steers: Arc<Steers>,
    /// Instructions handed over as their own prompt, still to be answered.
    joined: Mutex<Vec<SentPrompt>>,
    questions: Arc<Questions>,
    scope: Arc<LiveScope>,
    cancelled: AtomicBool,
}

/// How this agent takes an instruction into a turn it is already running, and
/// how many it was sent.
#[derive(Default)]
struct Steers {
    how: Option<AcpSteering>,
    sent: AtomicUsize,
}

impl Steers {
    fn sent(&self) -> usize {
        self.sent.load(Ordering::SeqCst)
    }
}

impl AcpRun {
    /// What the worker may touch from its next request on.
    pub(crate) fn set_scope(&self, scope: TaskScope) {
        self.scope.replace(scope);
    }

    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.questions.close();
        self.session.cancel();
        self.session.process().terminate(Termination::Cancelled);
    }

    pub(crate) async fn steer(&self, instruction: &str) -> Delivered {
        let blocks = vec![ContentBlock::from(instruction.to_owned())];
        // Counted first, so an answer that ends while it travels is not missed.
        self.steers.sent.fetch_add(1, Ordering::SeqCst);
        match self.steers.how {
            Some(AcpSteering::Extension) => match self.session.steer(blocks).await {
                Ok(Steered::Injected) => Delivered::InTurn,
                Ok(Steered::Elsewhere(outcome)) => Delivered::Missed(missed(&outcome)),
                Err(error) => Delivered::Missed(error.to_string()),
            },
            Some(AcpSteering::Prompt) => match self.session.send_prompt(blocks) {
                Ok(sent) => {
                    self.joined
                        .lock()
                        .expect("joined prompt lock is not poisoned")
                        .push(sent);
                    Delivered::InTurn
                }
                Err(error) => Delivered::Missed(error.to_string()),
            },
            None => Delivered::Missed("this worker only takes an instruction between runs".into()),
        }
    }

    pub(crate) fn take_question(&self) -> Option<Waiting> {
        self.questions.take()
    }

    async fn drain_joined(&self) {
        let sent = std::mem::take(
            &mut *self
                .joined
                .lock()
                .expect("joined prompt lock is not poisoned"),
        );
        for prompt in sent {
            prompt.settled().await;
        }
    }

    fn was_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

fn steering_for(adapter: &AcpAdapter, session: &AcpSession) -> Option<AcpSteering> {
    session
        .steering()
        .or_else(|| (adapter.id == OPENCODE_ADAPTER).then_some(AcpSteering::Prompt))
}

fn missed(outcome: &str) -> String {
    match outcome {
        "promptRequired" => "the run had already finished",
        "startedNewTurn" => "the worker put it in a run of its own",
        _ => "the worker did not take it",
    }
    .to_owned()
}

enum TurnEnd {
    Answered(Result<oga_acp::schema::PromptResponse, AcpError>),
    TimedOut,
}

pub(crate) async fn run(turn: AcpTurn<'_>) -> Result<AcpEnd, LifecycleError> {
    let AcpTurn {
        store,
        runner,
        task,
        profile,
        adapter,
        ..
    } = &turn;
    let acp_launch = AcpLaunch {
        profile,
        model: &task.model,
        effort: task.effort.as_deref(),
        cwd: &task.cwd,
    };
    if let Some(reason) = adapter.incompatibility_for(&acp_launch) {
        return open_failed(
            &turn,
            AcpError::Unavailable {
                stage: Stage::Spawn,
                reason,
            },
        );
    }
    let request =
        RunRequest::from_command(profile.provider, adapter.command(&acp_launch), &task.cwd)
            .with_env(worker_env(&task.id, &task.cwd));
    let start = match &turn.start {
        AcpStart::New => SessionStart::New,
        AcpStart::Restore {
            session_id,
            how: AcpRestore::Resume,
        } => SessionStart::Resume(SessionId::new(session_id.as_str())),
        AcpStart::Restore {
            session_id,
            how: AcpRestore::Load,
        } => SessionStart::Load(SessionId::new(session_id.as_str())),
    };
    let settings = adapter
        .settings_for(&acp_launch)
        .into_iter()
        .map(|setting| SessionSetting {
            id: setting.id,
            value: setting.value,
            required: setting.required,
        })
        .collect();
    let mut launch = Launch::new(request, task.scope.clone(), start)
        .settings(settings)
        .additional_directories(adapter.directories_for(&acp_launch));
    if let Some(release) = &adapter.release {
        launch = launch.release(match &release.versions {
            AcpVersions::Lines(lines) => AgentRelease::lines(&release.agent, lines),
            AcpVersions::Build(build) => AgentRelease::build(&release.agent, build),
        });
    }
    if let Some(method_id) = &adapter.authentication {
        launch = launch.authentication(method_id);
    }
    if adapter.oga_tools {
        launch = launch.mcp_servers(vec![oga_mcp_server(&task.id)]);
    }
    let questions = Arc::new(Questions::default());
    let scope = Arc::new(LiveScope::new(task.scope.clone()));
    let policy = Arc::new(TaskPolicy {
        store: Arc::clone(store),
        task_id: task.id.clone(),
        turn_id: turn.turn_id,
        cwd: PathBuf::from(&task.cwd),
        scope: Arc::clone(&scope),
        declines_questions: adapter.declines_questions,
        skills: skill_directories(turn.profile),
        refused: Refused::default(),
        questions: Arc::clone(&questions),
    });
    let refused = Arc::clone(&policy.refused);
    let turn_bound = task.timeout_ms.map_or(LONGEST_TURN, Duration::from_millis);
    let config = AcpConfig {
        // The lifecycle enforces the task's own bound; the transport's is only
        // a backstop behind it.
        prompt_timeout: if adapter.declines_questions {
            turn_bound + Duration::from_secs(60)
        } else {
            ANSWERED_TURN_BACKSTOP
        },
        ..AcpConfig::default()
    };
    let opening_bound = config.handshake_timeout;
    let session = match AcpSession::open(runner, launch, policy, config).await {
        Ok(session) => session,
        Err(error) => return open_failed(&turn, error),
    };
    if adapter.oga_tools && !session.agent_capabilities().mcp_capabilities.http {
        session.shutdown().await;
        return open_failed(
            &turn,
            AcpError::Unavailable {
                stage: Stage::Initialize,
                reason: "the agent cannot connect to Oga's tools over HTTP".into(),
            },
        );
    }

    let mut updates = session
        .take_updates()
        .expect("a freshly opened session still has its update stream");
    // `session/load` replays the whole conversation before it answers, and an
    // agent that finishes opening a session later keeps writing to it until it
    // says so. None of that is this turn, so it is counted and dropped rather
    // than recorded.
    let mut replayed = 0usize;
    let mut opened_after = None;
    if let Some(opened) = adapter.opened_with.as_deref() {
        let waiting = Instant::now();
        match wait_for_update(&mut updates, opened, opening_bound).await {
            Some(dropped) => {
                replayed += dropped;
                opened_after = Some(waiting.elapsed());
            }
            None => {
                session.shutdown().await;
                return open_failed(
                    &turn,
                    AcpError::Unavailable {
                        stage: Stage::Session,
                        reason: "the agent never finished opening the session".into(),
                    },
                );
            }
        }
    }
    while updates.try_recv().is_ok() {
        replayed += 1;
    }
    let steering = steering_for(turn.adapter, &session);
    if let Err(error) = record_session(
        &turn,
        &acp_launch,
        &session,
        replayed,
        steering,
        opened_after,
    ) {
        session.shutdown().await;
        return Err(error);
    }

    let steers = Arc::new(Steers {
        how: steering,
        ..Steers::default()
    });
    let run = Arc::new(AcpRun {
        session,
        steers: Arc::clone(&steers),
        joined: Mutex::new(Vec::new()),
        questions,
        scope,
        cancelled: AtomicBool::new(false),
    });
    let active = ActiveRun::Acp(Arc::clone(&run));
    turn.active.insert(&task.id, active.clone());

    let mut transcript = Transcript {
        refused,
        steers,
        limits_in_calls: turn.profile.provider == Provider::Antigravity,
        ..Transcript::default()
    };
    run.questions.clock.start(turn_bound);
    let mut ended = match load_task(store, &task.id) {
        Ok(current) => {
            if current.is_none_or(|current| current.state != TaskState::Running) {
                run.cancel();
            }
            converse(
                &turn,
                &run,
                &mut updates,
                &mut transcript,
                turn.prompt,
                &run.questions.clock,
            )
            .await
        }
        Err(error) => Err(error.into()),
    };
    // An agent that ends a turn on an error of its own is still running with
    // the session open, so it is asked to carry on rather than the task failed.
    let mut retries = 0;
    while retries < MAX_ABORT_RETRIES && !run.was_cancelled() {
        let Ok(TurnEnd::Answered(Err(AcpError::TurnFailed { reason }))) = &ended else {
            break;
        };
        if transcript.rate_limit_wait().is_some() || is_out_of_allowance(reason) {
            break;
        }
        retries += 1;
        let recorded = record_turn_retry(&turn, &mut transcript, reason, retries).await;
        ended = match recorded {
            Ok(()) => {
                converse(
                    &turn,
                    &run,
                    &mut updates,
                    &mut transcript,
                    CONTINUE_AFTER_TURN_ERROR,
                    &run.questions.clock,
                )
                .await
            }
            Err(error) => Err(error),
        };
    }
    // Background work the worker left running lives until the session ends, so it can still wait for it.
    // A worker that ended without a word is asked once to finish and report.
    let mut waits = 0;
    let mut nudged = false;
    while waits < MAX_BACKGROUND_WAITS
        && !run.was_cancelled()
        && matches!(&ended, Ok(TurnEnd::Answered(Ok(response))) if response.stop_reason == StopReason::EndTurn)
    {
        let prompt = if transcript.left_work_running() {
            WAIT_FOR_BACKGROUND_WORK
        } else if transcript.said_nothing() && !nudged {
            nudged = true;
            REPORT_AFTER_SILENT_END
        } else {
            break;
        };
        waits += 1;
        ended = match record_background_wait(&turn, &mut transcript, waits).await {
            Ok(()) => {
                converse(
                    &turn,
                    &run,
                    &mut updates,
                    &mut transcript,
                    prompt,
                    &run.questions.clock,
                )
                .await
            }
            Err(error) => Err(error),
        };
    }
    run.questions.close();
    let ended = withdraw_question(store, &task.id)
        .await
        .map_err(LifecycleError::from)
        .and(ended);
    let ended = match ended {
        Ok(ended) => ended,
        Err(error) => {
            run.cancel();
            run.session.shutdown().await;
            turn.active.remove(&task.id, &active);
            return Err(error);
        }
    };
    if matches!(ended, TurnEnd::TimedOut) {
        run.session.cancel();
    }
    run.drain_joined().await;
    run.session.shutdown().await;
    turn.active.remove(&task.id, &active);
    // Updates the agent sent before it answered are still queued once it is
    // gone, so they are recorded after the process is ended rather than lost.
    while let Ok(notification) = updates.try_recv() {
        transcript
            .push(store, &task.id, turn.turn_id, notification)
            .await?;
    }
    transcript.flush(store, &task.id, turn.turn_id).await?;

    let diagnostics = run.session.diagnostics();
    if !diagnostics.stderr.trim().is_empty() {
        append_turn_event(
            store,
            &task.id,
            turn.turn_id,
            "worker_stderr".into(),
            json!({"text": diagnostics.stderr, "truncated": diagnostics.stderr_truncated}),
        )
        .await?;
    }
    let mut worker = outcome(ended, run.was_cancelled(), &transcript, &diagnostics.stderr);
    worker.output = transcript.with_earlier_answers(worker.output);
    let usage = transcript.usage(charged_for_session(&turn)?);
    let settled = settle_task(
        store,
        task,
        turn.turn_id,
        Settlement::from_usage(&usage),
        &worker,
    )?;
    record_profile_outcome(store, task, &worker)?;
    Ok(AcpEnd::Settled(Box::new(RunOutcome {
        task: settled,
        worker,
    })))
}

/// How much of this turn's session the task has already paid for.
fn charged_for_session(turn: &AcpTurn<'_>) -> Result<f64, LifecycleError> {
    let AcpStart::Restore { session_id, .. } = &turn.start else {
        return Ok(0.0);
    };
    let task_id = &turn.task.id;
    if let Some(charged) = last_charged_total(turn.store, task_id, session_id, turn.turn_id)? {
        return Ok(charged);
    }
    if opened_session(turn.store, task_id, session_id)? {
        return Ok(0.0);
    }
    Ok(turn.task.cost_usd.unwrap_or_default())
}

/// The session's total, in US dollars, when an earlier turn last charged it. A
/// later turn can already be running while this one ends. A turn that Oga
/// lost, by restarting or sleeping, reported a total but never charged it; its
/// `run_interrupted` event carries the time the turn ended.
fn last_charged_total(
    store: &Store,
    task_id: &str,
    session_id: &str,
    turn_id: i64,
) -> Result<Option<f64>, StoreError> {
    store.with_connection(|connection| {
        Ok(connection
            .query_row(
                "SELECT json_extract(payload,'$.cost.amount') FROM task_events
                 WHERE task_id=?1 AND event_type='agent.usage_update' AND turn_id<?3
                   AND json_extract(payload,'$.cost.amount') IS NOT NULL
                   AND lower(json_extract(payload,'$.cost.currency'))='usd'
                   AND turn_id NOT IN (
                     SELECT task_turns.id FROM task_turns
                     JOIN task_events lost ON lost.task_id=task_turns.task_id
                       AND lost.event_type='run_interrupted'
                       AND lost.created_at=task_turns.ended_at
                     WHERE task_turns.task_id=?1)
                   AND turn_id IN (
                     SELECT turn_id FROM task_events
                     WHERE task_id=?1 AND event_type IN ('session_captured','session_reused')
                       AND json_extract(payload,'$.acpSessionId')=?2)
                 ORDER BY id DESC LIMIT 1",
                params![task_id, session_id, turn_id],
                |row| row.get(0),
            )
            .optional()?)
    })
}

/// Whether this task started the session, so all of its cost is the task's own.
fn opened_session(store: &Store, task_id: &str, session_id: &str) -> Result<bool, StoreError> {
    store.with_connection(|connection| {
        Ok(connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM task_events
             WHERE task_id=?1 AND event_type='session_captured'
               AND json_extract(payload,'$.acpSessionId')=?2)",
            params![task_id, session_id],
            |row| row.get(0),
        )?)
    })
}

const CONTINUE_AFTER_TURN_ERROR: &str = "Your last step stopped on an error inside the worker, not in your work. Continue from where you stopped, without redoing finished steps.";

async fn record_turn_retry(
    turn: &AcpTurn<'_>,
    transcript: &mut Transcript,
    reason: &str,
    attempt: usize,
) -> Result<(), LifecycleError> {
    transcript
        .flush(turn.store, &turn.task.id, turn.turn_id)
        .await?;
    append_turn_event(
        turn.store,
        &turn.task.id,
        turn.turn_id,
        "provider_retry".into(),
        json!({
            "provider": turn.profile.provider.as_str(),
            "kind": "turn_error",
            "attempt": attempt,
            "maxAttempts": MAX_ABORT_RETRIES,
            "error": reason,
        }),
    )
    .await?;
    Ok(())
}

/// Waits one run asks for before it settles as unfinished.
const MAX_BACKGROUND_WAITS: usize = 2;

const WAIT_FOR_BACKGROUND_WORK: &str = "Your run isn't over: you ended your turn while work you started, such as a background command or subagent, was still going, and it stops when your turn ends. Wait for it to finish, then finish the task and give your final report.";

const REPORT_AFTER_SILENT_END: &str = "Your run isn't over: you ended your turn without writing anything, so nobody knows whether the task is done. Finish any work that is left, then give your final report.";

async fn record_background_wait(
    turn: &AcpTurn<'_>,
    transcript: &mut Transcript,
    attempt: usize,
) -> Result<(), LifecycleError> {
    transcript
        .flush(turn.store, &turn.task.id, turn.turn_id)
        .await?;
    append_turn_event(
        turn.store,
        &turn.task.id,
        turn.turn_id,
        "background_wait".into(),
        json!({
            "said": transcript.final_message.trim(),
            "attempt": attempt,
            "maxAttempts": MAX_BACKGROUND_WAITS,
        }),
    )
    .await?;
    transcript.final_message.clear();
    Ok(())
}

async fn converse(
    turn: &AcpTurn<'_>,
    run: &AcpRun,
    updates: &mut mpsc::UnboundedReceiver<SessionNotification>,
    transcript: &mut Transcript,
    prompt: &str,
    clock: &TurnClock,
) -> Result<TurnEnd, LifecycleError> {
    let prompt = run
        .session
        .prompt(vec![ContentBlock::from(prompt.to_owned())]);
    tokio::pin!(prompt);
    let deadline = clock.expired();
    tokio::pin!(deadline);
    let mut receiving = true;
    loop {
        tokio::select! {
            answer = &mut prompt => {
                // Everything the agent sent before its answer is already queued.
                while let Ok(notification) = updates.try_recv() {
                    transcript
                        .push(turn.store, &turn.task.id, turn.turn_id, notification)
                        .await?;
                }
                if answer.is_ok() && run.steers.how == Some(AcpSteering::Prompt) {
                    transcript.end_answer();
                }
                return Ok(TurnEnd::Answered(answer));
            }
            () = &mut deadline => return Ok(TurnEnd::TimedOut),
            notification = updates.recv(), if receiving => match notification {
                Some(notification) => {
                    transcript
                        .push(turn.store, &turn.task.id, turn.turn_id, notification)
                        .await?;
                }
                None => receiving = false,
            },
        }
    }
}

/// A turn that ended while a question was still open leaves the task running
/// again, so it settles from how the turn ended.
async fn withdraw_question(store: &Arc<Store>, task_id: &str) -> Result<(), StoreError> {
    let task_id = task_id.to_owned();
    let now = now_iso();
    store
        .write(move |tx| {
            tx.execute(
                "UPDATE tasks SET state='running',question=NULL,updated_at=? WHERE id=? AND state='needs_input'",
                params![now, task_id],
            )?;
            Ok(())
        })
        .await
}

async fn wait_for_update(
    updates: &mut mpsc::UnboundedReceiver<SessionNotification>,
    kind: &str,
    bound: Duration,
) -> Option<usize> {
    let waiting = async {
        let mut taken = 0;
        while let Some(notification) = updates.recv().await {
            taken += 1;
            let update = serde_json::to_value(&notification.update).ok();
            if update.is_some_and(|update| update["sessionUpdate"] == kind) {
                return Some(taken);
            }
        }
        None
    };
    tokio::time::timeout(bound, waiting).await.ok().flatten()
}

fn open_failed(turn: &AcpTurn<'_>, error: AcpError) -> Result<AcpEnd, LifecycleError> {
    let now = now_iso();
    let (worker, forget_session) = match error {
        AcpError::Unavailable { stage, reason } => {
            if turn.may_fall_back && transport::failed_before_a_verified_agent(stage) {
                return Ok(AcpEnd::FallBack(TaskTransport::cli(
                    TransportReason::Unavailable,
                    Some(format!("{stage}: {reason}")),
                    &now,
                )));
            }
            let restoring = matches!(turn.start, AcpStart::Restore { .. });
            let message = if restoring && stage == Stage::Session {
                format!(
                    "{} couldn't reopen this task's conversation ({reason}). Resume the task to start a new one from a summary of the work so far.",
                    turn.profile.id
                )
            } else if stage == Stage::Configure && restoring {
                format!(
                    "{} can't use this task's model or effort over ACP ({reason}). Move the task to another model or worker to continue.",
                    turn.profile.id
                )
            } else if stage == Stage::Configure {
                format!(
                    "{} can't use this task's model or effort over ACP ({reason}). Set the worker to use its command line, or move the task to another model or worker.",
                    turn.profile.id
                )
            } else {
                format!(
                    "{} couldn't connect over ACP ({reason}). Resume the task once it can, or move it to another worker.",
                    turn.profile.id
                )
            };
            (
                failed(CompletionCode::WorkerError, message),
                restoring && stage == Stage::Session,
            )
        }
        AcpError::Refused {
            kind: Refusal::Authentication,
            reason,
        } => (
            failed(
                CompletionCode::Auth,
                format!(
                    "{} needs you to sign in again ({reason}). Sign in to that account, then resume the task.",
                    turn.profile.id
                ),
            ),
            false,
        ),
        AcpError::Refused {
            kind: Refusal::Permission,
            reason,
        } => (
            failed(
                CompletionCode::PermissionDenied,
                format!(
                    "{} declined to start this task ({reason}). Check what that worker is allowed to do, then resume the task.",
                    turn.profile.id
                ),
            ),
            false,
        ),
        AcpError::PromptInFlight { reason } | AcpError::TurnFailed { reason } => (
            failed(CompletionCode::WorkerError, stopped_mid_turn(&reason)),
            false,
        ),
    };
    if forget_session {
        turn.store.transaction(|tx| {
            tx.execute(
                "UPDATE tasks SET transport_json=json_remove(transport_json,'$.acpSessionId') WHERE id=?",
                [&turn.task.id],
            )?;
            append_event(
                tx,
                &turn.task.id,
                "session_rejected",
                TaskState::Running,
                &json!({"transport": Transport::Acp, "profile": turn.task.profile_id}),
                &now,
                Some(turn.turn_id),
            )?;
            Ok(())
        })?;
    }
    let settled = settle_task(
        turn.store,
        turn.task,
        turn.turn_id,
        Settlement::default(),
        &worker,
    )?;
    record_profile_outcome(turn.store, turn.task, &worker)?;
    Ok(AcpEnd::Settled(Box::new(RunOutcome {
        task: settled,
        worker,
    })))
}

fn record_session(
    turn: &AcpTurn<'_>,
    launch: &AcpLaunch<'_>,
    session: &AcpSession,
    replayed: usize,
    steering: Option<AcpSteering>,
    opened_after: Option<Duration>,
) -> Result<(), LifecycleError> {
    let now = now_iso();
    let times = session.opening_times();
    let mut timings = json!({
        "spawnMs": times.spawn.as_millis(),
        "initializeMs": times.initialize.as_millis(),
        "sessionMs": times.session.as_millis(),
        "configureMs": times.configure.as_millis(),
    });
    if let Some(opened_after) = opened_after {
        timings["openedMs"] = json!(opened_after.as_millis());
    }
    let task = turn.task;
    let acp_session_id = session.session_id().0.to_string();
    let transport = TaskTransport {
        kind: Transport::Acp,
        reason: None,
        detail: None,
        acp_session_id: Some(acp_session_id.clone()),
        restore: restore_for(session.agent_capabilities()),
        steering,
        agent: Some(AcpAgentIdentity {
            adapter: turn.adapter.id.clone(),
            name: session.agent_info().map(|info| info.name.clone()),
            version: session.agent_info().map(|info| info.version.clone()),
            protocol_version: session.protocol_version().as_u16(),
        }),
        decided_at: if matches!(turn.start, AcpStart::Restore { .. }) {
            task.transport
                .as_ref()
                .map_or_else(|| now.clone(), |recorded| recorded.decided_at.clone())
        } else {
            now.clone()
        },
    };
    let identity = session.process().identity();
    let worker = TaskWorker {
        pid: identity.pid,
        pgid: identity.pgid,
        broker_pid: std::process::id(),
        started_at: now.clone(),
    };
    let native_session = turn
        .adapter
        .native_sessions_from
        .as_deref()
        .filter(|agent| session.agent_info().is_some_and(|info| info.name == *agent))
        .filter(|_| turn.adapter.is_native_session(launch, &acp_session_id))
        .map(|_| acp_session_id.clone());
    let restored = matches!(turn.start, AcpStart::Restore { .. });
    let (transport_json, worker_json) = (encode(&transport)?, encode(&worker)?);
    turn.store.transaction(|tx| {
        tx.execute(
            "UPDATE tasks SET transport_json=?,worker_json=?,session_id=COALESCE(?,session_id) WHERE id=?",
            params![transport_json, worker_json, native_session, task.id],
        )?;
        append_event(
            tx,
            &task.id,
            "worker_spawned",
            TaskState::Running,
            &json!({
                "provider": turn.profile.provider,
                "model": &task.model,
                "pid": identity.pid,
                "transport": Transport::Acp,
                "agent": transport.agent,
                "timings": timings,
            }),
            &now,
            Some(turn.turn_id),
        )?;
        let mut payload = json!({
            "provider": turn.profile.provider.as_str(),
            "transport": Transport::Acp,
            "acpSessionId": acp_session_id,
        });
        if let Some(native) = &native_session {
            payload["sessionId"] = json!(native);
        }
        if restored {
            payload["replayedUpdates"] = json!(replayed);
        }
        append_event(
            tx,
            &task.id,
            if restored {
                "session_reused"
            } else {
                "session_captured"
            },
            TaskState::Running,
            &payload,
            &now,
            Some(turn.turn_id),
        )?;
        Ok(())
    })?;
    Ok(())
}

fn restore_for(capabilities: &AgentCapabilities) -> Option<AcpRestore> {
    if capabilities.session_capabilities.resume.is_some() {
        Some(AcpRestore::Resume)
    } else if capabilities.load_session {
        Some(AcpRestore::Load)
    } else {
        None
    }
}

fn oga_mcp_server(task_id: &str) -> McpServer {
    McpServer::Http(
        McpServerHttp::new("oga", format!("{}/mcp", broker_base_url()))
            .headers(vec![HttpHeader::new("x-oga-task-id", task_id)]),
    )
}

fn outcome(
    ended: TurnEnd,
    was_cancelled: bool,
    transcript: &Transcript,
    stderr: &str,
) -> WorkerOutcome {
    let (answer, stop_reason) = match ended {
        TurnEnd::TimedOut => (None, None),
        TurnEnd::Answered(answer) => {
            let stop_reason = answer
                .as_ref()
                .ok()
                .map(|response| stop_reason_name(&response.stop_reason));
            (Some(answer), stop_reason)
        }
    };
    // An agent that gave up on a rate-limited provider is what stopped the run,
    // whatever the turn went on to call it: the work stands and only the limit
    // has to clear, so that reading wins over the stop reason.
    let mut worker = if was_cancelled {
        cancelled()
    } else if let Some(waiting) = transcript.rate_limit_wait() {
        waiting
    } else {
        match answer {
            None => failed(CompletionCode::Timeout, "provider run timed out".into()),
            Some(Ok(response)) => match response.stop_reason {
            StopReason::EndTurn => match transcript.stopped_on_refusal() {
                Some(paths) => asks_after_refusal(&paths),
                None => interpret_worker_outcome(Some(0), transcript.final_text(), stderr, None),
            },
            StopReason::Cancelled => cancelled(),
            StopReason::MaxTokens => failed(
                CompletionCode::WorkerError,
                "The worker stopped at its output limit. Resume the task to continue.".into(),
            ),
            StopReason::MaxTurnRequests => failed(
                CompletionCode::WorkerError,
                "The worker stopped at its limit on steps for one run. Resume the task to continue."
                    .into(),
            ),
            StopReason::Refusal => failed(
                CompletionCode::WorkerError,
                "The worker declined to continue this task. Resume it with more context, or move it to another worker."
                    .into(),
            ),
            _ => failed(
                CompletionCode::WorkerError,
                "The worker stopped without saying why. Resume the task to continue.".into(),
            ),
            },
            Some(Err(AcpError::Refused {
                kind: Refusal::Authentication,
                reason,
            })) => failed(
                CompletionCode::Auth,
                format!(
                    "This worker needs you to sign in again ({reason}). Sign in to that account, then resume the task."
                ),
            ),
            Some(Err(AcpError::Refused {
                kind: Refusal::Permission,
                reason,
            })) => failed(
                CompletionCode::PermissionDenied,
                format!(
                    "The worker declined part of this task ({reason}). Check what that worker is allowed to do, then resume the task."
                ),
            ),
            Some(Err(
                AcpError::Unavailable { reason, .. }
                | AcpError::PromptInFlight { reason }
                | AcpError::TurnFailed { reason },
            )) => turn_error(&reason),
        }
    };
    worker.completion.stop_reason = stop_reason;
    worker
}

fn stop_reason_name(reason: &StopReason) -> String {
    match reason {
        StopReason::EndTurn => "end_turn".into(),
        StopReason::Cancelled => "cancelled".into(),
        StopReason::MaxTokens => "max_tokens".into(),
        StopReason::MaxTurnRequests => "max_turn_requests".into(),
        StopReason::Refusal => "refusal".into(),
        _ => serde_json::to_value(reason)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| "unknown".into()),
    }
}

fn turn_error(reason: &str) -> WorkerOutcome {
    match classify_failure(reason) {
        CompletionCode::RateLimit => out_of_usage(reason),
        CompletionCode::Billing => failed(
            CompletionCode::Billing,
            format!(
                "This worker's account has no credit left ({reason}). Add credit to that account and resume the task, or hand it off to another worker."
            ),
        ),
        _ => failed(CompletionCode::WorkerError, stopped_mid_turn(reason)),
    }
}

fn out_of_usage(reason: &str) -> WorkerOutcome {
    let mut worker = failed(
        CompletionCode::RateLimit,
        format!(
            "This worker's account reached its usage limit ({reason}). Oga waits for the usage to reset, then runs the task again."
        ),
    );
    worker.completion.resets_at = rate_limit_reset_at(reason);
    worker
}

fn stopped_mid_turn(reason: &str) -> String {
    format!(
        "The worker stopped partway through ({reason}). Some of the work may already be done, so Oga didn't start it over; resume the task to continue."
    )
}

/// A worker that gave up on a refused step waits for a person to say how it
/// goes on, and the reply resumes it.
fn asks_after_refusal(paths: &[String]) -> WorkerOutcome {
    let question = if paths.is_empty() {
        "The worker stopped after Oga refused a step it asked to take. How should it go on without that step?".to_owned()
    } else {
        format!(
            "The worker stopped after Oga refused it access to {}, which this task can't reach. How should it go on without it?",
            paths.join(", ")
        )
    };
    WorkerOutcome {
        state: TaskState::NeedsInput,
        output: String::new(),
        question: Some(question.clone()),
        error: None,
        completion: completion(None, true, CompletionCode::PermissionDenied, Some(question)),
    }
}

fn failed(code: CompletionCode, reason: String) -> WorkerOutcome {
    WorkerOutcome {
        state: TaskState::Failed,
        output: String::new(),
        question: None,
        error: Some(reason.clone()),
        completion: completion(None, true, code, Some(reason)),
    }
}

fn cancelled() -> WorkerOutcome {
    let reason = "provider run was cancelled".to_owned();
    WorkerOutcome {
        state: TaskState::Cancelled,
        output: String::new(),
        question: None,
        error: Some(reason.clone()),
        completion: completion(None, true, CompletionCode::Cancelled, Some(reason)),
    }
}

async fn append_turn_event(
    store: &Arc<Store>,
    task_id: &str,
    turn_id: i64,
    kind: String,
    payload: Value,
) -> Result<(), StoreError> {
    let task_id = task_id.to_owned();
    let now = now_iso();
    store
        .write(move |tx| {
            append_event(
                tx,
                &task_id,
                &kind,
                TaskState::Running,
                &payload,
                &now,
                Some(turn_id),
            )?;
            Ok(())
        })
        .await
}

const ANSWER_BREAK: &str = "\n\n---\n\n";

/// The subagent an update comes from, with the metadata that says so.
struct Owner {
    key: String,
    meta: Value,
}

impl Owner {
    /// `None` when the update is the agent's own.
    fn from_meta(meta: &Value) -> Option<Self> {
        const CHILD_SESSION: &str = "opencode/child-session";
        let child = &meta[CHILD_SESSION];
        if let Some(id) = child["id"].as_str() {
            return Some(Self {
                key: id.to_owned(),
                meta: json!({CHILD_SESSION: child}),
            });
        }
        let parent = meta["claudeCode"]["parentToolUseId"].as_str()?;
        Some(Self {
            key: parent.to_owned(),
            meta: json!({"claudeCode": {"parentToolUseId": parent}}),
        })
    }
}

struct Pending {
    owner: Option<Owner>,
    kind: &'static str,
    message_id: Option<String>,
    text: String,
}

impl Pending {
    fn is_from(&self, owner: Option<&str>) -> bool {
        self.owner.as_ref().map(|owner| owner.key.as_str()) == owner
    }

    fn continues(&self, kind: &str, message_id: Option<&str>) -> bool {
        self.kind == kind && self.message_id.as_deref() == message_id
    }
}

// Streamed message and thought chunks become one event per message.
#[derive(Default)]
struct Transcript {
    /// Text still being written, one entry for the agent and one for each of
    /// its subagents, because their chunks arrive interleaved.
    pending: Vec<Pending>,
    /// The agent's last message: its own text since its last tool call.
    final_message: String,
    steers: Arc<Steers>,
    /// Instructions sent by the time `final_message` began.
    sent_at_start: usize,
    /// Instructions sent by the time the last answer ended.
    sent_at_end: usize,
    /// `final_message` is a whole answer, so more words begin another.
    answer_over: bool,
    /// Answers the agent finished before it acted on an instruction already
    /// sent, which its next answer does not repeat.
    earlier_answers: Vec<String>,
    /// The freshest total the agent reported for the whole session, in USD.
    session_cost: Option<f64>,
    /// The last thing the agent said about recovering from its model provider.
    /// Only the last one matters: an agent that paused and then got through
    /// reports that too.
    recovery: Option<ModelRecovery>,
    /// Claude's last word on the account's usage limit: whether it now turns
    /// requests away, and when it resets, in Unix seconds.
    usage_limit: Option<(bool, Option<u64>)>,
    /// Whether this agent reports its account's limit only as the result of
    /// the calls that ran into it.
    limits_in_calls: bool,
    /// The limit such a call ran into, until the agent speaks again.
    call_limit: Option<String>,
    refused: Refused,
}

/// Tool calls the task's policy refused, by id, with the paths outside its scope.
type Refused = Arc<Mutex<HashMap<String, Vec<String>>>>;

impl Transcript {
    async fn push(
        &mut self,
        store: &Arc<Store>,
        task_id: &str,
        turn_id: i64,
        notification: SessionNotification,
    ) -> Result<(), LifecycleError> {
        let chunk = match &notification.update {
            SessionUpdate::AgentMessageChunk(chunk) => Some(("agent_message_chunk", chunk)),
            SessionUpdate::AgentThoughtChunk(chunk) => Some(("agent_thought_chunk", chunk)),
            _ => None,
        };
        if let Some((kind, chunk)) = chunk {
            let ContentBlock::Text(text) = &chunk.content else {
                return Ok(());
            };
            let owner = chunk
                .meta
                .clone()
                .and_then(|meta| Owner::from_meta(&Value::Object(meta)));
            if owner.is_none() && !text.text.trim().is_empty() {
                self.call_limit = None;
            }
            if kind == "agent_message_chunk" && owner.is_none() {
                self.write_answer(&text.text);
            }
            let key = owner.as_ref().map(|owner| owner.key.clone());
            let message_id = chunk.message_id.as_ref().map(|id| id.0.to_string());
            let written = self
                .pending
                .iter_mut()
                .find(|pending| pending.is_from(key.as_deref()))
                .filter(|pending| pending.continues(kind, message_id.as_deref()));
            if let Some(pending) = written {
                pending.text.push_str(&text.text);
                return Ok(());
            }
            self.flush_owner(store, task_id, turn_id, key.as_deref())
                .await?;
            self.pending.push(Pending {
                owner,
                kind,
                message_id,
                text: text.text.clone(),
            });
            return Ok(());
        }
        let payload = serde_json::to_value(&notification.update)
            .map_err(|error| LifecycleError::Store(format!("invalid ACP update: {error}")))?;
        let owner = Owner::from_meta(&payload["_meta"]);
        if matches!(notification.update, SessionUpdate::ToolCall(_)) && owner.is_none() {
            self.final_message.clear();
        }
        if let SessionUpdate::UsageUpdate(usage) = &notification.update {
            self.session_cost = usage
                .cost
                .as_ref()
                .filter(|cost| cost.currency.eq_ignore_ascii_case("usd"))
                .map(|cost| cost.amount)
                .filter(|amount| amount.is_finite() && *amount >= 0.0)
                .or(self.session_cost);
            // Claude reports the cost as each answer ends.
            if usage.cost.is_some() && self.steers.how == Some(AcpSteering::Extension) {
                self.end_answer();
            }
        }
        let owner = owner.as_ref().map(|owner| owner.key.as_str());
        self.flush_owner(store, task_id, turn_id, owner).await?;
        for finished in subagents_ended_by(&payload) {
            self.flush_owner(store, task_id, turn_id, Some(finished))
                .await?;
        }
        if let Some(recovery) = payload.get("_meta").and_then(ModelRecovery::from_meta) {
            self.recovery = Some(recovery);
        }
        if let Some(limit) = payload
            .get("_meta")
            .and_then(|meta| meta.get("_claude/rateLimit"))
        {
            self.usage_limit = Some((limit["status"] == "rejected", limit["resetsAt"].as_u64()));
        }
        if self.limits_in_calls {
            self.call_limit = call_limit(&payload).or(self.call_limit.take());
        }
        let kind = payload
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .unwrap_or("session_update")
            .to_owned();
        append_turn_event(store, task_id, turn_id, format!("agent.{kind}"), payload).await?;
        Ok(())
    }

    async fn flush(
        &mut self,
        store: &Arc<Store>,
        task_id: &str,
        turn_id: i64,
    ) -> Result<(), LifecycleError> {
        for pending in std::mem::take(&mut self.pending) {
            record_text(store, task_id, turn_id, pending).await?;
        }
        Ok(())
    }

    async fn flush_owner(
        &mut self,
        store: &Arc<Store>,
        task_id: &str,
        turn_id: i64,
        owner: Option<&str>,
    ) -> Result<(), LifecycleError> {
        let Some(at) = self
            .pending
            .iter()
            .position(|pending| pending.is_from(owner))
        else {
            return Ok(());
        };
        let pending = self.pending.remove(at);
        record_text(store, task_id, turn_id, pending).await
    }

    fn write_answer(&mut self, text: &str) {
        if self.answer_over && !text.trim().is_empty() {
            self.answer_over = false;
            self.final_message.clear();
        }
        if self.final_message.is_empty() {
            self.sent_at_start = self.steers.sent();
        }
        self.final_message.push_str(text);
    }

    /// Sets a finished answer aside when an instruction is still to be acted
    /// on, because the agent's next step and answer take its place.
    fn end_answer(&mut self) {
        let sent = self.steers.sent();
        if sent == self.sent_at_end {
            return;
        }
        self.sent_at_end = sent;
        self.answer_over = true;
        if self.was_cut_off() {
            return;
        }
        let answer = interpret_worker_outcome(Some(0), self.final_message.as_str(), "", None);
        if !matches!(answer.state, TaskState::Completed | TaskState::NeedsInput) {
            return;
        }
        self.earlier_answers.push(answer.output);
        // The agent went on to finish, so no refusal so far is what stops it.
        self.refused
            .lock()
            .expect("refused tool call lock is not poisoned")
            .clear();
    }

    /// Whether an instruction stopped the agent mid-sentence. Several paragraphs
    /// always count as an answer: losing a report is worse than keeping part of one.
    fn was_cut_off(&self) -> bool {
        let interrupts = self.steers.how == Some(AcpSteering::Extension);
        let told_while_writing = self.steers.sent() > self.sent_at_start;
        let text = self.final_message.trim();
        let one_paragraph = !text.contains("\n\n");
        let mid_sentence = text.ends_with(|last: char| last.is_alphanumeric() || last == ',');
        interrupts && told_while_writing && one_paragraph && mid_sentence
    }

    /// The run's output: every answer it finished, oldest first. An answer
    /// that a later one repeats is left out.
    fn with_earlier_answers(&self, last: String) -> String {
        if self.earlier_answers.is_empty() {
            return last;
        }
        let last = if last == NO_FINAL_MESSAGE { "" } else { &last };
        let answers: Vec<&str> = self
            .earlier_answers
            .iter()
            .map(String::as_str)
            .chain([last])
            .map(str::trim)
            .collect();
        answers
            .iter()
            .enumerate()
            .filter(|(index, answer)| {
                !answer.is_empty()
                    && !answers[index + 1..]
                        .iter()
                        .any(|later| later.contains(*answer))
            })
            .map(|(_, answer)| *answer)
            .collect::<Vec<_>>()
            .join(ANSWER_BREAK)
    }

    // A rate-limited provider leaves the work untouched; wait for its reset.
    fn rate_limit_wait(&self) -> Option<WorkerOutcome> {
        if let Some((true, resets_at)) = self.usage_limit {
            let mut worker = failed(
                CompletionCode::RateLimit,
                "This worker's account reached its usage limit. Oga waits for the usage to reset, then runs the task again.".into(),
            );
            worker.completion.resets_at = resets_at
                .and_then(|seconds| seconds.checked_mul(1_000))
                .and_then(iso_from_unix_millis);
            return Some(worker);
        }
        if let Some(reason) = &self.call_limit {
            return Some(out_of_usage(reason));
        }
        let reason = self
            .recovery
            .as_ref()
            .filter(|recovery| recovery.rate_limited())?
            .message
            .clone()
            .unwrap_or_else(|| "the provider stopped answering".to_owned());
        let mut worker = failed(
            CompletionCode::RateLimit,
            format!(
                "This worker's model is rate limited ({reason}). Oga waits for the usage to reset, then runs the task again."
            ),
        );
        worker.completion.resets_at = rate_limit_reset_at(&reason);
        Some(worker)
    }

    /// An agent that had a step refused and ended without a word after its
    /// last tool call gave up on the task rather than finished it. The paths
    /// are every one it was refused this turn.
    fn stopped_on_refusal(&self) -> Option<Vec<String>> {
        if !self.final_message.trim().is_empty() {
            return None;
        }
        let refused = self
            .refused
            .lock()
            .expect("refused tool call lock is not poisoned");
        if refused.is_empty() {
            return None;
        }
        let mut paths: Vec<String> = refused.values().flatten().cloned().collect();
        paths.sort();
        paths.dedup();
        Some(paths)
    }

    /// An agent that ended its turn with no words, and was not turned away by
    /// a limit or a refusal that explain it.
    fn said_nothing(&self) -> bool {
        self.final_message.trim().is_empty()
            && self.rate_limit_wait().is_none()
            && self.stopped_on_refusal().is_none()
    }

    fn left_work_running(&self) -> bool {
        !self.said_nothing()
            && self.rate_limit_wait().is_none()
            && self.stopped_on_refusal().is_none()
            && interpret_worker_outcome(Some(0), self.final_text(), "", None)
                .completion
                .code
                == CompletionCode::Unfinished
    }

    fn final_text(&self) -> String {
        if self.final_message.trim().is_empty() {
            NO_FINAL_MESSAGE.to_owned()
        } else {
            self.final_message.clone()
        }
    }

    // ACP reports session totals, so charge only the growth since the last charge.
    fn usage(&self, charged: f64) -> Usage {
        Usage {
            cost_usd: self.session_cost.map(|total| (total - charged).max(0.0)),
            ..Usage::default()
        }
    }
}

async fn record_text(
    store: &Arc<Store>,
    task_id: &str,
    turn_id: i64,
    pending: Pending,
) -> Result<(), LifecycleError> {
    let mut payload = json!({
        "sessionUpdate": pending.kind,
        "content": {"type": "text", "text": pending.text},
    });
    if let Some(message_id) = pending.message_id {
        payload["messageId"] = json!(message_id);
    }
    if let Some(owner) = pending.owner {
        payload["_meta"] = owner.meta;
    }
    let kind = format!("agent.{}", pending.kind);
    append_turn_event(store, task_id, turn_id, kind, payload).await?;
    Ok(())
}

/// The usage limit a failed Antigravity call ran into, in the provider's words.
fn call_limit(payload: &Value) -> Option<String> {
    const PROVIDER_ERROR: &str = "Encountered retryable error from model provider:";
    let error = payload["rawOutput"]
        .as_str()
        .filter(|_| payload["status"] == "failed")?
        .strip_prefix(PROVIDER_ERROR)?;
    if classify_failure(error) != CompletionCode::RateLimit {
        return None;
    }
    // The provider's own words close the text, quoted behind a status code.
    let said = error.rsplit_once("): ").map_or(error, |(_, said)| said);
    Some(said.trim().trim_end_matches(['.', '"', ')']).to_owned())
}

/// The keys a subagent may go by whose launching call just ended.
fn subagents_ended_by(payload: &Value) -> impl Iterator<Item = &str> {
    let ended = matches!(payload["status"].as_str(), Some("completed" | "failed"));
    [
        &payload["toolCallId"],
        &payload["rawOutput"]["metadata"]["sessionID"],
    ]
    .into_iter()
    .filter(move |_| ended)
    .filter_map(Value::as_str)
}

/// What the worker may touch right now. A reply can widen it while the run is
/// open, so the policy reads it on every request.
struct LiveScope(Mutex<Granted>);

struct Granted {
    scope: TaskScope,
    /// Paths outside the task's folder that a person allowed, which no scope
    /// rule can name. The flag is true for write access.
    elsewhere: Vec<(bool, PathBuf)>,
}

impl LiveScope {
    fn new(scope: TaskScope) -> Self {
        Self(Mutex::new(Granted {
            scope,
            elsewhere: Vec::new(),
        }))
    }

    fn granted(&self) -> std::sync::MutexGuard<'_, Granted> {
        self.0.lock().expect("scope lock is not poisoned")
    }

    fn replace(&self, scope: TaskScope) {
        self.granted().scope = scope;
    }

    fn covers(&self, cwd: &Path, writes: bool, path: &Path) -> bool {
        let granted = self.granted();
        let rules = if writes {
            &granted.scope.write
        } else {
            &granted.scope.read
        };
        scope_covers(cwd, rules, path)
            || granted
                .elsewhere
                .iter()
                .any(|(wrote, allowed)| allowed == path && (*wrote || !writes))
    }

    /// Lets these paths through from now on and returns the scope as it now
    /// stands, to keep with the task.
    fn allow(&self, cwd: &Path, writes: bool, paths: &[String]) -> TaskScope {
        let mut granted = self.granted();
        for path in paths.iter().map(Path::new) {
            let Some(relative) = relative_inside(cwd, path) else {
                if !granted.elsewhere.iter().any(|(_, known)| known == path) {
                    granted.elsewhere.push((writes, path.to_path_buf()));
                }
                continue;
            };
            let scope = &mut granted.scope;
            if writes && !scope_covers(cwd, &scope.write, path) {
                scope.write.push(relative.clone());
            }
            if !scope_covers(cwd, &scope.read, path) {
                scope.read.push(relative);
            }
        }
        granted.scope.clone()
    }
}

struct TaskPolicy {
    store: Arc<Store>,
    task_id: String,
    turn_id: i64,
    cwd: PathBuf,
    scope: Arc<LiveScope>,
    /// Every request is a question for a person, and nobody is there to answer.
    declines_questions: bool,
    /// Skill folders, which the agent reads whatever the scope.
    skills: Vec<PathBuf>,
    refused: Refused,
    questions: Arc<Questions>,
}

impl TaskPolicy {
    fn outside_scope(
        &self,
        fields: &oga_acp::schema::ToolCallUpdateFields,
        writes: bool,
    ) -> Vec<String> {
        let reported: Vec<PathBuf> = fields
            .locations
            .iter()
            .flatten()
            .map(|location| location.path.clone())
            .collect();
        let paths = self.shell_locations(fields, &reported).unwrap_or(reported);
        paths
            .iter()
            .map(PathBuf::as_path)
            .filter(|path| !self.scope.covers(&self.cwd, writes, path))
            .filter(|path| {
                writes
                    || !self
                        .skills
                        .iter()
                        .any(|skills| relative_inside(skills, path).is_some())
            })
            .map(|path| path.display().to_string())
            .collect()
    }

    /// The paths of a shell command that only reads. `None` for any other step,
    /// and for a command Oga cannot follow.
    fn shell_locations(
        &self,
        fields: &oga_acp::schema::ToolCallUpdateFields,
        reported: &[PathBuf],
    ) -> Option<Vec<PathBuf>> {
        fields
            .raw_input
            .as_ref()
            .and_then(Value::as_object)
            .filter(|input| {
                input.keys().all(|field| {
                    matches!(
                        field.as_str(),
                        "command" | "description" | "timeout" | "run_in_background"
                    )
                })
            })
            .and_then(|input| input.get("command"))
            .and_then(Value::as_str)
            .filter(|_| fields.kind == Some(ToolKind::Execute))
            .and_then(|command| crate::shell_scope::locations(&self.cwd, command, reported))
    }

    fn step(&self, fields: &oga_acp::schema::ToolCallUpdateFields) -> Step {
        let reads = matches!(fields.kind, Some(ToolKind::Read | ToolKind::Search))
            || self.shell_locations(fields, &[]).is_some();
        if reads {
            Step::OnlyReads
        } else {
            Step::MayChange
        }
    }

    /// Parks the task on a question for a person and waits for the answer.
    async fn ask(
        &self,
        next: tokio::sync::OwnedMutexGuard<()>,
        step: Step,
        mut payload: Value,
        question: String,
    ) -> Option<Answer> {
        let store = Arc::clone(&self.store);
        let (task_id, turn_id) = (self.task_id.clone(), self.turn_id);
        let open = async move {
            payload["question"] = json!(question);
            let now = now_iso();
            let opened = store
                .write(move |tx| {
                    let changed = tx.execute(
                        "UPDATE tasks SET state='needs_input',question=?,updated_at=? WHERE id=? AND state='running'",
                        params![question, now, task_id],
                    )?;
                    if changed == 1 {
                        append_event(
                            tx,
                            &task_id,
                            "permission_asked",
                            TaskState::NeedsInput,
                            &payload,
                            &now,
                            Some(turn_id),
                        )?;
                    }
                    Ok(changed == 1)
                })
                .await;
            opened.unwrap_or_else(|error| {
                eprintln!("asking about a permission failed: {error}");
                false
            })
        };
        self.questions.ask(next, step, open).await
    }

    /// Saves the scope with the task, so the paths a person let through stay
    /// let through if the task is resumed.
    async fn keep_scope(&self, scope: TaskScope) {
        let task_id = self.task_id.clone();
        let saved = match encode(&scope) {
            Ok(json) => {
                self.store
                    .write(move |tx| {
                        tx.execute(
                            "UPDATE tasks SET scope_json=? WHERE id=?",
                            params![json, task_id],
                        )?;
                        Ok(())
                    })
                    .await
            }
            Err(error) => Err(error),
        };
        if let Err(error) = saved {
            eprintln!("saving the scope of {} failed: {error}", self.task_id);
        }
    }
}

impl AcpPolicy for TaskPolicy {
    fn permission(&self, request: RequestPermissionRequest) -> PolicyFuture<'_, Decision> {
        Box::pin(async move {
            let fields = &request.tool_call.fields;
            let writes = matches!(
                fields.kind,
                Some(ToolKind::Edit | ToolKind::Delete | ToolKind::Move)
            );
            let mut outside = self.outside_scope(fields, writes);
            // Kept until this step is decided, so what an answer lets through
            // is known before the next question is put to the person.
            let mut turn = None;
            if !outside.is_empty() && !self.declines_questions {
                turn = Some(self.questions.turn().await);
                outside = self.outside_scope(fields, writes);
            }
            let mut payload = json!({
                "toolCallId": request.tool_call.tool_call_id.0.as_ref(),
                "title": fields.title,
                "kind": fields.kind,
                "access": if writes { "write" } else { "read" },
                "outsideScope": outside,
            });
            // Only the scope stands in the way, so the person decides.
            let answer = if let Some(turn) = &mut turn
                && !outside.is_empty()
            {
                let command = fields
                    .title
                    .as_deref()
                    .filter(|_| fields.kind == Some(ToolKind::Execute));
                let question = permission_question(command, writes, &outside);
                let next = turn.next.take().expect("a turn asks once");
                let step = self.step(fields);
                match self.ask(next, step, payload.clone(), question).await {
                    Some(answer) => Some(answer),
                    None => return Decision::Cancel,
                }
            } else {
                None
            };
            let allowed = match answer.as_ref().map(|answer| answer.verdict) {
                Some(Verdict::Allow) => true,
                Some(Verdict::Refuse) => false,
                // A reply that widened the scope has already let the step through.
                Some(Verdict::Instead) => self.outside_scope(fields, writes).is_empty(),
                None => outside.is_empty() && !self.declines_questions,
            };
            if allowed && !outside.is_empty() {
                let scope = self.scope.allow(&self.cwd, writes, &outside);
                self.keep_scope(scope).await;
            }
            let decision = choose(&request.options, allowed);
            // An instruction already says how the worker goes on.
            let told_how = answer
                .as_ref()
                .is_some_and(|answer| answer.instruction.is_some());
            if !allowed && !told_how {
                self.refused
                    .lock()
                    .expect("refused tool call lock is not poisoned")
                    .insert(
                        request.tool_call.tool_call_id.0.to_string(),
                        outside.clone(),
                    );
            }
            payload["allowed"] = json!(allowed);
            if answer.is_some() {
                payload["answeredByPerson"] = json!(true);
            }
            if self.declines_questions {
                payload["unattended"] = json!(true);
            }
            if let Err(error) = append_turn_event(
                &self.store,
                &self.task_id,
                self.turn_id,
                "permission_answered".into(),
                payload,
            )
            .await
            {
                eprintln!(
                    "recording a permission answer for {} failed: {error}",
                    self.task_id
                );
            }
            decision
        })
    }
}

fn choose(options: &[PermissionOption], allowed: bool) -> Decision {
    let preferred = if allowed {
        [
            PermissionOptionKind::AllowOnce,
            PermissionOptionKind::AllowAlways,
        ]
    } else {
        [
            PermissionOptionKind::RejectOnce,
            PermissionOptionKind::RejectAlways,
        ]
    };
    preferred
        .iter()
        .find_map(|kind| options.iter().find(|option| option.kind == *kind))
        .map_or_else(
            || Decision::Refuse {
                message: if allowed {
                    "the agent offered no way to allow this".into()
                } else {
                    "this reaches outside the task's scope".into()
                },
            },
            |option| Decision::Select(option.option_id.clone()),
        )
}

fn scope_covers(cwd: &Path, rules: &[String], path: &Path) -> bool {
    let Some(relative) = relative_inside(cwd, path) else {
        return false;
    };
    rules.iter().any(|rule| {
        let mut rule = rule.trim().replace('\\', "/");
        while let Some(stripped) = rule.strip_prefix("./") {
            rule = stripped.to_owned();
        }
        let rule = rule.trim_end_matches('/');
        if rule == "**" {
            return true;
        }
        let base = rule.strip_suffix("/**").unwrap_or(rule);
        relative == base || relative.starts_with(&format!("{base}/"))
    })
}

fn relative_inside(cwd: &Path, path: &Path) -> Option<String> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let normal = normalize(&absolute)?;
    let bases = [
        normalize(cwd),
        std::fs::canonicalize(cwd)
            .ok()
            .and_then(|real| normalize(&real)),
    ];
    bases.into_iter().flatten().find_map(|base| {
        normal
            .strip_prefix(&base)
            .ok()
            .map(|relative| relative.to_string_lossy().replace('\\', "/"))
    })
}

#[cfg(test)]
mod tests {
    use oga_acp::schema::{
        PermissionOptionId, ToolCallLocation, ToolCallUpdate, ToolCallUpdateFields,
    };

    use super::*;

    fn rules(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn scope_rules_read_like_the_sandbox() {
        let cwd = Path::new("/repo");
        let write = rules(&["src/**", "README.md", "docs"]);
        assert!(scope_covers(cwd, &write, Path::new("/repo/src/lib.rs")));
        assert!(scope_covers(cwd, &write, Path::new("/repo/README.md")));
        assert!(scope_covers(cwd, &write, Path::new("/repo/docs/guide.md")));
        assert!(!scope_covers(cwd, &write, Path::new("/repo/srcs/lib.rs")));
        assert!(!scope_covers(
            cwd,
            &write,
            Path::new("/repo/src/../Cargo.toml")
        ));
        assert!(!scope_covers(cwd, &write, Path::new("/etc/passwd")));
        assert!(scope_covers(
            cwd,
            &rules(&["**"]),
            Path::new("/repo/any/where")
        ));
        assert!(!scope_covers(cwd, &rules(&["**"]), Path::new("/elsewhere")));
    }

    fn option(id: &str, kind: PermissionOptionKind) -> PermissionOption {
        PermissionOption::new(PermissionOptionId::new(id), id, kind)
    }

    #[test]
    fn an_answer_is_a_one_time_choice_matching_the_verdict() {
        let options = [
            option("always", PermissionOptionKind::AllowAlways),
            option("once", PermissionOptionKind::AllowOnce),
            option("no", PermissionOptionKind::RejectOnce),
        ];
        assert_eq!(
            choose(&options, true),
            Decision::Select(PermissionOptionId::new("once"))
        );
        assert_eq!(
            choose(&options, false),
            Decision::Select(PermissionOptionId::new("no"))
        );
        assert!(matches!(
            choose(&options[..2], false),
            Decision::Refuse { .. }
        ));
    }

    fn policy(store: Arc<Store>, declines_questions: bool) -> TaskPolicy {
        TaskPolicy {
            store,
            task_id: "task".into(),
            turn_id: 1,
            cwd: PathBuf::from("/repo"),
            scope: Arc::new(LiveScope::new(TaskScope {
                read: rules(&["**"]),
                write: rules(&["src/**"]),
            })),
            declines_questions,
            skills: vec![PathBuf::from("/home/.agents/skills")],
            refused: Refused::default(),
            questions: Arc::default(),
        }
    }

    fn request(kind: ToolKind, path: &str) -> RequestPermissionRequest {
        RequestPermissionRequest::new(
            "session",
            ToolCallUpdate::new(
                "tool",
                ToolCallUpdateFields::new()
                    .kind(kind)
                    .locations(vec![ToolCallLocation::new(path)]),
            ),
            vec![
                option("yes", PermissionOptionKind::AllowOnce),
                option("no", PermissionOptionKind::RejectOnce),
            ],
        )
    }

    #[tokio::test]
    async fn a_skill_folder_reads_whatever_the_scope() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = Arc::new(Store::open_writable(directory.path().join("oga.db")).expect("store"));
        let policy = policy(store, false);

        let read = policy
            .permission(request(
                ToolKind::Read,
                "/home/.agents/skills/ux/references/copy.md",
            ))
            .await;

        assert_eq!(read, Decision::Select(PermissionOptionId::new("yes")));
    }

    #[tokio::test]
    async fn an_adapter_that_cannot_hold_a_question_is_refused_on_the_spot() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = Arc::new(Store::open_writable(directory.path().join("oga.db")).expect("store"));
        let policy = policy(store, true);

        let outside = policy
            .permission(request(ToolKind::Edit, "/repo/Cargo.toml"))
            .await;

        assert_eq!(outside, Decision::Select(PermissionOptionId::new("no")));
    }
}
