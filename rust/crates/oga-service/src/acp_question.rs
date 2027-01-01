//! Permission requests outside the task's scope, put to a person one at a time
//! while the worker stays parked on them.

use std::{future::Future, sync::Mutex, time::Duration};

use oga_domain::PERMISSION_REPLY_HINT;
use tokio::{
    sync::{Notify, oneshot},
    time::Instant,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    Allow,
    Refuse,
    /// Refuse the step because the worker is to do something else.
    Instead,
}

impl Verdict {
    fn read(phrase: &str) -> Option<Self> {
        match phrase.trim().to_ascii_lowercase().as_str() {
            "allow" | "allow it" | "yes" | "y" | "ok" | "okay" | "go ahead" => Some(Self::Allow),
            "refuse" | "refuse it" | "no" | "n" | "don't" | "deny" => Some(Self::Refuse),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Refuse => "refuse",
            Self::Instead => "instead",
        }
    }
}

#[derive(Debug)]
pub(crate) struct Answer {
    pub(crate) verdict: Verdict,
    /// What the worker is told once it has the verdict.
    pub(crate) instruction: Option<String>,
    /// Closes when the request that asked has been decided.
    pub(crate) decided: Option<oneshot::Sender<()>>,
}

impl Answer {
    /// A yes or a no counts only as a whole sentence, and what follows it is an
    /// instruction. A yes that goes on to limit or take back what it allowed is
    /// an instruction throughout, because the step may be what it rules out.
    pub(crate) fn read(reply: &str) -> Self {
        let reply = reply.trim();
        let (first, rest) = first_sentence(reply);
        let (verdict, instruction) = match Verdict::read(first) {
            Some(Verdict::Allow) if !rest.is_empty() && !allows_outright(first, rest) => {
                (Verdict::Instead, reply)
            }
            Some(verdict) => (verdict, rest),
            None => (Verdict::Instead, reply),
        };
        Self {
            verdict,
            instruction: (!instruction.is_empty()).then(|| instruction.to_owned()),
            decided: None,
        }
    }
}

/// Whether a yes with more to say is plainly a yes. "OK" and "yes" also open
/// sentences that refuse, so only "allow" counts here.
fn allows_outright(first: &str, rest: &str) -> bool {
    let says_allow = matches!(
        first.trim().to_ascii_lowercase().as_str(),
        "allow" | "allow it"
    );
    says_allow && !rest.split_whitespace().any(limits)
}

fn limits(word: &str) -> bool {
    let word = word
        .trim_matches(|mark: char| !mark.is_alphanumeric())
        .to_lowercase()
        .replace('\u{2019}', "'");
    word.ends_with("n't")
        || matches!(
            word.as_str(),
            "no" | "not"
                | "never"
                | "cannot"
                | "dont"
                | "but"
                | "only"
                | "just"
                | "except"
                | "unless"
                | "if"
                | "until"
                | "without"
                | "wait"
                | "stop"
                | "refuse"
                | "deny"
                | "instead"
                | "actually"
        )
}

/// Splits after the first `.`, `!` or line end. A mark inside a word, as in a
/// file name, ends nothing.
fn first_sentence(reply: &str) -> (&str, &str) {
    let end = reply.char_indices().find(|&(index, mark)| match mark {
        '\n' => true,
        '.' | '!' => !reply[index + 1..].starts_with(|next: char| next.is_alphanumeric()),
        _ => false,
    });
    let Some((end, _)) = end else {
        return (reply, "");
    };
    let rest =
        reply[end..].trim_start_matches(|mark: char| ".!".contains(mark) || mark.is_whitespace());
    (&reply[..end], rest)
}

#[derive(Default)]
struct Slot {
    closed: bool,
    waiting: Option<oneshot::Sender<Answer>>,
}

#[derive(Default)]
pub(crate) struct Questions {
    /// Tokio's mutex is fair, so queued questions open oldest first.
    turn: tokio::sync::Mutex<()>,
    slot: Mutex<Slot>,
    pub(crate) clock: TurnClock,
}

impl Questions {
    /// `None` when the run stopped first or `open` could not put the question
    /// to anyone.
    pub(crate) async fn ask<Open>(&self, open: Open) -> Option<Answer>
    where
        Open: Future<Output = bool>,
    {
        let _turn = self.turn.lock().await;
        let (sender, answer) = oneshot::channel();
        {
            let mut slot = self.slot();
            if slot.closed {
                return None;
            }
            slot.waiting = Some(sender);
        }
        if !open.await {
            self.slot().waiting = None;
            return None;
        }
        self.clock.pause();
        let answer = answer.await.ok();
        self.clock.resume();
        answer
    }

    /// The open question's answer channel, taken so only one reply decides it.
    pub(crate) fn take(&self) -> Option<oneshot::Sender<Answer>> {
        self.slot().waiting.take()
    }

    /// Withdraws the open question and every one still queued.
    pub(crate) fn close(&self) {
        let mut slot = self.slot();
        slot.closed = true;
        slot.waiting = None;
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Slot> {
        self.slot
            .lock()
            .expect("question slot lock is not poisoned")
    }
}

/// The turn's deadline, which does not run while a person is being asked.
#[derive(Default)]
pub(crate) struct TurnClock {
    state: Mutex<ClockState>,
    resumed: Notify,
}

#[derive(Default)]
struct ClockState {
    deadline: Option<Instant>,
    paused_since: Option<Instant>,
}

impl TurnClock {
    pub(crate) fn start(&self, bound: Duration) {
        self.state().deadline = Some(Instant::now() + bound);
    }

    fn pause(&self) {
        self.state().paused_since.get_or_insert_with(Instant::now);
    }

    fn resume(&self) {
        {
            let mut state = self.state();
            if let Some(since) = state.paused_since.take()
                && let Some(deadline) = &mut state.deadline
            {
                *deadline += since.elapsed();
            }
        }
        self.resumed.notify_waiters();
    }

    pub(crate) async fn expired(&self) {
        loop {
            // Taken before the state is read, so a resume in between still wakes it.
            let resumed = self.resumed.notified();
            let deadline = {
                let state = self.state();
                state.deadline.filter(|_| state.paused_since.is_none())
            };
            match deadline {
                None => resumed.await,
                Some(deadline) if Instant::now() >= deadline => return,
                Some(deadline) => tokio::select! {
                    () = tokio::time::sleep_until(deadline) => {}
                    () = resumed => {}
                },
            }
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, ClockState> {
        self.state.lock().expect("turn clock lock is not poisoned")
    }
}

pub(crate) fn permission_question(
    command: Option<&str>,
    writes: bool,
    outside: &[String],
) -> String {
    let paths = outside.join(", ");
    let step = match command {
        Some(command) => {
            format!("run `{command}`, which reaches {paths}, outside what this task may use")
        }
        None if writes => format!("change {paths}, which this task isn't allowed to change"),
        None => format!("read {paths}, which this task isn't allowed to read"),
    };
    format!("The worker wants to {step}. Allow it? {PERMISSION_REPLY_HINT}")
}
