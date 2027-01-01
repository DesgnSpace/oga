//! Tells the user when a task stops, whether or not Oga is on screen.
//!
//! The shell already consumes every task's frames for the sidebar, so the same
//! stream decides what is worth interrupting for. Only the states a task
//! cannot leave on its own are worth a word: work that finished, work that
//! stopped short, and work that is waiting on an answer. Cancelling is the
//! user's own doing, so it passes in silence, and so does a stop that Oga
//! follows up by itself.

#[cfg(target_os = "macos")]
mod mac;

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use oga_client::bridge::TaskFollower;
use oga_domain::{EventPointer, PERMISSION_REPLY_HINT, TaskState};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokio::sync::Notify;

use crate::lifecycle;

/// Carries the task a clicked notification asked to see.
pub const OPEN_TASK_EVENT: &str = "oga-open-task";

/// How long tasks that stop together are held, so a batch that lands at once
/// arrives as one notification per outcome instead of one per task.
const COALESCE_WINDOW: Duration = Duration::from_millis(1_500);
/// How long a stop is held at least. What Oga does about it, such as waiting for
/// usage to reset, arrives as a frame of its own right after.
const SETTLE_TIME: Duration = Duration::from_millis(500);
/// How many stops are remembered, so a stream that reconnects and replays
/// cannot say the same thing twice.
const REMEMBERED_STOPS: usize = 256;
/// The longest task name a notification carries.
const MAX_NAME: usize = 80;
/// The longest question or reason a notification carries.
const MAX_REASON: usize = 180;
/// How many task names a grouped notification lists before counting the rest.
const NAMED_IN_GROUP: usize = 3;

/// What the user is told about a task that stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Finished,
    NeedsAnswer,
    Stopped,
}

/// The order a burst is announced in: good news, then what is waiting on the
/// user, then what went wrong.
const OUTCOMES: [Outcome; 3] = [Outcome::Finished, Outcome::NeedsAnswer, Outcome::Stopped];

impl Outcome {
    fn of(state: TaskState) -> Option<Self> {
        match state {
            TaskState::Completed => Some(Self::Finished),
            TaskState::NeedsInput => Some(Self::NeedsAnswer),
            TaskState::Failed | TaskState::Blocked => Some(Self::Stopped),
            _ => None,
        }
    }

    fn line(self) -> &'static str {
        match self {
            Self::Finished => "Finished.",
            Self::NeedsAnswer => "Waiting on your answer.",
            Self::Stopped => "Stopped before it finished.",
        }
    }

    fn heading(self, count: usize) -> String {
        match self {
            Self::Finished => format!("{count} tasks finished"),
            Self::NeedsAnswer => format!("{count} tasks are waiting on you"),
            Self::Stopped => format!("{count} tasks stopped before they finished"),
        }
    }
}

/// A task that reached a state it cannot leave on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    pub task_id: String,
    pub name: String,
    pub outcome: Outcome,
    /// The question it asks, or why it stopped.
    pub reason: Option<String>,
}

impl Stop {
    fn of(pointer: &EventPointer) -> Option<Self> {
        Some(Self {
            task_id: pointer.task_id.clone(),
            name: task_name(pointer),
            outcome: stop_outcome(pointer)?,
            reason: pointer.reason.clone(),
        })
    }

    /// What the user has to know to act: the question or the reason when the
    /// task gave one.
    fn body(&self) -> String {
        self.reason
            .as_deref()
            .map(banner_text)
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| self.outcome.line().to_owned())
    }
}

/// One notification, ready to hand to the platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub title: String,
    pub body: String,
    /// The task the notification opens, when it speaks for a single one.
    pub task_id: Option<String>,
}

/// Turns what stopped into what the user reads: one notification per outcome,
/// so twenty tasks landing together cost three banners rather than twenty.
pub fn messages(stops: &[Stop]) -> Vec<Message> {
    OUTCOMES
        .into_iter()
        .filter_map(|outcome| {
            let group: Vec<&Stop> = stops
                .iter()
                .filter(|stop| stop.outcome == outcome)
                .collect();
            match group.as_slice() {
                [] => None,
                [only] => Some(Message {
                    title: shorten(&only.name, MAX_NAME),
                    body: only.body(),
                    task_id: Some(only.task_id.clone()),
                }),
                many => Some(Message {
                    title: outcome.heading(many.len()),
                    body: names(many),
                    task_id: None,
                }),
            }
        })
        .collect()
}

/// Reads as "One and Two", or "One, Two, Three and 2 more".
fn names(stops: &[&Stop]) -> String {
    let mut named: Vec<String> = stops
        .iter()
        .take(NAMED_IN_GROUP)
        .map(|stop| shorten(&stop.name, MAX_NAME))
        .collect();
    let last = match stops.len() - named.len() {
        0 => named.pop().unwrap_or_default(),
        1 => "1 more".to_owned(),
        unnamed => format!("{unnamed} more"),
    };
    if named.is_empty() {
        return last;
    }
    format!("{} and {last}", named.join(", "))
}

fn shorten(text: &str, limit: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= limit {
        return trimmed.to_owned();
    }
    let kept: String = trimmed.chars().take(limit - 1).collect();
    format!("{}…", kept.trim_end())
}

/// A question or reason as one short line. A banner takes no typed reply, so
/// the hint about what to type is left out.
fn banner_text(reason: &str) -> String {
    let line = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = line.strip_suffix(PERMISSION_REPLY_HINT).unwrap_or(&line);
    let mut letters = line.chars();
    let Some(first) = letters.next() else {
        return String::new();
    };
    let sentence: String = first.to_uppercase().chain(letters).collect();
    shorten(&sentence, MAX_REASON)
}

/// The stops of one burst, held until the window closes.
#[derive(Default)]
struct Pending {
    stops: Vec<(Instant, Stop)>,
    seen: VecDeque<i64>,
}

impl Pending {
    /// Takes one frame, and answers whether it left something new to announce.
    /// A task holds one stop at most: its latest, and none once it goes on.
    fn note(&mut self, pointer: &EventPointer, on_screen: bool) -> bool {
        if left_its_stop(pointer) {
            self.stops
                .retain(|(_, stop)| stop.task_id != pointer.task_id);
        }
        let Some(stop) = Stop::of(pointer).filter(|_| !on_screen) else {
            return false;
        };
        if self.seen.contains(&pointer.id) {
            return false;
        }
        self.seen.push_back(pointer.id);
        if self.seen.len() > REMEMBERED_STOPS {
            self.seen.pop_front();
        }
        self.stops.retain(|(_, held)| held.task_id != stop.task_id);
        self.stops.push((Instant::now(), stop));
        true
    }

    /// Takes the stops that have held for long enough by `now`.
    fn take_settled(&mut self, now: Instant) -> Vec<Stop> {
        let (settled, fresh) = std::mem::take(&mut self.stops)
            .into_iter()
            .partition(|(since, _)| now.duration_since(*since) >= SETTLE_TIME);
        self.stops = fresh;
        settled.into_iter().map(|(_, stop)| stop).collect()
    }
}

/// Decides what the user hears about, and when.
pub struct Notifier<R: Runtime> {
    app: AppHandle<R>,
    follower: TaskFollower,
    enabled: Arc<AtomicBool>,
    pending: Arc<Mutex<Pending>>,
    stopped: Arc<Notify>,
}

impl<R: Runtime> Clone for Notifier<R> {
    fn clone(&self) -> Self {
        Self {
            app: self.app.clone(),
            follower: self.follower.clone(),
            enabled: self.enabled.clone(),
            pending: self.pending.clone(),
            stopped: self.stopped.clone(),
        }
    }
}

impl<R: Runtime> Notifier<R> {
    pub fn new(app: AppHandle<R>, follower: TaskFollower) -> Self {
        Self {
            app,
            follower,
            enabled: Arc::new(AtomicBool::new(true)),
            pending: Arc::new(Mutex::new(Pending::default())),
            stopped: Arc::new(Notify::new()),
        }
    }

    /// Starts the loop that holds a burst together and hands the platform the
    /// notifications it turned into, and readies the click route.
    pub fn start(&self) {
        #[cfg(target_os = "macos")]
        mac::route_clicks(self.app.clone());
        let notifier = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                notifier.stopped.notified().await;
                tokio::time::sleep(COALESCE_WINDOW).await;
                while notifier.announce() {
                    tokio::time::sleep(SETTLE_TIME).await;
                }
            }
        });
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
        if !enabled {
            self.pending().stops.clear();
        }
    }

    /// Takes one frame from the broker stream.
    pub fn note(&self, pointer: &EventPointer) {
        if !self.enabled.load(Ordering::Relaxed) {
            return;
        }
        // Asked before the lock is taken: the window answers from the main
        // thread, which may itself be waiting for the lock.
        let on_screen = stop_outcome(pointer).is_some() && self.on_screen(&pointer.task_id);
        let announce = self.pending().note(pointer, on_screen);
        if announce {
            self.stopped.notify_one();
        }
    }

    /// A task the user is already reading, in a window they are looking at,
    /// needs no banner: they are watching it land.
    fn on_screen(&self, task_id: &str) -> bool {
        if self.follower.watching().as_deref() != Some(task_id) {
            return false;
        }
        self.app
            .get_webview_window(lifecycle::MAIN_WINDOW_LABEL)
            .is_some_and(|window| {
                window.is_visible().unwrap_or(false) && window.is_focused().unwrap_or(false)
            })
    }

    /// Shows what has settled, and answers whether a newer stop is still held.
    fn announce(&self) -> bool {
        let (stops, holds_more) = {
            let mut pending = self.pending();
            let stops = pending.take_settled(Instant::now());
            (stops, !pending.stops.is_empty())
        };
        for message in messages(&stops) {
            self.show(message);
        }
        holds_more
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, Pending> {
        self.pending.lock().expect("pending notifications lock")
    }

    fn show(&self, message: Message) {
        #[cfg(target_os = "macos")]
        mac::show(&self.app, message);
        #[cfg(not(target_os = "macos"))]
        {
            use tauri_plugin_notification::NotificationExt;
            let _ = self
                .app
                .notification()
                .builder()
                .title(message.title)
                .body(message.body)
                .show();
        }
    }
}

/// Brings the window forward on the task a notification was about.
fn open_task<R: Runtime>(app: &AppHandle<R>, task_id: &str) {
    lifecycle::show_main_window(app);
    let _ = app.emit(OPEN_TASK_EVENT, task_id);
}

/// What the user calls the task. A frame falls back to the task's id when the
/// work was never named, and an id says nothing to the person reading a banner.
fn task_name(pointer: &EventPointer) -> String {
    let title = pointer.title.trim();
    if title.is_empty() || title == pointer.task_id {
        return "Your task".to_owned();
    }
    title.to_owned()
}

/// The events a task writes when it stops. A task also carries its state on
/// every frame while it runs, so the state alone would fire on activity that
/// merely followed the stop.
fn is_stop(event_type: &str) -> bool {
    matches!(
        event_type,
        "completed"
            | "failed"
            | "needs_input"
            | "blocked"
            | "permission_asked"
            | "checkout_preparation_failed"
            | INTERRUPTED
    )
}

/// The event a run writes when Oga restarting or the computer sleeping cut it
/// short.
const INTERRUPTED: &str = "run_interrupted";

/// How the task stopped, when the frame is the one that says so.
fn stop_outcome(pointer: &EventPointer) -> Option<Outcome> {
    if !is_stop(&pointer.event_type) {
        return None;
    }
    if pointer.event_type == INTERRUPTED {
        // Without a reason, Oga starts the run again by itself.
        pointer.reason.as_ref()?;
        // Nobody asked for this cancel, unlike one a person makes.
        if pointer.state == TaskState::Cancelled {
            return Some(Outcome::Stopped);
        }
    }
    Outcome::of(pointer.state)
}

/// Whether the frame shows the task past its stop: waiting for its next try,
/// working again, or cancelled by a person.
fn left_its_stop(pointer: &EventPointer) -> bool {
    pointer.event_type == "cancelled" || !pointer.state.settled()
}

/// Turns notifications on or off for the rest of the session; the web view
/// holds the user's choice and pushes it down at startup.
#[tauri::command]
pub fn set_task_notifications(notifier: tauri::State<'_, Notifier<tauri::Wry>>, enabled: bool) {
    notifier.set_enabled(enabled);
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    /// A frame as the service sends it.
    fn frame(id: i64, task: &str, event_type: &str, state: &str, reason: Value) -> EventPointer {
        let mut frame = json!({
            "id": id, "cursor": id, "taskId": task, "type": event_type, "kind": "lifecycle",
            "state": state, "at": "2026-01-01T00:00:00.000Z",
            "title": format!("Task {task}"), "summary": "Update",
        });
        if !reason.is_null() {
            frame["reason"] = reason;
        }
        serde_json::from_value(frame).expect("frame")
    }

    /// The banners one window of frames ends in.
    fn banners(frames: &[EventPointer]) -> Vec<(String, String)> {
        let mut pending = Pending::default();
        for frame in frames {
            pending.note(frame, false);
        }
        messages(&pending.take_settled(Instant::now() + SETTLE_TIME))
            .into_iter()
            .map(|message| (message.title, message.body))
            .collect()
    }

    fn banner(title: &str, body: &str) -> Vec<(String, String)> {
        vec![(title.to_owned(), body.to_owned())]
    }

    #[test]
    fn every_stop_that_waits_on_the_user_says_what_it_needs() {
        let asked =
            "The worker wants to read /srv/notes, which this task isn't allowed to read. Allow it?";
        for (event_type, state, reason, body) in [
            (
                "permission_asked",
                "needs_input",
                format!("{asked} Reply allow or refuse, or say what it should do instead."),
                asked,
            ),
            (
                "checkout_preparation_failed",
                "failed",
                "could not prepare checkout: the branch is gone".to_owned(),
                "Could not prepare checkout: the branch is gone",
            ),
            (
                "run_interrupted",
                "needs_input",
                "Stopped when Oga restarted. How should it go on?".to_owned(),
                "Stopped when Oga restarted. How should it go on?",
            ),
            (
                "run_interrupted",
                "cancelled",
                "Stopped when Oga restarted.".to_owned(),
                "Stopped when Oga restarted.",
            ),
        ] {
            assert_eq!(
                banners(&[frame(1, "a", event_type, state, json!(reason))]),
                banner("Task a", body),
                "{event_type} {state}"
            );
        }
    }

    #[test]
    fn only_a_stop_that_is_left_to_the_user_is_announced() {
        let cancelled = frame(1, "a", "cancelled", "cancelled", Value::Null);
        assert_eq!(banners(&[cancelled]), []);

        // Every later frame of a finished task carries its state too.
        let after_finishing = frame(1, "a", "agent.result", "completed", Value::Null);
        assert_eq!(banners(&[after_finishing]), []);

        // The task may have moved on by the time the frame is sent.
        for state in ["pending", "running", "cancelled", "failed"] {
            let restarted = frame(1, "a", "run_interrupted", state, Value::Null);
            assert_eq!(banners(&[restarted]), [], "{state}");
        }
    }

    #[test]
    fn a_failure_oga_waits_out_says_nothing() {
        assert_eq!(
            banners(&[
                frame(1, "a", "failed", "failed", json!("usage limit reached")),
                frame(2, "a", "hold_armed", "pending", Value::Null),
            ]),
            []
        );
    }

    #[test]
    fn a_failure_just_before_the_window_closes_waits_for_what_oga_does_next() {
        let mut pending = Pending::default();
        let failed = frame(1, "a", "failed", "failed", json!("usage limit reached"));
        pending.note(&failed, false);
        assert_eq!(pending.take_settled(Instant::now()), []);

        pending.note(&frame(2, "a", "hold_armed", "pending", Value::Null), false);
        assert_eq!(pending.take_settled(Instant::now() + SETTLE_TIME), []);
    }

    #[test]
    fn a_task_that_stops_twice_in_one_burst_counts_once() {
        assert_eq!(
            banners(&[
                frame(1, "a", "failed", "failed", json!("the connection dropped")),
                frame(
                    2,
                    "a",
                    "blocked",
                    "blocked",
                    json!("the plan was cancelled")
                ),
            ]),
            banner("Task a", "The plan was cancelled")
        );
    }

    #[test]
    fn a_long_task_name_is_cut_to_fit_a_banner() {
        let name = "x".repeat(200);

        let shortened = shorten(&name, MAX_NAME);

        assert_eq!(shortened.chars().count(), MAX_NAME);
        assert!(shortened.ends_with('…'));
    }
}
