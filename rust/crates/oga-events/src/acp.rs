//! ACP `session/update` notifications as activity rows.

use std::collections::{BTreeMap, HashMap, HashSet};

use oga_domain::{
    EventKind, EventPhase, PresentationType, Provider, TaskEvent, TaskEventPresentation,
    TaskEventView,
};
use serde_json::{Map, Value};

use crate::{
    ProviderViewOptions, cap, compact_change, compact_output, ends_with_search, exit_code,
    exit_summary, failed_summary, file_presentation, format_cost, format_search_outcome, humanize,
    mcp_result_text, message_presentation, number_f64, number_u64, oga_operation, patch_summary,
    patches::PatchedFiles, presentation_detail, presentation_kind, presentation_target,
    provider_view, reasoning_view, string_value, strip_terminal_codes,
    subagents::launches_opencode2_subagent, text_value,
    tool_presentation as tool_input_presentation, tool_title_with_input, tool_verb_with_input,
    usage_presentation,
};

const CONTEXT_TITLE: &str = "Context";

const SUBJECT_LIMIT: usize = 120;

pub(crate) const RECOVERY_ACTION_ID: &str = "model-response-recovery";

/// The one row every call to Command Code's task tools lands on, so the list
/// reads as a single checklist that moves on instead of one row per step.
const TASK_LIST_ACTION_ID: &str = "task-list";

/// Vendor-namespaced recovery metadata; unknown blocks are ignored.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelRecovery {
    /// The agent has stopped trying and needs something to change.
    pub paused: bool,
    /// A request went through again after the failed ones.
    pub recovered: bool,
    /// Why the provider failed, in the agent's own vocabulary.
    pub cause: Option<String>,
    pub attempt: Option<u64>,
    pub attempt_limit: Option<u64>,
    /// The agent's own line about it, written for a terminal.
    pub message: Option<String>,
}

impl ModelRecovery {
    pub fn from_meta(meta: &Value) -> Option<Self> {
        let recovery = meta.get("fx")?.get("modelResponseRecovery")?;
        let state = text_value(recovery.get("state"));
        Some(Self {
            paused: state == Some("paused"),
            recovered: state == Some("recovered"),
            cause: text_value(recovery.get("cause")).map(str::to_owned),
            attempt: number_u64(recovery.get("attempt")),
            attempt_limit: number_u64(recovery.get("attemptLimit")),
            message: text_value(recovery.get("message"))
                .map(|message| message.trim_matches(['⚠', ' ']).to_owned())
                .filter(|message| !message.is_empty()),
        })
    }

    pub fn rate_limited(&self) -> bool {
        self.paused && self.cause.as_deref() == Some("rate_limited")
    }

    fn title(&self) -> &'static str {
        match self.cause.as_deref() {
            Some("rate_limited") => "Rate limited",
            Some("provider_unavailable") => "Provider unavailable",
            _ => "Provider error",
        }
    }
}

/// OpenCode's own retry state: set while it waits to try a failed request
/// again, and set to null once a request goes through.
enum Retry<'a> {
    Waiting {
        attempt: Option<u64>,
        next_try: Option<&'a str>,
        status: Option<u64>,
        kind: Option<&'a str>,
        message: Option<&'a str>,
    },
    Cleared,
}

impl<'a> Retry<'a> {
    fn from_meta(meta: &'a Value) -> Option<Self> {
        let retry = meta.get("opencode/retry")?;
        if retry.is_null() {
            return Some(Self::Cleared);
        }
        let error = retry.get("error");
        Some(Self::Waiting {
            attempt: number_u64(retry.get("attempt")),
            next_try: text_value(retry.get("nextRetryAt")),
            status: number_u64(error.and_then(|error| error.get("status"))),
            kind: text_value(error.and_then(|error| error.get("type"))),
            message: text_value(error.and_then(|error| error.get("message"))),
        })
    }
}

pub(crate) fn acp_event_view(
    event: &TaskEvent,
    provider: Provider,
    payload: &BTreeMap<String, Value>,
) -> Option<TaskEventView> {
    match text_value(payload.get("sessionUpdate"))? {
        "agent_message_chunk" => Some(message_view(event, provider, payload)),
        "agent_thought_chunk" => Some(reasoning_view(event, provider, chunk_text(payload))),
        // The person's own words, which the task already shows in full. On a
        // restored session the agent replays every one of them, so the row
        // stays out of the story and behind the technical toggle.
        "user_message_chunk" => Some(prompt_view(event, provider, payload)),
        "tool_call" | "tool_call_update" => Some(tool_view(event, provider, payload)),
        "plan" => Some(plan_view(event, provider, payload)),
        "usage_update" => Some(context_view(event, provider, payload)),
        // Session bookkeeping: the agent listing what it can run, and restating
        // the session's own title. Neither is work, and both arrive around the
        // agent's closing words, where an ordinary row would compete with them.
        "available_commands_update" => Some(bookkeeping_view(event, provider, "Commands listed")),
        // Session bookkeeping is also where an agent reports its own model
        // provider failing, and that is the one thing here a reader needs.
        "session_info_update" => Some(
            match payload.get("_meta").and_then(ModelRecovery::from_meta) {
                Some(recovery) if recovery.recovered => {
                    retry_view(event, provider, &Retry::Cleared)
                }
                Some(recovery) => recovery_view(event, provider, &recovery),
                None => match payload.get("_meta").and_then(Retry::from_meta) {
                    Some(retry) => retry_view(event, provider, &retry),
                    None => bookkeeping_view(event, provider, "Session updated"),
                },
            },
        ),
        // The agent restating its model, effort and mode, with the full list
        // of everything each could be set to.
        "config_option_update" => Some(bookkeeping_view(event, provider, "Settings updated")),
        _ => None,
    }
}

fn bookkeeping_view(event: &TaskEvent, provider: Provider, title: &str) -> TaskEventView {
    provider_view(
        event,
        provider,
        EventKind::Lifecycle,
        EventPhase::Info,
        title,
        ProviderViewOptions {
            detail: None,
            presentation: None,
            minor: Some(true),
        },
    )
}

fn retry_view(event: &TaskEvent, provider: Provider, retry: &Retry) -> TaskEventView {
    let (title, phase, detail) = match retry {
        // The row the attempts shared keeps the last detail it was given, so the
        // recovery has to state itself.
        Retry::Cleared => (
            "Retry succeeded",
            EventPhase::Completed,
            Some("Retry succeeded".to_owned()),
        ),
        Retry::Waiting {
            attempt,
            next_try,
            status,
            kind,
            message,
        } => {
            let title =
                if *status == Some(429) || kind.is_some_and(|kind| kind.contains("rate-limit")) {
                    "Rate limited"
                } else if *status == Some(503) {
                    "Provider unavailable"
                } else {
                    "Provider error"
                };
            let wait = next_try
                .and_then(|next| seconds_between(&event.created_at, next))
                .map(|seconds| format!("next try in {seconds}s"));
            let parts = [
                Some(title.to_owned()),
                Some(match attempt {
                    Some(attempt) => format!("retrying, attempt {attempt}"),
                    None => "retrying".to_owned(),
                }),
                wait,
                message
                    .map(|message| message.trim().trim_end_matches('.').to_owned())
                    .filter(|message| !message.is_empty())
                    .map(|message| cap(&message, SUBJECT_LIMIT).0),
            ];
            (
                title,
                EventPhase::Info,
                Some(parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")),
            )
        }
    };
    let mut view = provider_view(
        event,
        provider,
        EventKind::Lifecycle,
        phase,
        title,
        ProviderViewOptions {
            detail,
            presentation: None,
            minor: None,
        },
    );
    view.action_id = Some(RECOVERY_ACTION_ID.to_owned());
    view.source_id = Some(Some(RECOVERY_ACTION_ID.to_owned()));
    view
}

/// Whole seconds from one `YYYY-MM-DDTHH:MM:SS[.fff]Z` stamp to a later one.
fn seconds_between(from: &str, to: &str) -> Option<u64> {
    fn epoch(stamp: &str) -> Option<i64> {
        let (date, time) = stamp.strip_suffix('Z')?.split_once('T')?;
        let mut date = date.split('-').map(|part| part.parse::<i64>().ok());
        let (year, month, day) = (date.next()??, date.next()??, date.next()??);
        let mut time = time.split(':');
        let hours: i64 = time.next()?.parse().ok()?;
        let minutes: i64 = time.next()?.parse().ok()?;
        let seconds: f64 = time.next()?.parse().ok()?;
        let year = if month <= 2 { year - 1 } else { year };
        let era = year.div_euclid(400);
        let year_of_era = year - era * 400;
        let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        let days = era * 146_097 + day_of_era - 719_468;
        Some(days * 86_400 + hours * 3_600 + minutes * 60 + seconds.round() as i64)
    }
    u64::try_from(epoch(to)? - epoch(from)?).ok()
}

fn recovery_view(event: &TaskEvent, provider: Provider, recovery: &ModelRecovery) -> TaskEventView {
    let title = recovery.title();
    let stage = match (recovery.paused, recovery.attempt, recovery.attempt_limit) {
        (true, _, Some(limit)) => format!("stopped after {limit} attempts"),
        (true, _, None) => "stopped".to_owned(),
        (false, Some(attempt), Some(limit)) => format!("retrying, attempt {attempt} of {limit}"),
        (false, _, _) => "retrying".to_owned(),
    };
    let mut view = provider_view(
        event,
        provider,
        EventKind::Lifecycle,
        if recovery.paused {
            EventPhase::Failed
        } else {
            EventPhase::Info
        },
        title,
        ProviderViewOptions {
            detail: Some(format!("{title} · {stage}")),
            presentation: None,
            minor: None,
        },
    );
    view.result = recovery
        .message
        .as_deref()
        .filter(|_| recovery.paused)
        .map(|message| cap(message, SUBJECT_LIMIT).0);
    view.action_id = Some(RECOVERY_ACTION_ID.to_owned());
    view.source_id = Some(Some(RECOVERY_ACTION_ID.to_owned()));
    view
}

fn chunk_text(payload: &BTreeMap<String, Value>) -> Option<String> {
    let content = payload.get("content")?;
    if text_value(content.get("type")) != Some("text") {
        return None;
    }
    // Chunks are slices of one text, so spaces and line breaks at their edges
    // are part of it and are kept exactly as sent.
    content
        .get("text")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn message_view(
    event: &TaskEvent,
    provider: Provider,
    payload: &BTreeMap<String, Value>,
) -> TaskEventView {
    let text = chunk_text(payload);
    let mut view = provider_view(
        event,
        provider,
        EventKind::Message,
        EventPhase::Info,
        "Agent message",
        ProviderViewOptions {
            detail: text.clone(),
            presentation: text.map(message_presentation),
            minor: None,
        },
    );
    view.complete = Some(true);
    view
}

fn prompt_view(
    event: &TaskEvent,
    provider: Provider,
    payload: &BTreeMap<String, Value>,
) -> TaskEventView {
    let text = chunk_text(payload);
    provider_view(
        event,
        provider,
        EventKind::Message,
        EventPhase::Info,
        "Prompt",
        ProviderViewOptions {
            detail: text.clone(),
            presentation: text.map(message_presentation),
            minor: Some(true),
        },
    )
}

#[derive(PartialEq)]
enum Subject {
    File,
    Command,
    Other,
}

struct Category {
    title: &'static str,
    done: &'static str,
    doing: &'static str,
    subject: Subject,
}

fn category(kind: Option<&str>) -> Category {
    match kind {
        Some("read") => Category {
            title: "Read file",
            done: "Read",
            doing: "Read",
            subject: Subject::File,
        },
        Some("edit") => Category {
            title: "Edit file",
            done: "Edited",
            doing: "Edited",
            subject: Subject::File,
        },
        Some("delete") => Category {
            title: "Delete file",
            done: "Deleted",
            doing: "Deleting",
            subject: Subject::File,
        },
        Some("move") => Category {
            title: "Move file",
            done: "Moved",
            doing: "Moving",
            subject: Subject::File,
        },
        Some("search") => Category {
            title: "Search",
            done: "Searched",
            doing: "Searching",
            subject: Subject::Other,
        },
        Some("execute") => Category {
            title: "Run command",
            done: "Ran",
            doing: "Running",
            subject: Subject::Command,
        },
        Some("fetch") => Category {
            title: "Fetch page",
            done: "Fetched",
            doing: "Fetching",
            subject: Subject::Other,
        },
        Some("switch_mode") => Category {
            title: "Change mode",
            done: "Changed",
            doing: "Changing",
            subject: Subject::Other,
        },
        // A call that names neither a kind nor a title says only that the
        // worker did something.
        _ => Category {
            title: "Activity",
            done: "Used",
            doing: "Using",
            subject: Subject::Other,
        },
    }
}

fn tool_view(
    event: &TaskEvent,
    provider: Provider,
    payload: &BTreeMap<String, Value>,
) -> TaskEventView {
    let kind = text_value(payload.get("kind"));
    let status = text_value(payload.get("status"));
    let complete = matches!(status, Some("completed" | "failed"));
    let mut phase = match status {
        Some("failed") => EventPhase::Failed,
        Some("completed") => EventPhase::Completed,
        _ => EventPhase::Started,
    };
    let cursor_error = cursor_error(provider, payload);
    if cursor_error.is_some() {
        phase = EventPhase::Failed;
    }
    let subject = text_value(payload.get("title"))
        .map(|title| cap(title.trim(), SUBJECT_LIMIT).0)
        .filter(|title| !title.is_empty());

    // A thinking call is the model reasoning out loud through a tool. It reads
    // as thinking, so it folds in with the thought chunks around it.
    if kind == Some("think") && !launches_opencode2_subagent(provider, payload) {
        let mut view = reasoning_view(event, provider, subject);
        view.action_id = tool_call_id(payload);
        view.source_id = Some(tool_call_id(payload));
        view.complete = Some(complete);
        return view;
    }

    if let Some(items) = todo_items(payload) {
        let task_call = is_task_call(payload);
        let mut view = todo_view(event, provider, items, Some(complete || task_call));
        view.action_id = if task_call {
            Some(TASK_LIST_ACTION_ID.to_owned())
        } else {
            tool_call_id(payload)
        };
        view.source_id = Some(tool_call_id(payload));
        return view;
    }

    if let Some(view) = named_tool_view(event, provider, payload, complete, phase) {
        return view;
    }

    let category = category(kind);
    let mut presentation = tool_presentation(provider, &category, payload, subject.clone());
    if cursor_error.is_some() {
        presentation.outcome = cursor_error;
    } else if is_unreported_cursor_edit(provider, payload) {
        presentation.outcome = Some("No change reported".to_owned());
    }
    if phase == EventPhase::Failed && presentation.outcome.is_none() {
        presentation.outcome = plain_reason(payload);
    }
    if category.subject == Subject::Command {
        match command_exit(provider, payload) {
            Some(exit) if exit.is_empty_search(provider, payload) => {
                presentation.outcome = exit.output;
            }
            // A command that ran but exited non-zero is a failed call, whatever
            // status the agent reports for the call itself.
            Some(exit) if exit.code != 0 => {
                phase = EventPhase::Failed;
                presentation.exit_code = Some(exit.code);
                presentation.outcome = Some(exit_summary(exit.code, exit.output.as_deref()));
            }
            Some(_) => {}
            // Command Code writes an exit code only when it is not zero, and a
            // pipe ends with its last program's code, so a failing test run
            // piped into another program shows only in its own summary line.
            None if provider == Provider::CommandCode && phase == EventPhase::Completed => {
                if let Some(summary) = result_text(payload)
                    .as_deref()
                    .and_then(failed_test_summary)
                {
                    phase = EventPhase::Failed;
                    presentation.outcome = Some(failed_summary(&summary));
                }
            }
            None => {}
        }
    }
    // Nothing but the agent's own title says what an uncategorised call did,
    // so that title names the row.
    let uncategorised =
        category.subject == Subject::Other && kind.is_none_or(|kind| kind == "other");
    let title = match subject.clone().filter(|_| uncategorised) {
        Some(agent_title) => agent_title,
        None => category.title.to_owned(),
    };
    let mut view = provider_view(
        event,
        provider,
        presentation_kind(&presentation),
        phase,
        &title,
        ProviderViewOptions {
            detail: presentation_detail(Some(&presentation)),
            presentation: Some(presentation.clone()),
            minor: None,
        },
    );
    view.verb = Some(
        if complete {
            category.done
        } else {
            category.doing
        }
        .to_owned(),
    );
    view.target = presentation_target(Some(&presentation));
    view.result = presentation.outcome.clone();
    view.complete = Some(complete);
    view.action_id = tool_call_id(payload);
    view.source_id = Some(tool_call_id(payload));
    view
}

fn meta_tool_name(payload: &BTreeMap<String, Value>) -> Option<String> {
    let name = payload.get("_meta")?.get("claudeCode")?.get("toolName");
    text_value(name).map(str::to_owned)
}

/// The tool a call ran: Claude names it in its metadata, the rest only in the
/// call's title.
pub(crate) fn tool_name(payload: &BTreeMap<String, Value>) -> Option<String> {
    meta_tool_name(payload)
        .or_else(|| text_value(payload.get(TOOL_NAME)).map(str::to_owned))
        .or_else(|| text_value(payload.get("title")).map(str::to_owned))
}

/// The tools whose own title is no use to a reader, and whose input says what
/// they did. Anything with a file, command, or diff of its own stays on the
/// kind-driven path.
fn is_named_tool(tool: &str) -> bool {
    oga_operation(tool).is_some()
        || tool.starts_with("mcp__")
        || matches!(
            tool.to_ascii_lowercase().as_str(),
            "skill"
                | "activate_skill"
                | "websearch"
                | "webfetch"
                | "glob"
                | "grep"
                | "execute"
                | "question"
                | "invalid"
                | "sendmessage"
                | "monitor"
                | "schedulewakeup"
                | "taskstop"
                | "toolsearch"
                | "listagents"
                | "subagenthandback"
        )
}

struct Named {
    title: String,
    verbs: (String, String),
    presentation: TaskEventPresentation,
    failed: bool,
}

fn first_line(text: &str) -> Option<String> {
    text.lines()
        .map(|line| line.trim().trim_start_matches('#').trim())
        .find(|line| !line.is_empty())
        .map(|line| cap(line, SUBJECT_LIMIT).0)
}

pub(crate) fn tool_text(text: Option<String>) -> TaskEventPresentation {
    let mut presentation = usage_presentation();
    presentation.kind = PresentationType::Tool;
    presentation.text = text;
    presentation
}

fn wake_delay(seconds: u64) -> String {
    let (count, unit) = if seconds >= 3600 && seconds.is_multiple_of(3600) {
        (seconds / 3600, "hour")
    } else if seconds >= 60 {
        (seconds.div_ceil(60), "minute")
    } else {
        (seconds, "second")
    };
    format!("in {count} {unit}{}", if count == 1 { "" } else { "s" })
}

fn named_tool(
    payload: &BTreeMap<String, Value>,
    tool: &str,
    input: Option<&Map<String, Value>>,
    failed: bool,
) -> Option<Named> {
    let empty = Map::new();
    let fields = input.unwrap_or(&empty);
    let result = result_text(payload);
    let lower = tool.to_ascii_lowercase();
    let custom = |title: &str, verbs: (&str, &str), presentation| {
        Some(Named {
            title: title.to_owned(),
            verbs: (verbs.0.to_owned(), verbs.1.to_owned()),
            presentation,
            failed,
        })
    };
    match lower.as_str() {
        "execute" => {
            let code = string_value(fields, &["code"])?;
            let mut presentation = usage_presentation();
            presentation.kind = PresentationType::Command;
            presentation.text = first_line(&code);
            presentation.command = Some(code);
            presentation.outcome = result.as_deref().and_then(compact_output);
            return custom("Run code", ("Ran", "Running"), presentation);
        }
        "question" => {
            let asked = fields
                .get("questions")
                .and_then(Value::as_array)
                .and_then(|questions| questions.first())
                .and_then(Value::as_object);
            let text = asked.and_then(|asked| {
                let question = string_value(asked, &["question"]);
                match (string_value(asked, &["header"]), question) {
                    (Some(header), Some(question)) => Some(format!("{header} — {question}")),
                    (header, question) => question.or(header),
                }
            });
            let mut presentation = tool_text(text.map(|text| cap(&text, SUBJECT_LIMIT).0));
            // The agent's own line about an unanswered question is written for
            // the agent, not for the person who never saw it.
            presentation.outcome = if failed {
                Some("No answer".to_owned())
            } else {
                result.as_deref().and_then(compact_output)
            };
            return custom("Ask question", ("Asked", "Asking"), presentation);
        }
        "invalid" => {
            let mut presentation = tool_text(string_value(fields, &["tool"]));
            presentation.outcome = string_value(fields, &["error"])
                .as_deref()
                .and_then(first_line)
                .or_else(|| result.as_deref().and_then(first_line));
            return Some(Named {
                title: "Invalid tool".to_owned(),
                verbs: ("Used".to_owned(), "Using".to_owned()),
                presentation,
                failed: true,
            });
        }
        "sendmessage" => {
            let text = string_value(fields, &["message", "summary"])
                .as_deref()
                .and_then(first_line);
            return custom("Send message", ("Messaged", "Messaging"), tool_text(text));
        }
        "subagenthandback" => {
            let text = string_value(fields, &["message"])
                .as_deref()
                .and_then(first_line);
            return custom(
                "Subagent report",
                ("Received", "Receiving"),
                tool_text(text),
            );
        }
        "monitor" => {
            let text = string_value(fields, &["description", "command"])
                .map(|text| cap(&text, SUBJECT_LIMIT).0);
            return custom("Watch command", ("Watched", "Watching"), tool_text(text));
        }
        "schedulewakeup" => {
            let text = number_u64(fields.get("delaySeconds"))
                .map(wake_delay)
                .or_else(|| string_value(fields, &["reason"]));
            return custom(
                "Schedule wake-up",
                ("Scheduled", "Scheduling"),
                tool_text(text),
            );
        }
        "taskstop" => {
            return custom(
                "Stop background task",
                ("Stopped", "Stopping"),
                tool_text(Some("background task".to_owned())),
            );
        }
        "listagents" => {
            return custom(
                "List agents",
                ("Listed", "Listing"),
                tool_text(Some("running agents".to_owned())),
            );
        }
        "toolsearch" => {
            let query = string_value(fields, &["query"])?;
            let text = match query.strip_prefix("select:") {
                Some(names) => names
                    .split(',')
                    .map(|name| humanize(name.trim().rsplit("__").next().unwrap_or(name)))
                    .collect::<Vec<_>>()
                    .join(", "),
                None => query,
            };
            return custom(
                "Load tools",
                ("Loaded", "Loading"),
                tool_text(Some(cap(&text, SUBJECT_LIMIT).0)),
            );
        }
        _ => {}
    }

    let mut state = Map::new();
    if let Some(text) = &result {
        state.insert("output".to_owned(), Value::String(text.clone()));
    }
    if let Some(metadata) = payload
        .get("rawOutput")
        .and_then(|output| output.get("metadata"))
    {
        state.insert("metadata".to_owned(), metadata.clone());
    }
    if let Some(title) = payload.get("title") {
        state.insert("title".to_owned(), title.clone());
    }
    let mut presentation =
        tool_input_presentation(tool, fields, Some(&state)).unwrap_or_else(|| tool_text(None));
    if presentation.outcome.is_none() && !matches!(lower.as_str(), "skill" | "activate_skill") {
        presentation.outcome = result.as_deref().and_then(compact_output);
    }
    Some(Named {
        title: tool_title_with_input(tool, input),
        verbs: (
            tool_verb_with_input(tool, input, true),
            tool_verb_with_input(tool, input, false),
        ),
        presentation,
        failed,
    })
}

fn named_tool_view(
    event: &TaskEvent,
    provider: Provider,
    payload: &BTreeMap<String, Value>,
    complete: bool,
    phase: EventPhase,
) -> Option<TaskEventView> {
    let tool = tool_name(payload)
        .map(|tool| cursor_tool_alias(provider, tool))
        .filter(|tool| is_named_tool(tool))?;
    let input = payload.get("rawInput").and_then(Value::as_object);
    let scoped = cursor_search_scope(provider, payload, input);
    let named = named_tool(
        payload,
        &tool,
        scoped.as_ref().or(input),
        phase == EventPhase::Failed,
    )?;
    let mut presentation = named.presentation;
    if provider == Provider::Cursor && presentation.outcome.is_none() {
        presentation.outcome =
            cursor_error(provider, payload).or_else(|| cursor_search_outcome(payload));
    }
    let phase = if named.failed {
        EventPhase::Failed
    } else {
        phase
    };
    let mut view = provider_view(
        event,
        provider,
        presentation_kind(&presentation),
        phase,
        &named.title,
        ProviderViewOptions {
            detail: presentation_detail(Some(&presentation)),
            presentation: Some(presentation.clone()),
            minor: None,
        },
    );
    view.verb = Some(if complete {
        named.verbs.0
    } else {
        named.verbs.1
    });
    view.target = presentation_target(Some(&presentation));
    view.result = presentation.outcome.clone();
    view.complete = Some(complete || named.failed);
    view.action_id = tool_call_id(payload);
    view.source_id = Some(tool_call_id(payload));
    Some(view)
}

pub(crate) fn tool_call_id(payload: &BTreeMap<String, Value>) -> Option<String> {
    text_value(payload.get("toolCallId"))
        .map(str::to_owned)
        .filter(|id| !id.is_empty())
}

const TOOL_NAME: &str = "toolName";

const CALL_FIELDS: [&str; 6] = ["kind", "status", "title", "name", "locations", "rawInput"];

#[derive(Default)]
pub(crate) struct AcpCalls {
    known: HashMap<(Option<i64>, String), Map<String, Value>>,
    tasks: TaskList,
}

/// The checklist Command Code builds one call at a time: `task_create` adds a
/// step and `task_update` moves one, so the list only exists across calls.
#[derive(Default)]
struct TaskList {
    steps: Vec<TaskStep>,
    /// The calls already counted, so an update repeated after the call ended
    /// does not move a step twice.
    applied: HashSet<(Option<i64>, String)>,
}

struct TaskStep {
    id: String,
    subject: String,
    status: String,
}

impl TaskList {
    fn apply(&mut self, tool: &str, input: &Map<String, Value>, result: Option<&str>) {
        match tool {
            "task_create" => {
                let Some(subject) = string_value(input, &["subject"]) else {
                    return;
                };
                let id = result
                    .and_then(created_task_id)
                    .unwrap_or_else(|| (self.steps.len() + 1).to_string());
                self.steps.retain(|step| step.id != id);
                self.steps.push(TaskStep {
                    id,
                    subject,
                    status: "pending".to_owned(),
                });
            }
            _ => {
                let Some(id) = task_id(input) else {
                    return;
                };
                let Some(at) = self.steps.iter().position(|step| step.id == id) else {
                    return;
                };
                match text_value(input.get("status")) {
                    Some("deleted") => {
                        self.steps.remove(at);
                        return;
                    }
                    Some(status @ ("pending" | "in_progress" | "completed")) => {
                        self.steps[at].status = status.to_owned();
                    }
                    _ => {}
                }
                if let Some(subject) = string_value(input, &["subject"]) {
                    self.steps[at].subject = subject;
                }
            }
        }
    }

    fn items(&self) -> Value {
        Value::Array(
            self.steps
                .iter()
                .map(|step| serde_json::json!({"content": step.subject, "status": step.status}))
                .collect(),
        )
    }
}

/// The number Command Code gave a new step: "Task #3 created: …".
fn created_task_id(result: &str) -> Option<String> {
    let rest = result.trim_start().strip_prefix("Task #")?;
    let id = rest
        .split(|character: char| !character.is_ascii_alphanumeric())
        .next()?;
    (!id.is_empty()).then(|| id.to_owned())
}

fn task_id(input: &Map<String, Value>) -> Option<String> {
    match input.get("taskId")? {
        Value::String(id) => Some(id.trim_start_matches('#').to_owned()),
        Value::Number(id) => Some(id.to_string()),
        _ => None,
    }
}

fn is_task_tool(tool: &str) -> bool {
    matches!(tool, "task_create" | "task_update")
}

/// Whether the call is one of Command Code's task tools, whose rows carry the
/// whole checklist rather than the step they touched.
fn is_task_call(payload: &BTreeMap<String, Value>) -> bool {
    tool_name(payload).is_some_and(|tool| is_task_tool(&tool))
}

impl AcpCalls {
    /// Fills an update in from the call it belongs to. Returns whether the
    /// event is a task-tool call that now carries the whole checklist.
    pub(crate) fn patch(&mut self, event: &mut TaskEvent) -> bool {
        let update = text_value(event.payload.get("sessionUpdate"));
        if !matches!(update, Some("tool_call" | "tool_call_update")) {
            return false;
        }
        let Some(id) = tool_call_id(&event.payload) else {
            return false;
        };
        let known = self.known.entry((event.turn_id, id.clone())).or_default();
        if update == Some("tool_call") {
            known.clear();
        }
        // An agent renames a call when it settles ("Loaded skill: ux"), so the
        // name it first gave is the one that says which tool ran.
        if let Some(name) = tool_name(&event.payload)
            && (!known.contains_key(TOOL_NAME) || meta_tool_name(&event.payload).is_some())
        {
            known.insert(TOOL_NAME.to_owned(), Value::String(name));
        }
        if let Some(name) = known.get(TOOL_NAME) {
            event.payload.insert(TOOL_NAME.to_owned(), name.clone());
        }
        for field in CALL_FIELDS {
            match event.payload.get(field) {
                Some(value) => {
                    known.insert(field.to_owned(), value.clone());
                }
                None => {
                    if let Some(value) = known.get(field) {
                        event.payload.insert(field.to_owned(), value.clone());
                    }
                }
            }
        }
        self.carry_task_list(event, &id)
    }

    fn carry_task_list(&mut self, event: &mut TaskEvent, id: &str) -> bool {
        let Some(tool) = tool_name(&event.payload).filter(|tool| is_task_tool(tool)) else {
            return false;
        };
        let Some(input) = event.payload.get("rawInput").and_then(Value::as_object) else {
            return false;
        };
        let mut input = input.clone();
        let call = (event.turn_id, id.to_owned());
        if text_value(event.payload.get("status")) == Some("completed")
            && !self.tasks.applied.contains(&call)
        {
            self.tasks
                .apply(&tool, &input, result_text(&event.payload).as_deref());
            self.tasks.applied.insert(call);
        }
        input.insert("todos".to_owned(), self.tasks.items());
        event
            .payload
            .insert("rawInput".to_owned(), Value::Object(input));
        true
    }
}

fn tool_presentation(
    provider: Provider,
    category: &Category,
    payload: &BTreeMap<String, Value>,
    subject: Option<String>,
) -> TaskEventPresentation {
    let cursor = provider == Provider::Cursor;
    let raw_input = payload.get("rawInput").and_then(Value::as_object);
    let diff = diff_content(payload);
    let located = || {
        if matches!(provider, Provider::Cursor | Provider::Claude) {
            location_file(payload)
        } else {
            location_path(payload)
        }
    };
    let mut presentation = usage_presentation();
    presentation.outcome = outcome(payload);
    if cursor && category.subject == Subject::Command && presentation.outcome.is_none() {
        presentation.outcome = command_stream(payload, false)
            .as_deref()
            .and_then(compact_output);
    }

    if category.subject == Subject::File {
        let patched = PatchedFiles::of(payload);
        if let Some(files) = patched.as_ref().filter(|files| files.paths.len() > 1) {
            presentation.kind = PresentationType::File;
            presentation.text = Some(cap(&files_summary(&files.paths), SUBJECT_LIMIT).0);
            presentation.change = files.size();
            presentation.outcome = None;
            return presentation;
        }
        let path = diff
            .and_then(|diff| text_value(diff.get("path")))
            .map(str::to_owned)
            .or_else(&located)
            .or_else(|| {
                raw_input.and_then(|input| string_value(input, &["filePath", "file_path", "path"]))
            });
        let patch = raw_input.and_then(patch_summary);
        let path = path
            .or_else(|| patch.as_ref().map(|patch| patch.paths[0].clone()))
            .or_else(|| patched.as_ref().map(|files| files.paths[0].clone()));
        if path.is_none()
            && let Some(files) = raw_input.and_then(|input| path_list(input, "paths"))
        {
            presentation.kind = PresentationType::Tool;
            presentation.text = Some(cap(&files_summary(&files), SUBJECT_LIMIT).0);
            return presentation;
        }
        if let Some(path) = path {
            let mut file = file_presentation(path.clone());
            file.outcome = content_text(payload)
                .and_then(|text| outcome_beyond_path(text.trim(), &path))
                .map(|outcome| cap(&outcome, SUBJECT_LIMIT).0);
            if cursor && file.outcome.is_none() {
                file.outcome = subject.as_deref().and_then(read_range);
            }
            file.change = patched
                .as_ref()
                .and_then(PatchedFiles::size)
                .or_else(|| {
                    let diff = diff?;
                    if cursor {
                        cursor_change_summary(diff)
                    } else {
                        change_summary(diff)
                    }
                })
                .or_else(|| patch.as_ref().and_then(|patch| patch.change()))
                .or_else(|| {
                    raw_input
                        .and_then(|input| string_value(input, &["content"]))
                        .map(|content| line_count(&content))
                });
            return file;
        }
    }
    if category.subject == Subject::Command
        && let Some(command) = raw_input
            .and_then(|input| string_value(input, &["command", "cmd"]))
            .or_else(|| subject.clone())
    {
        presentation.kind = PresentationType::Command;
        presentation.text = Some(cap(&command, SUBJECT_LIMIT).0);
        presentation.command = Some(command);
        return presentation;
    }
    presentation.kind = PresentationType::Tool;
    // Before its path arrives, Cursor names a file call only by what it does
    // ("Edit File"), which is no target.
    let subject = subject.filter(|_| !(cursor && category.subject == Subject::File));
    presentation.text = if category.title == "Search" {
        raw_input
            .and_then(search_subject)
            .or_else(|| subject.map(|title| title.trim_start_matches("Search: ").to_owned()))
    } else {
        subject
    }
    .or_else(located);
    presentation
}

/// What a search looked for and where: "pattern in path".
fn search_subject(input: &Map<String, Value>) -> Option<String> {
    let pattern = string_value(input, &["pattern", "query"])?;
    let place = string_value(input, &["path", "glob"]);
    Some(match place {
        Some(place) => format!("{pattern} in {place}"),
        None => pattern,
    })
}

fn path_list(input: &Map<String, Value>, key: &str) -> Option<Vec<String>> {
    let paths = input
        .get(key)?
        .as_array()?
        .iter()
        .filter_map(|path| path.as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    (!paths.is_empty()).then_some(paths)
}

/// Several files read in one call: how many, and the first few by name.
fn files_summary(paths: &[String]) -> String {
    const NAMED: usize = 3;
    let names = paths
        .iter()
        .take(NAMED)
        .map(|path| path.rsplit('/').next().unwrap_or(path))
        .collect::<Vec<_>>()
        .join(", ");
    match paths.len() {
        1 => names,
        count if count > NAMED => format!("{count} files \u{b7} {names} +{} more", count - NAMED),
        count => format!("{count} files \u{b7} {names}"),
    }
}

/// What an agent's note about a file change adds to the path the row already
/// names: "Edited /repo/a.rs (1 replacement)" is "1 replacement".
fn outcome_beyond_path(outcome: &str, path: &str) -> Option<String> {
    let first = outcome.lines().next().unwrap_or(outcome).trim();
    let Some((verb, rest)) = first.split_once(path) else {
        return Some(outcome.to_owned());
    };
    let rest = rest.trim();
    if verb.trim().contains(' ') {
        return Some(outcome.to_owned());
    }
    if rest.is_empty() {
        return None;
    }
    match rest
        .strip_prefix('(')
        .and_then(|rest| rest.strip_suffix(')'))
    {
        Some(note) => Some(note.to_owned()),
        None => Some(outcome.to_owned()),
    }
}

/// The line a failing test run ends with, when the output holds one.
fn failed_test_summary(output: &str) -> Option<String> {
    output
        .lines()
        .map(|line| strip_terminal_codes(line).trim().to_owned())
        .find(|line| line.starts_with("test result: FAILED"))
        .map(|line| cap(&line, SUBJECT_LIMIT).0)
}

fn location_path(payload: &BTreeMap<String, Value>) -> Option<String> {
    let locations = payload.get("locations")?.as_array()?;
    let first = locations.first()?;
    let path = text_value(first.get("path"))?;
    match number_u64(first.get("line")) {
        Some(line) => Some(format!("{path}:{line}")),
        None => Some(path.to_owned()),
    }
}

fn diff_content(payload: &BTreeMap<String, Value>) -> Option<&Map<String, Value>> {
    payload
        .get("content")?
        .as_array()?
        .iter()
        .filter_map(Value::as_object)
        .find(|entry| text_value(entry.get("type")) == Some("diff"))
}

fn change_summary(diff: &Map<String, Value>) -> Option<String> {
    let new_text = text_value(diff.get("newText"))?;
    match text_value(diff.get("oldText")) {
        Some(old_text) => Some(compact_change(old_text, new_text)),
        None => Some(line_count(new_text)),
    }
}

fn line_count(text: &str) -> String {
    let lines = text.lines().count().max(1);
    format!("{lines} line{}", if lines == 1 { "" } else { "s" })
}

fn outcome(payload: &BTreeMap<String, Value>) -> Option<String> {
    let text = content_text(payload)?;
    Some(cap(text.trim(), SUBJECT_LIMIT).0)
}

fn content_text(payload: &BTreeMap<String, Value>) -> Option<&str> {
    payload
        .get("content")?
        .as_array()?
        .iter()
        .filter_map(Value::as_object)
        .filter(|entry| text_value(entry.get("type")) == Some("content"))
        .filter_map(|entry| {
            let block = entry.get("content")?;
            (text_value(block.get("type")) == Some("text"))
                .then(|| text_value(block.get("text")))
                .flatten()
        })
        .find(|text| !text.trim().is_empty())
}

/// What a call returned: its content blocks, or the raw output an agent sends
/// instead when it has no blocks to send.
fn result_text(payload: &BTreeMap<String, Value>) -> Option<String> {
    content_text(payload)
        .map(str::to_owned)
        .or_else(|| payload.get("rawOutput").and_then(mcp_result_text))
}

/// How a command ended, and what it printed.
struct CommandExit {
    code: i64,
    output: Option<String>,
}

impl CommandExit {
    /// A search that matches nothing exits with 1, which is an answer rather
    /// than a failure. Command Code says so in words, for any command.
    fn is_empty_search(&self, provider: Provider, payload: &BTreeMap<String, Value>) -> bool {
        let is_search = payload
            .get("rawInput")
            .and_then(Value::as_object)
            .and_then(|input| string_value(input, &["command", "cmd"]))
            .is_none_or(|command| ends_with_search(&command));
        provider == Provider::CommandCode
            && self.code == 1
            && self.output.as_deref() == Some("No matches found")
            && is_search
    }
}

fn command_exit(provider: Provider, payload: &BTreeMap<String, Value>) -> Option<CommandExit> {
    if let Some(exit) = printed_exit(provider, payload) {
        return Some(exit);
    }
    let output = content_text(payload)
        .filter(|text| !text.starts_with("Exited with code "))
        .map(str::to_owned)
        .or_else(|| {
            (provider == Provider::Cursor)
                .then(|| command_stream(payload, true))
                .flatten()
        });
    reported_exit_code(payload).map(|code| CommandExit { code, output })
}

fn reported_exit_code(payload: &BTreeMap<String, Value>) -> Option<i64> {
    let from_output = payload
        .get("rawOutput")
        .and_then(Value::as_object)
        .and_then(|output| {
            exit_code(output).or_else(|| output.get("exitCode").and_then(Value::as_i64))
        });
    from_output.or_else(|| {
        payload
            .get("content")?
            .as_array()?
            .iter()
            .filter_map(|entry| text_value(entry.get("content")?.get("text")))
            .find_map(|text| text.strip_prefix("Exited with code ")?.trim().parse().ok())
    })
}

/// The exit code an agent writes on the first line, above the output: Command
/// Code as `Exit code: 1` or `Exit code: 1 (reason)`, and Claude as
/// `Exit code 1` inside a code fence, only on a call it reports as failed.
/// Any later line belongs to what the command printed.
fn printed_exit(provider: Provider, payload: &BTreeMap<String, Value>) -> Option<CommandExit> {
    let status = text_value(payload.get("status"));
    let text = content_text(payload)?;
    let (label, text) = match (provider, status) {
        (Provider::CommandCode, Some("completed" | "failed")) => ("Exit code: ", text),
        (Provider::Claude, Some("failed")) => ("Exit code ", without_fence(text)),
        _ => return None,
    };
    let (first, printed) = text.split_once('\n').unwrap_or((text, ""));
    let exit = first.trim_end().strip_prefix(label)?;
    let (code, reason) = match exit.split_once(' ') {
        Some((code, reason)) => (code, reason.strip_prefix('(')?.strip_suffix(')')?),
        None => (exit, ""),
    };
    let output = [printed.trim(), reason]
        .into_iter()
        .find(|text| !text.is_empty())
        .map(str::to_owned);
    Some(CommandExit {
        code: code.parse().ok()?,
        output,
    })
}

/// The text inside a Markdown code fence, or the text itself without one.
fn without_fence(text: &str) -> &str {
    text.strip_prefix("```")
        .and_then(|rest| rest.split_once('\n'))
        .map_or(text, |(_, body)| {
            body.trim_end().trim_end_matches('`').trim_end()
        })
}

/// The line range a Cursor read names in its title: "Read a.rs (281 - 730)".
fn read_range(title: &str) -> Option<String> {
    let range = title.trim_end().strip_suffix(')')?.rsplit_once(" (")?.1;
    let (from, to) = range.split_once(" - ")?;
    let (from, to) = (
        from.trim().parse::<u64>().ok()?,
        to.trim().parse::<u64>().ok()?,
    );
    Some(format!("lines {from}\u{2013}{to}"))
}

/// A file call's path without a line. Cursor counts lines from zero, and
/// Claude sends line 1 for a whole file, so neither line says where to look.
fn location_file(payload: &BTreeMap<String, Value>) -> Option<String> {
    let first = payload.get("locations")?.as_array()?.first()?;
    text_value(first.get("path")).map(str::to_owned)
}

/// What a Cursor command printed, from the stream that says most about it: its
/// errors when `errors_first`, else its standard output. The other stream
/// stands in when that one is empty.
fn command_stream(payload: &BTreeMap<String, Value>, errors_first: bool) -> Option<String> {
    let output = payload.get("rawOutput")?.as_object()?;
    let stream = |key: &str| {
        text_value(output.get(key))
            .filter(|text| !text.trim().is_empty())
            .map(str::to_owned)
    };
    if errors_first {
        stream("stderr").or_else(|| stream("stdout"))
    } else {
        stream("stdout").or_else(|| stream("stderr"))
    }
}

/// The reason a failed call gives as plain text in place of a result.
fn plain_reason(payload: &BTreeMap<String, Value>) -> Option<String> {
    text_value(payload.get("rawOutput")).and_then(first_line)
}

/// Why a Cursor call failed. Cursor reports such a call as completed and puts
/// the reason in its raw output.
fn cursor_error(provider: Provider, payload: &BTreeMap<String, Value>) -> Option<String> {
    let finished = matches!(
        text_value(payload.get("status")),
        Some("completed" | "failed")
    );
    if provider != Provider::Cursor || !finished {
        return None;
    }
    text_value(payload.get("rawOutput")?.get("error")).and_then(first_line)
}

/// Whether a Cursor edit finished without a diff, a message or an error, so
/// nothing says that the file changed.
fn is_unreported_cursor_edit(provider: Provider, payload: &BTreeMap<String, Value>) -> bool {
    let is_finished_edit = text_value(payload.get("kind")) == Some("edit")
        && text_value(payload.get("status")) == Some("completed");
    let returned_nothing = payload.get("rawOutput").is_none_or(Value::is_null)
        && payload
            .get("content")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty);
    provider == Provider::Cursor && is_finished_edit && returned_nothing
}

/// How much of a file an edit changed, as lines added and removed. A new file
/// arrives without a before and is its own line count.
fn cursor_change_summary(diff: &Map<String, Value>) -> Option<String> {
    let new_text = text_value(diff.get("newText"))?;
    let Some(old_text) = text_value(diff.get("oldText")) else {
        return Some(line_count(new_text));
    };
    let mut balance = HashMap::<&str, i64>::new();
    for line in old_text.lines() {
        *balance.entry(line).or_default() -= 1;
    }
    for line in new_text.lines() {
        *balance.entry(line).or_default() += 1;
    }
    let added: i64 = balance.values().filter(|count| **count > 0).sum();
    let removed: i64 = -balance.values().filter(|count| **count < 0).sum::<i64>();
    Some(if added == 0 && removed == 0 {
        "no change".to_owned()
    } else {
        format!("+{added} \u{2212}{removed}")
    })
}

/// Cursor's file finder is called "Find"; it does what a glob does.
fn cursor_tool_alias(provider: Provider, tool: String) -> String {
    if provider == Provider::Cursor && tool.eq_ignore_ascii_case("find") {
        "glob".to_owned()
    } else {
        tool
    }
}

/// Cursor names where a search ran in the call's location, not its input.
fn cursor_search_scope(
    provider: Provider,
    payload: &BTreeMap<String, Value>,
    input: Option<&Map<String, Value>>,
) -> Option<Map<String, Value>> {
    if provider != Provider::Cursor {
        return None;
    }
    let mut fields = input?.clone();
    if string_value(&fields, &["path"]).is_none() {
        fields.insert("path".to_owned(), Value::String(location_file(payload)?));
    }
    Some(fields)
}

/// Cursor reports how many files or matches a search found, not which.
fn cursor_search_outcome(payload: &BTreeMap<String, Value>) -> Option<String> {
    let output = payload.get("rawOutput")?.as_object()?;
    let capped = output.get("truncated").and_then(Value::as_bool) == Some(true);
    [("totalFiles", "file"), ("totalMatches", "match")]
        .into_iter()
        .find_map(|(key, noun)| {
            let found = number_u64(output.get(key))?;
            Some(format_search_outcome(found, noun, capped))
        })
}

/// Cursor sends a new file's diff as the two header lines of a unified diff
/// with their first character cut: `-- /dev/null` for the before and
/// `++ b/<path>` as the first line of the after. The file is only the lines
/// that follow.
pub(crate) fn tidy_cursor_diffs(event: &mut TaskEvent) {
    let Some(Value::Array(blocks)) = event.payload.get_mut("content") else {
        return;
    };
    for diff in blocks.iter_mut().filter_map(Value::as_object_mut) {
        let is_new_file = text_value(diff.get("type")) == Some("diff")
            && text_value(diff.get("oldText")).is_some_and(|old| old.trim() == "-- /dev/null");
        if !is_new_file {
            continue;
        }
        diff.remove("oldText");
        let body = text_value(diff.get("newText"))
            .and_then(|text| text.strip_prefix("++ b/"))
            .map(|rest| {
                rest.split_once('\n')
                    .map_or("", |(_, body)| body)
                    .to_owned()
            });
        if let Some(body) = body {
            diff.insert("newText".to_owned(), Value::String(body));
        }
    }
}

fn plan_view(
    event: &TaskEvent,
    provider: Provider,
    payload: &BTreeMap<String, Value>,
) -> TaskEventView {
    let entries = payload
        .get("entries")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut view = todo_view(event, provider, entries, None);
    view.source_id = Some(None);
    view
}

/// The items of an agent's todo tool (opencode's `todowrite` over ACP), from
/// its input or, once the call completes under a renamed title, its output.
fn todo_items(payload: &BTreeMap<String, Value>) -> Option<&[Value]> {
    let from_input = payload.get("rawInput").and_then(|input| input.get("todos"));
    let from_output = payload
        .get("rawOutput")
        .and_then(|output| output.get("metadata"))
        .and_then(|metadata| metadata.get("todos"));
    from_output
        .or(from_input)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
}

/// A checklist row, shared by ACP plans and todo tool calls. `complete` is the
/// call's own status when there is one; a plan is complete when every step is.
fn todo_view(
    event: &TaskEvent,
    provider: Provider,
    entries: &[Value],
    complete: Option<bool>,
) -> TaskEventView {
    let total = entries.len() as u64;
    let completed = entries
        .iter()
        .filter(|entry| text_value(entry.get("status")) == Some("completed"))
        .count() as u64;
    let mut presentation = usage_presentation();
    presentation.kind = PresentationType::Todo;
    presentation.total = Some(total);
    presentation.completed = Some(completed);
    presentation.text = Some(format!("{total} step{}", if total == 1 { "" } else { "s" }));
    presentation.outcome = entries
        .iter()
        .find(|entry| text_value(entry.get("status")) == Some("in_progress"))
        .or_else(|| {
            entries
                .iter()
                .find(|entry| text_value(entry.get("status")) == Some("pending"))
        })
        .and_then(|entry| text_value(entry.get("content")))
        .map(|content| cap(content.trim(), SUBJECT_LIMIT).0)
        .or_else(|| (total > 0 && completed == total).then(|| "all done".to_owned()));
    let done = complete.unwrap_or(total > 0 && completed == total);
    let mut view = provider_view(
        event,
        provider,
        EventKind::Tool,
        if done {
            EventPhase::Completed
        } else {
            EventPhase::Started
        },
        "Todo list",
        ProviderViewOptions {
            detail: presentation_detail(Some(&presentation)),
            presentation: Some(presentation.clone()),
            minor: None,
        },
    );
    view.verb = Some(if done { "Updated" } else { "Updating" }.to_owned());
    view.target = presentation.text.clone();
    view.result = presentation.outcome.clone();
    view.complete = Some(done);
    view
}

fn context_view(
    event: &TaskEvent,
    provider: Provider,
    payload: &BTreeMap<String, Value>,
) -> TaskEventView {
    let used = number_u64(payload.get("used"));
    let size = number_u64(payload.get("size"));
    let cost = session_cost(payload);
    let mut presentation = usage_presentation();
    presentation.tokens_in = used;
    presentation.total = size;
    presentation.cost_usd = cost;
    let detail = [
        match (used, size) {
            (Some(used), Some(size)) if size > 0 => Some(format!("{}% used", used * 100 / size)),
            _ => None,
        },
        cost.map(|cost| format!("{} so far", format_cost(cost))),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    provider_view(
        event,
        provider,
        EventKind::Usage,
        EventPhase::Info,
        CONTEXT_TITLE,
        ProviderViewOptions {
            detail: (!detail.is_empty()).then_some(detail),
            presentation: Some(presentation),
            minor: Some(true),
        },
    )
}

fn session_cost(payload: &BTreeMap<String, Value>) -> Option<f64> {
    let cost = payload.get("cost")?;
    if !text_value(cost.get("currency"))
        .is_some_and(|currency| currency.eq_ignore_ascii_case("usd"))
    {
        return None;
    }
    number_f64(cost.get("amount")).filter(|amount| *amount >= 0.0)
}

#[cfg(test)]
mod tests {
    use oga_domain::TaskState;
    use serde_json::json;

    use super::*;

    fn acp_event(id: i64, update: Value) -> TaskEvent {
        let kind = update
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .expect("an update names itself");
        TaskEvent {
            id,
            task_id: "t1".into(),
            kind: format!("agent.{kind}"),
            state: TaskState::Running,
            payload: update
                .as_object()
                .expect("an update is an object")
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            created_at: "2026-09-17T10:00:00.000Z".into(),
            turn_id: Some(1),
        }
    }

    fn view(update: Value) -> TaskEventView {
        crate::event_view(&acp_event(1, update), Provider::Claude)
    }

    #[test]
    fn chunks_keep_the_spaces_and_line_breaks_they_were_sent_with() {
        for (update, text) in [
            ("agent_message_chunk", " the worktree."),
            ("agent_thought_chunk", "decline "),
            ("agent_message_chunk", "\n\n"),
        ] {
            let view = view(json!({
                "sessionUpdate": update,
                "content": {"type": "text", "text": text}
            }));
            assert_eq!(view.detail.as_deref(), Some(text));
            assert_eq!(
                view.presentation
                    .and_then(|presentation| presentation.text)
                    .as_deref(),
                Some(text)
            );
        }
    }

    #[test]
    fn an_edit_reads_as_a_file_change_with_its_diff() {
        let view = view(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call_1",
            "title": "Edit src/main.rs",
            "kind": "edit",
            "status": "completed",
            "content": [{
                "type": "diff",
                "path": "/repo/src/main.rs",
                "oldText": "fn main() {}",
                "newText": "fn main() { run(); }",
            }],
            "locations": [{"path": "/repo/src/main.rs", "line": 1}],
        }));

        assert_eq!(view.title, "Edit file");
        assert_eq!(view.kind, EventKind::File);
        assert_eq!(view.phase, EventPhase::Completed);
        assert_eq!(view.verb.as_deref(), Some("Edited"));
        assert_eq!(view.target.as_deref(), Some("/repo/src/main.rs"));
        assert_eq!(view.action_id.as_deref(), Some("call_1"));
        assert_eq!(view.source_id, Some(Some("call_1".to_owned())));
        assert_eq!(view.complete, Some(true));
        let presentation = view.presentation.expect("an edit presents a file");
        assert_eq!(presentation.kind, PresentationType::File);
        assert_eq!(
            presentation.change.as_deref(),
            Some("fn main() {} → fn main() { run(); }")
        );
    }

    #[test]
    fn a_call_in_flight_opens_a_row_its_update_settles() {
        let started = view(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call_2",
            "title": "Run the tests",
            "kind": "execute",
            "status": "in_progress",
            "rawInput": {"command": "cargo test -p oga-events"},
        }));
        assert_eq!(started.title, "Run command");
        assert_eq!(started.kind, EventKind::Command);
        assert_eq!(started.phase, EventPhase::Started);
        assert_eq!(started.verb.as_deref(), Some("Running"));
        assert_eq!(started.complete, Some(false));
        assert_eq!(
            started
                .presentation
                .as_ref()
                .and_then(|value| value.command.as_deref()),
            Some("cargo test -p oga-events")
        );

        let settled = view(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call_2",
            "status": "failed",
            "content": [{"type": "content", "content": {"type": "text", "text": "1 test failed"}}],
        }));
        assert_eq!(settled.action_id.as_deref(), Some("call_2"));
        assert_eq!(settled.phase, EventPhase::Failed);
        assert_eq!(settled.complete, Some(true));
        assert_eq!(settled.result.as_deref(), Some("1 test failed"));
    }

    #[test]
    fn a_read_without_a_path_still_names_what_it_read() {
        let view = view(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call_4",
            "title": "Read the open buffer",
            "kind": "read",
            "status": "completed",
        }));
        assert_eq!(view.title, "Read file");
        assert_eq!(view.target.as_deref(), Some("Read the open buffer"));
    }

    #[test]
    fn a_plan_reads_as_the_same_checklist_every_provider_shows() {
        let view = view(json!({
            "sessionUpdate": "plan",
            "entries": [
                {"content": "Read the runner", "priority": "high", "status": "completed"},
                {"content": "Port the transport", "priority": "high", "status": "in_progress"},
            ],
        }));
        assert_eq!(view.title, "Todo list");
        assert_eq!(view.complete, Some(false));
        assert_eq!(view.source_id, Some(None));
        let presentation = view.presentation.expect("a plan presents a checklist");
        assert_eq!(presentation.kind, PresentationType::Todo);
        assert_eq!(presentation.total, Some(2));
        assert_eq!(presentation.completed, Some(1));
        assert_eq!(presentation.outcome.as_deref(), Some("Port the transport"));
    }

    #[test]
    fn an_opencode_todo_call_reads_as_the_checklist_after_its_title_changes() {
        let todos = json!([
            {"content": "Audit the tests", "status": "completed", "priority": "high"},
            {"content": "Run the suite", "status": "in_progress", "priority": "high"},
            {"content": "Open the PR", "status": "pending", "priority": "high"},
        ]);
        let view = view(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call_todo",
            "status": "completed",
            "title": "3 todos",
            "rawOutput": {"output": "[]", "metadata": {"todos": todos, "truncated": false}},
        }));
        assert_eq!(view.title, "Todo list");
        assert_eq!(view.complete, Some(true));
        assert_eq!(view.action_id.as_deref(), Some("call_todo"));
        let presentation = view.presentation.expect("a todo call presents a checklist");
        assert_eq!(presentation.kind, PresentationType::Todo);
        assert_eq!(presentation.total, Some(3));
        assert_eq!(presentation.completed, Some(1));
        assert_eq!(presentation.outcome.as_deref(), Some("Run the suite"));
    }

    #[test]
    fn a_context_reading_is_the_window_fill_and_never_a_token_bill() {
        let view = view(json!({
            "sessionUpdate": "usage_update",
            "used": 40_000,
            "size": 200_000,
            "cost": {"amount": 0.42, "currency": "USD"},
        }));
        assert_eq!(view.kind, EventKind::Usage);
        assert_eq!(view.title, CONTEXT_TITLE);
        assert_eq!(view.minor, Some(true));
        assert_eq!(view.detail.as_deref(), Some("20% used · $0.42 so far"));
        let presentation = view.presentation.expect("a reading presents usage");
        assert_eq!(presentation.tokens_in, Some(40_000));
        assert_eq!(presentation.tokens_out, None);
        assert_eq!(presentation.cost_usd, Some(0.42));
    }

    #[test]
    fn a_cost_in_another_currency_stays_unknown() {
        let payload: BTreeMap<String, Value> = json!({"cost": {"amount": 3.0, "currency": "EUR"}})
            .as_object()
            .expect("an object")
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        assert_eq!(session_cost(&payload), None);
    }

    /// Recorded from Antigravity's ACP probe: the call names the file it is
    /// about, and its completion says only that it finished.
    #[test]
    fn a_completion_that_says_only_that_it_finished_keeps_the_call_it_settles() {
        let views = crate::event_views(
            vec![
                acp_event(
                    1,
                    json!({
                        "sessionUpdate": "tool_call",
                        "toolCallId": "session:2",
                        "title": "Running edit_file",
                        "kind": "edit",
                        "status": "in_progress",
                        "locations": [{"path": "/repo/examples/event-sample.txt"}],
                        "rawInput": {"file_path": "/repo/examples/event-sample.txt"},
                    }),
                ),
                acp_event(
                    2,
                    json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": "session:2",
                        "status": "completed",
                        "rawOutput": "Create event sample file",
                    }),
                ),
            ],
            &crate::ProviderTimeline::single(Provider::Antigravity),
        );

        let settled = views.last().expect("the completion");
        assert_eq!(settled.title, "Edit file");
        assert_eq!(settled.kind, EventKind::File);
        assert_eq!(settled.phase, EventPhase::Completed);
        assert_eq!(
            settled
                .presentation
                .as_ref()
                .and_then(|value| value.path.as_deref()),
            Some("/repo/examples/event-sample.txt"),
            "a completion with no fields of its own still names the file"
        );
    }

    #[test]
    fn session_bookkeeping_stays_out_of_the_story() {
        for update in [
            json!({"sessionUpdate": "available_commands_update", "availableCommands": []}),
            json!({"sessionUpdate": "session_info_update", "title": "Port the runner"}),
        ] {
            let view = view(update);
            assert_eq!(view.minor, Some(true));
            assert_eq!(view.kind, EventKind::Lifecycle);
            assert_eq!(
                view.phase,
                EventPhase::Info,
                "{} reads as work in flight",
                view.title
            );
            assert!(
                !view.title.contains(['.', '_']),
                "{} leaked its wire name",
                view.title
            );
        }
    }

    /// Recorded from an fx run whose provider was down: ten identical session
    /// updates, each carrying the attempt it was on.
    #[test]
    fn a_failing_provider_reads_as_one_row_that_counts_its_attempts() {
        let retrying = view(json!({
            "sessionUpdate": "session_info_update",
            "_meta": {"fx": {"modelResponseRecovery": {
                "state": "active",
                "kind": "auto_retry",
                "cause": "provider_unavailable",
                "attempt": 1,
                "attemptLimit": 10,
                "message": "⚠ Provider unavailable · HTTP 503 · service_unavailable_error: Service temporarily unavailable. Please try again shortly. · retrying request · attempt 1/10",
            }}},
        }));

        assert_eq!(retrying.title, "Provider unavailable");
        assert_eq!(retrying.kind, EventKind::Lifecycle);
        assert_eq!(retrying.phase, EventPhase::Info);
        assert_ne!(retrying.minor, Some(true), "a reader has to see this");
        assert_eq!(
            retrying.detail.as_deref(),
            Some("Provider unavailable · retrying, attempt 1 of 10")
        );
        assert_eq!(
            retrying.result, None,
            "an attempt in flight says all it needs in one line"
        );
        assert_eq!(retrying.action_id.as_deref(), Some(RECOVERY_ACTION_ID));
        assert_eq!(
            retrying.source_id,
            Some(Some(RECOVERY_ACTION_ID.to_owned())),
            "every attempt patches the row the reader is already on"
        );
    }

    #[test]
    fn a_provider_that_gave_up_names_the_limit_and_reads_out_its_reason() {
        let paused = view(json!({
            "sessionUpdate": "session_info_update",
            "_meta": {"fx": {"modelResponseRecovery": {
                "state": "paused",
                "kind": "terminal_provider_error",
                "cause": "rate_limited",
                "requiredAction": "continue_later",
                "attempt": 10,
                "attemptLimit": 10,
                "message": "⚠ Rate limited · HTTP 429 · rate_limit_exceeded: Free tier requests on this model are rate-limited. · recovery paused after 10/10 attempts",
            }}},
        }));

        assert_eq!(paused.title, "Rate limited");
        assert_eq!(paused.phase, EventPhase::Failed);
        assert_eq!(
            paused.detail.as_deref(),
            Some("Rate limited · stopped after 10 attempts")
        );
        assert_eq!(
            paused.result.as_deref(),
            Some(
                "Rate limited · HTTP 429 · rate_limit_exceeded: Free tier requests on this model are rate-limited. · recovery paused a"
            ),
            "the agent's own reason stays readable without leading the row"
        );
        assert_eq!(paused.action_id.as_deref(), Some(RECOVERY_ACTION_ID));
    }

    #[test]
    fn a_failed_read_says_why_rather_than_naming_its_own_path() {
        let read = settled(vec![
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "read-1",
                "title": "Read notes.md",
                "kind": "read",
                "status": "in_progress",
                "locations": [{"path": "/repo/notes.md"}],
            }),
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "read-1",
                "status": "failed",
                "rawOutput": "The model provider turned the request away.",
            }),
        ]);
        assert_eq!(read.phase, EventPhase::Failed);
        assert_eq!(
            read.result.as_deref(),
            Some("The model provider turned the request away.")
        );
    }

    #[test]
    fn a_provider_that_came_back_ends_the_retry_row() {
        let recovered = view(json!({
            "sessionUpdate": "session_info_update",
            "_meta": {"fx": {"modelResponseRecovery": {
                "state": "recovered",
                "kind": "auto_recovered",
                "attempt": 3,
                "attemptLimit": 10,
            }}},
        }));
        assert_eq!(recovered.title, "Retry succeeded");
        assert_eq!(recovered.phase, EventPhase::Completed);
        assert_eq!(recovered.action_id.as_deref(), Some(RECOVERY_ACTION_ID));
    }

    #[test]
    fn a_recovery_shape_this_does_not_know_still_reads_as_a_row() {
        let bare = view(json!({
            "sessionUpdate": "session_info_update",
            "_meta": {"fx": {"modelResponseRecovery": {"state": "active"}}},
        }));
        assert_eq!(bare.title, "Provider error");
        assert_eq!(bare.detail.as_deref(), Some("Provider error · retrying"));

        for meta in [
            json!({"claudeCode": {"toolName": "Bash"}}),
            json!({"fx": {"somethingElse": true}}),
            json!("not an object"),
        ] {
            assert_eq!(
                ModelRecovery::from_meta(&meta),
                None,
                "{meta} is not a recovery run"
            );
        }
    }

    #[test]
    fn an_update_this_does_not_know_still_names_itself() {
        let view = view(json!({"sessionUpdate": "current_mode_update", "currentModeId": "ask"}));
        assert!(
            !view.title.contains(['.', '_']),
            "{} leaked its wire name",
            view.title
        );
    }

    /// The last row a call settles on, after every update has been folded in.
    fn settled(updates: Vec<Value>) -> TaskEventView {
        let events = updates
            .into_iter()
            .enumerate()
            .map(|(index, update)| acp_event(index as i64 + 1, update))
            .collect();
        crate::event_views(events, &crate::ProviderTimeline::single(Provider::OpenCode))
            .pop()
            .expect("a call has a row")
    }

    #[test]
    fn an_oga_search_reads_as_what_was_asked_not_the_tool_id() {
        let row = settled(vec![
            json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "mcp__oga__query", "rawInput": {}}),
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "t1", "kind": "other",
                "title": "mcp__oga__query",
                "rawInput": {"cwd": "/repo", "q": "existing auth code", "code": true},
                "_meta": {"claudeCode": {"toolName": "mcp__oga__query"}},
            }),
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed",
                "content": [{"type": "content", "content": {"type": "text", "text": "a.rs:1#f\nb.rs:2#g"}}],
            }),
        ]);
        assert_eq!(row.title, "Find code");
        assert_eq!(row.verb.as_deref(), Some("Searched"));
        assert_eq!(row.target.as_deref(), Some("existing auth code"));
    }

    #[test]
    fn a_skill_keeps_its_name_after_the_agent_renames_the_call() {
        let row = settled(vec![
            json!({"sessionUpdate": "tool_call", "toolCallId": "s1", "title": "skill", "rawInput": {}}),
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "s1", "kind": "other",
                "status": "in_progress", "title": "skill", "rawInput": {"id": "refactor"},
            }),
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "s1", "status": "completed",
                "title": "Loaded skill: refactor",
                "content": [{"type": "content", "content": {"type": "text", "text": "<skill_content name=\"refactor\">\n# Skill"}}],
            }),
        ]);
        assert_eq!(row.title, "Load skill");
        assert_eq!(row.verb.as_deref(), Some("Loaded"));
        assert_eq!(row.target.as_deref(), Some("refactor"));
        assert_eq!(row.result, None, "the skill's body is not a result");
    }

    #[test]
    fn an_unanswered_question_shows_what_was_asked() {
        let row = settled(vec![json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "q1", "kind": "other",
            "status": "failed", "title": "question",
            "rawInput": {"questions": [{
                "header": "Leftover work",
                "question": "How should I proceed?",
                "options": [{"label": "Stash it", "description": "…"}],
            }]},
            "content": [{"type": "content", "content": {"type": "text",
                "text": "The question couldn't be shown to the user in this client."}}],
        })]);
        assert_eq!(row.title, "Ask question");
        assert_eq!(row.phase, EventPhase::Failed);
        assert_eq!(
            row.target.as_deref(),
            Some("Leftover work — How should I proceed?")
        );
        assert_eq!(row.result.as_deref(), Some("No answer"));
    }

    #[test]
    fn a_command_that_exits_non_zero_reads_as_failed_with_its_code() {
        let row = settled(vec![
            json!({
                "sessionUpdate": "tool_call", "toolCallId": "c1", "kind": "execute",
                "title": "bun run build", "rawInput": {"command": "bun run build"},
            }),
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "completed",
                "content": [
                    {"type": "content", "content": {"type": "text", "text": "ENOENT: no such file, scandir 'dist'\nBun v1.4.2"}},
                    {"type": "content", "content": {"type": "text", "text": "Exited with code 1"}},
                ],
                "rawOutput": {"metadata": {"status": "completed", "exit": 1}},
            }),
        ]);
        assert_eq!(row.phase, EventPhase::Failed);
        assert_eq!(
            row.result.as_deref(),
            Some("Exited with code 1 · ENOENT: no such file, scandir 'dist'")
        );
        assert_eq!(row.presentation.and_then(|value| value.exit_code), Some(1));
    }

    #[test]
    fn a_zero_exit_stays_a_finished_command() {
        let row = settled(vec![json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "c2", "kind": "execute",
            "status": "completed", "title": "ls", "rawInput": {"command": "ls"},
            "content": [{"type": "content", "content": {"type": "text", "text": "a.txt"}}],
            "rawOutput": {"metadata": {"exit": 0}},
        })]);
        assert_eq!(row.phase, EventPhase::Completed);
        assert_eq!(row.result.as_deref(), Some("a.txt"));
    }

    #[test]
    fn a_patch_names_the_files_it_touched_not_the_agents_success_message() {
        let row = settled(vec![
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "p1", "kind": "edit",
                "status": "in_progress", "title": "patch",
                "rawInput": {"patchText": "*** Begin Patch\n*** Update File: landing/app/docs/page.tsx\n@@\n-old\n+new one\n+new two\n*** Add File: landing/app/x.tsx\n+x\n*** End Patch"},
            }),
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "p1", "status": "completed",
                "title": "Success. Updated the following files:\nM landing/app/docs/page.tsx",
                "content": [],
            }),
        ]);
        assert_eq!(row.kind, EventKind::File);
        assert_eq!(row.target.as_deref(), Some("landing/app/docs/page.tsx"));
        assert_eq!(
            row.presentation.and_then(|value| value.change).as_deref(),
            Some("1 more file · +3 −1")
        );
    }

    #[test]
    fn a_write_says_how_many_lines_it_wrote() {
        let row = settled(vec![json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "w1", "kind": "edit",
            "status": "completed", "title": "db/0010.sql",
            "locations": [{"path": "/repo/db/0010.sql"}],
            "rawInput": {"content": "a\nb\nc\n"},
            "content": [{"type": "content", "content": {"type": "text", "text": "Wrote file successfully."}}],
        })]);
        assert_eq!(row.target.as_deref(), Some("/repo/db/0010.sql"));
        assert_eq!(
            row.presentation.and_then(|value| value.change).as_deref(),
            Some("3 lines")
        );
    }

    #[test]
    fn a_tool_the_agent_does_not_have_reads_as_a_failed_call() {
        let row = settled(vec![
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "i1", "kind": "other",
                "status": "in_progress", "title": "invalid",
                "rawInput": {"tool": "rg", "error": "Model tried to call unavailable tool 'rg'. Available tools: bash"},
            }),
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "i1", "status": "completed",
                "title": "Invalid Tool",
                "content": [{"type": "content", "content": {"type": "text", "text": "The arguments provided to the tool are invalid"}}],
            }),
        ]);
        assert_eq!(row.title, "Invalid tool");
        assert_eq!(row.phase, EventPhase::Failed);
        assert_eq!(row.target.as_deref(), Some("rg"));
        assert_eq!(
            row.result.as_deref(),
            Some("Model tried to call unavailable tool 'rg'. Available tools: bash")
        );
    }

    #[test]
    fn a_result_sent_only_as_raw_output_reaches_the_row() {
        let row = settled(vec![json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "m1", "kind": "other",
            "status": "completed", "title": "mcp__pitas__list",
            "rawInput": {"query": "open items"},
            "rawOutput": "3 items found",
        })]);
        assert_eq!(row.target.as_deref(), Some("open items"));
        assert_eq!(row.result.as_deref(), Some("3 items found"));
    }

    #[test]
    fn a_search_and_a_fetch_show_their_input() {
        let grep = settled(vec![json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "g1", "kind": "search",
            "status": "completed", "title": "grep",
            "rawInput": {"pattern": "issue conflict", "path": "pwa/src"},
            "rawOutput": {"output": "Found 4 matches\nx", "metadata": {"matches": 4}},
        })]);
        assert_eq!(grep.target.as_deref(), Some("issue conflict in pwa/src"));
        assert_eq!(grep.result.as_deref(), Some("4 matches"));

        let fetch = settled(vec![json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "f1", "kind": "fetch",
            "status": "in_progress", "title": "webfetch",
            "rawInput": {"url": "https://developers.cloudflare.com/pages/", "format": "markdown"},
        })]);
        assert_eq!(fetch.title, "Fetch page");
        assert_eq!(
            fetch.target.as_deref(),
            Some("https://developers.cloudflare.com/pages/")
        );
    }

    #[test]
    fn a_subagent_report_leads_with_its_first_line() {
        let row = settled(vec![json!({
            "sessionUpdate": "tool_call", "toolCallId": "h1", "title": "SubagentHandback",
            "rawInput": {"message": "## Caveat first\n- every page went through WebFetch"},
        })]);
        assert_eq!(row.title, "Subagent report");
        assert_eq!(row.target.as_deref(), Some("Caveat first"));
    }
}
