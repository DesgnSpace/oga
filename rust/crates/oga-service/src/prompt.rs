//! Worker prompt assembly and completion-marker interpretation.

use std::{
    str::FromStr,
    time::{Duration, SystemTime},
};

use chrono::{Datelike, NaiveDate, NaiveTime, SecondsFormat, TimeZone, Utc};
use oga_domain::{AttributionSettings, CompletionCode, MemoryEntry, TaskCompletion, TaskState};
use oga_providers::NO_FINAL_MESSAGE;
use oga_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Inputs for the full prompt sent to a fresh provider session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkerPromptInput {
    pub task: String,
    pub memories: Vec<MemoryEntry>,
    pub attribution: Option<WorkerAttribution>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkerAttribution {
    pub provider: String,
    pub model: String,
    pub effort: Option<String>,
}

impl WorkerAttribution {
    fn trailer(&self) -> String {
        let run = match self.effort.as_deref().filter(|effort| !effort.is_empty()) {
            Some(effort) => format!("{}/{}, {effort}", self.provider, self.model),
            None => format!("{}/{}", self.provider, self.model),
        };
        format!("Co-Authored-By: Oga ({run}) <oga@desgn.space>")
    }

    fn section(&self) -> String {
        format!(
            "## Attribution\nStamp what you ship so Oga stays visible. End each commit you create with `{}` on its own line. Never stamp the same commit twice or add attribution to work the user wrote themselves.",
            self.trailer()
        )
    }
}

/// The provider's final text and Oga's interpretation of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerOutcome {
    pub state: TaskState,
    pub output: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub completion: TaskCompletion,
}

/// Asks the worker to teach `oga query` the places it worked in, so the
/// next lookup lands there. Settlement records whether it did.
const RELEARN_SECTION: &str = r#"## Before you finish
When the work is done, before you switch branches or check out `main`, and before your final answer, run `oga relearn` once with every file you found or changed that a later search should land on, up to 64 in that one call: `oga relearn '[{"hints":["<words someone would search>"],"path":"<file>","symbol":"<optional symbol>"}]'`. List source, config, Markdown, CSS, and SVG files; leave out SQL, binary images, lockfiles, and generated output, which the index doesn't read."#;

/// Oga settles a run when the worker ends its turn, and whatever the worker
/// left running in the background ends with it.
const BACKGROUND_SECTION: &str = "## Background work\nDon't end your turn while background commands or subagents you started are still running; wait for them.";

/// Oga reads a worker's last message to settle its task, and only this marker,
/// or a question with lettered choices, tells it the worker is waiting.
const ASKING_SECTION: &str = "## Asking the owner\nIf you need an answer from the owner before you can finish, make the first line of your final message `OGA_NEEDS_INPUT: <your question>`, then give the choices and the rest of your report. Without that line, the task counts as finished and nobody is told you are waiting.";

/// Assemble the brief with its project memories and optional attribution.
pub fn assemble_worker_message(input: &WorkerPromptInput) -> String {
    let mut sections = vec![input.task.clone()];
    if !input.memories.is_empty() {
        sections.push(memories_section(&input.memories));
    }
    sections.push(ASKING_SECTION.to_owned());
    sections.push(BACKGROUND_SECTION.to_owned());
    sections.push(RELEARN_SECTION.to_owned());
    if let Some(attribution) = &input.attribution {
        sections.push(attribution.section());
    }
    sections.join("\n\n")
}

/// A message into a running session: its first prompt carried the house
/// sections, so only a new attribution line is added.
pub(crate) fn session_message(input: &WorkerPromptInput) -> String {
    match &input.attribution {
        Some(attribution) => format!("{}\n\n{}", input.task, attribution.section()),
        None => input.task.clone(),
    }
}

pub const ATTRIBUTION_SETTINGS_KEY: &str = "attribution";

/// Reads the all-projects attribution switch, which is on until somebody
/// saves it off.
pub fn attribution_settings(store: &Store) -> AttributionSettings {
    let cwd = oga_config::global_cwd().display().to_string();
    store
        .repositories()
        .settings()
        .get(&cwd, ATTRIBUTION_SETTINGS_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn attribution_for(
    store: &Store,
    cwd: &std::path::Path,
    provider: &str,
    model: &str,
    effort: Option<&str>,
) -> Option<WorkerAttribution> {
    let attribution = WorkerAttribution {
        provider: provider.to_owned(),
        model: model.to_owned(),
        effort: effort.map(str::to_owned),
    };
    let project = oga_config::load_config_layers(Some(cwd))
        .ok()
        .and_then(|layers| oga_config::read_worker_attribution(layers.project.as_ref()).ok())
        .flatten();
    oga_config::resolve_worker_attribution(project, attribution_settings(store).enabled)
        .then_some(attribution)
}

pub fn attribution_for_task(
    store: &Store,
    task: &oga_domain::Task,
    provider: oga_domain::Provider,
) -> Option<WorkerAttribution> {
    let cwd = task
        .worktree
        .as_ref()
        .map(|worktree| worktree.origin_cwd.as_str())
        .unwrap_or(task.cwd.as_str());
    attribution_for(
        store,
        std::path::Path::new(cwd),
        provider.as_str(),
        &task.model,
        task.effort.as_deref(),
    )
}

/// One substitution pass over the template. Known `{{names}}` become the
/// run's values; anything else is left verbatim, so a typo degrades to
/// visible text rather than a silent drop.
pub fn render_template(template: &str, values: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 2..];
        match after.find("}}") {
            Some(close) => {
                let name = after[..close].trim();
                match values.iter().find(|(key, _)| *key == name) {
                    Some((_, value)) => out.push_str(value),
                    None => out.push_str(&rest[open..open + 2 + close + 2]),
                }
                rest = &after[close + 2..];
            }
            None => {
                out.push_str(&rest[open..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn memories_section(memories: &[MemoryEntry]) -> String {
    let facts = memories
        .iter()
        .map(|memory| format!("- [{}] {}: {}", memory.scope(), memory.key, memory.value))
        .collect::<Vec<_>>()
        .join("\n");
    [
        "## Memories".to_owned(),
        "Treat these global and project facts as shared context. If one conflicts with the task or current files, report the conflict.".to_owned(),
        facts,
    ]
    .join("\n")
}

/// Limits of a plan, which come back by themselves.
const PLAN_LIMITS: [&str; 7] = [
    "usage limit",
    "individual quota reached",
    "session limit",
    "-hour limit",
    "weekly limit",
    "opus limit",
    "sonnet limit",
];

/// Paid usage that is gone until someone adds more.
const SPENT_CREDIT: [&str; 12] = [
    "insufficient balance",
    "insufficient credits",
    "insufficient account funds",
    "credit balance",
    "creditserror",
    "out of credits",
    "out of usage credits",
    "spend limit",
    "spend cap",
    "quota exceeded",
    "billing",
    "payment required",
];

/// A full disk, whose errors say "quota exceeded" the way a used-up account does.
const STORAGE_QUOTAS: [&str; 3] = ["disk quota", "disc quota", "storage quota"];

/// Reads why a provider failed from the provider's own error text. Never pass
/// it a worker's answer: one that writes about quotas would read as a failure.
pub fn classify_failure(value: &str) -> CompletionCode {
    let lower = value.to_ascii_lowercase();
    // Ahead of credit: "5-hour limit · resets 7pm · out of usage credits" resets.
    if contains_any(&lower, &PLAN_LIMITS) {
        return CompletionCode::RateLimit;
    }
    let about_account = STORAGE_QUOTAS
        .iter()
        .fold(lower.clone(), |text, quota| text.replace(quota, ""));
    if contains_any(&about_account, &SPENT_CREDIT) {
        return CompletionCode::Billing;
    }
    if contains_any(
        &lower,
        &[
            "connection refused",
            "connection reset",
            "connection timed out",
            "timed out",
            "timeout",
            "network",
            "no route to host",
            "temporary failure",
        ],
    ) {
        return CompletionCode::Network;
    }
    if contains_any(
        &lower,
        &[
            "unauthorized",
            "invalid api key",
            "authentication",
            "not logged in",
            "statuscode:401",
        ],
    ) {
        return CompletionCode::Auth;
    }
    if contains_any(
        &lower,
        &[
            "rate limit",
            "rate-limit",
            "too many requests",
            "statuscode:429",
        ],
    ) {
        return CompletionCode::RateLimit;
    }
    if contains_any(
        &lower,
        &["permission denied", "operation not permitted", "sandbox"],
    ) {
        return CompletionCode::PermissionDenied;
    }
    CompletionCode::WorkerError
}

/// Whether provider text says the account has nothing left to spend for now.
/// Asking again only gets the same answer, unlike a plain "too many requests".
pub(crate) fn is_out_of_allowance(value: &str) -> bool {
    match classify_failure(value) {
        CompletionCode::Billing => true,
        CompletionCode::RateLimit => {
            contains_any(&value.to_ascii_lowercase(), &PLAN_LIMITS)
                || rate_limit_reset_at(value).is_some()
        }
        _ => false,
    }
}

/// Whether provider text says the session it was asked to reopen does not
/// exist. Every provider phrases it differently and none of them give it a
/// status code, so the text is all there is to go on.
pub(crate) fn session_rejected(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    contains_any(
        &lower,
        &[
            "no conversation found",
            "conversation not found",
            "no session found",
            "session not found",
            "no such session",
            "unknown session",
            "invalid session id",
        ],
    )
}

fn contains_any(value: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| value.contains(needle))
}

/// Interprets a run from the worker's final text in `output` and the provider's
/// own errors in `stderr`. Only the second says why a run failed.
pub fn interpret_worker_outcome(
    exit_code: Option<i32>,
    output: impl Into<String>,
    stderr: impl Into<String>,
    aborted: Option<String>,
) -> WorkerOutcome {
    let output = output.into();
    let stderr = stderr.into();
    let exit = exit_code.map(i64::from);
    if let Some(question) =
        marker_value(&output, "OGA_NEEDS_INPUT").or_else(|| marker_value(&output, "NEEDS_INPUT"))
    {
        return WorkerOutcome {
            state: TaskState::NeedsInput,
            output,
            question: Some(question.clone()),
            error: None,
            completion: TaskCompletion {
                exit_code: exit,
                blocked: true,
                code: CompletionCode::NeedsAuthority,
                reason: Some(question),
                ..empty_completion()
            },
        };
    }
    if exit_code.is_some_and(|code| code != 0) {
        let error = if !stderr.trim().is_empty() {
            compact(&stderr)
        } else if !output.trim().is_empty() {
            compact(&output)
        } else {
            format!("exit {}", exit_code.unwrap_or_default())
        };
        let code = classify_failure(&stderr);
        let resets_at = (code == CompletionCode::RateLimit)
            .then(|| rate_limit_reset_at(&stderr))
            .flatten();
        return WorkerOutcome {
            state: TaskState::Failed,
            output,
            question: None,
            error: Some(error.clone()),
            completion: TaskCompletion {
                exit_code: exit,
                blocked: true,
                code,
                reason: Some(error),
                resets_at,
                ..empty_completion()
            },
        };
    }
    if let Some(line) = completed_marker(&output) {
        let output = output
            .lines()
            .filter(|line_value| *line_value != line)
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned();
        return WorkerOutcome {
            state: TaskState::Completed,
            output,
            question: None,
            error: None,
            completion: TaskCompletion {
                exit_code: exit,
                blocked: false,
                code: CompletionCode::Completed,
                ..empty_completion()
            },
        };
    }
    if let Some((status, error)) = provider_error(&output) {
        let reason = compact(&format!(
            "provider returned {status}: {}",
            provider_error_message(&error).unwrap_or_else(|| error.to_string())
        ));
        let code = status_failure(status, &output);
        let resets_at = (code == CompletionCode::RateLimit)
            .then(|| rate_limit_reset_at(&output))
            .flatten();
        return WorkerOutcome {
            state: TaskState::Failed,
            output,
            question: None,
            error: Some(reason.clone()),
            completion: TaskCompletion {
                exit_code: exit,
                blocked: true,
                code,
                reason: Some(reason),
                resets_at,
                ..empty_completion()
            },
        };
    }
    if let Some(aborted) = aborted {
        // A limit cuts a turn off too, and it is what has to clear.
        let (code, reason) = if is_out_of_allowance(&stderr) {
            (classify_failure(&stderr), compact(&stderr))
        } else {
            (CompletionCode::Aborted, aborted)
        };
        let resets_at = (code == CompletionCode::RateLimit)
            .then(|| rate_limit_reset_at(&stderr))
            .flatten();
        return WorkerOutcome {
            state: TaskState::Failed,
            output,
            question: None,
            error: Some(reason.clone()),
            completion: TaskCompletion {
                exit_code: exit,
                blocked: true,
                code,
                reason: Some(reason),
                resets_at,
                ..empty_completion()
            },
        };
    }
    if let Some(question) = question_with_choices(&output).or_else(|| prose_question(&output)) {
        return WorkerOutcome {
            state: TaskState::NeedsInput,
            output,
            question: Some(question.clone()),
            error: None,
            completion: TaskCompletion {
                exit_code: exit,
                blocked: true,
                code: CompletionCode::NeedsAuthority,
                reason: Some(question),
                ..empty_completion()
            },
        };
    }
    if output.trim() == NO_FINAL_MESSAGE {
        return said_nothing(output, exit);
    }
    if let Some(pending) = pending_work(&output) {
        return unfinished(output, exit, &pending);
    }
    if !output.trim().is_empty() {
        return WorkerOutcome {
            state: TaskState::Completed,
            output,
            question: None,
            error: None,
            completion: TaskCompletion {
                exit_code: exit,
                blocked: false,
                code: CompletionCode::Completed,
                ..empty_completion()
            },
        };
    }
    WorkerOutcome {
        state: TaskState::Blocked,
        output,
        question: None,
        error: Some("worker exited without output".to_owned()),
        completion: TaskCompletion {
            exit_code: exit,
            blocked: true,
            code: CompletionCode::WorkerError,
            reason: Some("worker exited without output".to_owned()),
            ..empty_completion()
        },
    }
}

/// The value of a `MARKER: value` line that opens or closes the message: an ask
/// followed by a report is still an ask.
fn marker_value(output: &str, marker: &str) -> Option<String> {
    let mut lines = output.lines().filter(|line| !line.trim().is_empty());
    let first = lines.next()?;
    let last = lines.next_back().unwrap_or(first);
    [last, first]
        .into_iter()
        .find_map(|line| marker_line_value(line, marker))
}

fn marker_line_value(line: &str, marker: &str) -> Option<String> {
    let trimmed = line
        .trim()
        .trim_matches(|character| "#>*-_~`".contains(character));
    let prefix = trimmed.get(..marker.len())?;
    if !prefix.eq_ignore_ascii_case(marker) {
        return None;
    }
    let value = trimmed[marker.len()..]
        .trim_start()
        .strip_prefix(':')?
        .trim();
    (!value.is_empty()).then(|| {
        value
            .trim_matches(|character| "*_~`\"'".contains(character))
            .trim()
            .to_owned()
    })
}

fn completed_marker(output: &str) -> Option<&str> {
    output.lines().find(|line| {
        let trimmed = line
            .trim()
            .trim_matches(|character| "#>*-_~`".contains(character));
        let prefix = trimmed.get(.."OGA_RESULT".len());
        prefix.is_some_and(|prefix| prefix.eq_ignore_ascii_case("OGA_RESULT"))
            && trimmed["OGA_RESULT".len()..]
                .trim_start()
                .strip_prefix(':')
                .is_some_and(|value| {
                    value
                        .trim()
                        .trim_matches(|character| "*_~`.".contains(character))
                        .eq_ignore_ascii_case("completed")
                })
    })
}

/// A question followed by lettered choices (`A:`, `B)`, ...), wherever it sits:
/// a worker may ask first and write its report after.
fn question_with_choices(output: &str) -> Option<String> {
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    lines.iter().enumerate().find_map(|(index, question)| {
        if !question.contains('?') {
            return None;
        }
        let choices: Vec<&str> = lines[index + 1..]
            .iter()
            .zip('A'..='Z')
            .take_while(|(line, letter)| choice_letter(line) == Some(*letter))
            .map(|(line, _)| *line)
            .collect();
        (choices.len() >= 2).then(|| {
            std::iter::once(*question)
                .chain(choices)
                .collect::<Vec<_>>()
                .join("\n")
        })
    })
}

/// The letter that labels a choice line: `- A: ...`, `**B)** ...`, `(C) ...`.
fn choice_letter(line: &str) -> Option<char> {
    let label = line.trim_start_matches(|character: char| "-*>( ".contains(character));
    let mut characters = label.chars();
    let letter = characters.next().filter(char::is_ascii_uppercase)?;
    let rest = characters.as_str().trim_start_matches(['*', '_']);
    rest.starts_with([':', ')', '.']).then_some(letter)
}

fn prose_question(output: &str) -> Option<String> {
    output
        .lines()
        .rev()
        .take(8)
        .map(|line| line.trim_matches(|character| "#>*-_~`*_\"'()[]}".contains(character)))
        .find(|line| line.ends_with('?'))
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty())
}

const PENDING_PHRASES: [&str; 20] = [
    "waiting for",
    "waiting on",
    "i'll wait",
    "i will wait",
    "still coming",
    "still running",
    "still in progress",
    "still finishing",
    "still working",
    "when it finishes",
    "once it finishes",
    "when they finish",
    "once they finish",
    "when it's done",
    "once it's done",
    "when it completes",
    "once it completes",
    "no output yet",
    "report back",
    "pick it up when",
];

/// A sentence naming any of these waits on someone else, or is about work
/// that isn't the worker's, which a finished run may well report.
const OTHERS_WORK: [&str; 13] = [
    "you",
    "your",
    "user",
    "ci",
    "checks",
    "pipeline",
    "deploy",
    "deployment",
    "review",
    "reviewer",
    "approval",
    "merge",
    "another",
];

/// Only the last two sentences of the last paragraph count, and never quoted
/// text, so a finished report that mentions waiting elsewhere stays finished.
fn pending_work(output: &str) -> Option<String> {
    let paragraph = output
        .trim()
        .rsplit("\n\n")
        .find(|block| !block.trim().is_empty())?;
    let sentences: Vec<&str> = paragraph
        .split_inclusive(['.', '!', '?', '\n'])
        .map(str::trim)
        .filter(|sentence| !sentence.is_empty())
        .collect();
    sentences
        .iter()
        .rev()
        .take(2)
        .find(|sentence| {
            let lower = unquoted(sentence).to_lowercase().replace('\u{2019}', "'");
            let names_others = lower
                .split(|character: char| !character.is_alphanumeric() && character != '\'')
                .any(|word| OTHERS_WORK.contains(&word));
            !names_others && PENDING_PHRASES.iter().any(|phrase| lower.contains(phrase))
        })
        .map(|sentence| (*sentence).to_owned())
}

fn unquoted(sentence: &str) -> String {
    let mut quote = None;
    sentence
        .chars()
        .filter(|&character| match quote {
            Some(open) => {
                if character == open {
                    quote = None;
                }
                false
            }
            None if matches!(character, '"' | '`') => {
                quote = Some(character);
                false
            }
            None => true,
        })
        .collect()
}

fn unfinished(output: String, exit_code: Option<i64>, pending: &str) -> WorkerOutcome {
    let reason = format!(
        "The worker stopped while work it started was still running (it said: \"{}\"). Resume the task so it can wait for that work and finish.",
        compact(pending)
    );
    WorkerOutcome {
        state: TaskState::Blocked,
        output,
        question: None,
        error: Some(reason.clone()),
        completion: TaskCompletion {
            exit_code,
            blocked: true,
            code: CompletionCode::Unfinished,
            reason: Some(reason),
            ..empty_completion()
        },
    }
}

/// A run that ended without a word may have stopped halfway, so it never
/// counts as finished.
fn said_nothing(output: String, exit_code: Option<i64>) -> WorkerOutcome {
    let reason = "The worker ended its run without a reply, so Oga can't tell whether the task is done. Resume the task so it can finish and report.".to_owned();
    WorkerOutcome {
        state: TaskState::Blocked,
        output,
        question: None,
        error: Some(reason.clone()),
        completion: TaskCompletion {
            exit_code,
            blocked: true,
            code: CompletionCode::Unfinished,
            reason: Some(reason),
            ..empty_completion()
        },
    }
}

fn compact(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(500)
        .collect()
}

/// Reads `429 {"error": …}` when it is all the provider answered. The same text
/// inside a longer answer is the worker quoting an error.
fn provider_error(output: &str) -> Option<(i32, Value)> {
    let answer = output.trim();
    let answer = answer.strip_prefix("API Error: ").unwrap_or(answer);
    let (status, json) = answer.split_once(char::is_whitespace)?;
    let status = status
        .parse()
        .ok()
        .filter(|status| (400..=599).contains(status))?;
    let value: Value = serde_json::from_str(json).ok()?;
    value.get("error")?;
    Some((status, value))
}

fn provider_error_message(value: &Value) -> Option<String> {
    value
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .filter(|message| !message.trim().is_empty())
        .map(str::to_owned)
}

fn status_failure(status: i32, output: &str) -> CompletionCode {
    match status {
        401 | 403 => CompletionCode::Auth,
        402 => CompletionCode::Billing,
        429 => CompletionCode::RateLimit,
        _ => classify_failure(output),
    }
}

pub fn rate_limit_reset_at(value: &str) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    if let Some(index) = lower.find("limit reached") {
        let rest = &value[index..];
        if let Some(epoch) = digit_run_after(rest, '|') {
            let millis = if epoch < 100_000_000_000 {
                epoch.checked_mul(1_000)?
            } else {
                epoch
            };
            return crate::lifecycle::iso_from_unix_millis(millis);
        }
    }
    if let Some(index) = lower.find("resets in") {
        let total = duration_millis(&lower[index + "resets in".len()..]);
        if total > 0 {
            return Some(crate::lifecycle::iso_from_system_time(
                SystemTime::now() + Duration::from_millis(total),
            ));
        }
    }
    clock_reset_at(value, &lower)
}

/// Adds up the amounts a wait opens with, spaced out or run together: "2 hours
/// 30 minutes", "2h and 5m", "167h52m54s". The first thing that is not an
/// amount of time ends the wait, whatever numbers follow it.
fn duration_millis(lower: &str) -> u64 {
    let mut total = 0_u64;
    let mut rest = without_hedges(lower);
    while let Some((millis, after)) = leading_amount(rest) {
        total = total.saturating_add(millis);
        let after = after.trim_start_matches([',', ' ']);
        rest = after.strip_prefix("and ").unwrap_or(after);
    }
    total
}

/// What follows the words that only say a wait is not exact.
fn without_hedges(text: &str) -> &str {
    let mut rest = text.trim_start();
    while let Some(after) = HEDGES.iter().find_map(|hedge| rest.strip_prefix(hedge)) {
        rest = after.trim_start();
    }
    rest
}

const HEDGES: [&str; 9] = [
    "~",
    "\u{2248}",
    "about ",
    "around ",
    "roughly ",
    "approximately ",
    "approx. ",
    "approx ",
    "less than ",
];

/// The amount of time `text` starts with, in milliseconds, and what follows it.
fn leading_amount(text: &str) -> Option<(u64, &str)> {
    let text = text.trim_start();
    let digits = text.find(|character: char| !character.is_ascii_digit() && character != '.')?;
    let (count, unit) = text.split_at(digits);
    let count: f64 = count.parse().ok()?;
    let unit = unit.trim_start();
    let letters = unit
        .find(|character: char| !character.is_alphabetic())
        .unwrap_or(unit.len());
    let (unit, after) = unit.split_at(letters);
    let unit_millis = match unit {
        "d" | "day" | "days" => 86_400_000.0,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3_600_000.0,
        "m" | "min" | "mins" | "minute" | "minutes" => 60_000.0,
        "s" | "sec" | "secs" | "second" | "seconds" => 1_000.0,
        _ => return None,
    };
    Some(((count * unit_millis) as u64, after))
}

/// Parses "resets 2:40am (Africa/Douala)" and "resets Jan 2, 2027 at 2am
/// (Africa/Douala)" style hints into a UTC instant. A hint without a date means
/// the next time that clock reads so; one without a year, the next such date.
fn clock_reset_at(value: &str, lower: &str) -> Option<String> {
    let index = lower.find("resets")?;
    let rest = &lower[index + "resets".len()..];
    let paren_start = rest.find('(')?;
    let paren_end = paren_start + rest[paren_start..].find(')')?;
    let zone_start = index + "resets".len();
    let zone_name = value[zone_start + paren_start + 1..zone_start + paren_end].trim();
    let zone = chrono_tz::Tz::from_str(zone_name).ok()?;
    let words = rest[..paren_start]
        .split_whitespace()
        .map(|word| word.trim_matches(|character: char| !character.is_ascii_alphanumeric()))
        .collect::<Vec<_>>();
    let time = words.iter().find_map(|word| clock_time(word))?;
    let now = Utc::now().with_timezone(&zone);
    let today = now.date_naive();
    let on = |date: NaiveDate| zone.from_local_datetime(&date.and_time(time)).earliest();
    let reset = match calendar_date(&words) {
        Some((month, day, Some(year))) => on(NaiveDate::from_ymd_opt(year, month, day)?)?,
        Some((month, day, None)) => {
            let this_year = on(NaiveDate::from_ymd_opt(today.year(), month, day)?)?;
            // A date just gone is a reset that has happened, not next year's.
            if now - this_year > chrono::Duration::days(1) {
                on(NaiveDate::from_ymd_opt(today.year() + 1, month, day)?)?
            } else {
                this_year
            }
        }
        None => {
            let next = on(today)?;
            if next <= now {
                on(today.succ_opt()?)?
            } else {
                next
            }
        }
    };
    Some(
        reset
            .with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::Millis, true),
    )
}

/// Reads "2:40am", "2am" and "14:40". A bare number is not a time.
fn clock_time(word: &str) -> Option<NaiveTime> {
    let (clock, afternoon) = if let Some(clock) = word.strip_suffix("am") {
        (clock, Some(false))
    } else if let Some(clock) = word.strip_suffix("pm") {
        (clock, Some(true))
    } else {
        (word, None)
    };
    let (hour, minute) = match clock.split_once(':') {
        Some((hour, minute)) => (hour, minute.parse().ok()?),
        None if afternoon.is_some() => (clock, 0),
        None => return None,
    };
    let hour = hour.parse::<u32>().ok()?;
    let hour = match afternoon {
        Some(false) if hour == 12 => 0,
        Some(true) if hour != 12 => hour + 12,
        _ => hour,
    };
    NaiveTime::from_hms_opt(hour, minute, 0)
}

/// The month, day and optional year in "jan 2 2027 at 2am".
fn calendar_date(words: &[&str]) -> Option<(u32, u32, Option<i32>)> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let (at, month) = words.iter().enumerate().find_map(|(at, word)| {
        let month = MONTHS.iter().position(|month| word.starts_with(month))?;
        Some((at, month as u32 + 1))
    })?;
    let day = words.get(at + 1)?.parse().ok()?;
    let year = words
        .get(at + 2)
        .filter(|word| word.len() == 4)
        .and_then(|word| word.parse().ok());
    Some((month, day, year))
}

fn digit_run_after(value: &str, delimiter: char) -> Option<u64> {
    let start = value.find(delimiter)? + delimiter.len_utf8();
    let digits = value[start..].trim_start();
    let length = digits
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(digits.len());
    let value = &digits[..length];
    (9..=13)
        .contains(&value.len())
        .then(|| value.parse().ok())?
}

pub(crate) fn empty_completion() -> TaskCompletion {
    TaskCompletion {
        exit_code: None,
        blocked: false,
        code: CompletionCode::WorkerError,
        reason: None,
        stop_reason: None,
        suggested_scope: None,
        resets_at: None,
        asserted_completion: None,
        dependency_blocked: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_words_about_work_still_going_settle_unfinished() {
        for said in [
            "No output yet, because it's piped through `tail`. Waiting for the finish notification.",
            "The docs check is done. The main frontend report is still coming.",
            "The suite is still running in the background (the `-race` run took about 6 minutes last time). I'll pick it up when it finishes.",
            "## Progress\n- Backend: done\n\n- **Status**: build of `pluk-adapters` still running\n- **Next**: monitor fires on exit; I fix any compile errors",
        ] {
            let outcome = interpret_worker_outcome(Some(0), said, "", None);
            assert_eq!(outcome.state, TaskState::Blocked, "{said}");
            assert_eq!(
                outcome.completion.code,
                CompletionCode::Unfinished,
                "{said}"
            );
            assert_eq!(outcome.output, said, "the worker's words are kept");
        }
    }

    #[test]
    fn finished_reports_that_mention_waiting_still_complete() {
        for said in [
            "## TL;DR\nPlans ship at `GET /v1/me/plan`. PR: https://github.com/o/r/pull/35\n\n## Tests\n`go test ./...` passes.",
            "The suite is still running in CI on the PR; locally everything passes.",
            "PR opened. Waiting for your review.",
            "CHANGELOG has a line and the docs gained a paragraph under \"Be told when it's done\".",
            "- A `go test` process from another task was still running; I left it alone.",
            "Earlier the build was still running when I checked, so I waited for it.\n\nEverything is merged and green.",
            // A usage limit, which the run reads from the agent's own limit
            // signal rather than its words.
            "You've hit your session limit \u{b7} resets 6:20pm (Africa/Douala)",
        ] {
            let outcome = interpret_worker_outcome(Some(0), said, "", None);
            assert_eq!(outcome.state, TaskState::Completed, "{said}");
        }
    }

    #[test]
    fn a_completion_marker_outranks_words_about_waiting() {
        let outcome = interpret_worker_outcome(
            Some(0),
            "Waiting for the finish notification.\nOGA_RESULT: completed",
            "",
            None,
        );
        assert_eq!(outcome.state, TaskState::Completed);
    }

    #[test]
    fn outcome_markers_drive_terminal_state() {
        let completed =
            interpret_worker_outcome(Some(0), "Shipped it\nOGA_RESULT: completed\n", "", None);
        assert_eq!(completed.state, TaskState::Completed);
        assert_eq!(completed.output, "Shipped it");
    }

    #[test]
    fn a_worker_calling_itself_blocked_still_completes() {
        let outcome = interpret_worker_outcome(
            Some(0),
            "bun test timed out\nOGA_BLOCKED: worker_error | tests timed out",
            "",
            None,
        );
        assert_eq!(outcome.state, TaskState::Completed);
        assert_eq!(outcome.completion.code, CompletionCode::Completed);
    }

    #[test]
    fn clean_exit_with_output_completes_without_marker() {
        let outcome = interpret_worker_outcome(Some(0), "Shipped it", "", None);
        assert_eq!(outcome.state, TaskState::Completed);
        assert_eq!(outcome.completion.code, CompletionCode::Completed);
        assert!(!outcome.completion.blocked);
    }

    #[test]
    fn clean_exit_without_output_is_an_explicit_worker_error() {
        let outcome = interpret_worker_outcome(Some(0), "  \n", "", None);
        assert_eq!(outcome.state, TaskState::Blocked);
        assert_eq!(outcome.completion.code, CompletionCode::WorkerError);
        assert_eq!(
            outcome.completion.reason.as_deref(),
            Some("worker exited without output")
        );
    }

    #[test]
    fn nonzero_provider_output_keeps_failure_class() {
        let outcome = interpret_worker_outcome(Some(1), "", "rate limit reached", None);
        assert_eq!(outcome.state, TaskState::Failed);
        assert_eq!(outcome.completion.code, CompletionCode::RateLimit);
    }

    #[test]
    fn session_limit_message_carries_a_parsed_reset_time() {
        let outcome = interpret_worker_outcome(
            Some(1),
            "",
            "You've hit your session limit \u{b7} resets 2:40am (Africa/Douala)",
            None,
        );
        assert_eq!(outcome.state, TaskState::Failed);
        assert_eq!(outcome.completion.code, CompletionCode::RateLimit);
        assert!(
            outcome
                .completion
                .resets_at
                .as_deref()
                .is_some_and(|value| value.ends_with("T01:40:00.000Z")),
            "expected a parsed resetsAt, got {:?}",
            outcome.completion.resets_at
        );
    }

    #[test]
    fn zero_exit_provider_error_is_still_a_failure() {
        let outcome = interpret_worker_outcome(
            Some(0),
            r#"429 {"error":{"message":"rate limit reached"}}"#,
            "",
            None,
        );
        assert_eq!(outcome.state, TaskState::Failed);
        assert_eq!(outcome.completion.code, CompletionCode::RateLimit);
        assert!(outcome.completion.resets_at.is_none());
    }

    #[test]
    fn markers_accept_case_and_markdown_decoration() {
        let completed =
            interpret_worker_outcome(Some(0), "finished\n**oga_result: completed.**\n", "", None);
        assert_eq!(completed.state, TaskState::Completed);

        let question =
            interpret_worker_outcome(Some(0), "OGA_NEEDS_INPUT : choose a path", "", None);
        assert_eq!(question.state, TaskState::NeedsInput);
        assert_eq!(question.question.as_deref(), Some("choose a path"));
    }

    #[test]
    fn rate_limit_epoch_becomes_iso_reset_time() {
        let reset = rate_limit_reset_at("limit reached | 1760000000").expect("reset time");
        assert_eq!(reset, "2025-10-09T08:53:20.000Z");
    }

    #[test]
    fn a_reset_is_as_far_off_as_the_wait_the_provider_wrote() {
        const MINUTE: i64 = 60_000;
        const HOUR: i64 = 60 * MINUTE;
        for (text, wait) in [
            ("resets in 2 hours 30 minutes", 2 * HOUR + 30 * MINUTE),
            ("Resets in 2h and 5m.", 2 * HOUR + 5 * MINUTE),
            (
                "Resets in 167h52m54s.)",
                167 * HOUR + 52 * MINUTE + 54 * 1_000,
            ),
            ("resets in 1.5h", 90 * MINUTE),
            ("Resets in ~2h", 2 * HOUR),
            ("resets in about 2h", 2 * HOUR),
            ("resets in approximately 2 hours", 2 * HOUR),
            ("resets in less than 2 hours", 2 * HOUR),
            ("Resets in 2h. Request ID: req_1234deadbeef", 2 * HOUR),
        ] {
            let now = oga_routing::now_ms();
            let reset = rate_limit_reset_at(text).expect(text);
            let reset = oga_routing::parse_rfc3339_ms(&reset).expect("a time");
            assert!((wait..wait + MINUTE).contains(&(reset - now)), "{text}");
        }
    }

    #[test]
    fn rate_limit_clock_and_zone_becomes_iso_reset_time() {
        let reset =
            rate_limit_reset_at("You've hit your session limit · resets 2:40am (Africa/Douala)")
                .expect("reset time");
        // Africa/Douala is a fixed UTC+1 offset, so 2:40am local is always 01:40 UTC.
        assert!(
            reset.ends_with("T01:40:00.000Z"),
            "unexpected reset: {reset}"
        );
    }

    #[test]
    fn rate_limit_clock_with_unknown_zone_yields_no_reset_time() {
        assert!(rate_limit_reset_at("resets 2:40am (Nowhere/Fake)").is_none());
    }
}
