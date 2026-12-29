// A reviewer's comments inside the changed files: the box one is typed in, the
// saved ones, and the way into the reply box.

import * as React from "react";
import type { CommentedLines, PlacedComment, ReviewComment } from "@/domain/changes/comments";
import { dropUnsavedText, keepUnsavedText, readUnsavedText } from "@/state/review-comments";
import { submitShortcut } from "./Composer";

/** The id of the comment in the box before it is first saved. */
export const NEW_COMMENT_ID = "new";

export function commentCount(count: number): string {
  return `${count} comment${count === 1 ? "" : "s"}`;
}

/** Names the lines the way the reader sees them, with numbers only where the diff shows them. */
function linesLabel(lines: CommentedLines | undefined): string {
  if (lines === undefined) return "Whole file";
  const removed = lines.side === "old";
  const count = lines.quote.length;
  if (!lines.numbered) {
    if (count === 1) return removed ? "Removed line" : "Line";
    return removed ? `${count} removed lines` : `${count} lines`;
  }
  const numbers = lines.start === lines.end ? `line ${lines.start}` : `lines ${lines.start}–${lines.end}`;
  return removed ? `Removed ${numbers}` : numbers.replace("l", "L");
}

const STATE_LABELS = {
  current: undefined,
  changed: "Line has changed",
  missing: "Line not shown here",
} satisfies Record<PlacedComment["state"], string | undefined>;

export interface CommentActions {
  /** The comment whose box is open. */
  openId?: string;
  /** Names the box's unsaved words, so they come back when it opens again. */
  textKey: (comment: ReviewComment) => string;
  onEdit: (comment: ReviewComment) => void;
  onDelete: (comment: ReviewComment) => void;
  onSave: (comment: ReviewComment, body: string) => void;
  onClose: () => void;
}

export function CommentStack({ placed, actions }: { placed: PlacedComment[]; actions: CommentActions }) {
  return (
    <div className="review-comments">
      {placed.map(({ comment, position, state }) =>
        comment.id === actions.openId ? (
          <CommentBox key={comment.id} comment={comment} actions={actions} />
        ) : (
          <SavedComment
            key={comment.id}
            comment={comment}
            stateLabel={STATE_LABELS[state]}
            quoted={position === undefined}
            actions={actions}
          />
        ),
      )}
    </div>
  );
}

function SavedComment({
  comment,
  stateLabel,
  quoted,
  actions,
}: {
  comment: ReviewComment;
  stateLabel?: string;
  /** Shows the lines commented on, for a comment that is not under them. */
  quoted: boolean;
  actions: CommentActions;
}) {
  const { lines, body, attached } = comment;
  return (
    <article className="review-comment" aria-label={`Comment: ${linesLabel(lines)}`}>
      <div className="review-comment-head">
        <span>{linesLabel(lines)}</span>
        {stateLabel !== undefined && <span className="review-comment-state">{stateLabel}</span>}
        {attached && <span>Added to message</span>}
        <span className="review-comment-actions">
          <button className="text-button" type="button" onClick={() => actions.onEdit(comment)}>Edit</button>
          <button className="text-button" type="button" onClick={() => actions.onDelete(comment)}>Delete</button>
        </span>
      </div>
      {quoted && lines !== undefined && <pre className="review-comment-quote">{lines.quote.join("\n")}</pre>}
      <p className="review-comment-body">{body}</p>
    </article>
  );
}

function CommentBox({ comment, actions }: { comment: ReviewComment; actions: CommentActions }) {
  const textKey = actions.textKey(comment);
  const [body, setBody] = React.useState(() => readUnsavedText(textKey) ?? comment.body);
  const inputRef = React.useRef<HTMLTextAreaElement>(null);
  React.useEffect(() => inputRef.current?.focus(), []);
  const empty = body.trim() === "";

  const save = () => {
    if (empty) return;
    dropUnsavedText(textKey);
    actions.onSave(comment, body.trim());
  };

  return (
    <form
      className="review-comment-form"
      onSubmit={(event) => {
        event.preventDefault();
        save();
      }}
      onKeyDown={(event) => {
        if (event.nativeEvent.isComposing) return;
        if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
          event.preventDefault();
          save();
        } else if (event.key === "Escape") {
          // Stops here, so the full-screen review around the box stays open.
          event.stopPropagation();
          actions.onClose();
        }
      }}
    >
      <textarea
        ref={inputRef}
        className="review-comment-input"
        rows={3}
        aria-label={`Comment on ${linesLabel(comment.lines).toLowerCase()}`}
        placeholder="Say what should change…"
        value={body}
        onChange={(event) => {
          setBody(event.target.value);
          keepUnsavedText(textKey, event.target.value);
        }}
      />
      <div className="review-comment-form-actions">
        <button className="task-action" type="button" onClick={actions.onClose}>Cancel</button>
        <button className="task-action task-action-primary" type="submit" disabled={empty} title={`Save comment (${submitShortcut()})`}>
          Save comment
        </button>
      </div>
    </form>
  );
}

/** Comments whose file is not in the list on screen, so none is out of reach. */
export function UnlistedComments({
  files,
  actions,
}: {
  files: { path: string; comments: ReviewComment[] }[];
  actions: CommentActions;
}) {
  return (
    <section className="review-comments-unlisted" aria-label="Comments on files not shown here">
      <p className="changed-file-note">Comments on files not shown here</p>
      {files.map(({ path, comments }) => (
        <div key={path}>
          <p className="review-comments-path" title={path}>{path}</p>
          <CommentStack placed={comments.map((comment) => ({ comment, state: "current" }))} actions={actions} />
        </div>
      ))}
    </section>
  );
}
