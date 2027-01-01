//! Tasks over ACP, through the real dispatcher, against a scripted agent and a
//! scripted command line: no account, no model, no network.

use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use oga_domain::{
    AcpRestore, AcpSteering, CompletionCode, Profile, Provider, Task, TaskScope, TaskState,
    TaskTransport, Transport, TransportPreference, TransportReason,
};
use oga_providers::{AcpAdapter, AcpAdapters};
use oga_service::{
    CancelRequest, DispatchRequest, Dispatcher, ReplyRequest, ResumeRequest, SteerRequest, cancel,
    reconcile::ReconcileTrigger, reply, resume, set_transport_preference, steer,
};
use oga_store::Store;
use serde_json::{Value, json};
use tempfile::TempDir;

const NOW: &str = "2026-01-01T00:00:00.000Z";

struct Harness {
    _directory: TempDir,
    cwd: PathBuf,
    log: PathBuf,
    store: Arc<Store>,
    dispatcher: Dispatcher,
}

/// A Claude profile with no custom command, so it is eligible for ACP, whose
/// command line resolves to a script that records that it ran.
fn harness(mode: &str) -> Harness {
    harness_with(mode, env!("CARGO_BIN_EXE_fake-acp-agent"))
}

fn harness_with(mode: &str, agent: &str) -> Harness {
    let directory = if mode == "shell-scope" {
        let temporary = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.oga_tmp");
        fs::create_dir_all(&temporary).expect("temporary parent directory");
        tempfile::tempdir_in(temporary).expect("temporary directory")
    } else {
        tempfile::tempdir().expect("temporary directory")
    };
    let cwd = directory.path().join("project");
    let bin = directory.path().join("bin");
    fs::create_dir_all(cwd.join("src")).expect("project");
    fs::create_dir_all(&bin).expect("bin");
    let cli = bin.join("claude");
    fs::write(
        &cli,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$PWD/cli-ran\"\nprintf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"ran on the command line\\nOGA_RESULT: completed\",\"session_id\":\"cli-session-1\"}'\n",
    )
    .expect("fake command line");
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).expect("executable");

    let store = Arc::new(Store::open_writable(directory.path().join("oga.db")).expect("store"));
    let profile = Profile {
        id: "work".into(),
        label: "Work".into(),
        provider: Provider::Claude,
        default_model: "model-one".into(),
        enabled: true,
        env: BTreeMap::from([
            ("PATH".into(), bin.display().to_string()),
            (
                "CLAUDE_CONFIG_DIR".into(),
                directory.path().join("account").display().to_string(),
            ),
        ]),
        capabilities: vec![],
        command: None,
    };
    store
        .repositories()
        .profiles()
        .insert(&profile, NOW)
        .expect("profile");
    store
        .repositories()
        .settings()
        .put(
            &oga_config::canonical_cwd(oga_config::global_cwd())
                .display()
                .to_string(),
            oga_config::MODEL_SETTINGS_KEY,
            &serde_json::json!({"profiles": {"work": {"modelEnabled": {"model-one": true}}}})
                .to_string(),
            NOW,
        )
        .expect("model settings");

    let log = directory.path().join("agent.log");
    let (agent, mode, log_arg) = (agent.to_owned(), mode.to_owned(), log.display().to_string());
    let adapters = AcpAdapters::builtin().register(
        Provider::Claude,
        AcpAdapter::new("fake-claude-acp", move |_| {
            vec![agent.clone(), mode.clone(), log_arg.clone()]
        })
        .oga_tools(true),
    );
    let dispatcher = Dispatcher::new(store.clone(), oga_runner::ProviderRunner::default())
        .with_acp_adapters(adapters);
    Harness {
        _directory: directory,
        cwd,
        log,
        store,
        dispatcher,
    }
}

/// Answers `opencode run` the way OpenCode's command line does, after noting
/// that it ran.
const OPENCODE_CLI: &str = r#"printf '%s\n' "$@" >> "$PWD/cli-ran"
printf '%s\n' '{"type":"step_start","sessionID":"ses_cli1"}' '{"type":"text","part":{"text":"ran on the command line\nOGA_RESULT: completed"}}'
"#;

/// An OpenCode profile on the adapters Oga ships, with `opencode` resolving to
/// a script: `opencode acp` starts the scripted agent in `mode`, and its
/// command line records that it ran. `without-acp` is an OpenCode with no ACP
/// server, and `missing` is no OpenCode at all.
fn opencode_harness(mode: &str) -> Harness {
    opencode_harness_on(Provider::OpenCode, "opencode", mode)
}

/// The same for an OpenCode 2 profile, whose executable is `opencode2`.
fn opencode2_harness(mode: &str) -> Harness {
    opencode2_harness_named("opencode2", mode)
}

/// An OpenCode 2 profile whose only executable is `executable`. A name other
/// than `opencode` or `opencode2` is one the profile names in `OPENCODE2_BIN`.
fn opencode2_harness_named(executable: &str, mode: &str) -> Harness {
    opencode_harness_on(Provider::OpenCode2, executable, mode)
}

/// `--version` answers the way the release behind `mode` prints it: `opencode`
/// is OpenCode 1, anything else on an OpenCode 2 profile is OpenCode 2, and on
/// an OpenCode profile a mode starting `opencode2` is OpenCode 2.
fn opencode_harness_on(provider: Provider, executable: &str, mode: &str) -> Harness {
    let reports_v2 = match provider {
        Provider::OpenCode2 => mode != "opencode",
        _ => mode.starts_with("opencode2"),
    };
    let version = if reports_v2 {
        "opencode v2.0.1"
    } else {
        "1.18.31"
    };
    let directory = tempfile::tempdir().expect("temporary directory");
    let cwd = directory.path().join("project");
    let bin = directory.path().join("bin");
    fs::create_dir_all(cwd.join("src")).expect("project");
    fs::create_dir_all(&bin).expect("bin");
    let log = directory.path().join("agent.log");
    let acp = match mode {
        "without-acp" => "echo 'opencode: unknown command acp' >&2; exit 1".to_owned(),
        _ => format!(
            "exec '{}' '{mode}' '{}'",
            env!("CARGO_BIN_EXE_fake-acp-agent"),
            log.display()
        ),
    };
    if mode != "missing" {
        let cli = bin.join(executable);
        fs::write(
            &cli,
            format!(
                "#!/bin/sh\nif [ \"$1\" = --version ]; then\n  echo '{version}'; exit 0\nfi\nif [ \"$1\" = acp ]; then\n  {acp}\nfi\n{OPENCODE_CLI}"
            ),
        )
        .expect("fake opencode");
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).expect("executable");
    }

    let store = Arc::new(Store::open_writable(directory.path().join("oga.db")).expect("store"));
    let profile = Profile {
        id: "work".into(),
        label: "Work".into(),
        provider,
        default_model: "opencode/deep".into(),
        enabled: true,
        env: BTreeMap::from([
            ("PATH".into(), bin.display().to_string()),
            (
                "XDG_DATA_HOME".into(),
                directory.path().join("account").display().to_string(),
            ),
        ]),
        capabilities: vec![],
        command: None,
    };
    let mut profile = profile;
    if !["opencode", "opencode2"].contains(&executable) {
        profile.env.insert(
            oga_providers::OPENCODE2_BIN.into(),
            bin.join(executable).display().to_string(),
        );
    }
    store
        .repositories()
        .profiles()
        .insert(&profile, NOW)
        .expect("profile");
    store
        .repositories()
        .settings()
        .put(
            &oga_config::canonical_cwd(oga_config::global_cwd())
                .display()
                .to_string(),
            oga_config::MODEL_SETTINGS_KEY,
            &serde_json::json!({"profiles": {"work": {"modelEnabled": {"opencode/deep": true}}}})
                .to_string(),
            NOW,
        )
        .expect("model settings");
    let dispatcher = Dispatcher::new(store.clone(), oga_runner::ProviderRunner::default());
    Harness {
        _directory: directory,
        cwd,
        log,
        store,
        dispatcher,
    }
}

impl Harness {
    async fn run(&self, prompt: &str) -> Task {
        self.run_with(DispatchRequest::new("work", prompt, &self.cwd))
            .await
    }

    async fn run_with(&self, request: DispatchRequest) -> Task {
        self.dispatcher
            .dispatch_and_wait(request)
            .await
            .expect("dispatched")
    }

    /// Signs in a second account, `other`, that a task can move to.
    fn add_second_account(&self) {
        let mut other = self
            .store
            .repositories()
            .profiles()
            .get("work")
            .expect("profile")
            .expect("work profile");
        other.id = "other".into();
        self.store
            .repositories()
            .profiles()
            .insert(&other, NOW)
            .expect("other profile");
        self.store
            .repositories()
            .settings()
            .put(
                &oga_config::canonical_cwd(oga_config::global_cwd())
                    .display()
                    .to_string(),
                oga_config::MODEL_SETTINGS_KEY,
                &serde_json::json!({"profiles": {
                    "work": {"modelEnabled": {"model-one": true}},
                    "other": {"modelEnabled": {"model-one": true}},
                }})
                .to_string(),
                NOW,
            )
            .expect("model settings");
    }

    /// Leaves a turn as Oga does when it restarts before the turn is charged.
    fn lose_turn(&self, id: &str, ordinal: i64, cost_before: f64) {
        self.store
            .transaction(|tx| {
                tx.execute(
                    "UPDATE tasks SET cost_usd=? WHERE id=?",
                    rusqlite::params![cost_before, id],
                )?;
                tx.execute(
                    "UPDATE task_turns SET status='interrupted',ended_at=? WHERE task_id=? AND ordinal=?",
                    rusqlite::params![NOW, id, ordinal],
                )?;
                oga_store::append_event(
                    tx,
                    id,
                    "run_interrupted",
                    TaskState::Failed,
                    &json!({"reason": "stopped when Oga restarted"}),
                    NOW,
                    None,
                )?;
                Ok(())
            })
            .expect("a lost turn");
    }

    /// What a `replay` agent streams for its nth prompt.
    fn script(&self, prompt: usize, updates: &[Value]) {
        let lines: Vec<String> = updates.iter().map(Value::to_string).collect();
        fs::write(
            self.cwd.join(format!("turn-{prompt}.jsonl")),
            lines.join("\n"),
        )
        .expect("a script");
    }

    /// The task as its first run left it, even when Oga will start it again.
    async fn first_end(&self, prompt: &str) -> Task {
        let dispatched = self
            .dispatcher
            .dispatch(DispatchRequest::new("work", prompt, &self.cwd))
            .await
            .expect("dispatched");
        self.settle(&dispatched.task.id).await
    }

    async fn settle(&self, id: &str) -> Task {
        for _ in 0..2_000 {
            let task = self.dispatcher.task(id).expect("task");
            if task.state.settled() || task.state == TaskState::Pending {
                return task;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("task did not settle: {id}");
    }

    /// Waits until the worker is parked on a question for a person.
    async fn await_question(&self, id: &str) -> Task {
        for _ in 0..2_000 {
            let task = self.dispatcher.task(id).expect("task");
            if task.state == TaskState::NeedsInput {
                return task;
            }
            assert!(!task.state.settled(), "settled without asking: {task:?}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the worker never asked: {id}");
    }

    /// Starts a task scoped to its own folder whose worker asks to reach
    /// outside it, and waits for the question.
    async fn asked(&self, timeout: Option<Duration>) -> Task {
        let mut request = DispatchRequest::new("work", "back up the library", &self.cwd);
        if let Some(timeout) = timeout {
            request = request.timeout(timeout);
        }
        let dispatched = self.dispatcher.dispatch(request).await.expect("dispatched");
        self.await_question(&dispatched.task.id).await
    }

    /// Every complete line the agent has logged. A line still being written
    /// while a turn runs is left for the next read.
    fn agent_log(&self) -> Vec<Value> {
        fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    /// Waits until the agent has been sent `method`, so a test can act on a
    /// turn while it is still running.
    async fn await_received(&self, method: &str) {
        for _ in 0..2_000 {
            if !self.received(method).is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the agent was never sent {method}");
    }

    async fn await_event(&self, id: &str, kind: &str) {
        for _ in 0..2_000 {
            if self.events(id).iter().any(|event| event.kind == kind) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("{kind} was never recorded");
    }

    fn received(&self, method: &str) -> Vec<Value> {
        self.agent_log()
            .into_iter()
            .filter(|entry| entry["received"]["method"] == method)
            .map(|entry| entry["received"]["params"].clone())
            .collect()
    }

    fn cli_runs(&self) -> Vec<String> {
        fs::read_to_string(self.cwd.join("cli-ran"))
            .map(|args| args.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }

    fn events(&self, id: &str) -> Vec<oga_domain::TaskEvent> {
        self.store.repositories().events().list(id).expect("events")
    }
}

/// The session's total so far.
fn spent(amount: f64, currency: &str) -> Value {
    json!({
        "sessionUpdate": "usage_update", "used": 1, "size": 10,
        "cost": {"amount": amount, "currency": currency},
    })
}

fn said(text: &str) -> Value {
    json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}})
}

/// `update` as OpenCode 2 relays it from a subagent.
fn from_subagent(mut update: Value) -> Value {
    update["_meta"] =
        json!({"opencode/child-session": {"id": "ses_child", "title": "Count lines"}});
    update
}

fn transport(task: &Task) -> &TaskTransport {
    task.transport.as_ref().expect("transport recorded")
}

#[tokio::test]
async fn a_task_completes_a_full_turn_over_acp() {
    let harness = harness("turn");

    let task = harness.run("summarise the readme").await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(task.output.starts_with("Done."), "{}", task.output);
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Acp);
    assert_eq!(recorded.acp_session_id.as_deref(), Some("acp-session-1"));
    assert_eq!(recorded.restore, Some(AcpRestore::Resume));
    let agent = recorded.agent.as_ref().expect("agent identity");
    assert_eq!(agent.adapter, "fake-claude-acp");
    assert_eq!(agent.version.as_deref(), Some("2.1.0"));
    assert_eq!(
        task.session_id, None,
        "an ACP id is not a provider session a terminal could resume"
    );

    let prompts = harness.received("session/prompt");
    assert_eq!(prompts.len(), 1);
    let sessions = harness.received("session/new");
    let server = &sessions[0]["mcpServers"][0];
    assert_eq!(server["name"], "oga");
    assert_eq!(server["headers"][0]["name"], "x-oga-task-id");
    assert_eq!(server["headers"][0]["value"], task.id.as_str());
    let started = &harness.agent_log()[0]["env"];
    assert_eq!(started["OGA_TASK_ID"], task.id.as_str());
    assert!(
        started["CLAUDE_CONFIG_DIR"]
            .as_str()
            .is_some_and(|dir| dir.ends_with("/account")),
        "the agent runs in the profile's own account: {started}"
    );
    assert!(harness.cli_runs().is_empty());

    let events = harness.events(&task.id);
    let turn = harness
        .store
        .repositories()
        .turns()
        .list(&task.id)
        .expect("turns")
        .into_iter()
        .next()
        .expect("turn");
    let started = events
        .iter()
        .find(|event| event.kind == "started")
        .expect("started event");
    assert_eq!(started.turn_id, Some(turn.id));
    let completed = events
        .iter()
        .find(|event| event.kind == "completed")
        .expect("completed event");
    assert_eq!(completed.payload["completion"]["stopReason"], "end_turn");

    let messages: Vec<String> = events
        .iter()
        .filter(|event| event.kind == "agent.agent_message_chunk")
        .map(|event| {
            event.payload["content"]["text"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(
        messages,
        ["Looking at the task", "Done.\nOGA_RESULT: completed"]
    );
}

#[tokio::test]
async fn a_session_total_is_charged_once_however_often_the_agent_reports_it() {
    let harness = harness("usage");

    let first = harness.run("edit the library").await;

    assert_eq!(first.state, TaskState::Completed, "{first:?}");
    assert_eq!(
        first.cost_usd,
        Some(1.25),
        "the freshest session total is the spend, not the sum of every reading"
    );
    assert!(!first.cost_usd_estimated);
    assert_eq!(
        first.turns, None,
        "ACP publishes no turn count, so it stays unknown"
    );
    let readings: Vec<(u64, f64)> = harness
        .events(&first.id)
        .iter()
        .filter(|event| event.kind == "agent.usage_update")
        .map(|event| {
            (
                event.payload["used"].as_u64().expect("a window fill"),
                event.payload["cost"]["amount"].as_f64().expect("a total"),
            )
        })
        .collect();
    assert_eq!(readings, [(12_000, 0.5), (24_000, 1.25)]);

    resume(
        &harness.dispatcher,
        ResumeRequest::new(&first.id).instruction("again"),
    )
    .await
    .expect("resumed");
    let second = harness.settle(&first.id).await;

    assert_eq!(second.state, TaskState::Completed, "{second:?}");
    assert_eq!(
        second.cost_usd,
        Some(2.5),
        "a second turn charges what the session grew by, never the whole total again"
    );
}

/// The scripted agent's total is 1.25 more after each prompt.
#[tokio::test]
async fn a_task_that_changed_session_is_charged_what_each_session_grew_by() {
    let harness = harness("usage");
    harness.add_second_account();
    let id = harness.run("edit the library").await.id;
    // Only a task that stopped short can move to another account.
    harness
        .store
        .transaction(|tx| {
            tx.execute("UPDATE tasks SET state='failed' WHERE id=?", [&id])?;
            Ok(())
        })
        .expect("a stopped task");

    oga_service::handoff(
        &harness.dispatcher,
        oga_service::HandoffRequest::new(&id).profile("other"),
    )
    .await
    .expect("handed off");
    let moved = harness.settle(&id).await;

    assert_eq!(
        moved.cost_usd,
        Some(1.25 + 2.5),
        "a new session is charged from its first cent"
    );

    let follow_up = async || {
        resume(
            &harness.dispatcher,
            ResumeRequest::new(&id).instruction("again"),
        )
        .await
        .expect("resumed");
        harness.settle(&id).await.cost_usd
    };
    assert_eq!(
        follow_up().await,
        Some(3.75 + 1.25),
        "a reopened session is charged from its own last total"
    );

    // A handoff interrupts a turn too, and still charges it.
    harness
        .store
        .transaction(|tx| {
            tx.execute(
                "UPDATE task_turns SET status='interrupted' WHERE task_id=? AND ordinal=3",
                [&id],
            )?;
            Ok(())
        })
        .expect("a turn ended by a handoff");
    assert_eq!(
        follow_up().await,
        Some(5.0 + 1.25),
        "a turn is charged once, however it ended"
    );

    harness.lose_turn(&id, 4, 5.0);
    assert_eq!(
        follow_up().await,
        Some(5.0 + 2.5),
        "what a lost turn spent is charged with the next one"
    );
}

#[tokio::test]
async fn a_session_whose_first_turn_was_lost_is_charged_from_its_first_cent() {
    let harness = harness("usage");
    let id = harness.run("edit the library").await.id;
    // What the task spent before, in a session of another account.
    harness.lose_turn(&id, 1, 5.0);

    resume(
        &harness.dispatcher,
        ResumeRequest::new(&id).instruction("again"),
    )
    .await
    .expect("resumed");

    assert_eq!(harness.settle(&id).await.cost_usd, Some(5.0 + 2.5));
}

/// A handoff to another model of the same account reopens the session in a new
/// turn, which can report its own total before the old turn has ended.
#[tokio::test]
async fn a_turn_that_ends_late_is_charged_from_the_total_before_it() {
    let harness = harness("replay");
    harness.script(1, &[spent(1.0, "USD"), said("Started.")]);
    harness.script(
        2,
        &[
            spent(3.0, "USD"),
            json!({"waitFor": "overtaken"}),
            said("Done."),
        ],
    );
    let id = harness.run("edit the library").await.id;
    resume(
        &harness.dispatcher,
        ResumeRequest::new(&id).instruction("again"),
    )
    .await
    .expect("resumed");
    harness.await_event(&id, "session_reused").await;
    let opened = harness
        .events(&id)
        .into_iter()
        .find(|event| event.kind == "session_reused")
        .expect("the reopened session");
    harness
        .store
        .transaction(|tx| {
            tx.execute(
                "INSERT INTO task_turns(task_id,ordinal,status) VALUES(?,3,'interrupted')",
                [&id],
            )?;
            let turn = Some(tx.last_insert_rowid());
            let now = oga_routing::format_rfc3339_ms(oga_routing::now_ms());
            for (kind, payload) in [
                ("session_reused", json!(opened.payload)),
                ("agent.usage_update", spent(5.0, "USD")),
            ] {
                oga_store::append_event(tx, &id, kind, TaskState::Running, &payload, &now, turn)?;
            }
            Ok(())
        })
        .expect("the turn that took over");
    fs::write(harness.cwd.join("overtaken"), "").expect("released");

    assert_eq!(harness.settle(&id).await.cost_usd, Some(1.0 + 2.0));
}

#[tokio::test]
async fn a_total_in_another_currency_is_no_baseline_for_dollars() {
    let harness = harness("replay");
    harness.script(
        1,
        &[spent(10.0, "USD"), spent(900.0, "JPY"), said("Started.")],
    );
    harness.script(2, &[spent(12.0, "USD"), said("Done.")]);
    let id = harness.run("edit the library").await.id;

    resume(
        &harness.dispatcher,
        ResumeRequest::new(&id).instruction("again"),
    )
    .await
    .expect("resumed");

    assert_eq!(harness.settle(&id).await.cost_usd, Some(12.0));
}

/// Recorded from an fx run: the agent retried a failing provider, gave up on a
/// usage limit, and answered `refusal`. Nothing refused anything, and the work
/// only needs the limit to clear.
#[tokio::test]
async fn a_provider_that_gave_up_on_a_usage_limit_settles_as_rate_limited() {
    let harness = harness("recovery");

    let dispatched = harness
        .dispatcher
        .dispatch(DispatchRequest::new(
            "work",
            "port the runner",
            &harness.cwd,
        ))
        .await
        .expect("dispatched");
    let task = harness.settle(&dispatched.task.id).await;

    assert_eq!(
        task.state,
        TaskState::Pending,
        "the run waits for the limit instead of dying: {task:?}"
    );
    let hold = oga_service::holds::get_hold(&harness.store, &task.id)
        .expect("a hold read")
        .expect("a hold");
    assert_eq!(hold.await_profile.as_deref(), Some("work"));
    assert!(
        hold.note.starts_with("Waiting for usage to reset"),
        "{}",
        hold.note
    );
    let completion = task.completion.as_ref().expect("a completion");
    assert_eq!(completion.code, CompletionCode::RateLimit);
    assert_eq!(
        completion.stop_reason.as_deref(),
        Some("refusal"),
        "what the agent said is still on the record"
    );
    let reason = completion.reason.as_deref().expect("a reason");
    assert!(
        reason.contains("rate limited") && reason.contains("rate_limit_exceeded"),
        "{reason}"
    );

    let rows: Vec<String> = harness
        .events(&task.id)
        .iter()
        .filter(|event| event.kind == "agent.session_info_update")
        .map(|event| oga_events::event_view(event, Provider::Claude))
        .map(|view| view.detail.unwrap_or(view.title))
        .collect();
    assert_eq!(
        rows,
        [
            "Provider unavailable · retrying, attempt 1 of 3",
            "Provider unavailable · retrying, attempt 2 of 3",
            "Provider unavailable · retrying, attempt 3 of 3",
            "Rate limited · stopped after 3 attempts",
        ],
        "every attempt reads as itself, and none of them says \"Session updated\""
    );
}

/// How long from now until the task's rate-limit hold lets it try again.
fn wait_until_next_try(hold: &oga_domain::TaskHold) -> Duration {
    let start = oga_routing::parse_rfc3339_ms(hold.start_at.as_deref().expect("a start time"))
        .expect("an RFC 3339 start time");
    Duration::from_millis((start - oga_routing::now_ms()).max(0) as u64)
}

fn held(harness: &Harness, id: &str) -> oga_domain::TaskHold {
    oga_service::holds::get_hold(&harness.store, id)
        .expect("a hold read")
        .expect("a hold")
}

/// Waits until a rate-limited run has parked, `runs` runs in.
async fn parked_after(harness: &Harness, id: &str, runs: usize) -> oga_domain::TaskHold {
    for _ in 0..2_000 {
        let task = harness.dispatcher.task(id).expect("task");
        let failed = harness
            .events(id)
            .iter()
            .filter(|event| event.kind == "failed")
            .count();
        if failed == runs
            && task.state == TaskState::Pending
            && let Some(hold) = oga_service::holds::get_hold(&harness.store, id).expect("hold")
        {
            return hold;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let task = harness.dispatcher.task(id).expect("task");
    panic!(
        "the run did not wait for the limit: {:?} {:?}",
        task.state, task.completion
    );
}

/// Recorded from Claude and OpenCode 2 workers, except the spend limit, which is
/// from Claude Code's error reference.
#[tokio::test]
async fn an_account_that_is_out_of_usage_never_settles_as_a_plain_failure() {
    for (message, code) in [
        (
            "You've hit your 5-hour limit \u{b7} resets 7:10pm (Africa/Douala)",
            CompletionCode::RateLimit,
        ),
        (
            "You've hit your 5-hour limit \u{b7} resets 7:40pm (Africa/Douala) \u{b7} out of usage credits",
            CompletionCode::RateLimit,
        ),
        (
            "You've hit your weekly limit \u{b7} resets 6am (Africa/Douala)",
            CompletionCode::RateLimit,
        ),
        (
            "POST /alpha/generate \u{2192} 400 error: You have insufficient credits to make this request. Please purchase more credits to continue using the service.",
            CompletionCode::Billing,
        ),
        (
            "You're out of usage credits. /model to switch models.",
            CompletionCode::Billing,
        ),
        (
            "You've hit your org's monthly spend limit \u{b7} visit https://claude.ai/admin-settings/usage to raise it",
            CompletionCode::Billing,
        ),
        (
            "API Error: Connection dropped (ECONNRESET)",
            CompletionCode::WorkerError,
        ),
        (
            "EDQUOT: disk quota exceeded, write",
            CompletionCode::WorkerError,
        ),
    ] {
        let harness = harness("usage-limit-error");
        fs::write(harness.cwd.join("provider-error.txt"), message).expect("provider error");
        let dispatched = harness
            .dispatcher
            .dispatch(DispatchRequest::new(
                "work",
                "port the runner",
                &harness.cwd,
            ))
            .await
            .expect("dispatched");
        let task = harness.settle(&dispatched.task.id).await;
        let completion = task.completion.expect("completion");
        assert_eq!(completion.code, code, "{message}");
        if code == CompletionCode::RateLimit {
            assert!(completion.resets_at.is_some(), "{message}");
            let hold = parked_after(&harness, &dispatched.task.id, 1).await;
            assert_eq!(hold.start_at, completion.resets_at, "{message}");
        }
    }
}

fn retries(harness: &Harness, id: &str) -> usize {
    harness
        .events(id)
        .iter()
        .filter(|event| event.kind == "provider_retry")
        .count()
}

#[tokio::test]
async fn a_used_up_allowance_is_not_asked_again_but_any_other_error_is() {
    for (message, asked_again) in [
        ("The usage limit has been reached", 0),
        ("Credit balance is too low", 0),
        ("Connection dropped (ECONNRESET)", 2),
        ("429 Too Many Requests", 2),
    ] {
        let harness = harness("usage-limit-error");
        fs::write(harness.cwd.join("provider-error.txt"), message).expect("provider error");

        let task = harness.first_end("port the runner").await;

        assert_eq!(retries(&harness, &task.id), asked_again, "{message}");
        assert_eq!(
            harness.received("session/prompt").len(),
            asked_again + 1,
            "{message}"
        );
    }
}

#[tokio::test]
async fn a_limit_named_just_before_the_error_stops_the_retries() {
    let harness = harness("replay");
    let mut updates: Vec<Value> = (0..40)
        .map(|step| json!({"sessionUpdate": "tool_call", "toolCallId": format!("call-{step}"), "title": "Read"}))
        .collect();
    updates.push(json!({
        "sessionUpdate": "usage_update", "used": 1, "size": 10,
        "_meta": {"_claude/rateLimit": {"status": "rejected"}},
    }));
    updates.push(json!({"error": "The request failed"}));
    harness.script(1, &updates);

    let task = harness.first_end("port the runner").await;

    assert_eq!(retries(&harness, &task.id), 0);
}

#[tokio::test]
async fn a_wait_for_a_known_time_lasts_until_that_time() {
    let harness = harness("usage-limit-error");
    fs::write(
        harness.cwd.join("provider-error.txt"),
        "Monthly usage limit reached. Resets in 20 days",
    )
    .expect("provider error");
    let limited = harness.first_end("port the runner").await.id;
    let mut later = DispatchRequest::new("work", "port the runner", &harness.cwd);
    later.start_at = Some("10d".into());
    let later = harness
        .dispatcher
        .dispatch(later)
        .await
        .expect("dispatched")
        .task
        .id;

    let waits = [
        (parked_after(&harness, &limited, 1).await, 20),
        (held(&harness, &later), 10),
    ];

    for (hold, days) in waits {
        assert!(
            wait_until_next_try(&hold) > Duration::from_secs((days * 24 - 1) * 3_600),
            "{hold:?}"
        );
        assert!(
            Some(&hold.expires_at) > hold.start_at.as_ref(),
            "the wait gives up before the time it names: {hold:?}"
        );
    }
}

#[tokio::test]
async fn a_command_line_cut_off_by_a_used_up_allowance_is_not_run_again() {
    for (message, code, asked_again) in [
        (
            "The usage limit has been reached. Resets in 2h30m",
            CompletionCode::RateLimit,
            0,
        ),
        ("The connection dropped", CompletionCode::Aborted, 2),
    ] {
        let harness = opencode_harness("without-acp");
        let cli = harness.cwd.with_file_name("bin").join("opencode");
        fs::write(
            &cli,
            format!(
                r#"#!/bin/sh
[ "$1" = --version ] && echo 1.18.31 && exit 0
[ "$1" = acp ] && exit 1
printf '%s
' '{{"type":"step_start","sessionID":"ses_cli1"}}' '{{"type":"error","error":{{"message":"{message}"}}}}' '{{"type":"step_finish","part":{{"reason":"error","tokens":{{"output":0}}}}}}'
"#
            ),
        )
        .expect("fake opencode");

        let task = harness.first_end("port the runner").await;

        assert_eq!(retries(&harness, &task.id), asked_again, "{message}");
        let completion = task.completion.expect("completion");
        assert_eq!(completion.code, code, "{message}: {completion:?}");
        assert_eq!(
            completion.resets_at.is_some(),
            code == CompletionCode::RateLimit,
            "{message}"
        );
    }
}

/// OpenCode 2 reports no usage, so the reset time is never known: the agent
/// only answers the prompt with an error.
#[tokio::test]
async fn a_usage_limit_with_no_reset_time_waits_longer_after_each_try() {
    let harness = harness("usage-limit-error");
    let dispatched = harness
        .dispatcher
        .dispatch(DispatchRequest::new(
            "work",
            "port the runner",
            &harness.cwd,
        ))
        .await
        .expect("dispatched");
    let id = dispatched.task.id;

    let first = parked_after(&harness, &id, 1).await;
    assert_eq!(first.await_profile.as_deref(), Some("work"));
    assert!(first.note.contains("reset time unknown"), "{}", first.note);
    let first_wait = wait_until_next_try(&first);
    assert!(
        (Duration::from_secs(14 * 60)..=Duration::from_secs(15 * 60)).contains(&first_wait),
        "{first_wait:?}"
    );

    let held = resume(
        &harness.dispatcher,
        ResumeRequest::new(&id)
            .instruction("pick up where you stopped")
            .start_at("rate_limit"),
    )
    .await
    .expect("held resume");
    assert_eq!(held.state, TaskState::Pending);
    let asked = oga_service::holds::get_hold(&harness.store, &id)
        .expect("hold")
        .expect("resume hold");
    assert!(asked.note.contains("reset time unknown"), "{}", asked.note);
    assert!(
        wait_until_next_try(&asked) <= Duration::from_secs(15 * 60),
        "asking again does not add a try: {:?}",
        wait_until_next_try(&asked)
    );

    // The guess comes due while the account is still out.
    harness
        .store
        .transaction(|tx| {
            tx.execute(
                "UPDATE task_holds SET start_at='2000-01-01T00:00:00.000Z',next_check_at='2000-01-01T00:00:00.000Z' WHERE task_id=?",
                [id.as_str()],
            )?;
            tx.execute(
                "UPDATE profile_failures SET failed_at='2000-01-01T00:00:00.000Z'",
                [],
            )?;
            Ok(())
        })
        .expect("hold due");
    let swept = harness.dispatcher.sweep_holds().expect("sweep");
    assert_eq!(swept.released.len(), 1, "{swept:?}");

    let second = parked_after(&harness, &id, 2).await;
    assert!(
        second.note.contains("reset time unknown"),
        "{}",
        second.note
    );
    let second_wait = wait_until_next_try(&second);
    assert!(
        (Duration::from_secs(29 * 60)..=Duration::from_secs(30 * 60)).contains(&second_wait),
        "a second try that hits the limit waits longer: {second_wait:?}"
    );
}

fn prompt_texts(harness: &Harness) -> Vec<String> {
    harness
        .received("session/prompt")
        .iter()
        .map(|prompt| {
            prompt["prompt"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
}

#[tokio::test]
async fn a_worker_that_ends_its_turn_on_background_work_is_asked_to_wait_and_finishes() {
    let harness = harness("background");

    let task = harness.run("run the suite and fix what fails").await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert_eq!(task.output, "The suite passed: 212 tests, no races.");
    let prompts = prompt_texts(&harness);
    assert_eq!(
        prompts.len(),
        2,
        "one wait, in the same session: {prompts:?}"
    );
    assert!(
        prompts[1].contains("Wait for it to finish"),
        "{}",
        prompts[1]
    );
    assert_eq!(harness.received("session/new").len(), 1);
    let waits: Vec<_> = harness
        .events(&task.id)
        .into_iter()
        .filter(|event| event.kind == "background_wait")
        .collect();
    assert_eq!(waits.len(), 1);
    assert!(
        waits[0].payload["said"]
            .as_str()
            .is_some_and(|said| said.ends_with("Waiting for the finish notification.")),
        "{:?}",
        waits[0].payload
    );
}

#[tokio::test]
async fn a_worker_that_keeps_leaving_background_work_running_settles_unfinished() {
    let harness = harness("background-stuck");

    let task = harness.run("run the suite and push").await;

    assert_eq!(
        task.state,
        TaskState::Blocked,
        "never completed while its work still runs: {task:?}"
    );
    let completion = task.completion.as_ref().expect("a completion");
    assert_eq!(completion.code, CompletionCode::Unfinished);
    let reason = completion.reason.as_deref().expect("a reason");
    assert!(
        reason.contains("Waiting for the finish notification.") && reason.contains("Resume"),
        "{reason}"
    );
    assert_eq!(prompt_texts(&harness).len(), 3, "the run and two waits");

    resume(&harness.dispatcher, ResumeRequest::new(&task.id))
        .await
        .expect("an unfinished task resumes");
}

#[tokio::test]
async fn a_worker_that_ends_its_turn_without_a_word_is_asked_once_to_report() {
    let harness = harness("silent-once");

    let task = harness.run("edit the file and report").await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert_eq!(task.output, "Edited the file and the checks pass.");
    let prompts = prompt_texts(&harness);
    assert_eq!(prompts.len(), 2, "one nudge: {prompts:?}");
    assert!(prompts[1].contains("final report"), "{}", prompts[1]);
    assert_eq!(harness.received("session/new").len(), 1);
}

#[tokio::test]
async fn a_worker_that_never_says_anything_settles_unfinished_not_completed() {
    let harness = harness("silent");

    let task = harness.run("edit the file and report").await;

    assert_eq!(task.state, TaskState::Blocked, "{task:?}");
    let completion = task.completion.as_ref().expect("a completion");
    assert_eq!(completion.code, CompletionCode::Unfinished);
    let reason = completion.reason.as_deref().expect("a reason");
    assert!(
        reason.contains("without a reply") && reason.contains("Resume"),
        "{reason}"
    );
    assert_eq!(prompt_texts(&harness).len(), 2, "the run and one nudge");

    resume(&harness.dispatcher, ResumeRequest::new(&task.id))
        .await
        .expect("an unfinished task resumes");
}

/// Recorded from claude-agent-acp: the account's limit turned the agent away
/// mid-run, and it ended the turn on the limit notice as its final words.
#[tokio::test]
async fn a_claude_worker_turned_away_by_its_usage_limit_waits_for_the_reset() {
    let harness = harness("usage-limit");

    let dispatched = harness
        .dispatcher
        .dispatch(DispatchRequest::new(
            "work",
            "research providers",
            &harness.cwd,
        ))
        .await
        .expect("dispatched");
    let task = harness.settle(&dispatched.task.id).await;

    assert_eq!(task.state, TaskState::Pending, "{task:?}");
    let completion = task.completion.as_ref().expect("a completion");
    assert_eq!(completion.code, CompletionCode::RateLimit);
    assert_eq!(
        completion.resets_at.as_deref(),
        Some("2026-09-28T17:20:00.000Z")
    );
}

#[tokio::test]
async fn a_follow_up_resumes_the_same_acp_conversation() {
    let harness = harness("turn");
    let first = harness.run("start").await;

    resume(
        &harness.dispatcher,
        ResumeRequest::new(&first.id).instruction("now the tests"),
    )
    .await
    .expect("resumed");
    let second = harness.settle(&first.id).await;

    assert_eq!(second.state, TaskState::Completed, "{second:?}");
    assert_eq!(harness.received("session/new").len(), 1);
    let resumed = harness.received("session/resume");
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0]["sessionId"], "acp-session-1");
    let prompts = harness.received("session/prompt");
    assert_eq!(prompts.len(), 2);
    let text = prompts[1]["prompt"][0]["text"]
        .as_str()
        .expect("prompt text");
    assert!(text.contains("now the tests"), "{text}");
    assert!(
        !text.contains("start"),
        "a continuation sends only the instruction: {text}"
    );
}

#[tokio::test]
async fn a_disconnect_after_the_prompt_fails_and_is_never_run_again() {
    let harness = harness("exit-after-prompt");

    let task = harness.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    let completion = task.completion.as_ref().expect("completion");
    assert_eq!(completion.code, CompletionCode::WorkerError);
    assert!(
        completion
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("didn't start it over")),
        "{completion:?}"
    );
    assert_eq!(transport(&task).kind, Transport::Acp);
    assert_eq!(harness.received("session/prompt").len(), 1);
    assert!(
        harness.cli_runs().is_empty(),
        "a prompt that may have run is never sent through the command line"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        harness.dispatcher.task(&task.id).expect("task").state,
        TaskState::Failed
    );
    assert_eq!(harness.received("session/prompt").len(), 1);
}

#[tokio::test]
async fn auto_falls_back_to_the_command_line_only_before_any_prompt_and_stays_there() {
    let harness = harness("no-http");

    let task = harness.run("do the work").await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(harness.received("session/prompt").is_empty());
    assert!(!harness.cli_runs().is_empty());
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Cli);
    assert_eq!(recorded.reason, Some(TransportReason::Unavailable));
    assert!(
        recorded
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("Oga's tools")),
        "{recorded:?}"
    );
    assert_eq!(task.session_id.as_deref(), Some("cli-session-1"));
    assert!(
        harness
            .events(&task.id)
            .iter()
            .any(|event| event.kind == "transport_fallback")
    );

    let started = harness.agent_log().len();
    resume(
        &harness.dispatcher,
        ResumeRequest::new(&task.id).instruction("keep going"),
    )
    .await
    .expect("resumed");
    let resumed = harness.settle(&task.id).await;

    assert_eq!(resumed.state, TaskState::Completed, "{resumed:?}");
    assert_eq!(
        harness.agent_log().len(),
        started,
        "a task that fell back never starts an ACP agent again"
    );
    assert!(
        harness
            .cli_runs()
            .windows(2)
            .any(|pair| pair == ["--resume", "cli-session-1"])
    );
}

#[tokio::test]
async fn a_profile_set_to_the_command_line_never_starts_an_agent() {
    let harness = harness("turn");
    set_transport_preference(&harness.store, "work", TransportPreference::Cli, NOW)
        .expect("preference");

    let task = harness.run("do the work").await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert_eq!(task.output.trim(), "ran on the command line");
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Cli);
    assert_eq!(recorded.reason, Some(TransportReason::Preference));
    assert!(
        harness.agent_log().is_empty(),
        "a profile asked for its command line never starts an agent to find out"
    );
}

#[tokio::test]
async fn explicit_acp_fails_visibly_when_the_agent_cannot_start() {
    let harness = harness_with("turn", "/nonexistent/acp-agent");
    set_transport_preference(&harness.store, "work", TransportPreference::Acp, NOW)
        .expect("preference");

    let task = harness.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert!(
        task.error
            .as_deref()
            .is_some_and(|error| error.contains("couldn't connect over ACP")),
        "{task:?}"
    );
    assert!(harness.cli_runs().is_empty());
}

#[tokio::test]
async fn an_authentication_refusal_never_falls_back() {
    let harness = harness("auth");

    let task = harness.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert_eq!(
        task.completion.as_ref().map(|completion| completion.code),
        Some(CompletionCode::Auth)
    );
    assert!(harness.cli_runs().is_empty());
    assert!(harness.received("session/prompt").is_empty());
}

#[tokio::test]
async fn a_task_from_before_acp_resumes_on_its_command_line() {
    let harness = harness("turn");
    let task = Task {
        id: "before-acp".into(),
        profile_id: "work".into(),
        model: "model-one".into(),
        prompt: "old work".into(),
        cwd: harness.cwd.display().to_string(),
        state: TaskState::Completed,
        created_at: NOW.into(),
        updated_at: NOW.into(),
        scope: TaskScope {
            read: vec!["**".into()],
            write: vec!["**".into()],
        },
        session_id: Some("claude-old-session".into()),
        transport: Some(TaskTransport::cli(TransportReason::Legacy, None, NOW)),
        ..Task::default()
    };
    harness
        .store
        .repositories()
        .tasks()
        .insert(&task)
        .expect("task");

    resume(
        &harness.dispatcher,
        ResumeRequest::new("before-acp").instruction("one more thing"),
    )
    .await
    .expect("resumed");
    let resumed = harness.settle("before-acp").await;

    assert_eq!(resumed.state, TaskState::Completed, "{resumed:?}");
    assert!(harness.agent_log().is_empty(), "no ACP agent was started");
    assert!(
        harness
            .cli_runs()
            .windows(2)
            .any(|pair| pair == ["--resume", "claude-old-session"])
    );
    assert_eq!(transport(&resumed).reason, Some(TransportReason::Legacy));
}

#[tokio::test]
async fn a_loaded_conversation_is_not_counted_as_the_new_turn() {
    let harness = harness("load-only");
    let first = harness.run("start").await;
    assert_eq!(transport(&first).restore, Some(AcpRestore::Load));

    resume(
        &harness.dispatcher,
        ResumeRequest::new(&first.id).instruction("again"),
    )
    .await
    .expect("resumed");
    let second = harness.settle(&first.id).await;

    assert_eq!(second.state, TaskState::Completed, "{second:?}");
    assert_eq!(harness.received("session/load").len(), 1);
    let events = harness.events(&first.id);
    let reused = events
        .iter()
        .find(|event| event.kind == "session_reused")
        .expect("session reused");
    assert_eq!(reused.payload["replayedUpdates"], 3);
    assert!(
        events.iter().all(|event| {
            event
                .payload
                .get("content")
                .and_then(|content| content["text"].as_str())
                .is_none_or(|text| !text.contains("earlier"))
        }),
        "replayed history is never recorded as work"
    );
    assert!(!second.output.contains("earlier"), "{}", second.output);
}

#[tokio::test]
async fn permission_answers_follow_the_tasks_scope() {
    let harness = harness("permission");
    let request = DispatchRequest::new("work", "edit things", &harness.cwd).scope(TaskScope {
        read: vec!["**".into()],
        write: vec!["src/**".into()],
    });

    let dispatched = harness
        .dispatcher
        .dispatch(request)
        .await
        .expect("dispatched");
    harness.await_question(&dispatched.task.id).await;
    reply(
        &harness.dispatcher,
        ReplyRequest::new(&dispatched.task.id, "refuse"),
    )
    .await
    .expect("replied");
    let task = harness.settle(&dispatched.task.id).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(
        task.output.contains("inside: allow, outside: reject"),
        "{}",
        task.output
    );
    let answers: Vec<bool> = harness
        .events(&task.id)
        .iter()
        .filter(|event| event.kind == "permission_answered")
        .map(|event| event.payload["allowed"].as_bool().expect("allowed"))
        .collect();
    assert_eq!(answers, [true, false]);
}

const FIELD_SCRIPTS_COMMAND: &str = "cd /Users/malico/tinkerbin/design-cm/src/components/cmr; ls phone-number id-number money-amount; cat phone-number/phone-number.js id-number/id-number.js money-amount/money-amount.js; ls ../../lib ../../scripts 2>/dev/null";

fn shell_scope_fixture(harness: &Harness, command: &str, reported: &Path) -> DispatchRequest {
    let input = serde_json::json!({
        "command": command,
        "locations": [{"path": reported}],
    });
    DispatchRequest::new("work", input.to_string(), &harness.cwd).scope(src_only())
}

fn shell_scope_harness() -> Harness {
    let mut harness = harness("shell-scope");
    harness.cwd = fs::canonicalize(&harness.cwd).expect("canonical project folder");
    harness
}

#[tokio::test]
async fn shell_scope_follows_cd_before_reading_the_field_scripts() {
    let harness = shell_scope_harness();
    fs::create_dir_all(harness.cwd.join("src/components/cmr")).expect("component directory");
    let command = FIELD_SCRIPTS_COMMAND.replace(
        "/Users/malico/tinkerbin/design-cm",
        &harness.cwd.display().to_string(),
    );
    let reported = harness.cwd.join("../../lib");
    let dispatched = harness
        .dispatcher
        .dispatch(shell_scope_fixture(&harness, &command, &reported))
        .await
        .expect("dispatched");
    let task = harness.settle(&dispatched.task.id).await;
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(task.output.contains("step: allow"), "{}", task.output);
    assert!(
        !harness
            .events(&task.id)
            .iter()
            .any(|event| event.kind == "permission_asked"),
        "an in-scope command must not wait on the owner"
    );
    assert_eq!(task.scope, src_only(), "checking must not widen scope");
}

const SEARCH_SCREENS_COMMAND: &str = "cd ROOT/web/src/screens && cat ComposerTray 2>/dev/null; cat task/ComposerTray.tsx task/TaskMetadata.tsx; rg -n \"useState\" task/Transcript.tsx; rg -n \"TaskDetail\" ../shell/TitleBar.tsx";

#[tokio::test]
async fn shell_scope_follows_cd_into_a_search_of_a_sibling_folder() {
    let harness = shell_scope_harness();
    fs::create_dir_all(harness.cwd.join("web/src/screens/task")).expect("screens directory");
    fs::create_dir_all(harness.cwd.join("web/src/shell")).expect("shell directory");
    let command = SEARCH_SCREENS_COMMAND.replace("ROOT", &harness.cwd.display().to_string());
    let reported = harness.cwd.join("../shell/TitleBar.tsx");
    let dispatched = harness
        .dispatcher
        .dispatch(shell_scope_fixture(&harness, &command, &reported))
        .await
        .expect("dispatched");
    let task = harness.settle(&dispatched.task.id).await;
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(task.output.contains("step: allow"), "{}", task.output);
}

#[tokio::test]
async fn shell_scope_still_parks_a_cd_that_leaves_the_project() {
    let harness = shell_scope_harness();
    let command = "cd ..; cat private.txt";
    let reported = harness.cwd.join("private.txt");
    let dispatched = harness
        .dispatcher
        .dispatch(shell_scope_fixture(&harness, command, &reported))
        .await
        .expect("dispatched");
    let asked = harness.await_question(&dispatched.task.id).await;
    assert!(
        asked
            .question
            .as_deref()
            .is_some_and(|question| question.contains(
                &harness
                    .cwd
                    .parent()
                    .expect("parent")
                    .join("private.txt")
                    .display()
                    .to_string()
            )),
        "{asked:?}"
    );
    reply(&harness.dispatcher, ReplyRequest::new(&asked.id, "refuse"))
        .await
        .expect("replied");
    let task = harness.settle(&asked.id).await;
    assert!(task.output.contains("step: reject"), "{}", task.output);
    assert_eq!(task.scope, src_only(), "refusal must not widen scope");
}

#[tokio::test]
async fn shell_scope_keeps_conditional_directories_and_unknown_shell_syntax_safe() {
    for (command, reported, allowed) in [
        (
            "cd ./src/components/cmr && cat ../../lib",
            "../../lib",
            true,
        ),
        (
            "false || cd ./src/components/cmr; cat ../../lib",
            "../../lib",
            true,
        ),
        (
            "cd ./src/components/cmr || cd ..; cat ../../lib",
            "../../lib",
            true,
        ),
        (
            "cd ./missing || cd ./src/components/cmr; cat ../../lib",
            "../../lib",
            true,
        ),
        ("true || cd ..; cat src/lib.rs", "src/lib.rs", true),
        (
            "false && cd ./src/components/cmr; cat ../private.txt",
            "../private.txt",
            false,
        ),
        ("cd ./missing; cat ../private.txt", "../private.txt", false),
        ("cd \"./src/with spaces\"; cat ../lib.rs", "../lib.rs", true),
        (
            "cd './src/components/cmr'; cat ../../lib",
            "../../lib",
            true,
        ),
        ("cd \"$VAR\"; cat ../../lib", "../../lib", false),
        ("cd src/components/cmr; cat ../../lib", "../../lib", false),
        ("cd ..; cat private.txt", "../private.txt", false),
        ("cd $(pwd); cat ../../lib", "../../lib", false),
        (
            "(cd ./src/components/cmr); cat ../../lib",
            "../../lib",
            false,
        ),
        (
            "cd ./src/components/cmr & cat ../../lib",
            "../../lib",
            false,
        ),
        (
            "cd ./src/components/cmr; eval 'cat ../../lib'",
            "../../lib",
            false,
        ),
        (
            "cd ./src/components/cmr; cat ../../lib /outside/private.txt",
            "/outside/private.txt",
            false,
        ),
        (
            "cd ./src/components/cmr; cat ../../lib",
            "/outside/provider-blocked.txt",
            false,
        ),
    ] {
        let harness = shell_scope_harness();
        fs::create_dir_all(harness.cwd.join("src/components/cmr")).expect("component directory");
        fs::create_dir_all(harness.cwd.join("src/with spaces")).expect("quoted directory");
        let dispatched = harness
            .dispatcher
            .dispatch(shell_scope_fixture(
                &harness,
                command,
                &harness.cwd.join(reported),
            ))
            .await
            .expect("dispatched");
        if !allowed {
            let asked = harness.await_question(&dispatched.task.id).await;
            reply(&harness.dispatcher, ReplyRequest::new(&asked.id, "refuse"))
                .await
                .expect("replied");
        }
        let task = harness.settle(&dispatched.task.id).await;
        assert_eq!(task.state, TaskState::Completed, "{command}: {task:?}");
        let decision = if allowed {
            "step: allow"
        } else {
            "step: reject"
        };
        assert!(task.output.contains(decision), "{command}: {}", task.output);
        assert_eq!(task.scope, src_only(), "{command}: scope changed");
    }
}

#[tokio::test]
async fn shell_scope_does_not_hide_a_symlink_escape_after_cd() {
    let harness = shell_scope_harness();
    fs::create_dir_all(harness.cwd.join("src/components/cmr")).expect("component directory");
    std::os::unix::fs::symlink(
        harness.cwd.parent().expect("parent"),
        harness.cwd.join("src/lib"),
    )
    .expect("symlink");
    let dispatched = harness
        .dispatcher
        .dispatch(shell_scope_fixture(
            &harness,
            "cd ./src/components/cmr; cat ../../lib/private.txt",
            &harness.cwd.join("../../lib/private.txt"),
        ))
        .await
        .expect("dispatched");
    let asked = harness.await_question(&dispatched.task.id).await;
    reply(&harness.dispatcher, ReplyRequest::new(&asked.id, "refuse"))
        .await
        .expect("replied");
    let task = harness.settle(&asked.id).await;
    assert!(task.output.contains("step: reject"), "{}", task.output);
    assert_eq!(task.scope, src_only(), "refusal must not widen scope");
}

#[tokio::test]
async fn shell_scope_does_not_reinterpret_paths_in_options_or_after_a_failed_redirection() {
    for command in [
        "cd ./src; grep --file=ROOT/private.txt private.txt",
        "cd ./src 999999>/dev/null; cat private.txt",
        "cd ./src; true 999999>/dev/null || cd ..; cat private.txt",
    ] {
        let harness = shell_scope_harness();
        let command = command.replace("ROOT", &harness.cwd.display().to_string());
        let scope = TaskScope {
            read: vec!["src/**".into()],
            write: vec!["src/**".into()],
        };
        let request = shell_scope_fixture(&harness, &command, &harness.cwd.join("private.txt"))
            .scope(scope.clone());
        let dispatched = harness
            .dispatcher
            .dispatch(request)
            .await
            .expect("dispatched");
        let task = harness.settle(&dispatched.task.id).await;
        assert_eq!(task.state, TaskState::NeedsInput, "{command}: {task:?}");
        reply(&harness.dispatcher, ReplyRequest::new(&task.id, "refuse"))
            .await
            .expect("replied");
        let task = harness.settle(&task.id).await;
        assert!(
            task.output.contains("step: reject"),
            "{command}: {}",
            task.output
        );
        assert_eq!(task.scope, scope, "refusal must not widen scope");
    }
}

/// `private.txt` sits beside `src`, outside the scope. Each command either
/// reads it or leaves the folder it runs in or the files it reads uncertain.
#[tokio::test]
async fn shell_scope_still_asks_about_searches_it_cannot_follow() {
    for command in [
        "cd ./src; rg -n needle ../private.txt",
        "cd ./src; rg -nf private.txt needle lib.rs",
        "cd ./src; rg --pre private.txt needle lib.rs",
        "cd ./src; rg -e needle private.txt",
        "cd ./src; rg -n -- needle private.txt",
        "cd ./src; rg private.txt",
        "cd ./src; rg -n private.txt lib.rs",
        "cd ./src; grep private.txt lib.rs",
        "cd ./src; rg -n needle folder private.txt",
        "cd ./src; grep needle folder private.txt",
        "cd ./src; rg -n needle linked/private.txt",
        "cd ./src; rg -n needle =private.txt private.txt",
        "cd ./src || rg -n needle private.txt 2>/dev/null; cat ../private.txt",
        "cd ./missing && cat lib.rs 2>/dev/null; rg -n needle private.txt",
        "(cd ./src && cat lib.rs 2>/dev/null); rg -n needle private.txt",
        "cd ./src && cat lib.rs 2>private.txt; rg -n needle private.txt",
        "cat src/lib.rs && cd ./src 999999>/dev/null; rg -n needle private.txt",
        "cd ./src && true 999999>/dev/null || cd ..; rg -n needle private.txt",
    ] {
        let harness = shell_scope_harness();
        fs::create_dir_all(harness.cwd.join("src/folder")).expect("searched folder");
        std::os::unix::fs::symlink(&harness.cwd, harness.cwd.join("src/linked")).expect("symlink");
        let scope = TaskScope {
            read: vec!["src/**".into()],
            write: vec!["src/**".into()],
        };
        let request = shell_scope_fixture(&harness, command, &harness.cwd.join("private.txt"))
            .scope(scope.clone());
        let dispatched = harness
            .dispatcher
            .dispatch(request)
            .await
            .expect("dispatched");
        let task = harness.settle(&dispatched.task.id).await;
        assert_eq!(task.state, TaskState::NeedsInput, "{command}: {task:?}");
    }
}

const PRINT_LINES_COMMAND: &str = "cd ROOT/rust/crates/alpha; sed -n 420,490p src/lib.rs; sed -n '12,$p' tests/run.rs; sed -n 7p ../beta/src/file.rs";

#[tokio::test]
async fn shell_scope_follows_cd_into_printing_lines_of_a_sibling_folder() {
    let harness = shell_scope_harness();
    fs::create_dir_all(harness.cwd.join("rust/crates/alpha")).expect("first crate");
    fs::create_dir_all(harness.cwd.join("rust/crates/beta/src")).expect("second crate");
    let command = PRINT_LINES_COMMAND.replace("ROOT", &harness.cwd.display().to_string());
    let reported = harness.cwd.join("../beta/src/file.rs");
    let dispatched = harness
        .dispatcher
        .dispatch(shell_scope_fixture(&harness, &command, &reported))
        .await
        .expect("dispatched");
    let task = harness.settle(&dispatched.task.id).await;
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(task.output.contains("step: allow"), "{}", task.output);
}

/// Only `src` may be read. Each command either reads outside it, or does more
/// than print lines and names a file that would wrongly pass as one in `src`.
#[tokio::test]
async fn shell_scope_still_asks_about_sed_that_leaves_the_scope_or_does_more_than_print() {
    for (command, reported) in [
        ("cd ./src; sed -n 1p ../../private.txt", "../../private.txt"),
        (
            "cd ./src; sed -n 1p linked/private.txt",
            "linked/private.txt",
        ),
        ("cd ./missing; sed -n 1p ../private.txt", "../private.txt"),
        ("cd ./src; sed -n 1p private.txt | sh", "private.txt"),
        ("cd ./src; sed -i 1p private.txt", "private.txt"),
        ("cd ./src; sed -n 1p private.txt -i", "private.txt"),
        ("cd ./src; sed -n -i 1p private.txt", "private.txt"),
        ("cd ./src; sed -n '1w out' private.txt", "private.txt"),
        ("cd ./src; sed -n '1e cmd' private.txt", "private.txt"),
        ("cd ./src; sed -n 's/a/b/w out' private.txt", "private.txt"),
        ("cd ./src; sed -n '1p;2w out' private.txt", "private.txt"),
        ("cd ./src; sed -n '1,2w p' private.txt", "private.txt"),
        ("cd ./src; sed -n -f script private.txt", "private.txt"),
        ("cd ./src; sed -n -e 1p private.txt", "private.txt"),
        ("cd ./src; sed 1p private.txt", "private.txt"),
        ("cd ./src; sed -n 1p", "private.txt"),
        (
            "cd ./src; sed -n 1p private.txt 2>/dev/null ../../private.txt",
            "private.txt",
        ),
        (
            "cd ./src; sed -n 1p private.txt 2>/dev/null -i",
            "private.txt",
        ),
        (
            "cd ./src; cat private.txt 2>/dev/null ../../private.txt",
            "private.txt",
        ),
    ] {
        let harness = shell_scope_harness();
        std::os::unix::fs::symlink(&harness.cwd, harness.cwd.join("src/linked")).expect("symlink");
        let request =
            shell_scope_fixture(&harness, command, &harness.cwd.join(reported)).scope(TaskScope {
                read: vec!["src/**".into()],
                write: vec!["src/**".into()],
            });
        let dispatched = harness
            .dispatcher
            .dispatch(request)
            .await
            .expect("dispatched");
        let task = harness.settle(&dispatched.task.id).await;
        assert_eq!(task.state, TaskState::NeedsInput, "{command}: {task:?}");
    }
}

#[tokio::test]
async fn shell_scope_keeps_approval_when_the_tool_selects_its_own_folder_or_shell() {
    for field in ["cwd", "workdir", "directory", "working_directory", "shell"] {
        let harness = shell_scope_harness();
        let command = "cd ./src; cat private.txt";
        let mut raw_input = serde_json::json!({"command": command});
        raw_input[field] = serde_json::json!("/somewhere/else");
        let input = serde_json::json!({
            "command": command,
            "rawInput": raw_input,
            "locations": [{"path": harness.cwd.join("private.txt")}],
        });
        let scope = TaskScope {
            read: vec!["src/**".into()],
            write: vec!["src/**".into()],
        };
        let request =
            DispatchRequest::new("work", input.to_string(), &harness.cwd).scope(scope.clone());
        let dispatched = harness
            .dispatcher
            .dispatch(request)
            .await
            .expect("dispatched");
        let task = harness.settle(&dispatched.task.id).await;
        assert_eq!(task.state, TaskState::NeedsInput, "{field}: {task:?}");
        reply(&harness.dispatcher, ReplyRequest::new(&task.id, "refuse"))
            .await
            .expect("replied");
        let task = harness.settle(&task.id).await;
        assert!(
            task.output.contains("step: reject"),
            "{field}: {}",
            task.output
        );
        assert_eq!(task.scope, scope, "refusal must not widen scope");
    }
}

#[tokio::test]
async fn a_worker_that_stops_on_a_refused_step_asks_how_to_go_on() {
    let harness = harness("refused-then-quiet");
    let dispatched = harness
        .dispatcher
        .dispatch(DispatchRequest::new("work", "edit things", &harness.cwd))
        .await
        .expect("dispatched");
    harness.await_question(&dispatched.task.id).await;
    reply(
        &harness.dispatcher,
        ReplyRequest::new(&dispatched.task.id, "refuse"),
    )
    .await
    .expect("replied");

    let task = harness.settle(&dispatched.task.id).await;

    assert_eq!(task.state, TaskState::NeedsInput, "{task:?}");
    assert!(
        task.question
            .as_deref()
            .is_some_and(|question| question.contains("/tmp/scratch")),
        "{task:?}"
    );
    let completion = task.completion.expect("completion");
    assert_eq!(completion.code, CompletionCode::PermissionDenied);
    assert!(
        completion
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("/tmp/scratch")),
        "{completion:?}"
    );
}

/// The option the agent was given for its permission request.
fn chosen_option(harness: &Harness) -> Vec<String> {
    harness
        .agent_log()
        .into_iter()
        .filter(|entry| entry["received"]["id"] == 9004 && entry["received"]["method"].is_null())
        .map(|entry| {
            entry["received"]["result"]["outcome"]["optionId"]
                .as_str()
                .unwrap_or("none")
                .to_owned()
        })
        .collect()
}

#[tokio::test]
async fn a_step_outside_the_scope_waits_for_the_person_and_allowing_it_carries_the_turn_on() {
    let harness = harness("outside");

    let asked = harness.asked(None).await;

    let question = asked.question.clone().expect("question");
    assert!(
        question.contains("cp src/lib.rs /tmp/lib.rs.bak"),
        "{question}"
    );
    assert!(question.contains("/tmp/lib.rs.bak"), "{question}");
    assert!(
        chosen_option(&harness).is_empty(),
        "nothing was answered yet"
    );
    reply(&harness.dispatcher, ReplyRequest::new(&asked.id, "Allow"))
        .await
        .expect("replied");
    let task = harness.settle(&asked.id).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(task.output.contains("step: allow"), "{}", task.output);
    assert_eq!(
        chosen_option(&harness),
        ["allow"],
        "allowed once, never always"
    );
    assert_eq!(
        harness.received("session/prompt").len(),
        1,
        "the same turn carried on"
    );
    let kinds: Vec<String> = harness
        .events(&task.id)
        .into_iter()
        .map(|event| event.kind)
        .collect();
    for kind in [
        "permission_asked",
        "permission_replied",
        "permission_answered",
    ] {
        assert!(
            kinds.iter().any(|recorded| recorded == kind),
            "{kind}: {kinds:?}"
        );
    }
    assert!(!kinds.iter().any(|kind| kind == "answered"), "{kinds:?}");
}

fn src_only() -> TaskScope {
    TaskScope {
        read: vec!["**".into()],
        write: vec!["src/**".into()],
    }
}

async fn park_on_the_manifest(harness: &Harness) -> Task {
    let dispatched = harness
        .dispatcher
        .dispatch(DispatchRequest::new("work", "edit things", &harness.cwd).scope(src_only()))
        .await
        .expect("dispatched");
    harness.await_question(&dispatched.task.id).await
}

#[tokio::test]
async fn a_reply_that_widens_the_scope_lets_the_worker_through_without_asking_again() {
    let harness = harness("edit-outside-twice");
    let asked = park_on_the_manifest(&harness).await;
    let widened = TaskScope {
        read: vec!["**".into()],
        write: vec!["src/**".into(), "Cargo.toml".into()],
    };

    let replied = reply(
        &harness.dispatcher,
        ReplyRequest::new(&asked.id, "yes, the manifest is part of this").scope(widened.clone()),
    )
    .await
    .expect("replied");
    let task = harness.settle(&asked.id).await;

    assert_eq!(
        replied.task.scope, widened,
        "the answer returns the new scope"
    );
    assert_eq!(replied.note, None, "the wider scope let the step through");
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert_eq!(task.scope, widened, "the record keeps the new scope");
    assert!(
        task.output.contains("first: allow, second: allow"),
        "{}",
        task.output
    );
}

#[tokio::test]
async fn allowing_a_step_outside_the_scope_lets_that_path_through_for_the_rest_of_the_task() {
    let harness = harness("edit-outside-twice");
    let asked = park_on_the_manifest(&harness).await;

    reply(&harness.dispatcher, ReplyRequest::new(&asked.id, "allow"))
        .await
        .expect("replied");
    let task = harness.settle(&asked.id).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(
        task.output.contains("first: allow, second: allow"),
        "{}",
        task.output
    );
    assert!(
        task.scope.write.iter().any(|rule| rule == "Cargo.toml"),
        "the record shows what was let through: {:?}",
        task.scope
    );
}

#[tokio::test]
async fn refusing_a_step_outside_the_scope_gives_the_worker_its_reject_option() {
    let harness = harness("outside");
    let asked = harness.asked(None).await;

    reply(&harness.dispatcher, ReplyRequest::new(&asked.id, "refuse"))
        .await
        .expect("replied");
    let task = harness.settle(&asked.id).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(task.output.contains("step: reject"), "{}", task.output);
    assert_eq!(chosen_option(&harness), ["reject"]);
    let answered = harness
        .events(&task.id)
        .into_iter()
        .find(|event| event.kind == "permission_answered")
        .expect("answer recorded");
    assert_eq!(answered.payload["allowed"], false);
}

#[tokio::test]
async fn a_written_reply_refuses_the_step_and_reaches_the_worker_as_an_instruction() {
    let harness = harness("outside-steer");
    let asked = harness.asked(None).await;

    reply(
        &harness.dispatcher,
        ReplyRequest::new(&asked.id, "keep the backup inside the project instead"),
    )
    .await
    .expect("replied");
    let task = harness.settle(&asked.id).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(
        task.output
            .contains("step: reject, told: keep the backup inside the project instead"),
        "{}",
        task.output
    );
    assert_eq!(chosen_option(&harness), ["reject"]);
    assert_eq!(harness.received("session/prompt").len(), 1);
}

/// Whether the agent was given its answer before the instruction that came with it.
fn answered_before_told(harness: &Harness) -> bool {
    let log = harness.agent_log();
    let answered = log
        .iter()
        .position(|entry| entry["received"]["id"] == 9004 && entry["received"]["method"].is_null());
    let told = log
        .iter()
        .position(|entry| entry["received"]["method"] == "_session/steering");
    matches!((answered, told), (Some(answered), Some(told)) if answered < told)
}

#[tokio::test]
async fn an_answer_with_more_to_say_decides_the_step_and_passes_the_rest_on() {
    for (mode, said, option, answer, title, instruction) in [
        (
            "outside-read-steer",
            "allow. You may read any package under crates",
            "reject",
            "instead",
            "You refused permission and said what to do instead",
            "allow. You may read any package under crates",
        ),
        (
            "outside-read-steer",
            "Allow. You may read at most 10 lines.",
            "reject",
            "instead",
            "You refused permission and said what to do instead",
            "Allow. You may read at most 10 lines.",
        ),
        (
            "outside-steer",
            "Allow. Read-only access.",
            "reject",
            "instead",
            "You refused permission and said what to do instead",
            "Allow. Read-only access.",
        ),
        (
            "outside-steer",
            "allow. You may read the docs folder",
            "reject",
            "instead",
            "You refused permission and said what to do instead",
            "allow. You may read the docs folder",
        ),
        (
            "outside-steer",
            "No. Keep the backup inside the project.",
            "reject",
            "refuse",
            "You refused permission",
            "Keep the backup inside the project.",
        ),
        (
            "outside-steer",
            "OK. Don't run that.",
            "reject",
            "instead",
            "You refused permission and said what to do instead",
            "OK. Don't run that.",
        ),
        (
            "outside-steer",
            "Allow. But only the docs.",
            "reject",
            "instead",
            "You refused permission and said what to do instead",
            "Allow. But only the docs.",
        ),
        (
            "outside-steer",
            "Allow, but only this file",
            "reject",
            "instead",
            "You refused permission and said what to do instead",
            "Allow, but only this file",
        ),
        (
            "outside-steer",
            "y.txt is the wrong name",
            "reject",
            "instead",
            "You refused permission and said what to do instead",
            "y.txt is the wrong name",
        ),
    ] {
        let harness = harness(mode);
        let asked = harness.asked(None).await;

        let replied = reply(&harness.dispatcher, ReplyRequest::new(&asked.id, said))
            .await
            .expect("replied");
        let told_it_was_refused = replied
            .note
            .is_some_and(|note| note.contains("step was refused"));
        assert_eq!(told_it_was_refused, answer == "instead", "{said}");
        let task = harness.settle(&asked.id).await;

        assert_eq!(task.state, TaskState::Completed, "{said}: {task:?}");
        assert_eq!(
            task.output,
            format!("step: {option}, told: {instruction}"),
            "{said}"
        );
        assert!(answered_before_told(&harness), "{said}");
        assert_eq!(task.scope, asked.scope, "{said}: scope changed");
        let replied = harness
            .events(&task.id)
            .into_iter()
            .find(|event| event.kind == "permission_replied")
            .expect("the reply is recorded");
        assert_eq!(replied.payload["answer"], answer, "{said}");
        assert_eq!(replied.payload["instruction"], instruction, "{said}");
        let row = oga_events::event_view(&replied, Provider::Claude);
        assert_eq!(row.title, title, "{said}");
        assert_eq!(row.detail.as_deref(), Some(instruction), "{said}");
    }
}

/// What a command reaches is read from the files it names, which the worker can
/// change while the person thinks.
#[tokio::test]
async fn a_refused_command_stays_refused_when_its_files_change_before_the_answer() {
    let harness = harness("outside-search-steer");
    let asked = harness.asked(None).await;
    fs::create_dir(harness.cwd.join("notes")).expect("a folder where no file was");

    let said = "allow, but not that secret";
    let replied = reply(&harness.dispatcher, ReplyRequest::new(&asked.id, said))
        .await
        .expect("replied");

    assert!(replied.note.is_some());
    let task = harness.settle(&asked.id).await;
    assert_eq!(task.output, format!("step: reject, told: {said}"));
}

/// The worker can ask about its next step before it has heard the whole answer
/// to this one.
#[tokio::test]
async fn an_instruction_arrives_even_when_another_question_is_waiting() {
    for _ in 0..5 {
        let harness = harness("outside-pair-steer");
        let asked = harness.asked(None).await;
        let id = &asked.id;

        reply(
            &harness.dispatcher,
            ReplyRequest::new(id, "No. Keep the backup inside the project."),
        )
        .await
        .expect("the first answer and its instruction");
        let next = harness.await_question(id).await;
        assert!(
            next.question
                .as_deref()
                .is_some_and(|question| question.contains("second.bak")),
            "{next:?}"
        );
        reply(&harness.dispatcher, ReplyRequest::new(id, "allow"))
            .await
            .expect("the second answer");

        assert_eq!(
            harness.settle(id).await.output,
            "reject, allow, told: Keep the backup inside the project."
        );
    }
}

#[tokio::test]
async fn a_scope_that_points_outside_the_folder_is_refused_wherever_it_is_given() {
    let harness = harness("outside");
    for entry in ["/opt/packages/**", "~/packages", "src/../../packages"] {
        let elsewhere = || TaskScope {
            read: vec!["src/**".into(), entry.into()],
            write: Vec::new(),
        };
        let fresh = DispatchRequest::new("work", "look around", &harness.cwd).scope(elsewhere());
        let created = harness.dispatcher.dispatch(fresh).await.err();
        let asked = harness.asked(None).await.id;
        let answer = ReplyRequest::new(&asked, "allow").scope(elsewhere());
        let replied = reply(&harness.dispatcher, answer).await.err();
        cancel(&harness.dispatcher, CancelRequest::new(&asked))
            .await
            .expect("cancelled");
        let again = ResumeRequest::new(&asked).scope(elsewhere());
        let resumed = resume(&harness.dispatcher, again).await.err();

        for refusal in [
            created.map(|error| error.to_string()),
            replied.map(|error| error.to_string()),
            resumed.map(|error| error.to_string()),
        ] {
            let refusal = refusal.expect(entry);
            assert!(refusal.contains(entry), "{refusal}");
        }

        let mut remembered =
            DispatchRequest::new("work", "look around", &harness.cwd).scope(elsewhere());
        remembered.grant_id = Some("saved".into());
        remembered.remember_scope = false;
        let accepted = harness.dispatcher.dispatch(remembered).await;
        let accepted = accepted.expect("a scope saved before still works").task;
        cancel(&harness.dispatcher, CancelRequest::new(&accepted.id))
            .await
            .expect("cancelled");
    }
}

#[tokio::test]
async fn waiting_on_the_person_does_not_count_against_the_turns_timeout() {
    let harness = harness("outside");
    let asked = harness.asked(Some(Duration::from_millis(300))).await;

    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(
        harness.dispatcher.task(&asked.id).expect("task").state,
        TaskState::NeedsInput
    );
    reply(&harness.dispatcher, ReplyRequest::new(&asked.id, "allow"))
        .await
        .expect("replied");
    let task = harness.settle(&asked.id).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(task.output.contains("step: allow"), "{}", task.output);
}

#[tokio::test]
async fn cancelling_while_the_worker_waits_on_a_person_stops_the_run() {
    let harness = harness("outside");
    let asked = harness.asked(None).await;

    cancel(&harness.dispatcher, CancelRequest::new(&asked.id))
        .await
        .expect("cancelled");
    let task = harness.settle(&asked.id).await;

    assert_eq!(task.state, TaskState::Cancelled, "{task:?}");
}

#[tokio::test]
async fn cancelling_stops_the_agent_and_settles_the_task() {
    let harness = harness("hang");
    let dispatched = harness
        .dispatcher
        .dispatch(DispatchRequest::new("work", "wait forever", &harness.cwd))
        .await
        .expect("dispatched");
    harness.await_received("session/prompt").await;

    cancel(&harness.dispatcher, CancelRequest::new(&dispatched.task.id))
        .await
        .expect("cancelled");
    let task = harness.settle(&dispatched.task.id).await;

    assert_eq!(task.state, TaskState::Cancelled, "{task:?}");
    let worker = harness
        .store
        .with_connection(|connection| {
            Ok(connection.query_row(
                "SELECT worker_json FROM tasks WHERE id=?",
                [&task.id],
                |row| row.get::<_, Option<String>>(0),
            )?)
        })
        .expect("worker column");
    let pid = worker
        .as_deref()
        .and_then(|json| serde_json::from_str::<Value>(json).ok())
        .and_then(|worker| worker["pid"].as_u64());
    if let Some(pid) = pid {
        for _ in 0..400 {
            if oga_runner::process_liveness(pid as u32) != oga_runner::Liveness::Alive {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_ne!(
            oga_runner::process_liveness(pid as u32),
            oga_runner::Liveness::Alive
        );
    }
    assert_eq!(harness.received("session/prompt").len(), 1);
}

#[tokio::test]
async fn an_instruction_reaches_the_turn_a_worker_is_already_running() {
    let harness = harness("steer");
    let dispatched = harness
        .dispatcher
        .dispatch(DispatchRequest::new(
            "work",
            "rename the field",
            &harness.cwd,
        ))
        .await
        .expect("dispatched");
    harness.await_received("session/prompt").await;

    let outcome = steer(
        &harness.dispatcher,
        SteerRequest::new(&dispatched.task.id).instruction("call it label instead"),
    )
    .await
    .expect("steered");

    assert!(
        !outcome.queued,
        "the instruction was handed over, not queued"
    );
    let task = harness.settle(&dispatched.task.id).await;
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(
        task.output.contains("call it label instead"),
        "the running turn picked it up: {}",
        task.output
    );
    assert_eq!(
        transport(&task).steering,
        Some(AcpSteering::Extension),
        "what the agent offered is kept with the transport"
    );
    let handed = harness.received("_session/steering");
    assert_eq!(handed.len(), 1);
    assert_eq!(handed[0]["prompt"][0]["text"], "call it label instead");
    assert_eq!(
        handed[0]["_meta"]["steering"]["idleBehavior"], "promptRequired",
        "an idle agent must not start a turn nobody is waiting on"
    );
    assert_eq!(
        harness.received("session/prompt").len(),
        1,
        "the instruction joined the turn instead of starting another"
    );
    let kinds: Vec<String> = harness
        .events(&task.id)
        .into_iter()
        .map(|event| event.kind)
        .collect();
    assert!(kinds.iter().any(|kind| kind == "steered"), "{kinds:?}");
    assert!(
        !kinds.iter().any(|kind| kind == "follow_up_queued"),
        "{kinds:?}"
    );
}

/// Runs an agent that is told something mid-run and acts on it only after the
/// answer it was writing, which `mode` picks.
async fn told_late(harness: &Harness) -> Task {
    let dispatched = harness
        .dispatcher
        .dispatch(DispatchRequest::new(
            "work",
            "rename the field",
            &harness.cwd,
        ))
        .await
        .expect("dispatched");
    harness.await_received("session/prompt").await;
    tell(harness, &dispatched.task.id).await
}

async fn tell(harness: &Harness, id: &str) -> Task {
    steer(
        &harness.dispatcher,
        SteerRequest::new(id).instruction("push it too"),
    )
    .await
    .expect("steered");
    harness.settle(id).await
}

const LATE_REPORT: &str = "Renamed the field in 4 files.\n\n- tests: 14 passed";

#[tokio::test]
async fn a_report_written_before_an_instruction_was_read_stays_in_the_output() {
    let both = format!("{LATE_REPORT}\n\n---\n\nPushed.");
    for (mode, state, output) in [
        ("late-steer", TaskState::Completed, both.as_str()),
        // The question the first answer closed on was settled by the instruction.
        (
            "late-steer-asked",
            TaskState::Completed,
            "OGA_NEEDS_INPUT: Should I push it?\n\n---\n\nPushed.",
        ),
        ("late-steer-repeats", TaskState::Completed, LATE_REPORT),
        ("late-steer-only", TaskState::Completed, LATE_REPORT),
        ("late-steer-waiting", TaskState::Completed, "Pushed."),
        ("late-steer-silent", TaskState::Blocked, LATE_REPORT),
        ("late-steer-limit", TaskState::Failed, LATE_REPORT),
        (
            "late-steer-asks",
            TaskState::NeedsInput,
            "Renamed the field in 4 files.\n\n- tests: 14 passed\n\n---\n\nOGA_NEEDS_INPUT: Which remote?",
        ),
    ] {
        let harness = harness(mode);

        let task = told_late(&harness).await;

        assert_eq!(task.state, state, "{mode}: {task:?}");
        assert_eq!(task.output, output, "{mode}");
        if state == TaskState::NeedsInput {
            assert_eq!(task.question.as_deref(), Some("Which remote?"), "{mode}");
        }
    }
}

#[tokio::test]
async fn words_an_instruction_cut_off_are_left_out_of_the_output() {
    let harness = harness("late-steer-cut");
    let dispatched = harness
        .dispatcher
        .dispatch(DispatchRequest::new(
            "work",
            "rename the field",
            &harness.cwd,
        ))
        .await
        .expect("dispatched");
    let id = &dispatched.task.id;
    harness.await_event(id, "agent.usage_update").await;

    let task = tell(&harness, id).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert_eq!(task.output, "Pushed.");
}

#[tokio::test]
async fn a_report_written_before_a_joined_prompt_was_read_stays_in_the_output() {
    let harness = opencode_harness("opencode-join-late");

    let task = told_late(&harness).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert_eq!(task.output, format!("{LATE_REPORT}\n\n---\n\nPushed."));
}

#[tokio::test]
async fn a_worker_that_takes_no_instruction_mid_turn_still_queues_it() {
    let harness = harness("hang");
    let dispatched = harness
        .dispatcher
        .dispatch(DispatchRequest::new("work", "wait forever", &harness.cwd))
        .await
        .expect("dispatched");
    harness.await_received("session/prompt").await;

    let outcome = steer(
        &harness.dispatcher,
        SteerRequest::new(&dispatched.task.id).instruction("check the tests too"),
    )
    .await
    .expect("steered");

    assert!(outcome.queued, "it waits for this run to finish");
    assert_eq!(outcome.task.queued_follow_ups, Some(1));
    assert_eq!(
        transport(&harness.dispatcher.task(&dispatched.task.id).expect("task")).steering,
        None,
        "this agent never offered to take one"
    );
    assert!(
        harness.received("_session/steering").is_empty(),
        "an agent that did not offer it is never asked"
    );
    let queued = harness
        .events(&dispatched.task.id)
        .into_iter()
        .find(|event| event.kind == "follow_up_queued")
        .expect("queued event");
    assert_eq!(queued.payload["instruction"], "check the tests too");
    assert!(
        !queued.payload.contains_key("reason"),
        "nothing was tried, so there is nothing to explain"
    );

    cancel(&harness.dispatcher, CancelRequest::new(&dispatched.task.id))
        .await
        .expect("cancelled");
    harness.settle(&dispatched.task.id).await;
}

#[tokio::test]
async fn an_instruction_the_worker_will_not_take_falls_back_to_the_queue() {
    let harness = harness("steer-refused");
    let dispatched = harness
        .dispatcher
        .dispatch(DispatchRequest::new(
            "work",
            "rename the field",
            &harness.cwd,
        ))
        .await
        .expect("dispatched");
    harness.await_received("session/prompt").await;

    let outcome = steer(
        &harness.dispatcher,
        SteerRequest::new(&dispatched.task.id).instruction("call it label instead"),
    )
    .await
    .expect("steered");

    assert!(outcome.queued, "it fell back to waiting its turn");
    assert_eq!(harness.received("_session/steering").len(), 1);
    let queued = harness
        .events(&dispatched.task.id)
        .into_iter()
        .find(|event| event.kind == "follow_up_queued")
        .expect("queued event");
    assert_eq!(queued.payload["instruction"], "call it label instead");
    assert_eq!(
        queued.payload["reason"], "the run had already finished",
        "the record says why it had to wait"
    );
    let task = harness.dispatcher.task(&dispatched.task.id).expect("task");
    assert_eq!(
        transport(&task).steering,
        Some(AcpSteering::Extension),
        "the agent did offer to take one"
    );
}

#[tokio::test]
async fn an_instruction_joins_the_run_an_opencode_worker_is_already_on() {
    let harness = opencode_harness("opencode-join");
    let dispatched = harness
        .dispatcher
        .dispatch(DispatchRequest::new(
            "work",
            "rename the field",
            &harness.cwd,
        ))
        .await
        .expect("dispatched");
    harness.await_received("session/prompt").await;

    let outcome = steer(
        &harness.dispatcher,
        SteerRequest::new(&dispatched.task.id).instruction("call it label instead"),
    )
    .await
    .expect("steered");

    assert!(
        !outcome.queued,
        "the instruction was handed over, not queued"
    );
    let task = harness.settle(&dispatched.task.id).await;
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(
        task.output.contains("call it label instead"),
        "the running turn picked it up: {}",
        task.output
    );
    assert_eq!(
        transport(&task).steering,
        Some(AcpSteering::Prompt),
        "OpenCode advertises nothing, so the adapter is what says it takes one"
    );
    let prompts = harness.received("session/prompt");
    assert_eq!(
        prompts.len(),
        2,
        "the instruction went over as a prompt of its own"
    );
    assert_eq!(prompts[1]["prompt"][0]["text"], "call it label instead");
    assert_eq!(
        prompts[1]["sessionId"], prompts[0]["sessionId"],
        "on the session the turn is already running in"
    );
    assert!(
        harness.received("_session/steering").is_empty(),
        "an agent that never offered the extension is not asked over it"
    );
    let kinds: Vec<String> = harness
        .events(&task.id)
        .into_iter()
        .map(|event| event.kind)
        .collect();
    assert!(kinds.iter().any(|kind| kind == "steered"), "{kinds:?}");
    assert!(
        !kinds.iter().any(|kind| kind == "follow_up_queued"),
        "{kinds:?}"
    );
}

#[tokio::test]
async fn a_joined_instruction_leaves_the_turn_settling_once() {
    let harness = opencode_harness("opencode-join");
    let dispatched = harness
        .dispatcher
        .dispatch(DispatchRequest::new(
            "work",
            "edit the library",
            &harness.cwd,
        ))
        .await
        .expect("dispatched");
    harness.await_received("session/prompt").await;
    steer(
        &harness.dispatcher,
        SteerRequest::new(&dispatched.task.id).instruction("call it label instead"),
    )
    .await
    .expect("steered");

    let task = harness.settle(&dispatched.task.id).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let events = harness.events(&task.id);
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "completed")
            .count(),
        1,
        "both prompts answer for the one run they shared, which settles once"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "agent.usage_update")
            .count(),
        1
    );
    assert_eq!(
        task.cost_usd,
        Some(0.5),
        "the run is charged for once, not once per prompt"
    );
}

#[tokio::test]
async fn a_restart_picks_an_acp_conversation_back_up_instead_of_dropping_it() {
    let harness = harness("turn");
    let task = Task {
        id: "interrupted".into(),
        profile_id: "work".into(),
        model: "model-one".into(),
        prompt: "long work".into(),
        cwd: harness.cwd.display().to_string(),
        state: TaskState::Running,
        created_at: NOW.into(),
        updated_at: NOW.into(),
        transport: Some(TaskTransport {
            kind: Transport::Acp,
            reason: None,
            detail: None,
            acp_session_id: Some("acp-session-1".into()),
            restore: Some(AcpRestore::Resume),
            agent: None,
            steering: None,
            decided_at: NOW.into(),
        }),
        ..Task::default()
    };
    harness
        .store
        .repositories()
        .tasks()
        .insert(&task)
        .expect("task");

    let report = harness
        .dispatcher
        .reconcile(ReconcileTrigger::BrokerStart)
        .expect("reconciled");

    assert_eq!(report.resumed, ["interrupted"]);
    assert!(report.stopped.is_empty());
    assert!(!Path::new(&harness.cwd.join("cli-ran")).exists());
}

#[tokio::test]
async fn waking_from_sleep_leaves_a_task_whose_agent_is_still_connecting() {
    let slow = tempfile::tempdir().expect("temporary directory");
    let agent = slow.path().join("slow-agent");
    fs::write(
        &agent,
        format!(
            "#!/bin/sh\nsleep 1.5\nexec '{}' \"$@\"\n",
            env!("CARGO_BIN_EXE_fake-acp-agent")
        ),
    )
    .expect("slow agent");
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).expect("executable");
    let harness = harness_with("turn", agent.to_str().expect("agent path"));
    let task = harness
        .dispatcher
        .dispatch(DispatchRequest::new(
            "work",
            "summarise the readme",
            &harness.cwd,
        ))
        .await
        .expect("dispatched")
        .task;
    for _ in 0..200 {
        if harness.dispatcher.task(&task.id).expect("task").state == TaskState::Running {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let report = harness
        .dispatcher
        .reconcile(ReconcileTrigger::Wake)
        .expect("reconciled");

    assert_eq!(report.touched(), 0, "{report:?}");
    let task = harness.settle(&task.id).await;
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
}

#[tokio::test]
async fn a_restart_while_the_worker_waits_on_a_person_leaves_the_task_waiting() {
    let harness = harness("turn");
    let task = Task {
        id: "asking".into(),
        profile_id: "work".into(),
        model: "model-one".into(),
        prompt: "back up the library".into(),
        cwd: harness.cwd.display().to_string(),
        state: TaskState::NeedsInput,
        question: Some("The worker wants to run `cp a /tmp/b`. Allow it?".into()),
        created_at: NOW.into(),
        updated_at: NOW.into(),
        ..Task::default()
    };
    harness
        .store
        .repositories()
        .tasks()
        .insert(&task)
        .expect("task");
    let gone = u32::MAX / 2;
    harness
        .store
        .transaction(|connection| {
            connection.execute(
                "UPDATE tasks SET worker_json=? WHERE id='asking'",
                [serde_json::json!({"pid": gone, "pgid": gone, "brokerPid": gone, "startedAt": NOW})
                    .to_string()],
            )?;
            Ok(())
        })
        .expect("worker recorded");

    let report = harness
        .dispatcher
        .reconcile(ReconcileTrigger::BrokerStart)
        .expect("reconciled");

    assert_eq!(report.asking, ["asking"]);
    let task = harness.dispatcher.task("asking").expect("task");
    assert_eq!(task.state, TaskState::NeedsInput, "{task:?}");
    assert!(
        task.question
            .as_deref()
            .is_some_and(|question| question.contains("How should it go on")),
        "{task:?}"
    );
    let again = harness
        .dispatcher
        .reconcile(ReconcileTrigger::BrokerStart)
        .expect("reconciled");
    assert_eq!(again.touched(), 0, "a second pass finds nothing left");
}

#[tokio::test]
async fn a_turn_past_the_tasks_timeout_fails_as_a_timeout() {
    let harness = harness("hang");

    let task = harness
        .run_with(
            DispatchRequest::new("work", "wait forever", &harness.cwd)
                .timeout(Duration::from_millis(300)),
        )
        .await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert_eq!(
        task.completion.as_ref().map(|completion| completion.code),
        Some(CompletionCode::Timeout)
    );
    assert_eq!(harness.received("session/prompt").len(), 1);
    assert!(harness.cli_runs().is_empty());
}

#[tokio::test]
async fn a_handoff_to_another_account_decides_its_transport_again() {
    let harness = harness("exit-after-prompt");
    let first = harness.run("start").await;
    assert_eq!(first.state, TaskState::Failed, "{first:?}");
    let first_decided_at = transport(&first).decided_at.clone();

    let mut other = harness
        .store
        .repositories()
        .profiles()
        .get("work")
        .expect("profile")
        .expect("work profile");
    other.id = "other".into();
    harness
        .store
        .repositories()
        .profiles()
        .insert(&other, NOW)
        .expect("other profile");
    harness
        .store
        .repositories()
        .settings()
        .put(
            &oga_config::canonical_cwd(oga_config::global_cwd())
                .display()
                .to_string(),
            oga_config::MODEL_SETTINGS_KEY,
            &serde_json::json!({"profiles": {
                "work": {"modelEnabled": {"model-one": true}},
                "other": {"modelEnabled": {"model-one": true}},
            }})
            .to_string(),
            NOW,
        )
        .expect("model settings");

    oga_service::handoff(
        &harness.dispatcher,
        oga_service::HandoffRequest::new(first.id.clone()).profile("other"),
    )
    .await
    .expect("handed off");
    let moved = harness.settle(&first.id).await;

    assert_eq!(moved.state, TaskState::Failed, "{moved:?}");
    assert_eq!(moved.profile_id, "other");
    assert_ne!(
        transport(&moved).decided_at,
        first_decided_at,
        "a fresh session on a different account is a fresh decision, not the old account's"
    );
}

#[tokio::test]
async fn a_handoff_to_another_account_leaves_the_acp_conversation_behind() {
    let harness = harness("exit-after-prompt");
    let first = harness.run("start").await;
    assert_eq!(first.state, TaskState::Failed, "{first:?}");
    harness.add_second_account();

    oga_service::handoff(
        &harness.dispatcher,
        oga_service::HandoffRequest::new(first.id.clone()).profile("other"),
    )
    .await
    .expect("handed off");
    let moved = harness.settle(&first.id).await;

    assert_eq!(moved.state, TaskState::Failed, "{moved:?}");
    assert_eq!(moved.profile_id, "other");
    assert_eq!(
        harness.received("session/new").len(),
        2,
        "another account opens its own conversation"
    );
    assert!(harness.received("session/resume").is_empty());
}

fn methods(harness: &Harness) -> Vec<String> {
    harness
        .agent_log()
        .iter()
        .filter_map(|entry| entry["received"]["method"].as_str())
        .map(str::to_owned)
        .collect()
}

fn chosen_settings(harness: &Harness) -> Vec<(String, String)> {
    harness
        .received("session/set_config_option")
        .iter()
        .map(|params| {
            (
                params["configId"].as_str().unwrap_or_default().to_owned(),
                params["value"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn opencode_runs_over_acp_by_default_with_its_model_effort_and_account() {
    let harness = opencode_harness("opencode");
    let mut request = DispatchRequest::new("work", "summarise the readme", &harness.cwd);
    request.effort = Some("high".into());

    let task = harness.run_with(request).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Acp);
    assert_eq!(recorded.acp_session_id.as_deref(), Some("ses_acp1"));
    assert_eq!(
        recorded.agent.as_ref().map(|agent| agent.adapter.as_str()),
        Some("opencode-acp")
    );
    assert_eq!(
        task.session_id.as_deref(),
        Some("ses_acp1"),
        "OpenCode's ACP session is the session its terminal resumes"
    );
    assert_eq!(
        methods(&harness),
        [
            "initialize",
            "session/new",
            "session/set_config_option",
            "session/set_config_option",
            "session/prompt",
        ],
        "the model and effort are chosen before the prompt goes out"
    );
    assert_eq!(
        chosen_settings(&harness),
        [
            ("model".to_owned(), "opencode/deep".to_owned()),
            ("effort".to_owned(), "high".to_owned()),
        ]
    );
    assert_eq!(
        harness.received("session/new")[0]["mcpServers"],
        serde_json::json!([]),
        "OpenCode keeps its own MCP servers and, as on its command line, gets no Oga tools"
    );
    assert!(
        harness.agent_log()[0]["env"]["XDG_DATA_HOME"]
            .as_str()
            .is_some_and(|dir| dir.ends_with("/account")),
        "the agent runs in the profile's own account"
    );
    assert!(harness.cli_runs().is_empty());
}

#[tokio::test]
async fn opencode_without_an_acp_server_runs_on_its_command_line_before_any_prompt() {
    let harness = opencode_harness("without-acp");

    let task = harness.run("do the work").await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Cli);
    assert_eq!(recorded.reason, Some(TransportReason::Unavailable));
    assert_eq!(task.session_id.as_deref(), Some("ses_cli1"));
    let ran = harness.cli_runs();
    assert!(
        ran.windows(2)
            .any(|pair| pair == ["--model", "opencode/deep"]),
        "{ran:?}"
    );
    assert!(
        harness
            .events(&task.id)
            .iter()
            .any(|event| event.kind == "transport_fallback")
    );

    let missing = opencode_harness("missing");
    let task = missing.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Cli);
    assert_eq!(recorded.reason, Some(TransportReason::Unavailable));
    assert!(missing.agent_log().is_empty());
}

#[tokio::test]
async fn an_opencode_worker_whose_only_opencode_is_v2_fails_before_starting_it() {
    for preference in [TransportPreference::Auto, TransportPreference::Cli] {
        let harness = opencode_harness("opencode2");
        set_transport_preference(&harness.store, "work", preference, NOW).expect("preference");

        let task = harness.run("do the work").await;

        assert_eq!(task.state, TaskState::Failed, "{preference:?}: {task:?}");
        let error = task.error.as_deref().unwrap_or_default();
        assert!(
            error.contains("is version 2.0.1") && error.contains("opencode-2 worker"),
            "{preference:?}: {error}"
        );
        assert!(harness.agent_log().is_empty(), "{preference:?}");
        assert!(harness.cli_runs().is_empty(), "{preference:?}");
    }
}

#[tokio::test]
async fn an_opencode_model_it_does_not_offer_never_reaches_the_prompt_or_the_command_line() {
    for preference in [TransportPreference::Auto, TransportPreference::Acp] {
        let harness = opencode_harness("opencode-no-model");
        set_transport_preference(&harness.store, "work", preference, NOW).expect("preference");

        let task = harness.run("do the work").await;

        let case = preference.as_str();
        assert_eq!(task.state, TaskState::Failed, "{case}: {task:?}");
        assert!(
            task.error
                .as_deref()
                .is_some_and(|error| error.contains("doesn't offer opencode/deep as a model")),
            "{case}: {task:?}"
        );
        assert!(harness.received("session/prompt").is_empty(), "{case}");
        assert!(chosen_settings(&harness).is_empty(), "{case}");
        assert!(
            harness.cli_runs().is_empty(),
            "{case}: an agent Oga reached is never stepped around through the command line"
        );
    }
}

#[tokio::test]
async fn an_opencode_follow_up_continues_its_session_and_a_lost_prompt_is_never_rerun() {
    let harness = opencode_harness("opencode");
    let first = harness.run("start").await;

    resume(
        &harness.dispatcher,
        ResumeRequest::new(&first.id).instruction("now the tests"),
    )
    .await
    .expect("resumed");
    let second = harness.settle(&first.id).await;

    assert_eq!(second.state, TaskState::Completed, "{second:?}");
    let resumed = harness.received("session/resume");
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0]["sessionId"], "ses_acp1");
    assert_eq!(harness.received("session/new").len(), 1);
    assert_eq!(harness.received("session/prompt").len(), 2);
    assert_eq!(
        chosen_settings(&harness)
            .iter()
            .filter(|(id, _)| id == "model")
            .count(),
        2,
        "a resumed session is given the task's model again"
    );
    assert!(harness.cli_runs().is_empty());

    let lost = opencode_harness("opencode-exit-after-prompt");
    let task = lost.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert_eq!(lost.received("session/prompt").len(), 1);
    assert!(
        lost.cli_runs().is_empty(),
        "a prompt that may have run is never sent through the command line"
    );
}

#[tokio::test]
async fn only_opencode_itself_gives_a_task_a_terminal_session() {
    let harness = opencode_harness("opencode-renamed");

    let task = harness.run("do the work").await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert_eq!(transport(&task).acp_session_id.as_deref(), Some("ses_acp1"));
    assert_eq!(
        task.session_id, None,
        "an agent that does not report itself as OpenCode has no session OpenCode can resume"
    );
}

#[tokio::test]
async fn an_opencode_task_from_before_acp_resumes_on_its_command_line() {
    let harness = opencode_harness("opencode");
    let task = Task {
        id: "before-acp".into(),
        profile_id: "work".into(),
        model: "opencode/deep".into(),
        prompt: "old work".into(),
        cwd: harness.cwd.display().to_string(),
        state: TaskState::Completed,
        created_at: NOW.into(),
        updated_at: NOW.into(),
        scope: TaskScope {
            read: vec!["**".into()],
            write: vec!["**".into()],
        },
        session_id: Some("ses_old".into()),
        ..Task::default()
    };
    harness
        .store
        .repositories()
        .tasks()
        .insert(&task)
        .expect("task");

    resume(
        &harness.dispatcher,
        ResumeRequest::new("before-acp").instruction("one more thing"),
    )
    .await
    .expect("resumed");
    let resumed = harness.settle("before-acp").await;

    assert_eq!(resumed.state, TaskState::Completed, "{resumed:?}");
    assert!(harness.agent_log().is_empty(), "no ACP agent was started");
    assert!(
        harness
            .cli_runs()
            .windows(2)
            .any(|pair| pair == ["--session", "ses_old"])
    );
    assert_eq!(transport(&resumed).reason, Some(TransportReason::Legacy));
}

#[tokio::test]
async fn opencode2_runs_over_acp_by_default_with_its_model_effort_and_account() {
    let harness = opencode2_harness("opencode2");
    let mut request = DispatchRequest::new("work", "summarise the readme", &harness.cwd);
    request.effort = Some("high".into());

    let task = harness.run_with(request).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Acp);
    let agent = recorded.agent.as_ref().expect("agent identity");
    assert_eq!(agent.adapter, "opencode2-acp");
    assert_eq!(agent.version.as_deref(), Some("2.0.1"));
    assert_eq!(recorded.acp_session_id.as_deref(), Some("ses_acp1"));
    assert_eq!(
        task.session_id.as_deref(),
        Some("ses_acp1"),
        "the verified release's ACP session is the session `opencode2 --session` continues"
    );
    assert_eq!(
        methods(&harness),
        [
            "initialize",
            "session/new",
            "session/set_config_option",
            "session/set_config_option",
            "session/prompt",
        ],
        "the model and effort are chosen before the prompt goes out"
    );
    assert_eq!(
        chosen_settings(&harness),
        [
            ("model".to_owned(), "opencode/deep".to_owned()),
            ("effort".to_owned(), "high".to_owned()),
        ],
        "the two halves of --model opencode/deep#high"
    );
    let opened = &harness.received("session/new")[0];
    assert_eq!(
        opened["cwd"], task.cwd,
        "the session opens in the task's directory"
    );
    assert_eq!(
        opened["mcpServers"],
        serde_json::json!([]),
        "as on its command line, OpenCode 2 gets no Oga tools"
    );
    assert!(
        harness.agent_log()[0]["env"]["XDG_DATA_HOME"]
            .as_str()
            .is_some_and(|dir| dir.ends_with("/account")),
        "the agent runs in the profile's own account"
    );
    assert!(harness.cli_runs().is_empty());
}

#[tokio::test]
async fn opencode2_without_acp_runs_on_its_command_line_before_any_prompt() {
    let harness = opencode2_harness("without-acp");
    let mut request = DispatchRequest::new("work", "do the work", &harness.cwd);
    request.effort = Some("high".into());

    let task = harness.run_with(request).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Cli);
    assert_eq!(recorded.reason, Some(TransportReason::Unavailable));
    assert_eq!(task.session_id.as_deref(), Some("ses_cli1"));
    let ran = harness.cli_runs();
    assert_eq!(
        ran[..9],
        [
            "run",
            "--standalone",
            "--format",
            "json",
            "--model",
            "opencode/deep#high",
            "--auto",
            "--",
            "do the work",
        ],
        "a private server, the effort after `#`, and no directory flag: it ran in the task's directory"
    );
    assert!(
        harness
            .events(&task.id)
            .iter()
            .any(|event| event.kind == "transport_fallback")
    );

    let missing = opencode2_harness("missing");
    let task = missing.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Cli);
    assert_eq!(recorded.reason, Some(TransportReason::Unavailable));
    assert!(missing.agent_log().is_empty());
}

#[tokio::test]
async fn a_later_opencode2_minor_release_runs_over_acp() {
    let harness = opencode2_harness("opencode2-later");

    let task = harness.run("do the work").await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Acp, "{recorded:?}");
    let agent = recorded.agent.as_ref().expect("agent identity");
    assert_eq!(agent.version.as_deref(), Some("2.5.1"));
    assert!(harness.cli_runs().is_empty());
}

#[tokio::test]
async fn an_opencode_release_outside_major_2_never_opens_a_session() {
    // `opencode` is an OpenCode 1 release answering as `opencode2`, under the
    // same name.
    for mode in ["opencode2-next", "opencode", "opencode2-renamed"] {
        let harness = opencode2_harness(mode);

        let task = harness.run("do the work").await;

        assert_eq!(task.state, TaskState::Completed, "{mode}: {task:?}");
        let recorded = transport(&task);
        assert_eq!(recorded.kind, Transport::Cli, "{mode}");
        assert!(
            recorded
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("OpenCode 2.x")),
            "{mode}: {recorded:?}"
        );
        assert_eq!(methods(&harness), ["initialize"], "{mode}");
        assert_eq!(task.session_id.as_deref(), Some("ses_cli1"), "{mode}");
        assert!(!harness.cli_runs().is_empty(), "{mode}");
    }

    let explicit = opencode2_harness("opencode2-next");
    set_transport_preference(&explicit.store, "work", TransportPreference::Acp, NOW)
        .expect("preference");
    let task = explicit.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert!(
        task.error
            .as_deref()
            .is_some_and(|error| error.contains("not OpenCode 3.0.0")),
        "{task:?}"
    );
    assert_eq!(methods(&explicit), ["initialize"]);
    assert!(explicit.cli_runs().is_empty());
}

#[tokio::test]
async fn opencode2_runs_an_opencode_that_reports_v2_and_never_an_opencode_1() {
    let harness = opencode2_harness_named("opencode", "opencode2");

    let task = harness.run("do the work").await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert_eq!(transport(&task).kind, Transport::Acp);
    assert_eq!(task.session_id.as_deref(), Some("ses_acp1"));

    let v1 = opencode2_harness_named("opencode", "opencode");
    let task = v1.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert_eq!(transport(&task).reason, Some(TransportReason::Unavailable));
    assert!(v1.agent_log().is_empty(), "OpenCode 1 was never started");
    assert!(v1.cli_runs().is_empty());
}

#[tokio::test]
async fn opencode2_runs_the_executable_its_profile_names() {
    let harness = opencode2_harness_named("opencode-next", "opencode2");
    let mut request = DispatchRequest::new("work", "do the work", &harness.cwd);
    request.effort = Some("high".into());

    let task = harness.run_with(request).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert_eq!(transport(&task).kind, Transport::Acp);
    assert_eq!(
        chosen_settings(&harness),
        [
            ("model".to_owned(), "opencode/deep".to_owned()),
            ("effort".to_owned(), "high".to_owned()),
        ]
    );
}

#[tokio::test]
async fn an_opencode2_command_line_task_resumes_its_session_in_the_task_directory() {
    let harness = opencode2_harness("without-acp");
    let first = harness.run("start").await;
    assert_eq!(first.session_id.as_deref(), Some("ses_cli1"));

    resume(
        &harness.dispatcher,
        ResumeRequest::new(&first.id).instruction("now the tests"),
    )
    .await
    .expect("resumed");
    let second = harness.settle(&first.id).await;

    assert_eq!(second.state, TaskState::Completed, "{second:?}");
    let ran = harness.cli_runs();
    assert!(
        ran.windows(2).any(|pair| pair == ["--session", "ses_cli1"]),
        "{ran:?}"
    );
}

#[tokio::test]
async fn an_opencode2_follow_up_continues_its_session_and_a_lost_prompt_is_never_rerun() {
    let harness = opencode2_harness("opencode2");
    let first = harness.run("start").await;

    resume(
        &harness.dispatcher,
        ResumeRequest::new(&first.id).instruction("now the tests"),
    )
    .await
    .expect("resumed");
    let second = harness.settle(&first.id).await;

    assert_eq!(second.state, TaskState::Completed, "{second:?}");
    let resumed = harness.received("session/resume");
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0]["sessionId"], "ses_acp1");
    assert_eq!(harness.received("session/new").len(), 1);
    assert_eq!(harness.received("session/prompt").len(), 2);
    assert_eq!(
        chosen_settings(&harness)
            .iter()
            .filter(|(id, _)| id == "model")
            .count(),
        2,
        "a resumed session is given the task's model again"
    );
    assert!(harness.cli_runs().is_empty());

    let lost = opencode2_harness("opencode2-exit-after-prompt");
    let task = lost.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert_eq!(lost.received("session/prompt").len(), 1);
    assert!(
        lost.cli_runs().is_empty(),
        "a prompt that may have run is never sent through the command line"
    );
}

#[tokio::test]
async fn an_opencode2_task_from_before_acp_resumes_on_its_command_line() {
    let harness = opencode2_harness("opencode2");
    let task = Task {
        id: "before-acp".into(),
        profile_id: "work".into(),
        model: "opencode/deep".into(),
        prompt: "old work".into(),
        cwd: harness.cwd.display().to_string(),
        state: TaskState::Completed,
        created_at: NOW.into(),
        updated_at: NOW.into(),
        scope: TaskScope {
            read: vec!["**".into()],
            write: vec!["**".into()],
        },
        session_id: Some("ses_old".into()),
        ..Task::default()
    };
    harness
        .store
        .repositories()
        .tasks()
        .insert(&task)
        .expect("task");

    resume(
        &harness.dispatcher,
        ResumeRequest::new("before-acp").instruction("one more thing"),
    )
    .await
    .expect("resumed");
    let resumed = harness.settle("before-acp").await;

    assert_eq!(resumed.state, TaskState::Completed, "{resumed:?}");
    assert!(harness.agent_log().is_empty(), "no ACP agent was started");
    assert!(
        harness
            .cli_runs()
            .windows(2)
            .any(|pair| pair == ["--session", "ses_old"])
    );
    assert_eq!(transport(&resumed).reason, Some(TransportReason::Legacy));
}

/// Answers `claude -p` the way Claude Code's command line does, after noting
/// that it ran.
const CLAUDE_CLI: &str = r#"printf '%s\n' "$@" >> "$PWD/cli-ran"
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"ran on the command line\nOGA_RESULT: completed","session_id":"cli-session-1"}'
"#;

/// A Claude profile on the adapters Oga ships, with `claude-agent-acp`
/// resolving to the scripted agent in `mode` and `claude` to a command line
/// that records that it ran. `missing` is an account with no adapter installed.
fn claude_harness(mode: &str) -> Harness {
    let directory = tempfile::tempdir().expect("temporary directory");
    let cwd = directory.path().join("project");
    let bin = directory.path().join("bin");
    let account = directory.path().join("account");
    fs::create_dir_all(cwd.join("src")).expect("project");
    fs::create_dir_all(account.join("skills")).expect("skills");
    fs::create_dir_all(&bin).expect("bin");
    let log = directory.path().join("agent.log");
    if mode != "missing" {
        let adapter = bin.join("claude-agent-acp");
        fs::write(
            &adapter,
            format!(
                "#!/bin/sh\nexec '{}' '{mode}' '{}'\n",
                env!("CARGO_BIN_EXE_fake-acp-agent"),
                log.display()
            ),
        )
        .expect("fake adapter");
        fs::set_permissions(&adapter, fs::Permissions::from_mode(0o755)).expect("executable");
    }
    let cli = bin.join("claude");
    fs::write(&cli, format!("#!/bin/sh\n{CLAUDE_CLI}")).expect("fake command line");
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).expect("executable");

    let store = Arc::new(Store::open_writable(directory.path().join("oga.db")).expect("store"));
    let profile = Profile {
        id: "work".into(),
        label: "Work".into(),
        provider: Provider::Claude,
        default_model: "claude-opus-4-5".into(),
        enabled: true,
        env: BTreeMap::from([
            ("PATH".into(), bin.display().to_string()),
            ("CLAUDE_CONFIG_DIR".into(), account.display().to_string()),
        ]),
        capabilities: vec![],
        command: None,
    };
    store
        .repositories()
        .profiles()
        .insert(&profile, NOW)
        .expect("profile");
    store
        .repositories()
        .settings()
        .put(
            &oga_config::canonical_cwd(oga_config::global_cwd())
                .display()
                .to_string(),
            oga_config::MODEL_SETTINGS_KEY,
            &serde_json::json!({"profiles": {"work": {"modelEnabled": {"claude-opus-4-5": true}}}})
                .to_string(),
            NOW,
        )
        .expect("model settings");
    let dispatcher = Dispatcher::new(store.clone(), oga_runner::ProviderRunner::default());
    Harness {
        _directory: directory,
        cwd,
        log,
        store,
        dispatcher,
    }
}

#[tokio::test]
async fn claude_runs_over_acp_by_default_with_its_model_effort_account_and_tools() {
    let harness = claude_harness("claude");
    let mut request = DispatchRequest::new("work", "summarise the readme", &harness.cwd);
    request.effort = Some("high".into());

    let task = harness.run_with(request).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Acp);
    assert_eq!(
        recorded.agent.as_ref().map(|agent| agent.adapter.as_str()),
        Some("claude-agent-acp")
    );
    assert_eq!(
        task.session_id.as_deref(),
        recorded.acp_session_id.as_deref(),
        "the adapter opens a Claude Code session, so a terminal can resume it"
    );
    assert_eq!(
        methods(&harness),
        [
            "initialize",
            "session/new",
            "session/set_config_option",
            "session/prompt",
        ],
        "the effort is chosen before the prompt goes out"
    );
    assert_eq!(
        chosen_settings(&harness),
        [("effort".to_owned(), "high".to_owned())],
        "the model rides the environment, not the session's own aliases"
    );
    let opened = &harness.received("session/new")[0];
    assert_eq!(
        opened["mcpServers"][0]["name"], "oga",
        "the tools --mcp-config carries reach the session"
    );
    assert_eq!(
        opened["mcpServers"][0]["headers"][0]["value"], task.id,
        "Oga's tools answer as this task"
    );
    assert!(
        opened["additionalDirectories"][0]
            .as_str()
            .is_some_and(|dir| dir.ends_with("/account/skills")),
        "the skills --add-dir names are opened as workspace roots: {opened}"
    );
    let started = &harness.agent_log()[0]["env"];
    assert_eq!(started["ANTHROPIC_MODEL"], "claude-opus-4-5");
    assert!(
        started["CLAUDE_CONFIG_DIR"]
            .as_str()
            .is_some_and(|dir| dir.ends_with("/account")),
        "the agent runs in the profile's own account"
    );
    assert!(harness.cli_runs().is_empty());
}

#[tokio::test]
async fn claude_without_its_adapter_installed_runs_on_its_command_line_before_any_prompt() {
    let harness = claude_harness("missing");

    let task = harness.run("do the work").await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Cli);
    assert_eq!(recorded.reason, Some(TransportReason::Unavailable));
    assert_eq!(task.session_id.as_deref(), Some("cli-session-1"));
    assert!(harness.agent_log().is_empty());
    let ran = harness.cli_runs();
    assert!(
        ran.windows(2)
            .any(|pair| pair == ["--model", "claude-opus-4-5"]),
        "{ran:?}"
    );
    assert!(
        harness
            .events(&task.id)
            .iter()
            .any(|event| event.kind == "transport_fallback")
    );
}

#[tokio::test]
async fn a_claude_effort_it_cannot_offer_never_reaches_the_prompt_or_the_command_line() {
    for preference in [TransportPreference::Auto, TransportPreference::Acp] {
        let harness = claude_harness("claude-no-effort");
        set_transport_preference(&harness.store, "work", preference, NOW).expect("preference");
        let mut request = DispatchRequest::new("work", "do the work", &harness.cwd);
        request.effort = Some("high".into());

        let task = harness.run_with(request).await;

        let case = preference.as_str();
        assert_eq!(task.state, TaskState::Failed, "{case}: {task:?}");
        assert!(
            task.error
                .as_deref()
                .is_some_and(|error| error.contains("can't use this task's model or effort")),
            "{case}: {task:?}"
        );
        assert!(harness.received("session/prompt").is_empty(), "{case}");
        assert!(
            harness.cli_runs().is_empty(),
            "{case}: an agent Oga reached is never stepped around through the command line"
        );
    }
}

#[tokio::test]
async fn only_claudes_own_adapter_gives_a_task_a_terminal_session() {
    let harness = claude_harness("claude-renamed");

    let task = harness.run("do the work").await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(transport(&task).acp_session_id.is_some());
    assert_eq!(
        task.session_id, None,
        "another agent behind the same command names no session Claude Code can resume"
    );
}

#[tokio::test]
async fn a_claude_follow_up_continues_its_session_and_a_lost_prompt_is_never_rerun() {
    let harness = claude_harness("claude");
    let first = harness.run("start").await;

    resume(
        &harness.dispatcher,
        ResumeRequest::new(&first.id).instruction("now the tests"),
    )
    .await
    .expect("resumed");
    let second = harness.settle(&first.id).await;

    assert_eq!(second.state, TaskState::Completed, "{second:?}");
    let resumed = harness.received("session/resume");
    assert_eq!(resumed.len(), 1);
    assert_eq!(
        resumed[0]["sessionId"].as_str(),
        transport(&second).acp_session_id.as_deref()
    );
    assert_eq!(harness.received("session/new").len(), 1);
    assert_eq!(harness.received("session/prompt").len(), 2);
    assert!(harness.cli_runs().is_empty());

    let lost = claude_harness("claude-exit-after-prompt");
    let task = lost.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert_eq!(lost.received("session/prompt").len(), 1);
    assert!(
        lost.cli_runs().is_empty(),
        "a prompt that may have run is never sent through the command line"
    );
}

#[tokio::test]
async fn a_claude_task_from_before_acp_resumes_on_its_command_line() {
    let harness = claude_harness("claude");
    let task = Task {
        id: "before-acp".into(),
        profile_id: "work".into(),
        model: "claude-opus-4-5".into(),
        prompt: "old work".into(),
        cwd: harness.cwd.display().to_string(),
        state: TaskState::Completed,
        created_at: NOW.into(),
        updated_at: NOW.into(),
        scope: TaskScope {
            read: vec!["**".into()],
            write: vec!["**".into()],
        },
        session_id: Some("claude-session-old".into()),
        ..Task::default()
    };
    harness
        .store
        .repositories()
        .tasks()
        .insert(&task)
        .expect("task");

    resume(
        &harness.dispatcher,
        ResumeRequest::new("before-acp").instruction("one more thing"),
    )
    .await
    .expect("resumed");
    let resumed = harness.settle("before-acp").await;

    assert_eq!(resumed.state, TaskState::Completed, "{resumed:?}");
    assert!(harness.agent_log().is_empty(), "no ACP agent was started");
    assert!(
        harness
            .cli_runs()
            .windows(2)
            .any(|pair| pair == ["--resume", "claude-session-old"])
    );
    assert_eq!(transport(&resumed).reason, Some(TransportReason::Legacy));
}

/// Answers `codex exec` the way Codex's command line does, after noting that it
/// ran.
const CODEX_CLI: &str = r#"printf '%s\n' "$@" >> "$PWD/cli-ran"
printf '%s\n' '{"type":"thread.started","thread_id":"019a4c1e-0000-7000-8000-00000000c11a"}' '{"type":"item.completed","item":{"type":"agent_message","text":"ran on the command line\nOGA_RESULT: completed"}}'
"#;

/// A Codex profile on the adapters Oga ships, with `codex-acp` resolving to the
/// scripted agent in `mode` and `codex` to a command line that records that it
/// ran. `missing` is an account with no adapter installed. The profile names its
/// own `CODEX_API_KEY`, blank unless a test signs in with one, so a key the test
/// process inherits never decides the transport.
fn codex_harness(mode: &str, api_key: &str) -> Harness {
    let directory = tempfile::tempdir().expect("temporary directory");
    let cwd = directory.path().join("project");
    let bin = directory.path().join("bin");
    let account = directory.path().join("account");
    fs::create_dir_all(cwd.join("src")).expect("project");
    fs::create_dir_all(&account).expect("account");
    fs::create_dir_all(&bin).expect("bin");
    let log = directory.path().join("agent.log");
    if mode != "missing" {
        let adapter = bin.join("codex-acp");
        fs::write(
            &adapter,
            format!(
                "#!/bin/sh\nexec '{}' '{mode}' '{}'\n",
                env!("CARGO_BIN_EXE_fake-acp-agent"),
                log.display()
            ),
        )
        .expect("fake adapter");
        fs::set_permissions(&adapter, fs::Permissions::from_mode(0o755)).expect("executable");
    }
    let cli = bin.join("codex");
    fs::write(&cli, format!("#!/bin/sh\n{CODEX_CLI}")).expect("fake command line");
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).expect("executable");

    let store = Arc::new(Store::open_writable(directory.path().join("oga.db")).expect("store"));
    let profile = Profile {
        id: "work".into(),
        label: "Work".into(),
        provider: Provider::Codex,
        default_model: "gpt-5.5".into(),
        enabled: true,
        env: BTreeMap::from([
            ("PATH".into(), bin.display().to_string()),
            ("CODEX_HOME".into(), account.display().to_string()),
            ("CODEX_API_KEY".into(), api_key.into()),
        ]),
        capabilities: vec![],
        command: None,
    };
    store
        .repositories()
        .profiles()
        .insert(&profile, NOW)
        .expect("profile");
    store
        .repositories()
        .settings()
        .put(
            &oga_config::canonical_cwd(oga_config::global_cwd())
                .display()
                .to_string(),
            oga_config::MODEL_SETTINGS_KEY,
            &serde_json::json!({"profiles": {"work": {"modelEnabled": {"gpt-5.5": true}}}})
                .to_string(),
            NOW,
        )
        .expect("model settings");
    let dispatcher = Dispatcher::new(store.clone(), oga_runner::ProviderRunner::default());
    Harness {
        _directory: directory,
        cwd,
        log,
        store,
        dispatcher,
    }
}

#[tokio::test]
async fn codex_runs_over_acp_by_default_with_its_model_effort_account_and_tools() {
    let harness = codex_harness("codex", "");
    let mut request = DispatchRequest::new("work", "summarise the readme", &harness.cwd);
    request.effort = Some("high".into());

    let task = harness.run_with(request).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Acp);
    let agent = recorded.agent.as_ref().expect("agent identity");
    assert_eq!(agent.adapter, "codex-acp");
    assert_eq!(agent.version.as_deref(), Some("1.12.0"));
    assert_eq!(
        task.session_id.as_deref(),
        recorded.acp_session_id.as_deref(),
        "the adapter opens a Codex thread, so a terminal can resume it"
    );
    assert_eq!(
        methods(&harness),
        [
            "initialize",
            "session/new",
            "session/set_config_option",
            "session/prompt",
        ],
        "full access is chosen before the prompt goes out"
    );
    assert_eq!(
        chosen_settings(&harness),
        [("mode".to_owned(), "agent-full-access".to_owned())],
        "the session already holds the model and effort the launch's config named"
    );
    let opened = &harness.received("session/new")[0];
    assert_eq!(
        opened["mcpServers"][0]["name"], "oga",
        "the tools -c mcp_servers.oga carries reach the session"
    );
    assert_eq!(
        opened["mcpServers"][0]["headers"][0]["value"], task.id,
        "Oga's tools answer as this task"
    );
    let started = &harness.agent_log()[0]["env"];
    assert!(
        started["CODEX_HOME"]
            .as_str()
            .is_some_and(|dir| dir.ends_with("/account")),
        "the agent runs in the profile's own account: {started}"
    );
    let config: Value =
        serde_json::from_str(started["CODEX_CONFIG"].as_str().expect("config overrides"))
            .expect("config is JSON");
    assert_eq!(
        config,
        serde_json::json!({"model": "gpt-5.5", "model_reasoning_effort": "high"})
    );
    assert_eq!(started["DISABLE_MCP_CONFIG_FILTERING"], "true");
    assert!(harness.cli_runs().is_empty());
}

#[tokio::test]
async fn codex_without_its_adapter_installed_runs_on_its_command_line_before_any_prompt() {
    let harness = codex_harness("missing", "");

    let task = harness.run("do the work").await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Cli);
    assert_eq!(recorded.reason, Some(TransportReason::Unavailable));
    assert_eq!(
        task.session_id.as_deref(),
        Some("019a4c1e-0000-7000-8000-00000000c11a")
    );
    assert!(harness.agent_log().is_empty());
    let ran = harness.cli_runs();
    assert!(
        ran.windows(2).any(|pair| pair == ["--model", "gpt-5.5"]),
        "{ran:?}"
    );
    assert!(
        harness
            .events(&task.id)
            .iter()
            .any(|event| event.kind == "transport_fallback")
    );
}

#[tokio::test]
async fn a_codex_adapter_oga_was_not_verified_against_never_opens_a_session() {
    for mode in ["codex-next", "codex-renamed"] {
        let harness = codex_harness(mode, "");

        let task = harness.run("do the work").await;

        assert_eq!(task.state, TaskState::Completed, "{mode}: {task:?}");
        let recorded = transport(&task);
        assert_eq!(recorded.kind, Transport::Cli, "{mode}");
        assert!(
            recorded
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("@agentclientprotocol/codex-acp 1.12.x")),
            "{mode}: {recorded:?}"
        );
        assert_eq!(methods(&harness), ["initialize"], "{mode}");
        assert!(!harness.cli_runs().is_empty(), "{mode}");
    }

    let explicit = codex_harness("codex-next", "");
    set_transport_preference(&explicit.store, "work", TransportPreference::Acp, NOW)
        .expect("preference");
    let task = explicit.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert!(
        task.error
            .as_deref()
            .is_some_and(|error| error.contains("not @agentclientprotocol/codex-acp 1.13.0")),
        "{task:?}"
    );
    assert_eq!(methods(&explicit), ["initialize"]);
    assert!(explicit.cli_runs().is_empty());
}

#[tokio::test]
async fn a_codex_account_that_signs_in_with_an_api_key_keeps_to_its_command_line() {
    let harness = codex_harness("codex", "sk-test");

    let task = harness.run("do the work").await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Cli);
    assert_eq!(recorded.reason, Some(TransportReason::Unavailable));
    assert!(
        recorded
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("CODEX_API_KEY")),
        "{recorded:?}"
    );
    assert!(harness.agent_log().is_empty(), "the adapter never started");
    assert!(!harness.cli_runs().is_empty());

    let explicit = codex_harness("codex", "sk-test");
    set_transport_preference(&explicit.store, "work", TransportPreference::Acp, NOW)
        .expect("preference");
    let task = explicit.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert!(
        task.error
            .as_deref()
            .is_some_and(|error| error.contains("CODEX_API_KEY")),
        "{task:?}"
    );
    assert!(explicit.agent_log().is_empty());
    assert!(explicit.cli_runs().is_empty());
}

#[tokio::test]
async fn a_codex_adapter_without_full_access_never_reaches_the_prompt_or_the_command_line() {
    let harness = codex_harness("codex-no-full-access", "");

    let task = harness.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert!(
        task.error
            .as_deref()
            .is_some_and(|error| error.contains("agent-full-access")),
        "{task:?}"
    );
    assert!(harness.received("session/prompt").is_empty());
    assert!(
        harness.cli_runs().is_empty(),
        "an agent Oga reached is never stepped around through the command line"
    );
}

#[tokio::test]
async fn a_codex_follow_up_continues_its_thread_and_a_lost_prompt_is_never_rerun() {
    let harness = codex_harness("codex", "");
    let first = harness.run("start").await;

    resume(
        &harness.dispatcher,
        ResumeRequest::new(&first.id).instruction("now the tests"),
    )
    .await
    .expect("resumed");
    let second = harness.settle(&first.id).await;

    assert_eq!(second.state, TaskState::Completed, "{second:?}");
    let resumed = harness.received("session/resume");
    assert_eq!(resumed.len(), 1);
    assert_eq!(
        resumed[0]["sessionId"].as_str(),
        second.session_id.as_deref(),
        "the thread a terminal would resume is the one the follow-up continues"
    );
    assert_eq!(harness.received("session/new").len(), 1);
    assert_eq!(harness.received("session/prompt").len(), 2);
    assert_eq!(
        chosen_settings(&harness),
        [
            ("mode".to_owned(), "agent-full-access".to_owned()),
            ("mode".to_owned(), "agent-full-access".to_owned()),
        ],
        "a restored session is given full access again before its prompt"
    );
    assert!(harness.cli_runs().is_empty());

    let lost = codex_harness("codex-exit-after-prompt", "");
    let task = lost.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert_eq!(lost.received("session/prompt").len(), 1);
    assert!(
        lost.cli_runs().is_empty(),
        "a prompt that may have run is never sent through the command line"
    );
}

#[tokio::test]
async fn a_codex_task_from_before_acp_resumes_on_its_command_line() {
    let harness = codex_harness("codex", "");
    let task = Task {
        id: "before-acp".into(),
        profile_id: "work".into(),
        model: "gpt-5.5".into(),
        prompt: "old work".into(),
        cwd: harness.cwd.display().to_string(),
        state: TaskState::Completed,
        created_at: NOW.into(),
        updated_at: NOW.into(),
        scope: TaskScope {
            read: vec!["**".into()],
            write: vec!["**".into()],
        },
        session_id: Some("019a0000-0000-7000-8000-0000000001d0".into()),
        ..Task::default()
    };
    harness
        .store
        .repositories()
        .tasks()
        .insert(&task)
        .expect("task");

    resume(
        &harness.dispatcher,
        ResumeRequest::new("before-acp").instruction("one more thing"),
    )
    .await
    .expect("resumed");
    let resumed = harness.settle("before-acp").await;

    assert_eq!(resumed.state, TaskState::Completed, "{resumed:?}");
    assert!(harness.agent_log().is_empty(), "no ACP agent was started");
    assert!(
        harness
            .cli_runs()
            .windows(2)
            .any(|pair| pair == ["resume", "019a0000-0000-7000-8000-0000000001d0"])
    );
    assert_eq!(transport(&resumed).reason, Some(TransportReason::Legacy));
}

/// Answers `agy --print` the way Antigravity's command line does, after noting
/// that it ran.
const ANTIGRAVITY_CLI: &str = r#"printf '%s\n' "$@" >> "$PWD/cli-ran"
printf '%s\n' '{"event":"init","conversation_id":"c0ffee00-0000-4000-8000-00000000c11a"}' '{"event":"result","result":{"response":"ran on the command line\nOGA_RESULT: completed","conversation_id":"c0ffee00-0000-4000-8000-00000000c11a"}}'
"#;

/// A Google sign-in the ACP server keeps in its own Gemini home.
const GOOGLE_SIGN_IN: &str = r#"{"auth": {"type": "oauth-personal"}}"#;

/// An Antigravity profile on the adapters Oga ships, with its own Gemini home,
/// `agy_acp_server.par` resolving to the scripted server in `mode`, and `agy`
/// to a command line that records that it ran. `missing` is an account with no
/// ACP server installed. `sign_in` is the server's `settings.json`, saved with a
/// token when it names a Google sign-in; `None` is a server nobody signed in to.
fn antigravity_harness(mode: &str, sign_in: Option<&str>) -> Harness {
    let directory = tempfile::tempdir().expect("temporary directory");
    let cwd = directory.path().join("project");
    let bin = directory.path().join("bin");
    let server_home = directory.path().join("gemini").join("antigravity-acp");
    fs::create_dir_all(cwd.join("src")).expect("project");
    fs::create_dir_all(&server_home).expect("gemini home");
    fs::create_dir_all(&bin).expect("bin");
    if let Some(settings) = sign_in {
        fs::write(server_home.join("settings.json"), settings).expect("settings");
        fs::write(server_home.join("acp_token.json"), "{}").expect("token");
    }
    let log = directory.path().join("agent.log");
    if mode != "missing" {
        let server = bin.join("agy_acp_server.par");
        fs::write(
            &server,
            format!(
                "#!/bin/sh\nexec '{}' '{mode}' '{}'\n",
                env!("CARGO_BIN_EXE_fake-acp-agent"),
                log.display()
            ),
        )
        .expect("fake server");
        fs::set_permissions(&server, fs::Permissions::from_mode(0o755)).expect("executable");
    }
    let cli = bin.join("agy");
    fs::write(&cli, format!("#!/bin/sh\n{ANTIGRAVITY_CLI}")).expect("fake command line");
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).expect("executable");

    let store = Arc::new(Store::open_writable(directory.path().join("oga.db")).expect("store"));
    let profile = Profile {
        id: "work".into(),
        label: "Work".into(),
        provider: Provider::Antigravity,
        default_model: "gemini-3.6-flash-medium".into(),
        enabled: true,
        env: BTreeMap::from([
            ("PATH".into(), bin.display().to_string()),
            (
                "GEMINI_HOME".into(),
                directory.path().join("gemini").display().to_string(),
            ),
        ]),
        capabilities: vec![],
        command: None,
    };
    store
        .repositories()
        .profiles()
        .insert(&profile, NOW)
        .expect("profile");
    store
        .repositories()
        .settings()
        .put(
            &oga_config::canonical_cwd(oga_config::global_cwd())
                .display()
                .to_string(),
            oga_config::MODEL_SETTINGS_KEY,
            &serde_json::json!({"profiles": {"work": {"modelEnabled": {"gemini-3.6-flash-medium": true}}}})
                .to_string(),
            NOW,
        )
        .expect("model settings");
    let dispatcher = Dispatcher::new(store.clone(), oga_runner::ProviderRunner::default());
    Harness {
        _directory: directory,
        cwd,
        log,
        store,
        dispatcher,
    }
}

#[tokio::test]
async fn antigravity_runs_over_acp_by_default_with_its_model_and_gemini_home() {
    let harness = antigravity_harness("antigravity", Some(GOOGLE_SIGN_IN));
    let mut request = DispatchRequest::new("work", "summarise the readme", &harness.cwd);
    request.effort = Some("high".into());

    let task = harness.run_with(request).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(task.output.contains("Done."), "{task:?}");
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Acp);
    let agent = recorded.agent.as_ref().expect("agent identity");
    assert_eq!(agent.adapter, "antigravity-acp");
    assert_eq!(agent.version.as_deref(), Some("agy_acp_server_1.1.1"));
    assert_eq!(
        recorded.acp_session_id.as_deref(),
        Some("5b8e2c4a-1f3d-4e6b-9a7c-2d4f6e8a0b1c")
    );
    assert_eq!(recorded.restore, Some(AcpRestore::Resume));
    assert_eq!(
        task.session_id, None,
        "the server's conversation is not one `agy --conversation` can reopen"
    );
    assert_eq!(
        methods(&harness),
        [
            "initialize",
            "session/new",
            "session/set_config_option",
            "session/set_config_option",
            "session/prompt",
        ],
        "the model and the permission mode are chosen before the prompt goes out"
    );
    assert_eq!(
        chosen_settings(&harness),
        [
            ("model".to_owned(), "gemini-3.6-flash-medium".to_owned()),
            ("mode".to_owned(), "auto_edit".to_owned()),
        ],
        "the model --model names, approving every tool as --dangerously-skip-permissions does"
    );
    let opened = &harness.received("session/new")[0];
    assert_eq!(opened["cwd"], task.cwd);
    assert_eq!(
        opened["mcpServers"],
        serde_json::json!([]),
        "as on its command line, Antigravity gets no Oga tools"
    );
    let started = &harness.agent_log()[0]["env"];
    assert!(
        started["GEMINI_HOME"]
            .as_str()
            .is_some_and(|dir| dir.ends_with("/gemini")),
        "the server runs in the profile's own Gemini home: {started}"
    );
    if cfg!(target_os = "macos") {
        assert_eq!(
            started["AGY_ACP_FORCE_FILE_STORAGE"], "1",
            "a home of its own reads its own sign-in, not the shared keychain's"
        );
    }
    assert!(harness.cli_runs().is_empty());
}

#[tokio::test]
async fn antigravity_waits_for_the_limit_its_last_call_ran_into() {
    let refused = json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "call-1",
        "status": "failed",
        "rawOutput": "Encountered retryable error from model provider: Agent stopped. (\"request failed (code 429): Individual quota reached. Resets in 3h20m10s.\")",
    });
    let harness = antigravity_harness("antigravity-replay", Some(GOOGLE_SIGN_IN));
    harness.script(1, std::slice::from_ref(&refused));
    let dispatched = harness
        .dispatcher
        .dispatch(DispatchRequest::new(
            "work",
            "count the lines",
            &harness.cwd,
        ))
        .await
        .expect("dispatched");

    let hold = parked_after(&harness, &dispatched.task.id, 1).await;

    let wait = wait_until_next_try(&hold);
    let reset = Duration::from_secs(3 * 3_600 + 20 * 60 + 10);
    assert!(
        (reset - Duration::from_secs(30)..=reset).contains(&wait),
        "{wait:?}"
    );

    let recovered = antigravity_harness("antigravity-replay", Some(GOOGLE_SIGN_IN));
    recovered.script(1, &[refused, said("There are 12 lines.")]);

    let task = recovered.run("count the lines").await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
}

#[tokio::test]
async fn antigravity_without_a_ready_acp_server_runs_on_its_command_line_before_any_prompt() {
    for (mode, sign_in) in [("missing", Some(GOOGLE_SIGN_IN)), ("antigravity", None)] {
        let harness = antigravity_harness(mode, sign_in);

        let task = harness.run("do the work").await;

        assert_eq!(task.state, TaskState::Completed, "{mode}: {task:?}");
        assert_eq!(task.output.trim(), "ran on the command line", "{mode}");
        let recorded = transport(&task);
        assert_eq!(recorded.kind, Transport::Cli, "{mode}");
        assert_eq!(
            recorded.reason,
            Some(TransportReason::Unavailable),
            "{mode}"
        );
        assert_eq!(
            task.session_id.as_deref(),
            Some("c0ffee00-0000-4000-8000-00000000c11a"),
            "{mode}"
        );
        assert!(
            harness.received("session/prompt").is_empty(),
            "{mode}: no prompt reached the server"
        );
        let ran = harness.cli_runs();
        assert!(
            ran.windows(2)
                .any(|pair| pair == ["--model", "gemini-3.6-flash-medium"]),
            "{mode}: {ran:?}"
        );
        assert!(
            ran.iter()
                .any(|arg| arg == "--dangerously-skip-permissions"),
            "{mode}: {ran:?}"
        );
        assert!(
            harness
                .events(&task.id)
                .iter()
                .any(|event| event.kind == "transport_fallback"),
            "{mode}"
        );
    }

    let unsigned = antigravity_harness("antigravity", None);
    let task = unsigned.run("do the work").await;

    assert!(
        transport(&task)
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("isn't signed in")),
        "{task:?}"
    );
    assert!(
        unsigned.agent_log().is_empty(),
        "a server nobody signed in to is never started, so it cannot open a sign-in page"
    );
}

#[tokio::test]
async fn an_antigravity_model_its_server_does_not_offer_never_reaches_the_prompt_or_the_command_line()
 {
    let harness = antigravity_harness("antigravity-no-model", Some(GOOGLE_SIGN_IN));

    let task = harness.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert!(
        task.error.as_deref().is_some_and(|error| error
            .contains("doesn't offer gemini-3.6-flash-medium as a model")),
        "{task:?}"
    );
    assert!(harness.received("session/prompt").is_empty());
    assert!(
        harness.cli_runs().is_empty(),
        "a server Oga reached is never stepped around through the command line"
    );
}

#[tokio::test]
async fn explicit_acp_on_an_antigravity_server_nobody_signed_in_to_fails_visibly() {
    let harness = antigravity_harness("antigravity", None);
    set_transport_preference(&harness.store, "work", TransportPreference::Acp, NOW)
        .expect("preference");

    let task = harness.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert!(
        task.error
            .as_deref()
            .is_some_and(|error| error.contains("isn't signed in")),
        "{task:?}"
    );
    assert!(harness.agent_log().is_empty());
    assert!(harness.cli_runs().is_empty());
}

#[tokio::test]
async fn an_antigravity_server_that_refuses_the_sign_in_never_falls_back() {
    let harness = antigravity_harness("antigravity-auth", Some(GOOGLE_SIGN_IN));

    let task = harness.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert_eq!(
        task.completion.as_ref().map(|completion| completion.code),
        Some(CompletionCode::Auth),
        "{task:?}"
    );
    assert!(harness.received("session/prompt").is_empty());
    assert!(
        harness.cli_runs().is_empty(),
        "a refused sign-in is never stepped around through the command line"
    );
}

#[tokio::test]
async fn an_antigravity_build_oga_was_not_verified_against_never_opens_a_session() {
    for mode in ["antigravity-next", "antigravity-renamed"] {
        let harness = antigravity_harness(mode, Some(GOOGLE_SIGN_IN));

        let task = harness.run("do the work").await;

        assert_eq!(task.state, TaskState::Completed, "{mode}: {task:?}");
        let recorded = transport(&task);
        assert_eq!(recorded.kind, Transport::Cli, "{mode}");
        assert!(
            recorded
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("antigravity-acp agy_acp_server_1.1.1")),
            "{mode}: {recorded:?}"
        );
        assert_eq!(methods(&harness), ["initialize"], "{mode}");
        assert!(!harness.cli_runs().is_empty(), "{mode}");
    }

    let explicit = antigravity_harness("antigravity-next", Some(GOOGLE_SIGN_IN));
    set_transport_preference(&explicit.store, "work", TransportPreference::Acp, NOW)
        .expect("preference");
    let task = explicit.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert!(
        task.error
            .as_deref()
            .is_some_and(|error| error.contains("not antigravity-acp agy_acp_server_1.1.2")),
        "{task:?}"
    );
    assert_eq!(methods(&explicit), ["initialize"]);
    assert!(explicit.cli_runs().is_empty());
}

#[tokio::test]
async fn an_antigravity_follow_up_resumes_its_session_and_a_lost_prompt_is_never_rerun() {
    let harness = antigravity_harness("antigravity", Some(GOOGLE_SIGN_IN));
    let first = harness.run("start").await;

    resume(
        &harness.dispatcher,
        ResumeRequest::new(&first.id).instruction("now the tests"),
    )
    .await
    .expect("resumed");
    let second = harness.settle(&first.id).await;

    assert_eq!(second.state, TaskState::Completed, "{second:?}");
    let resumed = harness.received("session/resume");
    assert_eq!(resumed.len(), 1);
    assert_eq!(
        resumed[0]["sessionId"],
        "5b8e2c4a-1f3d-4e6b-9a7c-2d4f6e8a0b1c"
    );
    assert_eq!(harness.received("session/new").len(), 1);
    assert_eq!(harness.received("session/prompt").len(), 2);
    assert_eq!(
        chosen_settings(&harness)
            .iter()
            .filter(|(id, value)| id == "mode" && value == "auto_edit")
            .count(),
        2,
        "a resumed session sets its approval mode again before its prompt"
    );
    assert_eq!(second.session_id, None);
    assert!(harness.cli_runs().is_empty());

    let lost = antigravity_harness("antigravity-exit-after-prompt", Some(GOOGLE_SIGN_IN));
    let task = lost.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert_eq!(lost.received("session/prompt").len(), 1);
    assert!(
        lost.cli_runs().is_empty(),
        "a prompt that may have run is never sent through the command line"
    );
}

#[tokio::test]
async fn an_antigravity_task_from_before_acp_resumes_its_conversation_on_the_command_line() {
    let harness = antigravity_harness("antigravity", Some(GOOGLE_SIGN_IN));
    let task = Task {
        id: "before-acp".into(),
        profile_id: "work".into(),
        model: "gemini-3.6-flash-medium".into(),
        prompt: "old work".into(),
        cwd: harness.cwd.display().to_string(),
        state: TaskState::Completed,
        created_at: NOW.into(),
        updated_at: NOW.into(),
        scope: TaskScope {
            read: vec!["**".into()],
            write: vec!["**".into()],
        },
        session_id: Some("c0ffee00-0000-4000-8000-0000000001d0".into()),
        ..Task::default()
    };
    harness
        .store
        .repositories()
        .tasks()
        .insert(&task)
        .expect("task");

    resume(
        &harness.dispatcher,
        ResumeRequest::new("before-acp").instruction("one more thing"),
    )
    .await
    .expect("resumed");
    let resumed = harness.settle("before-acp").await;

    assert_eq!(resumed.state, TaskState::Completed, "{resumed:?}");
    assert!(harness.agent_log().is_empty(), "no ACP server was started");
    assert!(
        harness
            .cli_runs()
            .windows(2)
            .any(|pair| pair == ["--conversation", "c0ffee00-0000-4000-8000-0000000001d0"])
    );
    assert_eq!(transport(&resumed).reason, Some(TransportReason::Legacy));
}

/// Answers `pi --mode json` the way Pi's command line does, after noting that
/// it ran.
const PI_CLI: &str = r#"printf '%s\n' "$@" >> "$PWD/cli-ran"
printf '%s\n' '{"type":"session","id":"c0ffee00-0000-4000-8000-00000000c1a1"}' '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"ran on the command line\nOGA_RESULT: completed"}]}}'
"#;

/// The session id Pi's ACP adapter opens, which is Pi's own.
const PI_SESSION: &str = "0b7d4a8e-5c1f-4d2a-9e3b-6f8c1a2d4e5f";

/// A Pi profile on the adapters Oga ships, with its own home and agent
/// directory, `pi-acp` resolving to the scripted adapter in `mode`, and `pi` to
/// a command line that records that it ran. `missing` is an account without
/// the adapter installed. Each of `resources` is created in the project.
fn pi_harness(mode: &str, resources: &[&str]) -> Harness {
    let directory = tempfile::tempdir().expect("temporary directory");
    let cwd = directory.path().join("project");
    let bin = directory.path().join("bin");
    fs::create_dir_all(cwd.join("src")).expect("project");
    for resource in resources {
        fs::create_dir_all(cwd.join(resource)).expect("project resource");
    }
    fs::create_dir_all(&bin).expect("bin");
    let log = directory.path().join("agent.log");
    if mode != "missing" {
        let adapter = bin.join("pi-acp");
        fs::write(
            &adapter,
            format!(
                "#!/bin/sh\nexec '{}' '{mode}' '{}'\n",
                env!("CARGO_BIN_EXE_fake-acp-agent"),
                log.display()
            ),
        )
        .expect("fake adapter");
        fs::set_permissions(&adapter, fs::Permissions::from_mode(0o755)).expect("executable");
    }
    let cli = bin.join("pi");
    fs::write(&cli, format!("#!/bin/sh\n{PI_CLI}")).expect("fake command line");
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).expect("executable");

    let store = Arc::new(Store::open_writable(directory.path().join("oga.db")).expect("store"));
    let profile = Profile {
        id: "work".into(),
        label: "Work".into(),
        provider: Provider::Pi,
        default_model: "openai/gpt-5.5".into(),
        enabled: true,
        env: BTreeMap::from([
            ("PATH".into(), bin.display().to_string()),
            (
                "HOME".into(),
                directory.path().join("home").display().to_string(),
            ),
            (
                "PI_CODING_AGENT_DIR".into(),
                directory.path().join("agent").display().to_string(),
            ),
        ]),
        capabilities: vec![],
        command: None,
    };
    store
        .repositories()
        .profiles()
        .insert(&profile, NOW)
        .expect("profile");
    store
        .repositories()
        .settings()
        .put(
            &oga_config::canonical_cwd(oga_config::global_cwd())
                .display()
                .to_string(),
            oga_config::MODEL_SETTINGS_KEY,
            &serde_json::json!({"profiles": {"work": {"modelEnabled": {
                "openai/gpt-5.5": true,
                "anthropic/claude-sonnet-4-5": true,
            }}}})
            .to_string(),
            NOW,
        )
        .expect("model settings");
    let dispatcher = Dispatcher::new(store.clone(), oga_runner::ProviderRunner::default());
    Harness {
        _directory: directory,
        cwd,
        log,
        store,
        dispatcher,
    }
}

#[tokio::test]
async fn pi_runs_over_acp_by_default_with_its_model_thinking_level_and_account() {
    let harness = pi_harness("pi", &[]);
    let mut request = DispatchRequest::new("work", "summarise the readme", &harness.cwd);
    request.effort = Some("high".into());

    let task = harness.run_with(request).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(task.output.contains("Done."), "{task:?}");
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Acp);
    let agent = recorded.agent.as_ref().expect("agent identity");
    assert_eq!(agent.adapter, "pi-acp");
    assert_eq!(agent.version.as_deref(), Some("0.0.33"));
    assert_eq!(recorded.acp_session_id.as_deref(), Some(PI_SESSION));
    assert_eq!(
        recorded.restore,
        Some(AcpRestore::Load),
        "the adapter loads a session but cannot resume one"
    );
    assert_eq!(
        task.session_id.as_deref(),
        Some(PI_SESSION),
        "Pi's own session, which `pi --session-id` continues in a terminal"
    );
    assert_eq!(
        methods(&harness),
        [
            "initialize",
            "session/new",
            "session/set_config_option",
            "session/set_config_option",
            "session/prompt",
        ],
        "the model and thinking level are chosen before the prompt goes out"
    );
    assert_eq!(
        chosen_settings(&harness),
        [
            ("model".to_owned(), "openai/gpt-5.5".to_owned()),
            ("thought_level".to_owned(), "high".to_owned()),
        ],
        "the model --model names and the level --thinking names"
    );
    let opened = &harness.received("session/new")[0];
    assert_eq!(opened["cwd"], task.cwd);
    assert_eq!(
        opened["mcpServers"],
        serde_json::json!([]),
        "as on its command line, Pi gets no Oga tools"
    );
    let started = &harness.agent_log()[0]["env"];
    assert!(
        started["PI_CODING_AGENT_DIR"]
            .as_str()
            .is_some_and(|dir| dir.ends_with("/agent")),
        "{started}"
    );
    assert!(
        started["PI_CODING_AGENT_SESSION_DIR"]
            .as_str()
            .is_some_and(|dir| dir.ends_with("/agent/sessions")),
        "the adapter's pi keeps sessions where the command line does: {started}"
    );
    assert!(harness.cli_runs().is_empty());
}

#[tokio::test]
async fn a_pi_extension_question_is_declined_and_the_startup_summary_left_out() {
    let harness = pi_harness("pi-ask", &[]);
    let mut request = DispatchRequest::new("work", "deploy it", &harness.cwd);
    request.model = Some("anthropic/claude-sonnet-4-5".into());

    let task = harness.run_with(request).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert_eq!(
        task.output.trim(),
        "confirmed: no",
        "nobody is there to say yes, as on the command line, and the summary Pi writes after opening the session is not the answer"
    );
    assert_eq!(
        methods(&harness),
        ["initialize", "session/new", "session/prompt"],
        "the session already holds the model, so nothing stands between opening it and the prompt"
    );
    let answered: Vec<Value> = harness
        .events(&task.id)
        .into_iter()
        .filter(|event| event.kind == "permission_answered")
        .map(|event| Value::Object(event.payload.into_iter().collect()))
        .collect();
    assert_eq!(answered.len(), 1, "{answered:?}");
    assert_eq!(answered[0]["allowed"], false);
    assert_eq!(answered[0]["unattended"], true);
    assert!(
        !harness
            .events(&task.id)
            .iter()
            .any(|event| format!("{:?}", event.payload).contains("pi v0.85.1")),
        "the startup summary is not recorded as part of the turn"
    );
}

#[tokio::test]
async fn pi_keeps_to_its_command_line_before_any_prompt_when_acp_cannot_run_it_the_same_way() {
    for (mode, effort, resources) in [
        ("missing", None, &[][..]),
        ("pi", None, &[".pi/extensions"][..]),
        ("pi", None, &[".agents/skills"][..]),
    ] {
        let harness = pi_harness(mode, resources);
        let mut request = DispatchRequest::new("work", "do the work", &harness.cwd);
        request.effort = effort.map(str::to_owned);

        let task = harness.run_with(request).await;

        let case = format!("{mode} {effort:?} {resources:?}");
        assert_eq!(task.state, TaskState::Completed, "{case}: {task:?}");
        assert_eq!(task.output.trim(), "ran on the command line", "{case}");
        let recorded = transport(&task);
        assert_eq!(recorded.kind, Transport::Cli, "{case}");
        assert_eq!(
            recorded.reason,
            Some(TransportReason::Unavailable),
            "{case}"
        );
        assert_eq!(
            task.session_id.as_deref(),
            Some("c0ffee00-0000-4000-8000-00000000c1a1"),
            "{case}"
        );
        assert!(
            harness.received("session/prompt").is_empty(),
            "{case}: no prompt reached the adapter"
        );
        let ran = harness.cli_runs();
        assert!(
            ran.windows(2)
                .any(|pair| pair == ["--model", "openai/gpt-5.5"]),
            "{case}: {ran:?}"
        );
        assert!(
            ran.iter().any(|arg| arg == "--no-approve"),
            "{case}: {ran:?}"
        );
        assert!(
            harness
                .events(&task.id)
                .iter()
                .any(|event| event.kind == "transport_fallback"),
            "{case}"
        );
        if !resources.is_empty() {
            assert!(
                recorded
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("Pi files of its own")),
                "{case}: {recorded:?}"
            );
            assert!(
                harness.agent_log().is_empty(),
                "{case}: the adapter is never started for a project it would load"
            );
        }
    }

    let explicit = pi_harness("pi", &[".pi/settings.json"]);
    set_transport_preference(&explicit.store, "work", TransportPreference::Acp, NOW)
        .expect("preference");
    let task = explicit.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert!(
        task.error
            .as_deref()
            .is_some_and(|error| error.contains("Pi files of its own")),
        "{task:?}"
    );
    assert!(explicit.agent_log().is_empty());
    assert!(explicit.cli_runs().is_empty());
}

#[tokio::test]
async fn a_pi_thinking_level_it_does_not_offer_never_reaches_the_prompt_or_the_command_line() {
    let harness = pi_harness("pi", &[]);
    let mut request = DispatchRequest::new("work", "do the work", &harness.cwd);
    request.effort = Some("max".into());

    let task = harness.run_with(request).await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert!(
        task.error
            .as_deref()
            .is_some_and(|error| error.contains("doesn't offer max as a thought_level")),
        "{task:?}"
    );
    assert!(harness.received("session/prompt").is_empty());
    assert!(
        harness.cli_runs().is_empty(),
        "an adapter Oga reached is never stepped around through the command line"
    );
}

#[tokio::test]
async fn a_pi_adapter_oga_was_not_verified_against_never_opens_a_session() {
    for mode in ["pi-next", "pi-renamed"] {
        let harness = pi_harness(mode, &[]);

        let task = harness.run("do the work").await;

        assert_eq!(task.state, TaskState::Completed, "{mode}: {task:?}");
        let recorded = transport(&task);
        assert_eq!(recorded.kind, Transport::Cli, "{mode}");
        assert!(
            recorded
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("pi-acp 0.0.33")),
            "{mode}: {recorded:?}"
        );
        assert_eq!(methods(&harness), ["initialize"], "{mode}");
        assert!(!harness.cli_runs().is_empty(), "{mode}");
    }

    let explicit = pi_harness("pi-next", &[]);
    set_transport_preference(&explicit.store, "work", TransportPreference::Acp, NOW)
        .expect("preference");
    let task = explicit.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert!(
        task.error
            .as_deref()
            .is_some_and(|error| error.contains("not pi-acp 0.0.34")),
        "{task:?}"
    );
    assert_eq!(methods(&explicit), ["initialize"]);
    assert!(explicit.cli_runs().is_empty());
}

#[tokio::test]
async fn a_pi_follow_up_loads_its_session_and_a_lost_prompt_is_never_rerun() {
    let harness = pi_harness("pi", &[]);
    let first = harness.run("start").await;

    resume(
        &harness.dispatcher,
        ResumeRequest::new(&first.id).instruction("now the tests"),
    )
    .await
    .expect("resumed");
    let second = harness.settle(&first.id).await;

    assert_eq!(second.state, TaskState::Completed, "{second:?}");
    assert!(
        !second.output.contains("an earlier answer"),
        "the replayed conversation is not this turn's answer: {second:?}"
    );
    let loaded = harness.received("session/load");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0]["sessionId"], PI_SESSION);
    assert_eq!(harness.received("session/new").len(), 1);
    assert_eq!(harness.received("session/prompt").len(), 2);
    assert_eq!(
        chosen_settings(&harness)
            .iter()
            .filter(|(id, value)| id == "model" && value == "openai/gpt-5.5")
            .count(),
        2,
        "a loaded session is put back on the task's model before its prompt"
    );
    assert_eq!(second.session_id.as_deref(), Some(PI_SESSION));
    assert!(harness.cli_runs().is_empty());

    let lost = pi_harness("pi-exit-after-prompt", &[]);
    let task = lost.run("do the work").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert_eq!(lost.received("session/prompt").len(), 1);
    assert!(
        lost.cli_runs().is_empty(),
        "a prompt that may have run is never sent through the command line"
    );
}

#[tokio::test]
async fn a_pi_session_the_adapter_did_not_tie_to_a_session_file_is_never_given_to_a_terminal() {
    let harness = pi_harness("pi-unmapped", &[]);

    let task = harness.run("do the work").await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert_eq!(transport(&task).acp_session_id.as_deref(), Some(PI_SESSION));
    assert_eq!(task.session_id, None);
}

#[tokio::test]
async fn a_pi_task_from_before_acp_resumes_on_its_command_line() {
    let harness = pi_harness("pi", &[]);
    let task = Task {
        id: "before-acp".into(),
        profile_id: "work".into(),
        model: "openai/gpt-5.5".into(),
        prompt: "old work".into(),
        cwd: harness.cwd.display().to_string(),
        state: TaskState::Completed,
        created_at: NOW.into(),
        updated_at: NOW.into(),
        scope: TaskScope {
            read: vec!["**".into()],
            write: vec!["**".into()],
        },
        session_id: Some("c0ffee00-0000-4000-8000-0000000001d0".into()),
        ..Task::default()
    };
    harness
        .store
        .repositories()
        .tasks()
        .insert(&task)
        .expect("task");

    resume(
        &harness.dispatcher,
        ResumeRequest::new("before-acp").instruction("one more thing"),
    )
    .await
    .expect("resumed");
    let resumed = harness.settle("before-acp").await;

    assert_eq!(resumed.state, TaskState::Completed, "{resumed:?}");
    assert!(harness.agent_log().is_empty(), "no ACP adapter was started");
    assert!(
        harness
            .cli_runs()
            .windows(2)
            .any(|pair| pair == ["--session-id", "c0ffee00-0000-4000-8000-0000000001d0"])
    );
    assert_eq!(transport(&resumed).reason, Some(TransportReason::Legacy));
}

/// The session id Cursor's ACP server opens, which is Cursor's own.
const CURSOR_SESSION: &str = "3c9a1d7e-4b2f-4a8c-91d6-7e5b3f2a8c04";

/// What Cursor's CLI prints for `--version`.
const CURSOR_BUILD: &str = "2026.05.20-2b5dd59";

/// A Cursor profile on the adapters Oga ships, with `agent` resolving to a
/// script that prints `printed` for `--version` and otherwise starts the
/// scripted agent in `mode`. Cursor has no command line Oga runs, so nothing
/// here answers one.
fn cursor_harness(mode: &str) -> Harness {
    cursor_harness_printing(mode, CURSOR_BUILD)
}

fn cursor_harness_printing(mode: &str, printed: &str) -> Harness {
    let directory = tempfile::tempdir().expect("temporary directory");
    let cwd = directory.path().join("project");
    let bin = directory.path().join("bin");
    fs::create_dir_all(cwd.join("src")).expect("project");
    fs::create_dir_all(&bin).expect("bin");
    let log = directory.path().join("agent.log");
    let agent = bin.join("agent");
    fs::write(
        &agent,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '{printed}'; exit 0; fi\nexec '{}' '{mode}' '{}'\n",
            env!("CARGO_BIN_EXE_fake-acp-agent"),
            log.display()
        ),
    )
    .expect("fake agent");
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).expect("executable");

    let store = Arc::new(Store::open_writable(directory.path().join("oga.db")).expect("store"));
    let profile = Profile {
        id: "work".into(),
        label: "Work".into(),
        provider: Provider::Cursor,
        default_model: "claude-sonnet-5[thinking=true,effort=high]".into(),
        enabled: true,
        env: BTreeMap::from([("PATH".into(), bin.display().to_string())]),
        capabilities: vec![],
        command: None,
    };
    store
        .repositories()
        .profiles()
        .insert(&profile, NOW)
        .expect("profile");
    store
        .repositories()
        .settings()
        .put(
            &oga_config::canonical_cwd(oga_config::global_cwd())
                .display()
                .to_string(),
            oga_config::MODEL_SETTINGS_KEY,
            &serde_json::json!({"profiles": {"work": {"modelEnabled": {
                "claude-sonnet-5[thinking=true,effort=high]": true,
                "auto-smart[optimize_for=balanced]": true,
            }}}})
            .to_string(),
            NOW,
        )
        .expect("model settings");
    let dispatcher = Dispatcher::new(store.clone(), oga_runner::ProviderRunner::default());
    Harness {
        _directory: directory,
        cwd,
        log,
        store,
        dispatcher,
    }
}

#[tokio::test]
async fn cursor_runs_over_acp_with_its_sign_in_claimed_before_the_session() {
    let harness = cursor_harness("cursor");

    let task = harness.run("summarise the readme").await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(task.output.contains("Done."), "{task:?}");
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Acp);
    assert_eq!(
        recorded.agent.as_ref().expect("agent identity").adapter,
        "cursor-acp"
    );
    assert_eq!(recorded.acp_session_id.as_deref(), Some(CURSOR_SESSION));
    assert_eq!(
        recorded.restore,
        Some(AcpRestore::Load),
        "Cursor reopens a conversation with `session/load`, which it advertises in place of `session/resume`"
    );
    assert_eq!(
        task.session_id, None,
        "a Cursor ACP session is not among the account's chats, so no terminal reopens it"
    );
    assert_eq!(
        methods(&harness),
        [
            "initialize",
            "authenticate",
            "session/new",
            "session/set_config_option",
            "session/prompt",
        ],
        "the sign-in is claimed before a session is asked for"
    );
    assert_eq!(
        harness.received("authenticate")[0]["methodId"],
        "cursor_login",
        "the method the server advertised, spending the sign-in the account already holds"
    );
    assert_eq!(
        chosen_settings(&harness),
        [(
            "model".to_owned(),
            "claude-sonnet-5[thinking=true,effort=high]".to_owned()
        )],
        "the session already runs with full tool access, so only the model is chosen"
    );
    let opened = &harness.received("session/new")[0];
    assert_eq!(opened["cwd"], task.cwd);
    assert_eq!(
        opened["mcpServers"][0]["name"], "oga",
        "Oga's own tools ride the session's HTTP MCP servers"
    );
}

#[tokio::test]
async fn a_cursor_model_the_account_cannot_reach_never_runs_anywhere_else() {
    let harness = cursor_harness("cursor-no-model");

    let task = harness.run("summarise the readme").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert!(
        !methods(&harness).contains(&"session/prompt".to_owned()),
        "the model is chosen before the prompt goes out"
    );
    assert!(
        harness.cli_runs().is_empty(),
        "Cursor is reached over ACP alone, so nothing falls back to a command line"
    );
}

#[tokio::test]
async fn a_cursor_sign_in_oga_cannot_claim_never_opens_a_session() {
    let harness = cursor_harness("cursor-no-sign-in");

    let task = harness.run("summarise the readme").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    assert_eq!(
        methods(&harness),
        ["initialize"],
        "a sign-in this client cannot claim stops the run before a session is asked for"
    );
    assert!(harness.cli_runs().is_empty());
}

#[tokio::test]
async fn an_agent_command_that_is_grok_never_runs_as_cursor() {
    let harness = cursor_harness_printing("cursor", "grok 1.0.62 (1474f9cbdd91) [stable]");

    let task = harness.run("summarise the readme").await;

    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    let error = task.error.as_deref().expect("a reason on the task");
    assert!(error.contains("isn't Cursor's CLI"), "{error}");
    assert!(error.contains("is Grok"), "{error}");
    assert!(
        error.contains("curl https://cursor.com/install -fsS | bash"),
        "{error}"
    );
    assert!(
        methods(&harness).is_empty(),
        "Grok was never started as an ACP server: {:?}",
        methods(&harness)
    );
    assert!(harness.cli_runs().is_empty());
}

#[tokio::test]
async fn a_cursor_follow_up_reopens_its_conversation_with_session_load() {
    let harness = cursor_harness("cursor");
    let first = harness.run("start").await;

    resume(
        &harness.dispatcher,
        ResumeRequest::new(&first.id).instruction("now the tests"),
    )
    .await
    .expect("resumed");
    let second = harness.settle(&first.id).await;

    assert_eq!(second.state, TaskState::Completed, "{second:?}");
    let loaded = harness.received("session/load");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0]["sessionId"], CURSOR_SESSION);
    assert_eq!(harness.received("session/new").len(), 1);
    assert_eq!(harness.received("session/prompt").len(), 2);
    assert_eq!(
        harness.received("authenticate").len(),
        2,
        "the sign-in is claimed again before the conversation is loaded"
    );
    assert!(
        !second.output.contains("an earlier answer"),
        "the replayed conversation is not this turn's answer: {second:?}"
    );
}

#[tokio::test]
async fn cursors_extension_calls_never_stall_a_turn_or_show_up_as_activity() {
    let harness = cursor_harness("cursor-extensions");

    let task = harness.run("plan the migration").await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(
        task.output.contains("question: error -32601"),
        "the agent's blocking question is answered at once, so it never waits: {task:?}"
    );
    assert!(
        harness
            .events(&task.id)
            .iter()
            .all(|event| !event.kind.contains("cursor")),
        "notifications Oga has no reading for add no rows"
    );
}

const COMMAND_CODE_SESSION: &str = "7a4f2c1b-9e8d-4c3a-b6f5-1d2e3f4a5b6c";

fn command_code_harness(mode: &str) -> Harness {
    let directory = tempfile::tempdir().expect("temporary directory");
    let cwd = directory.path().join("project");
    let bin = directory.path().join("bin");
    let home = directory.path().join("home");
    fs::create_dir_all(cwd.join("src")).expect("project");
    fs::create_dir_all(&bin).expect("bin");
    fs::create_dir_all(home.join(".commandcode")).expect("commandcode home");
    fs::write(home.join(".commandcode/auth.json"), "{}").expect("auth.json");
    let log = directory.path().join("agent.log");
    let agent = bin.join("command-code");
    fs::write(
        &agent,
        format!(
            "#!/bin/sh\nexec '{}' '{mode}' '{}'\n",
            env!("CARGO_BIN_EXE_fake-acp-agent"),
            log.display()
        ),
    )
    .expect("fake agent");
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).expect("executable");

    let store = Arc::new(Store::open_writable(directory.path().join("oga.db")).expect("store"));
    let profile = Profile {
        id: "work".into(),
        label: "Work".into(),
        provider: Provider::CommandCode,
        default_model: "moonshotai/Kimi-K3".into(),
        enabled: true,
        env: BTreeMap::from([
            ("HOME".into(), home.display().to_string()),
            ("PATH".into(), bin.display().to_string()),
        ]),
        capabilities: vec![],
        command: None,
    };
    store
        .repositories()
        .profiles()
        .insert(&profile, NOW)
        .expect("profile");
    store
        .repositories()
        .settings()
        .put(
            &oga_config::canonical_cwd(oga_config::global_cwd())
                .display()
                .to_string(),
            oga_config::MODEL_SETTINGS_KEY,
            &serde_json::json!({"profiles": {"work": {"modelEnabled": {
                "moonshotai/Kimi-K3": true,
                "deepseek/deepseek-v4-flash": true,
            }}}})
            .to_string(),
            NOW,
        )
        .expect("model settings");
    let dispatcher = Dispatcher::new(store.clone(), oga_runner::ProviderRunner::default());
    Harness {
        _directory: directory,
        cwd,
        log,
        store,
        dispatcher,
    }
}

#[tokio::test]
async fn command_code_runs_over_acp_with_its_sign_in_claimed_and_records_its_session() {
    let harness = command_code_harness("command-code");

    let dispatched = harness
        .dispatcher
        .dispatch({
            let mut request = DispatchRequest::new("work", "summarise the readme", &harness.cwd);
            request.effort = Some("high".into());
            request
        })
        .await
        .expect("dispatched");
    let task = harness.settle(&dispatched.task.id).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert!(task.output.contains("Done."), "{task:?}");
    let recorded = transport(&task);
    assert_eq!(recorded.kind, Transport::Acp);
    assert_eq!(
        recorded.agent.as_ref().expect("agent identity").adapter,
        "command-code-acp"
    );
    assert_eq!(
        recorded.acp_session_id.as_deref(),
        Some(COMMAND_CODE_SESSION)
    );
    assert_eq!(recorded.restore, Some(AcpRestore::Resume));
    assert_eq!(
        task.session_id.as_deref(),
        Some(COMMAND_CODE_SESSION),
        "Command Code ACP sessions share the terminal's session namespace"
    );
    assert_eq!(
        methods(&harness),
        [
            "initialize",
            "authenticate",
            "session/new",
            "session/set_config_option",
            "session/set_config_option",
            "session/prompt",
        ],
    );
    assert_eq!(
        harness.received("authenticate")[0]["methodId"],
        "command-code-cli",
    );
    assert_eq!(
        chosen_settings(&harness),
        [
            ("model".to_owned(), "moonshotai/Kimi-K3".to_owned()),
            ("effort".to_owned(), "high".to_owned()),
        ],
    );
    let opened = &harness.received("session/new")[0];
    assert_eq!(opened["cwd"], task.cwd);
    assert_eq!(opened["mcpServers"][0]["name"], "oga");

    resume(
        &harness.dispatcher,
        ResumeRequest::new(&task.id).instruction("now the tests"),
    )
    .await
    .expect("resumed");
    let resumed = harness.settle(&task.id).await;

    assert_eq!(resumed.state, TaskState::Completed, "{resumed:?}");
    assert_eq!(
        harness.received("session/resume")[0]["sessionId"],
        COMMAND_CODE_SESSION
    );
    assert_eq!(harness.received("session/prompt").len(), 2);
}

#[tokio::test]
async fn an_opencode_that_is_slow_to_report_its_version_once_still_runs_the_next_task() {
    let harness = opencode_harness("opencode");
    let opencode = harness
        .cwd
        .parent()
        .expect("harness directory")
        .join("bin/opencode");
    let answers = fs::read_to_string(&opencode).expect("fake opencode");
    let slow_once = answers.replacen(
        "if [ \"$1\" = --version ]; then\n",
        "if [ \"$1\" = --version ]; then\n  if [ ! -e \"$0.asked\" ]; then touch \"$0.asked\"; exec sleep 120; fi\n",
        1,
    );
    fs::write(&opencode, slow_once).expect("slow opencode");

    let first = harness
        .dispatcher
        .dispatch(DispatchRequest::new("work", "summarise", &harness.cwd))
        .await
        .expect("dispatched");
    let waited = std::time::Instant::now();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        waited.elapsed() < Duration::from_secs(2),
        "the version check held up the broker for {:?}",
        waited.elapsed()
    );
    let mut first = harness.dispatcher.task(&first.task.id).expect("task");
    for _ in 0..600 {
        if first.state.settled() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        first = harness.dispatcher.task(&first.id).expect("task");
    }
    assert_eq!(first.state, TaskState::Failed, "{first:?}");

    let next = harness.run("summarise again").await;

    assert_eq!(next.state, TaskState::Completed, "{next:?}");
}

#[tokio::test]
async fn starting_a_worker_records_how_long_each_step_of_connecting_took() {
    let harness = harness("turn");
    let started = std::time::Instant::now();

    let task = harness.run("summarise the readme").await;

    let spent = started.elapsed().as_millis() as u64;
    let spawned = harness
        .events(&task.id)
        .into_iter()
        .find(|event| event.kind == "worker_spawned")
        .expect("worker_spawned");
    let timings = &spawned.payload["timings"];
    let mut total = 0;
    for stage in ["spawnMs", "initializeMs", "sessionMs", "configureMs"] {
        let millis = timings[stage]
            .as_u64()
            .unwrap_or_else(|| panic!("{stage} missing from {timings}"));
        total += millis;
    }
    assert!(
        total <= spent,
        "{timings} took longer than the run's {spent} ms"
    );
}

#[tokio::test]
async fn a_subagents_words_never_mix_with_the_workers_own() {
    let harness = opencode2_harness("opencode2-replay");
    let step = json!({"sessionUpdate": "tool_call", "toolCallId": "ses_child:1", "title": "read"});
    harness.script(
        1,
        &[
            said("Two files "),
            from_subagent(said("The first has ")),
            said("need a change."),
            from_subagent(said("forty lines.")),
            from_subagent(step),
            from_subagent(said("The second is empty.")),
        ],
    );

    let task = harness.run("count the lines").await;

    assert_eq!(task.output, "Two files need a change.", "{task:?}");
    let mut words: Vec<(bool, String)> = harness
        .events(&task.id)
        .iter()
        .filter(|event| event.kind == "agent.agent_message_chunk")
        .map(|event| oga_events::event_view(event, Provider::OpenCode2))
        .map(|view| {
            let subagent = view.subagents.iter().any(|link| link.id == "ses_child");
            (subagent, view.detail.unwrap_or_default())
        })
        .collect();
    words.sort();
    assert_eq!(
        words,
        [
            (false, "Two files need a change.".to_owned()),
            (true, "The first has forty lines.".to_owned()),
            (true, "The second is empty.".to_owned()),
        ]
    );
}

#[tokio::test]
async fn each_of_the_workers_messages_is_its_own_row() {
    let harness = opencode2_harness("opencode2-replay");
    let message = |id: &str, text: &str| {
        let mut update = said(text);
        update["messageId"] = json!(id);
        update
    };
    harness.script(
        1,
        &[
            message("one", "Reading "),
            message("one", "the files."),
            message("two", "All good."),
        ],
    );

    let task = harness.run("check the files").await;

    let rows: Vec<(Value, Value)> = harness
        .events(&task.id)
        .iter()
        .filter(|event| event.kind == "agent.agent_message_chunk")
        .map(|event| {
            (
                event.payload["messageId"].clone(),
                event.payload["content"]["text"].clone(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (json!("one"), json!("Reading the files.")),
            (json!("two"), json!("All good.")),
        ]
    );
}
