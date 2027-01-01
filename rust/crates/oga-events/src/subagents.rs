//! How subagents end, for the providers that say so inside a call's text, by
//! counting, or not at all.

use std::collections::{BTreeMap, HashSet};

use oga_domain::{
    EventPhase, Provider, SubagentEnd, SubagentLink, SubagentRole, TaskEvent, TaskEventView,
};
use serde_json::{Map, Value};

use crate::{
    acp::{tool_call_id, tool_name, tool_text},
    acp_content_text, completed, one_line, opencode2_report, presentation_detail, string_value,
    subagent_label, text_value,
};

type Payload = BTreeMap<String, Value>;

/// Whether an OpenCode 2 call starts a subagent. A subagent's own launches name
/// the tool only in `name`, because their title leads with the subagent's.
pub(crate) fn launches_opencode2_subagent(provider: Provider, payload: &Payload) -> bool {
    provider == Provider::OpenCode2
        && (tool_name(payload).as_deref() == Some("subagent")
            || text_value(payload.get("name")) == Some("subagent"))
}

pub(crate) fn opencode2_launch(payload: &Payload) -> SubagentLink {
    let status = text_value(payload.get("status"));
    let input = payload.get("rawInput").and_then(Value::as_object);
    let output = payload.get("rawOutput").and_then(Value::as_object);
    let metadata = output
        .and_then(|output| output.get("metadata"))
        .and_then(Value::as_object);
    let text = acp_content_text(payload)
        .or_else(|| output.and_then(|output| string_value(output, &["error"])));
    let (named, report) =
        opencode2_report(text.as_deref()).map_or((None, None), |(id, report)| (Some(id), report));
    let id = metadata
        .and_then(|metadata| string_value(metadata, &["sessionID"]))
        .or_else(|| input.and_then(|input| string_value(input, &["sessionID"])))
        .or_else(|| named.clone())
        .or_else(|| text.as_deref().and_then(mentioned_session))
        .unwrap_or_else(|| format!("launch:{}", tool_call_id(payload).unwrap_or_default()));
    // A background launch settles at once, long before its subagent does.
    let reported = named.is_some()
        || metadata.is_some_and(|metadata| text_value(metadata.get("status")) == Some("completed"));
    let end = match status {
        Some("failed") => Some(SubagentEnd::Failed),
        Some("completed") if reported => Some(SubagentEnd::Done),
        _ => None,
    };
    let reason = (end == Some(SubagentEnd::Failed))
        .then(|| {
            let text = text.as_deref()?;
            one_line(
                text.split_once("): ")
                    .map_or(text, |(_, reason)| reason)
                    .to_owned(),
            )
        })
        .flatten();
    SubagentLink {
        id,
        role: SubagentRole::Launch,
        label: subagent_label(input),
        report,
        end,
        reason,
    }
}

/// The subagent a row belongs to, when the row is OpenCode 2 relaying a
/// subagent's own work.
pub(crate) fn opencode2_member(payload: &Payload) -> Option<SubagentLink> {
    let child = payload
        .get("_meta")?
        .get("opencode/child-session")?
        .as_object()?;
    let said = payload
        .get("content")
        .filter(|_| text_value(payload.get("sessionUpdate")) == Some("agent_message_chunk"))
        .and_then(|content| text_value(content.get("text")));
    Some(SubagentLink {
        id: string_value(child, &["id"])?,
        role: SubagentRole::Member,
        label: string_value(child, &["title"]).and_then(one_line),
        report: said.map(|said| said.trim().to_owned()),
        end: None,
        reason: None,
    })
}

/// The session a sentence names, as in "… (sessionID: ses_1)".
fn mentioned_session(text: &str) -> Option<String> {
    let (_, rest) = text.split_once("(sessionID: ")?;
    let (id, _) = rest.split_once(')')?;
    (!id.is_empty()).then(|| id.to_owned())
}

/// Command Code starts a subagent with `agent` and reads a background one back
/// with `agent_output`.
pub(crate) fn annotate_command_code(
    view: &mut TaskEventView,
    event: &TaskEvent,
    payload: &Payload,
) {
    match text_value(payload.get("title")) {
        Some("agent") => {
            let Some(link) = command_code_launch(event, payload) else {
                return;
            };
            show_launch(view, &link);
            // Progress repeats what the subagent has printed so far.
            if text_value(payload.get("status")) == Some("in_progress") {
                view.minor = Some(true);
            }
            view.subagents.push(link);
        }
        Some("agent_output") => {
            let input = payload.get("rawInput").and_then(Value::as_object);
            let asked = input
                .filter(|input| text_value(input.get("action")) != Some("status"))
                .and_then(|input| string_value(input, &["agent_id"]));
            let Some(id) = asked else {
                show_call(
                    view,
                    "Check subagents",
                    ("Checked", "Checking"),
                    "subagents",
                );
                return;
            };
            let (label, outcome) = command_code_report(event, payload);
            let target = label.as_deref().unwrap_or("subagent");
            show_call(view, "Subagent report", ("Received", "Receiving"), target);
            view.result = outcome.reason.clone();
            if outcome.end == Some(SubagentEnd::Failed) {
                view.phase = EventPhase::Failed;
            }
            view.subagents
                .push(outcome.into_link(id, SubagentRole::Report, label));
        }
        _ => {}
    }
}

#[derive(Default)]
struct Outcome {
    end: Option<SubagentEnd>,
    report: Option<String>,
    reason: Option<String>,
}

impl Outcome {
    /// Reads what a finished Command Code subagent printed. One that gave up
    /// says why in brackets, ahead of whatever it had written by then.
    fn from_text(text: &str) -> Self {
        let text = text
            .split_once("\n<usage>")
            .map_or(text, |(text, _)| text)
            .trim();
        let stopped = text
            .strip_prefix("[sub-agent stopped early: ")
            .and_then(|rest| rest.split_once(']'));
        let (reason, text) = stopped.map_or((None, text), |(reason, rest)| {
            (Some(reason.trim().to_owned()), rest.trim())
        });
        Self {
            end: Some(if reason.is_some() {
                SubagentEnd::Failed
            } else {
                SubagentEnd::Done
            }),
            report: (!text.is_empty()).then(|| text.to_owned()),
            reason,
        }
    }

    /// Reads a failure, which without a reason in brackets is the text itself.
    fn failed(text: &str) -> Self {
        let outcome = Self::from_text(text);
        if outcome.reason.is_some() {
            return outcome;
        }
        Self {
            end: Some(SubagentEnd::Failed),
            report: None,
            reason: outcome.report.and_then(one_line),
        }
    }

    fn into_link(self, id: String, role: SubagentRole, label: Option<String>) -> SubagentLink {
        SubagentLink {
            id,
            role,
            label,
            report: self.report,
            end: self.end,
            reason: self.reason,
        }
    }
}

fn command_code_launch(event: &TaskEvent, payload: &Payload) -> Option<SubagentLink> {
    let call = tool_call_id(payload)?;
    let label = subagent_label(payload.get("rawInput").and_then(Value::as_object));
    let text = acp_content_text(payload);
    let text = text.as_deref();
    // From here on the subagent goes by the id Command Code gave it.
    let background = text
        .filter(|text| text.starts_with("Background agent launched."))
        .and_then(|text| header_value(text, "agent_id"));
    let outcome = if background.is_some() {
        Outcome::default()
    } else if text_value(payload.get("status")) == Some("failed") {
        Outcome::failed(text.unwrap_or_default())
    } else if completed(event, payload) {
        Outcome::from_text(text.unwrap_or_default())
    } else {
        Outcome::default()
    };
    Some(outcome.into_link(background.unwrap_or(call), SubagentRole::Launch, label))
}

/// The label and outcome an `agent_output` call returned: `key: value` lines, a
/// blank line, then the subagent's own words.
fn command_code_report(event: &TaskEvent, payload: &Payload) -> (Option<String>, Outcome) {
    let Some(text) = acp_content_text(payload).filter(|_| completed(event, payload)) else {
        return (None, Outcome::default());
    };
    let (header, body) = text.split_once("\n\n").unwrap_or((&text, ""));
    let outcome = match header_value(header, "status").as_deref() {
        Some("completed") => Outcome::from_text(body),
        Some("failed" | "error") => Outcome::failed(body),
        _ => Outcome::default(),
    };
    (
        header_value(header, "description").and_then(one_line),
        outcome,
    )
}

fn header_value(header: &str, key: &str) -> Option<String> {
    header.lines().find_map(|line| {
        let value = line.strip_prefix(key)?.strip_prefix(':')?.trim();
        (!value.is_empty()).then(|| value.to_owned())
    })
}

/// Antigravity describes a subagent only in the result of the call that starts
/// it, and never says how it ended.
pub(crate) fn antigravity_launch(id: String, payload: &Payload) -> SubagentLink {
    let said = text_value(payload.get("rawOutput"))
        .map(str::to_owned)
        .and_then(one_line);
    let failed = text_value(payload.get("status")) == Some("failed");
    let (label, reason) = if failed { (None, said) } else { (said, None) };
    SubagentLink {
        id,
        role: SubagentRole::Launch,
        label,
        report: None,
        end: failed.then_some(SubagentEnd::Failed),
        reason,
    }
}

/// Writes a launch as the subagent it started, in place of the tool that did.
pub(crate) fn show_launch(view: &mut TaskEventView, link: &SubagentLink) {
    let verbs = if link.end.is_some() {
        ("Ran", "Ran")
    } else {
        ("Started", "Running")
    };
    let target = link.label.as_deref().unwrap_or("subagent");
    show_call(view, "Subagent", verbs, target);
    view.result = link.reason.clone();
    if link.end == Some(SubagentEnd::Failed) {
        view.phase = EventPhase::Failed;
    }
}

fn show_call(view: &mut TaskEventView, title: &str, verbs: (&str, &str), target: &str) {
    let presentation = tool_text(Some(target.to_owned()));
    let complete = view.complete == Some(true);
    view.title = title.to_owned();
    view.verb = Some(if complete { verbs.0 } else { verbs.1 }.to_owned());
    view.target = Some(target.to_owned());
    view.result = None;
    view.detail = presentation_detail(Some(&presentation));
    view.presentation = Some(presentation);
}

/// A launch whose own row failed, or that came with its report, has ended.
pub(crate) fn settle_links(view: &mut TaskEventView) {
    let failed = view.phase == EventPhase::Failed;
    for link in &mut view.subagents {
        if link.end.is_some() || link.role == SubagentRole::Member {
            continue;
        }
        let reported = link
            .report
            .as_deref()
            .is_some_and(|report| !report.trim().is_empty());
        if failed && link.role == SubagentRole::Launch {
            link.end = Some(SubagentEnd::Failed);
        } else if reported {
            link.end = Some(SubagentEnd::Done);
        }
    }
}

/// The subagents of one Codex run. Codex says that a subagent finished without
/// saying which, so only the count can tell that all of them have.
#[derive(Default)]
pub(crate) struct CodexSubagents {
    turn: Option<i64>,
    launched: HashSet<String>,
    /// Messages sent to a subagent, each of which it finishes again.
    interacted: HashSet<String>,
    completed: HashSet<String>,
}

impl CodexSubagents {
    /// Counts an item in. Returns whether it is the completion that accounts
    /// for every subagent so far.
    fn count(&mut self, event: &TaskEvent, item: &Map<String, Value>) -> bool {
        if event.turn_id.is_some() && event.turn_id != self.turn {
            *self = Self {
                turn: event.turn_id,
                ..Self::default()
            };
        }
        if text_value(event.payload.get("type")) != Some("item.completed") {
            return false;
        }
        let Some(id) = string_value(item, &["id"]) else {
            return false;
        };
        let kind = text_value(item.get("kind"));
        match text_value(item.get("type")) {
            Some("sub_agent_activity") if kind == Some("completed") => {
                self.completed.insert(id);
                return self.all_finished();
            }
            Some("sub_agent_activity") if kind == Some("interacted") => {
                self.interacted.insert(id);
            }
            Some("collab_tool_call")
                if text_value(item.get("tool")) == Some("spawn_agent")
                    && text_value(item.get("status")) != Some("failed") =>
            {
                let receivers = item.get("receiver_thread_ids").and_then(Value::as_array);
                let mut threads = receivers
                    .into_iter()
                    .flatten()
                    .filter_map(|id| text_value(Some(id)).map(str::to_owned))
                    .collect::<Vec<_>>();
                if threads.is_empty() {
                    threads.push(id);
                }
                self.launched.extend(threads);
            }
            _ => {}
        }
        false
    }

    fn all_finished(&self) -> bool {
        !self.launched.is_empty()
            && self.completed.len() >= self.launched.len() + self.interacted.len()
    }
}

/// Whether an event's row may say how the subagents above it ended, which
/// takes the turn's earlier subagent items to work out.
pub fn settles_subagents(event: &TaskEvent) -> bool {
    let item = event.payload.get("item");
    text_value(item.and_then(|item| item.get("type"))) == Some("sub_agent_activity")
        || run_ended_cleanly(event).is_some()
}

/// Says how the subagents above this row ended, on the rows that settle it.
pub(crate) fn close_open_subagents(
    view: &mut TaskEventView,
    event: &TaskEvent,
    provider: Provider,
    codex: &mut CodexSubagents,
) {
    if provider == Provider::Codex
        && let Some(item) = event.payload.get("item").and_then(Value::as_object)
    {
        if text_value(item.get("type")) == Some("sub_agent_activity") {
            view.minor = Some(true);
        }
        if codex.count(event, item) {
            view.open_subagents = Some(SubagentEnd::Done);
        }
    }
    let Some(clean) = run_ended_cleanly(event) else {
        return;
    };
    view.open_subagents = Some(match provider {
        Provider::Claude if clean => SubagentEnd::Done,
        Provider::Claude => SubagentEnd::Interrupted,
        Provider::Codex if codex.all_finished() => SubagentEnd::Done,
        _ => SubagentEnd::Unknown,
    });
    *codex = CodexSubagents::default();
}

/// Whether the run this event ends got to its own last word. `None` when the
/// event ends no run.
fn run_ended_cleanly(event: &TaskEvent) -> Option<bool> {
    let completion = event.payload.get("completion");
    let code = text_value(completion.and_then(|completion| completion.get("code")));
    let previous = text_value(event.payload.get("previousState"));
    match event.kind.as_str() {
        "completed" | "blocked" | "needs_input" => Some(code != Some("unfinished")),
        // The next instruction only starts behind a run that completed.
        "follow_up_started" => Some(true),
        "failed" | "cancelled" | "run_interrupted" => Some(false),
        "completion_asserted" if previous == Some("running") => Some(false),
        _ => None,
    }
}
