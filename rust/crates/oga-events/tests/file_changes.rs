//! What a call that edited files shows of its changes.

use oga_domain::{EventKind, Provider, TaskEvent, TaskEventView, TaskState};
use oga_events::ProviderTimeline;
use serde_json::{Value, json};

/// The row of an OpenCode 2 edit that ended with `content` and `files`.
fn edited(content: Value, files: Value) -> TaskEventView {
    let started = json!({
        "sessionUpdate": "tool_call", "toolCallId": "edit", "title": "patch", "kind": "edit",
    });
    let ended = json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "edit", "status": "completed",
        "locations": [{"path": "/repo/src/a.rs"}],
        "content": content,
        "rawOutput": {"metadata": {"files": files}},
    });
    let events = [
        (1, "agent.tool_call", started),
        (2, "agent.tool_call_update", ended),
    ]
    .map(|(id, kind, payload)| TaskEvent {
        id,
        task_id: "task".into(),
        kind: kind.into(),
        state: TaskState::Running,
        payload: serde_json::from_value(payload).expect("an object"),
        created_at: "2026-01-01T00:00:00.000Z".into(),
        turn_id: Some(1),
    });
    oga_events::event_views(
        events.into(),
        &ProviderTimeline::single(Provider::OpenCode2).in_folder("/repo/app"),
    )
    .pop()
    .expect("a row")
}

fn whole_file(path: &str) -> Value {
    json!({"type": "diff", "path": path, "oldText": "one\ntwo\n", "newText": "one\n2\n"})
}

fn patched(file: &str, line: &str) -> Value {
    json!({
        "file": file, "status": "modified", "additions": 1, "deletions": 1,
        "patch": format!("--- {file}\n+++ {file}\n@@ -1,2 +1,2 @@\n one\n-two\n+{line}\n"),
    })
}

fn change(row: &TaskEventView) -> Option<&str> {
    row.presentation.as_ref()?.change.as_deref()
}

#[test]
fn an_edit_reported_as_a_patch_and_as_a_whole_file_is_one_change() {
    let row = edited(
        json!([whole_file("/repo/src/a.rs")]),
        json!([patched("src/a.rs", "2")]),
    );

    assert_eq!(row.target.as_deref(), Some("/repo/src/a.rs"));
    assert_eq!(change(&row), Some("+1 −1"));
    let raw = row.raw_text.expect("the reported payload");
    assert!(!raw.contains("oldText"), "the edit is there twice: {raw}");
    assert!(raw.contains("+2"), "{raw}");
}

#[test]
fn an_edit_of_several_files_names_them_and_keeps_one_change_for_each() {
    let row = edited(
        json!([whole_file("/repo/src/a.rs"), whole_file("/repo/src/b.rs")]),
        json!([
            patched("src/a.rs", "2"),
            patched("src/b.rs", "2"),
            patched("src/a.rs", "second")
        ]),
    );

    assert_eq!(row.kind, EventKind::File);
    assert_eq!(row.target.as_deref(), Some("2 files · a.rs, b.rs"));
    assert_eq!(change(&row), Some("+3 −3"));
    let raw: Value = serde_json::from_str(&row.raw_text.expect("the payload")).expect("JSON");
    let files = raw["rawOutput"]["metadata"]["files"]
        .as_array()
        .expect("files");
    let named: Vec<&Value> = files.iter().map(|file| &file["file"]).collect();
    assert_eq!(named, ["src/a.rs", "src/b.rs"]);
    let patch = files[0]["patch"].as_str().expect("a patch");
    assert!(
        patch.contains("+2\n") && patch.contains("+second"),
        "{patch}"
    );
}

#[test]
fn a_file_without_a_patch_keeps_its_change_beside_one_that_has_it() {
    let row = edited(
        json!([whole_file("/repo/src/a.rs"), whole_file("/repo/src/b.rs")]),
        json!([
            patched("src/a.rs", "2"),
            {"file": "src/b.rs", "status": "modified"},
            {"file": "src/empty.rs", "status": "deleted"},
        ]),
    );

    assert_eq!(
        row.target.as_deref(),
        Some("3 files · a.rs, b.rs, empty.rs")
    );
    let raw: Value = serde_json::from_str(&row.raw_text.expect("the payload")).expect("JSON");
    let whole = raw["content"].as_array().expect("whole files");
    let whole: Vec<&Value> = whole.iter().map(|block| &block["path"]).collect();
    assert_eq!(whole, ["/repo/src/b.rs"]);
}

#[test]
fn a_patch_reported_after_its_file_was_only_named_is_shown() {
    let row = edited(
        json!([]),
        json!([{"file": "src/a.rs", "status": "modified"}, patched("src/a.rs", "2")]),
    );

    let raw: Value = serde_json::from_str(&row.raw_text.expect("the payload")).expect("JSON");
    let files = raw["rawOutput"]["metadata"]["files"].as_array();
    let [file] = files.expect("files").as_slice() else {
        panic!("one file: {files:?}");
    };
    assert_eq!(file["patch"], patched("src/a.rs", "2")["patch"]);
}

#[test]
fn a_patch_leaves_a_file_of_the_same_name_in_another_folder_alone() {
    let row = edited(
        json!([
            whole_file("/repo/config.ts"),
            whole_file("/repo/app/src/config.ts")
        ]),
        json!([patched("config.ts", "2")]),
    );

    let raw: Value = serde_json::from_str(&row.raw_text.expect("the payload")).expect("JSON");
    let whole = raw["content"].as_array().expect("whole files");
    let whole: Vec<&Value> = whole.iter().map(|block| &block["path"]).collect();
    assert_eq!(whole, ["/repo/app/src/config.ts"]);
}
