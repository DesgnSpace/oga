//! How subagents end, for the providers that never put it in a field of its own.

use oga_domain::{
    EventPhase, Provider, SubagentEnd, SubagentLink, SubagentRole, TaskEvent, TaskEventView,
    TaskState,
};
use oga_events::ProviderTimeline;
use serde_json::{Value, json};

fn event(id: i64, kind: &str, payload: Value) -> TaskEvent {
    TaskEvent {
        id,
        task_id: "task".into(),
        kind: kind.into(),
        state: TaskState::Running,
        payload: serde_json::from_value(payload).expect("an object"),
        created_at: "2026-01-01T00:00:00.000Z".into(),
        turn_id: Some(1),
    }
}

fn views(provider: Provider, events: Vec<(&str, Value)>) -> Vec<TaskEventView> {
    let events = events
        .into_iter()
        .zip(1..)
        .map(|((kind, payload), id)| event(id, kind, payload))
        .collect();
    oga_events::event_views(events, &ProviderTimeline::single(provider))
}

fn call(id: &str, title: &str, input: Value) -> (&'static str, Value) {
    let update =
        json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": title, "rawInput": input});
    ("agent.tool_call", update)
}

fn update(id: &str, status: &str, text: &str) -> (&'static str, Value) {
    let update = json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": id,
        "status": status,
        "content": [{"type": "content", "content": {"type": "text", "text": text}}],
    });
    ("agent.tool_call_update", update)
}

fn link(view: &TaskEventView, role: SubagentRole) -> &SubagentLink {
    view.subagents
        .iter()
        .find(|link| link.role == role)
        .unwrap_or_else(|| panic!("no {role:?} link on {view:?}"))
}

fn opencode2_settled(status: &str, metadata: Value, text: &str) -> (&'static str, Value) {
    let (kind, mut payload) = update("call", status, text);
    payload["rawOutput"] = json!({"metadata": metadata});
    (kind, payload)
}

fn opencode2_started(input: Value) -> (&'static str, Value) {
    let (kind, mut payload) = call("call", "subagent", input);
    payload["kind"] = json!("think");
    (kind, payload)
}

#[test]
fn a_failed_opencode2_subagent_says_why() {
    let views = views(
        Provider::OpenCode2,
        vec![
            opencode2_started(json!({"description": "Count lines", "sessionID": "ses_1"})),
            opencode2_settled(
                "failed",
                json!({"sessionID": "ses_1", "status": "running"}),
                "Subagent failed (sessionID: ses_1): The model is not available",
            ),
        ],
    );

    let failed = link(&views[1], SubagentRole::Launch);
    assert_eq!(views[1].phase, EventPhase::Failed);
    assert_eq!(failed.end, Some(SubagentEnd::Failed));
    assert_eq!(failed.reason.as_deref(), Some("The model is not available"));
    assert_eq!(failed.id, "ses_1");
}

#[test]
fn a_background_opencode2_subagent_is_known_by_its_session_and_reports_in_its_own_words() {
    let mut said = json!({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": "Forty lines."},
    });
    said["_meta"] = json!({"opencode/child-session": {"id": "ses_1", "title": "Count lines"}});
    let views = views(
        Provider::OpenCode2,
        vec![
            opencode2_started(json!({"description": "Count lines"})),
            opencode2_settled(
                "completed",
                json!({"sessionID": "ses_1", "status": "running"}),
                "The subagent is working in the background (sessionID: ses_1).",
            ),
            ("agent.agent_message_chunk", said),
        ],
    );

    let launch = link(&views[1], SubagentRole::Launch);
    assert_eq!(launch.id, "ses_1");
    assert_eq!(launch.end, None, "it only started");
    assert_eq!(views[1].target.as_deref(), Some("Count lines"));
    let member = link(&views[2], SubagentRole::Member);
    assert_eq!(member.id, "ses_1");
    assert_eq!(member.report.as_deref(), Some("Forty lines."));
}

fn codex(id: &str, item: Value) -> (&'static str, Value) {
    let mut item = item;
    item["id"] = json!(id);
    (
        "agent.item.completed",
        json!({"type": "item.completed", "item": item}),
    )
}

fn codex_spawn(id: &str) -> (&'static str, Value) {
    codex(
        id,
        json!({
            "type": "collab_tool_call",
            "tool": "spawn_agent",
            "receiver_thread_ids": [format!("thread-{id}")],
            "status": "completed",
        }),
    )
}

fn codex_activity(id: &str, kind: &str) -> (&'static str, Value) {
    codex(id, json!({"type": "sub_agent_activity", "kind": kind}))
}

fn completed() -> (&'static str, Value) {
    ("completed", json!({"completion": {"code": "completed"}}))
}

#[test]
fn codex_subagents_are_done_once_every_one_of_them_is_counted_as_finished() {
    let views = views(
        Provider::Codex,
        vec![
            codex_spawn("1"),
            codex_spawn("2"),
            codex_activity("3", "completed"),
            codex_activity("4", "interacted"),
            codex_activity("5", "completed"),
            codex_activity("6", "completed"),
            completed(),
        ],
    );

    let ends: Vec<_> = views.iter().map(|view| view.open_subagents).collect();
    let done = Some(SubagentEnd::Done);
    assert_eq!(ends, [None, None, None, None, None, done, done]);
}

#[test]
fn a_codex_run_that_ends_before_its_subagents_are_counted_never_calls_them_failed() {
    let views = views(
        Provider::Codex,
        vec![
            codex_spawn("1"),
            codex_spawn("2"),
            codex_activity("3", "completed"),
            ("failed", json!({"completion": {"code": "worker_error"}})),
        ],
    );

    assert_eq!(views[3].open_subagents, Some(SubagentEnd::Unknown));
}

#[test]
fn a_command_code_subagent_reports_in_the_call_that_ran_it() {
    let views = views(
        Provider::CommandCode,
        vec![
            call("call", "agent", json!({"description": "Count lines"})),
            update("call", "in_progress", "Reading"),
            update(
                "call",
                "completed",
                "Forty lines.\n\n<usage>total_tokens: 12\nturns: 1</usage>",
            ),
        ],
    );

    assert_eq!(views[0].title, "Subagent");
    assert_eq!(views[1].minor, Some(true));
    let launch = link(&views[2], SubagentRole::Launch);
    assert_eq!(launch.label.as_deref(), Some("Count lines"));
    assert_eq!(launch.report.as_deref(), Some("Forty lines."));
    assert_eq!(launch.end, Some(SubagentEnd::Done));
}

#[test]
fn a_command_code_subagent_that_stopped_early_failed_for_the_reason_it_gives() {
    let views = views(
        Provider::CommandCode,
        vec![
            call("call", "agent", json!({"description": "Count lines"})),
            update(
                "call",
                "completed",
                "[sub-agent stopped early: a tool was refused]\n\nI'll start with the first file.",
            ),
        ],
    );

    let launch = link(&views[1], SubagentRole::Launch);
    assert_eq!(launch.end, Some(SubagentEnd::Failed));
    assert_eq!(launch.reason.as_deref(), Some("a tool was refused"));
    assert_eq!(views[1].phase, EventPhase::Failed);
}

#[test]
fn a_background_command_code_subagent_reports_when_the_worker_reads_it_back() {
    let views = views(
        Provider::CommandCode,
        vec![
            call("call", "agent", json!({"description": "Count lines"})),
            update(
                "call",
                "completed",
                "Background agent launched.\nagent_id: bg-1-ab\nThe agent is working in the background.",
            ),
            call("list", "agent_output", json!({"action": "status"})),
            update(
                "list",
                "completed",
                "bg-1-ab [completed] general: Count lines",
            ),
            call("read", "agent_output", json!({"agent_id": "bg-1-ab"})),
            update(
                "read",
                "completed",
                "agent_id: bg-1-ab\nagent: general\ndescription: Count lines\nstatus: completed\n\nForty lines.",
            ),
        ],
    );

    let launch = link(&views[1], SubagentRole::Launch);
    assert_eq!((launch.id.as_str(), launch.end), ("bg-1-ab", None));
    assert!(
        views[3].subagents.is_empty(),
        "a status check reports nothing"
    );
    let report = link(&views[5], SubagentRole::Report);
    assert_eq!(report.id, "bg-1-ab");
    assert_eq!(report.report.as_deref(), Some("Forty lines."));
    assert_eq!(report.end, Some(SubagentEnd::Done));
}

#[test]
fn an_antigravity_subagent_is_named_by_the_result_of_its_launch() {
    let mut started =
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "call", "status": "completed"});
    started["rawOutput"] = json!("Count lines");
    let views = views(
        Provider::Antigravity,
        vec![
            call("call", "Running start_subagent", json!({})),
            ("agent.tool_call_update", started),
            completed(),
        ],
    );

    let launch = link(&views[1], SubagentRole::Launch);
    assert_eq!(launch.label.as_deref(), Some("Count lines"));
    assert_eq!(launch.end, None);
    assert_eq!(views[2].open_subagents, Some(SubagentEnd::Unknown));
}

#[test]
fn claude_subagents_end_the_way_their_run_did() {
    let ended = |kind, code| {
        let run = views(
            Provider::Claude,
            vec![(kind, json!({"completion": {"code": code}}))],
        );
        run[0].open_subagents
    };

    assert_eq!(ended("completed", "completed"), Some(SubagentEnd::Done));
    assert_eq!(ended("needs_input", "completed"), Some(SubagentEnd::Done));
    for (kind, code) in [
        ("failed", "worker_error"),
        ("failed", "timeout"),
        ("cancelled", "cancelled"),
        ("blocked", "unfinished"),
    ] {
        assert_eq!(ended(kind, code), Some(SubagentEnd::Interrupted), "{kind}");
    }
}

#[test]
fn a_failed_subagent_that_reported_still_failed() {
    for status in ["failed", "error"] {
        let claude = views(
            Provider::Claude,
            vec![(
                "agent.system",
                json!({
                    "type": "system", "subtype": "task_notification", "task_id": "sub-1",
                    "status": status, "result": "Counted half of the files.",
                }),
            )],
        );
        let claude = link(&claude[0], SubagentRole::Report);
        assert_eq!(claude.end, Some(SubagentEnd::Failed), "{status}");
        assert_eq!(claude.report.as_deref(), Some("Counted half of the files."));
    }

    let codex = views(
        Provider::Codex,
        vec![(
            "agent.item.completed",
            json!({"type": "item.completed", "item": {
                "id": "wait", "type": "collab_tool_call", "tool": "wait", "status": "completed",
                "receiver_thread_ids": ["sub-2"],
                "agents_states": {"sub-2": {"status": "errored", "message": "The model is busy"}},
            }}),
        )],
    );
    let codex = link(&codex[0], SubagentRole::Report);
    assert_eq!(codex.end, Some(SubagentEnd::Failed));
    assert_eq!(codex.reason.as_deref(), Some("The model is busy"));
}
