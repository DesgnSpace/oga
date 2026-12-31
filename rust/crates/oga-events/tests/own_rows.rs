//! The rows Oga writes about a run itself, as a reader of the activity sees
//! them: a title that stands alone, a detail that adds to it, and a phase that
//! belongs to the row rather than to the task.

use std::collections::BTreeMap;

use oga_domain::{EventPhase, Provider, TaskEvent, TaskEventView, TaskState};
use oga_events::event_view;
use serde_json::{Value, json};

fn row(kind: &str, state: TaskState, payload: Value) -> TaskEventView {
    let payload: BTreeMap<String, Value> = serde_json::from_value(payload).expect("payload");
    event_view(
        &TaskEvent {
            id: 1,
            task_id: "task".into(),
            kind: kind.into(),
            state,
            payload,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            turn_id: None,
        },
        Provider::Claude,
    )
}

#[test]
fn a_row_does_not_fail_or_finish_because_its_task_did() {
    for (kind, state) in [
        ("archived", TaskState::Failed),
        ("follow_ups_paused", TaskState::Failed),
        ("run_interrupted", TaskState::Cancelled),
        ("checkout_kept", TaskState::Completed),
        ("follow_up_queued", TaskState::Running),
        ("worker_spawned", TaskState::Running),
    ] {
        let view = row(kind, state, json!({}));
        assert_eq!(view.phase, EventPhase::Info, "{kind} on a {state:?} task");
    }
}

#[test]
fn a_row_about_something_that_went_wrong_reads_as_failed_wherever_the_task_stands() {
    for (kind, state) in [
        ("failed", TaskState::Failed),
        ("checkout_removal_failed", TaskState::Completed),
        ("network_retry_exhausted", TaskState::Pending),
    ] {
        let view = row(kind, state, json!({}));
        assert_eq!(view.phase, EventPhase::Failed, "{kind} on a {state:?} task");
    }
    assert_eq!(
        row("completed", TaskState::Completed, json!({})).phase,
        EventPhase::Completed
    );
}

#[test]
fn a_wait_that_ended_is_not_told_as_if_it_still_ran() {
    let ended =
        |note: &str| row("hold_released", TaskState::Pending, json!({ "note": note })).detail;

    assert_eq!(
        ended("Waiting for usage to reset · resumes 18:20").as_deref(),
        Some("no longer waiting for usage to reset")
    );
    assert_eq!(
        ended("waiting for Draft the menu to finish; will start even if one fails").as_deref(),
        Some("no longer waiting for Draft the menu to finish")
    );
    assert_eq!(ended("Starts Jan 1 at 10:00"), None);
}

/// The two texts are shown side by side.
#[test]
fn a_detail_never_repeats_its_title() {
    for (kind, payload) in [
        ("history_dropped", json!({"dropped": 12})),
        (
            "checkout_kept",
            json!({"reason": "kept because it has uncommitted work"}),
        ),
        (
            "checkout_removal_failed",
            json!({"error": "the folder is in use"}),
        ),
        (
            "checkout_preparation_failed",
            json!({"error": "could not prepare checkout: the branch is gone"}),
        ),
        (
            "provider_retry",
            json!({"attempt": 1, "maxAttempts": 2, "error": "the connection dropped"}),
        ),
        (
            "hold_armed",
            json!({"note": "Waiting for network", "wait": "network"}),
        ),
    ] {
        let view = row(kind, TaskState::Pending, payload);
        let detail = view.detail.expect(kind).to_lowercase();
        let opening = view
            .title
            .split([',', ' '])
            .next()
            .expect("title")
            .to_lowercase();
        assert!(!detail.contains(&opening), "{} / {detail}", view.title);
    }
}

#[test]
fn a_command_the_person_refused_is_not_called_a_read() {
    let view = row(
        "permission_answered",
        TaskState::Running,
        json!({
            "title": "cp menu.txt /tmp/menu.txt", "kind": "execute", "access": "read",
            "allowed": false, "outsideScope": ["/tmp/menu.txt"], "answeredByPerson": true,
        }),
    );
    assert_eq!(view.title, "Command refused");
}
