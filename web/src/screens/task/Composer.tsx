// The conversation composer routes one input to reply, steer, queue, or resume.

import * as React from "react";
import { updateReplyDraft, useReplyDraft } from "@/state/reply-drafts";
import { clearSentComments, detachComments, useReviewComments } from "@/state/review-comments";
import { commentsMessage } from "@/domain/changes/comments";
import type { Task, TaskScope } from "@/bridge/types";
import type { ActivitySubagent } from "@/domain/activity";
import type { TodoProgress } from "@/domain/trace";
import { ICON_SIZE, ReturnIcon } from "@/ui/icons";
import { ComposerTray } from "./ComposerTray";

export type ComposerSendMode = "primary" | "steer";

export type ComposerSendChoice = "now" | "queue";

export type ConversationInputRouting =
  | { type: "reply"; question: string }
  | { type: "steer" }
  | { type: "steer-and-queue" }
  | { type: "queue" }
  | { type: "resume"; textRequired: boolean }
  | { type: "none" };

export function routingForState(
  state: string,
  offerSteer: boolean,
  question: string | undefined,
): ConversationInputRouting {
  switch (state) {
    case "needs_input":
      return { type: "reply", question: question ?? "" };
    case "running":
      return offerSteer ? { type: "steer-and-queue" } : { type: "queue" };
    case "queued":
    case "answered":
      return { type: "queue" };
    case "preparing_checkout":
    case "removing_checkout":
      return { type: "none" };
    case "pending":
    case "failed":
    case "cancelled":
    case "blocked":
      return { type: "resume", textRequired: false };
    case "completed":
      return { type: "resume", textRequired: true };
    default:
      return { type: "none" };
  }
}

function placeholder(routing: ConversationInputRouting): string {
  switch (routing.type) {
    case "reply":
      return "Type your answer…";
    case "steer":
      return "Send a message…";
    case "steer-and-queue":
    case "queue":
      return "Add a follow-up…";
    case "resume":
      return routing.textRequired ? "Say what should happen next…" : "Add a message…";
    case "none":
      return "";
  }
}

function actionLabel(routing: ConversationInputRouting): string {
  switch (routing.type) {
    case "reply":
      return "Reply";
    case "steer":
      return "Send";
    case "steer-and-queue":
    case "queue":
      return "Queue";
    case "resume":
      return routing.textRequired ? "Send" : "Continue";
    case "none":
      return "Send";
  }
}

function routingsEqual(a: ConversationInputRouting, b: ConversationInputRouting): boolean {
  if (a.type !== b.type) return false;
  if (a.type === "resume" && b.type === "resume") return a.textRequired === b.textRequired;
  return true;
}

function isMac(): boolean {
  const platform = typeof navigator === "undefined" ? "" : `${navigator.platform} ${navigator.userAgent}`;
  return /Mac/.test(platform);
}

export function submitShortcut(): string {
  return isMac() ? "⌘↵" : "Ctrl+↵";
}

function alternateShortcut(): string {
  return isMac() ? "⌥↵" : "Alt+↵";
}

export function modeForChoice(choice: ComposerSendChoice): ComposerSendMode {
  return choice === "now" ? "steer" : "primary";
}

function otherChoice(choice: ComposerSendChoice): ComposerSendChoice {
  return choice === "now" ? "queue" : "now";
}

function choiceLabel(choice: ComposerSendChoice): string {
  return choice === "now" ? "Send now" : "Queue";
}

/** e.g. `⌘↵ to send now, ⌥↵ to queue` */
function sendHint(routing: ConversationInputRouting, choice: ComposerSendChoice): string {
  const submit = submitShortcut();
  if (routing.type !== "steer-and-queue") return `${submit} to ${actionLabel(routing).toLowerCase()}`;
  const alternate = alternateShortcut();
  return choice === "now"
    ? `${submit} to send now, ${alternate} to queue`
    : `${submit} to queue, ${alternate} to send now`;
}

function choiceHelp(choice: ComposerSendChoice): string {
  return choice === "now"
    ? "The run picks it up straight away"
    : "Goes when this run finishes";
}

export function isSendDisabled(routing: ConversationInputRouting, message: string): boolean {
  const empty = message.trim() === "";
  switch (routing.type) {
    case "steer":
    case "steer-and-queue":
    case "queue":
    case "reply":
      return empty;
    case "resume":
      return routing.textRequired && empty;
    case "none":
      return true;
  }
}

export function isResume(routing: ConversationInputRouting): boolean {
  return routing.type === "resume";
}

export interface ComposerRequest {
  mode: ComposerSendMode;
  instruction: string | undefined;
}

/** Return false to keep the draft text (the send failed); anything else clears it. */
export type ComposerSend = (request: ComposerRequest) => Promise<boolean | void> | boolean | void;

export interface ConversationComposerProps {
  routing: ConversationInputRouting;
  scope?: TaskScope;
  queued: string[];
  subagents: ActivitySubagent[];
  todos: TodoProgress | undefined;
  notice?: string | null;
  onSend: ComposerSend;
  onRemoveQueued: (index: number) => void;
  onSelectSubagent: (nodeId: string) => void;
  /** Set while the worker may be waiting for a yes or no, which comments would muddle. */
  holdComments?: boolean;
  task: Task;
  focusRequest?: { taskId: string; nonce: number };
  onFocusRequestConsumed: (nonce: number) => void;
}

const COMPOSER_MIN_HEIGHT = 44;
const COMPOSER_MAX_HEIGHT = 160;

export function ConversationComposer({
  routing,
  scope,
  queued,
  subagents,
  todos,
  notice,
  onSend,
  onRemoveQueued,
  onSelectSubagent,
  holdComments = false,
  task,
  focusRequest,
  onFocusRequestConsumed,
}: ConversationComposerProps) {
  const { text: draft, sending } = useReplyDraft(task.id);
  const setDraft = (text: string) => updateReplyDraft(task.id, { text });
  const comments = useReviewComments(task.id);
  const attached = React.useMemo(
    () =>
      Object.entries(comments)
        .map(([path, onFile]) => ({ path, comments: onFile.filter((comment) => comment.attached) }))
        .filter((file) => file.comments.length > 0),
    [comments],
  );
  const sentAlong = holdComments ? [] : attached;
  const message = [draft.trim(), commentsMessage(sentAlong)].filter((part) => part !== "").join("\n\n");
  // The send choice while a run is active. Send now is the default, and the
  // last choice sticks for this view only.
  const [choice, setChoice] = React.useState<ComposerSendChoice>("now");
  const dualSend = routing.type === "steer-and-queue";
  const mode = dualSend ? modeForChoice(choice) : "primary";
  const disabled = isSendDisabled(routing, message) || sending;
  const inputRef = React.useRef<HTMLTextAreaElement>(null);
  const label = dualSend ? choiceLabel(choice) : actionLabel(routing);
  const shortcut = submitShortcut();
  const alternate = alternateShortcut();
  const prompt =
    dualSend && choice === "now" ? "Send a message…" : placeholder(routing);
  const hint = routing.type === "none" ? "" : `${prompt.replace(/…$/, "")} · ${sendHint(routing, choice)}`;

  React.useEffect(() => {
    if (!focusRequest || focusRequest.taskId !== task.id) return;
    const input = inputRef.current;
    if (!input) return;
    input.focus();
    if (document.activeElement === input) onFocusRequestConsumed(focusRequest.nonce);
  }, [focusRequest, onFocusRequestConsumed, task.id]);

  const submit = async (mode: ComposerSendMode) => {
    if (disabled) return;
    updateReplyDraft(task.id, { sending: true });
    try {
      const cleared = await onSend({ mode, instruction: message === "" ? undefined : message });
      if (cleared === false) return;
      setDraft("");
      if (sentAlong.length > 0) {
        clearSentComments(task.id, new Set(sentAlong.flatMap((file) => file.comments)));
      }
    } finally {
      updateReplyDraft(task.id, { sending: false });
    }
  };

  const readOnlyScope = scope ? scope.write.length === 0 : false;
  const scopeLabel = scope ? (readOnlyScope ? "Read only" : "Can edit") : undefined;
  const scopeHelp = scope
    ? readOnlyScope
      ? "This run can read files but not change them."
      : "This run can change files."
    : undefined;
  const branch = task.worktree?.branch ?? task.branch;

  // Resetting height first makes scrollHeight reflect only the content, so it shrinks back too.
  React.useLayoutEffect(() => {
    const input = inputRef.current;
    if (!input) return;
    input.style.height = "0px";
    const next = Math.min(input.scrollHeight, COMPOSER_MAX_HEIGHT);
    input.style.height = `${Math.max(next, COMPOSER_MIN_HEIGHT)}px`;
    input.style.overflowY = input.scrollHeight > COMPOSER_MAX_HEIGHT ? "auto" : "hidden";
  }, [draft]);

  return (
    <section className="conversation-composer" aria-label="Task conversation">
      <div className="composer-stack">
        <ComposerTray
          queued={queued}
          subagents={subagents}
          todos={todos}
          comments={
            attached.length > 0
              ? { files: attached, held: holdComments, sending, onRemove: () => detachComments(task.id) }
              : undefined
          }
          onRemoveQueued={onRemoveQueued}
          onSelectSubagent={onSelectSubagent}
        />
        <form
          className="composer-card"
          onSubmit={(event) => {
            event.preventDefault();
            submit(mode);
          }}
        >
          <textarea
            ref={inputRef}
            className="composer-input"
            rows={1}
            placeholder={hint}
            value={draft}
            readOnly={sending}
            aria-busy={sending}
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
                event.preventDefault();
                void submit(mode);
                return;
              }
              if (dualSend && event.key === "Enter" && event.altKey) {
                event.preventDefault();
                void submit(modeForChoice(otherChoice(choice)));
                return;
              }
              if (event.key === "Escape" && draft !== "") {
                event.preventDefault();
                setDraft("");
              }
            }}
            aria-label={prompt}
          />
          <button
            className={`composer-send${message !== "" ? " composer-send-active" : ""}`}
            type="submit"
            disabled={disabled}
            aria-label={sending ? "Sending…" : `${label} — ${shortcut}`}
            title={sending ? "Sending…" : `${label} — ${shortcut}`}
          >
            <ReturnIcon size={ICON_SIZE.regular} />
          </button>
        </form>
      </div>
      <div className="composer-controls">
        <div className="composer-controls-left">
          {scopeLabel && (
            <span className="composer-scope-picker" title={scopeHelp}>
              {scopeLabel}
            </span>
          )}
          {branch && (
            <span className="composer-branch" title={branch}>
              {branch}
            </span>
          )}
        </div>
        <div className="composer-controls-right">
          {dualSend && (
            <div className="composer-send-choice" role="group" aria-label="Choose when your message goes">
              {(["now", "queue"] as const).map((option) => {
                const selected = option === choice;
                const key = selected ? shortcut : alternate;
                return (
                  <button
                    key={option}
                    className="composer-send-choice-option"
                    type="button"
                    disabled={sending}
                    aria-pressed={selected}
                    aria-label={`${choiceLabel(option)} — ${choiceHelp(option)}`}
                    title={`${choiceLabel(option)} — ${choiceHelp(option)} (${key})`}
                    onClick={() => setChoice(option)}
                  >
                    {choiceLabel(option)}
                  </button>
                );
              })}
            </div>
          )}
        </div>
      </div>
      <p className="composer-note">
        {notice ??
          (message === "" && routingsEqual(routing, { type: "resume", textRequired: false }) &&
            "Leave the message empty to continue the run.")}
      </p>
    </section>
  );
}
