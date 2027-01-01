use std::{collections::HashSet, fs, path::PathBuf};

use oga_domain::{Provider, SubagentRole, TaskEvent, TaskState};
use oga_events::ProviderTimeline;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredEvent {
    id: i64,
    event_type: String,
    state: TaskState,
    created_at: String,
    payload: serde_json::Map<String, serde_json::Value>,
}

impl From<StoredEvent> for TaskEvent {
    fn from(event: StoredEvent) -> Self {
        Self {
            id: event.id,
            task_id: "subagent-fixture".into(),
            kind: event.event_type,
            state: event.state,
            payload: event.payload.into_iter().collect(),
            created_at: event.created_at,
            turn_id: None,
        }
    }
}

/// Reads JSON held as text inside JSON too, where the order of keys shows.
fn without_key_order(value: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::String(text) => match serde_json::from_str(&text) {
            Ok(inner @ (Value::Object(_) | Value::Array(_))) => without_key_order(inner),
            _ => Value::String(text),
        },
        Value::Array(items) => items.into_iter().map(without_key_order).collect(),
        Value::Object(fields) => fields
            .into_iter()
            .map(|(name, field)| (name, without_key_order(field)))
            .collect(),
        other => other,
    }
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn provider(driver: &str) -> Provider {
    match driver {
        "claude" => Provider::Claude,
        "codex" => Provider::Codex,
        "opencode" => Provider::OpenCode,
        "opencode2" => Provider::OpenCode2,
        "antigravity" => Provider::Antigravity,
        "pi" => Provider::Pi,
        "fx" => Provider::Fx,
        _ => unreachable!("unknown fixture driver: {driver}"),
    }
}

fn events(driver: &str) -> Vec<TaskEvent> {
    let path = root().join(format!(
        "rust/crates/oga-events/tests/fixtures/subagents/{driver}.jsonl"
    ));
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<StoredEvent>(line).unwrap().into())
        .collect()
}

#[test]
fn subagent_fixtures_are_normalized_for_the_web() {
    for driver in [
        "claude",
        "codex",
        "opencode",
        "opencode2",
        "antigravity",
        "pi",
        "fx",
    ] {
        let views =
            oga_events::event_views(events(driver), &ProviderTimeline::single(provider(driver)));
        for view in views.iter().filter(|view| {
            view.subagents
                .iter()
                .any(|link| link.role == SubagentRole::Launch)
        }) {
            assert_eq!(
                view.kind,
                oga_domain::EventKind::Tool,
                "{driver} launch kind"
            );
            assert_eq!(view.title, "Subagent", "{driver} launch title");
        }
        let json = format!("{}\n", serde_json::to_string_pretty(&views).unwrap());
        let output = root().join(format!(
            "web/src/domain/activity/fixtures/subagents/{driver}.json"
        ));
        if std::env::var_os("UPDATE_SUBAGENT_FIXTURES").is_some() {
            fs::create_dir_all(output.parent().unwrap()).unwrap();
            fs::write(&output, &json).unwrap();
        } else {
            // Key order depends on which crates are built together.
            let [stored, built] = [&fs::read_to_string(&output).unwrap(), &json]
                .map(|text| without_key_order(serde_json::from_str(text).unwrap()));
            assert!(
                stored == built,
                "{driver}: refresh with UPDATE_SUBAGENT_FIXTURES=1"
            );
        }

        let launches = views
            .iter()
            .filter(|view| {
                view.subagents
                    .iter()
                    .any(|link| link.role == SubagentRole::Launch)
            })
            .filter(|view| {
                driver != "fx"
                    || view
                        .subagents
                        .iter()
                        .any(|link| link.role == SubagentRole::Launch && link.report.is_some())
            })
            .filter_map(|view| view.action_id.as_ref())
            .collect::<HashSet<_>>();
        let expected = match driver {
            "antigravity" => 1,
            "pi" => 0,
            _ => 3,
        };
        assert_eq!(launches.len(), expected, "{driver} launch count");

        if matches!(driver, "claude" | "opencode" | "opencode2" | "codex" | "fx") {
            let failed_launch_ids = views
                .iter()
                .filter(|view| view.phase == oga_domain::EventPhase::Failed)
                .flat_map(|view| &view.subagents)
                .filter(|link| link.role == SubagentRole::Launch)
                .map(|link| link.id.as_str())
                .collect::<HashSet<_>>();
            let launch_ids = views
                .iter()
                .flat_map(|view| &view.subagents)
                .filter(|link| link.role == SubagentRole::Launch)
                .filter(|link| !link.id.starts_with("launch:"))
                .filter(|link| !failed_launch_ids.contains(link.id.as_str()))
                .map(|link| link.id.clone())
                .collect::<HashSet<_>>();
            assert_eq!(launch_ids.len(), 3, "{driver} reported launch count");
            for id in launch_ids {
                assert!(
                    views.iter().flat_map(|view| &view.subagents).any(|link| {
                        link.id == id
                            && link
                                .report
                                .as_ref()
                                .is_some_and(|report| !report.is_empty())
                    }),
                    "{driver} launch {id} has no report"
                );
            }
        }

        if driver == "fx" {
            let failed = views
                .iter()
                .filter(|view| view.phase == oga_domain::EventPhase::Failed)
                .filter(|view| {
                    view.subagents
                        .iter()
                        .any(|link| link.role == SubagentRole::Launch)
                })
                .filter_map(|view| view.action_id.as_ref())
                .collect::<HashSet<_>>();
            assert_eq!(failed.len(), 3, "fx failed launches stay marked");
        }

        if matches!(driver, "claude" | "opencode2") {
            let launch_ids = views
                .iter()
                .flat_map(|view| &view.subagents)
                .filter(|link| link.role == SubagentRole::Launch)
                .map(|link| &link.id)
                .collect::<HashSet<_>>();
            for member in views
                .iter()
                .flat_map(|view| &view.subagents)
                .filter(|link| link.role == SubagentRole::Member)
            {
                assert!(
                    launch_ids.contains(&member.id),
                    "{driver} member {} has no launch",
                    member.id
                );
            }
        }
    }
}

#[test]
fn claude_acp_tool_response_is_a_live_report_and_links_later_batch_rows() {
    let events = events("claude");
    let response = events.iter().find(|event| event.id == 499725).unwrap();
    let live = oga_events::event_view(response, Provider::Claude);
    let live_link = live
        .subagents
        .iter()
        .find(|link| link.role == SubagentRole::Launch)
        .unwrap();

    assert_eq!(live.kind, oga_domain::EventKind::Tool);
    assert_eq!(live.title, "Subagent");
    assert_eq!(live_link.id, "toolu_01XyJeX4KZMZaeugPJZHTpnz");
    assert!(
        live_link
            .report
            .as_ref()
            .is_some_and(|report| !report.is_empty())
    );

    let batch = oga_events::event_views(events, &ProviderTimeline::single(Provider::Claude));
    let later = batch.iter().find(|view| view.id == 499726).unwrap();
    let later_link = later
        .subagents
        .iter()
        .find(|link| link.role == SubagentRole::Launch)
        .unwrap();

    assert_eq!(later.kind, oga_domain::EventKind::Tool);
    assert_eq!(later.title, "Subagent");
    assert_eq!(later_link.id, live_link.id);
    assert_eq!(later_link.report, live_link.report);
}
