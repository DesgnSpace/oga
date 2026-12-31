use std::{fs, path::PathBuf};

use oga_domain::{EventKind, EventPhase, Provider, SubagentRole, TaskEvent, TaskEventView};
use serde_json::json;

/// A real Claude run over ACP, trimmed to two shell calls that open titled
/// only "Terminal" and receive their command in a later update.
const TERMINAL: (&str, &str) = ("events.jsonl", "claude-acp-terminal.json");

/// Real Claude calls over ACP, one of each kind: a read, a web search, a
/// command, an edit, a new file, and a background subagent with a command of
/// its own. Each opens with no input and receives it in later updates that do
/// not repeat the call's kind.
const CALLS: (&str, &str) = ("calls.jsonl", "claude-acp-calls.json");

fn views(recording: &str) -> Vec<TaskEventView> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/claude-acp")
        .join(recording);
    let events = fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<TaskEvent>(line).unwrap())
        .collect();
    oga_events::event_views(
        events,
        &oga_events::ProviderTimeline::single(Provider::Claude),
    )
}

#[test]
fn a_finished_command_keeps_the_command_its_update_brought() {
    let views = views(TERMINAL.0);
    let call: Vec<_> = views
        .iter()
        .filter(|view| {
            view.source_id.as_ref().and_then(Option::as_deref)
                == Some("toolu_01AFbRDHENCmaTrS2E6qLP6u")
        })
        .collect();
    let command = call
        .last()
        .unwrap()
        .presentation
        .as_ref()
        .unwrap()
        .command
        .as_deref()
        .unwrap();
    // The completing update carries only the output; the command must still
    // be the one the worker ran, never the "Terminal" title or the output.
    assert!(
        command.starts_with("grep -v '^#' /tmp/bub.txt"),
        "{command}"
    );
}

#[test]
fn a_background_subagent_is_a_launch_that_has_not_reported() {
    let views = views(CALLS.0);
    let launch: Vec<_> = views
        .iter()
        .filter(|view| view.action_id.as_deref() == Some("toolu_01ECzHqAKwbzoRxHu14bJcZB"))
        .collect();
    let last = launch.last().unwrap();
    assert_eq!(last.kind, EventKind::Tool);
    assert_eq!(last.phase, EventPhase::Completed);
    let [link] = last.subagents.as_slice() else {
        panic!("one launch, not {:?}", last.subagents);
    };
    assert_eq!(link.role, SubagentRole::Launch);
    assert_eq!(link.label.as_deref(), Some("Review group A components"));
    // Claude's note that the subagent started is not the subagent's answer.
    assert_eq!(link.report, None);
}

/// A shell call that ended with `status` and returned `text`.
fn shell(status: &str, text: &str) -> TaskEventView {
    let event = serde_json::from_value::<TaskEvent>(json!({
        "id": 1,
        "taskId": "task",
        "type": "agent.tool_call_update",
        "state": "running",
        "createdAt": "2026-01-01T00:00:00.000Z",
        "payload": {
            "sessionUpdate": "tool_call_update",
            "toolCallId": "toolu_1",
            "kind": "execute",
            "status": status,
            "title": "make release",
            "rawInput": {"command": "make release"},
            "content": [{"type": "content", "content": {"type": "text", "text": text}}],
        },
    }))
    .unwrap();
    oga_events::event_views(
        vec![event],
        &oga_events::ProviderTimeline::single(Provider::Claude),
    )
    .remove(0)
}

#[test]
fn a_failed_command_says_its_exit_code_and_the_line_that_failed() {
    let failed = shell(
        "failed",
        "```\nExit code 2\nPacking the crate\nfatal: no signing key\nSee the manual\n```",
    );
    assert_eq!(failed.phase, EventPhase::Failed);
    assert_eq!(
        failed.result.as_deref(),
        Some("Exited with code 2 \u{b7} fatal: no signing key")
    );
    assert_eq!(failed.presentation.unwrap().exit_code, Some(2));

    let silent = shell("failed", "```\nExit code 1\n```");
    assert_eq!(silent.result.as_deref(), Some("Exited with code 1"));
}

#[test]
fn a_command_that_prints_an_exit_code_did_not_fail() {
    let printed = shell("completed", "```console\nExit code 1\n```");
    assert_eq!(printed.phase, EventPhase::Completed);
    assert_eq!(printed.presentation.unwrap().exit_code, None);
}

/// Rewrites the rows the web tests read: `cargo test -p oga-events --test
/// claude_acp -- --ignored`.
#[test]
#[ignore = "rewrites web/src/domain/activity/fixtures/claude-acp-*.json"]
fn refresh_the_web_fixtures() {
    for (recording, rows) in [TERMINAL, CALLS] {
        let json = format!(
            "{}\n",
            serde_json::to_string_pretty(&views(recording)).unwrap()
        );
        let output = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../web/src/domain/activity/fixtures")
            .join(rows);
        fs::write(output, json).unwrap();
    }
}
