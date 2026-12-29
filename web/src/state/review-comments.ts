// Comments a reviewer left on changed files, per task, kept in their own
// browser until a message takes them to the worker.

import * as React from "react";
import type { CommentedLines, ReviewComment } from "@/domain/changes/comments";
import { createTaskFileStore } from "./task-file-store";
import { toast } from "./toast";

export type FileComments = Record<string, ReviewComment[]>;

// Comments are the reviewer's own words, so no limit ever drops them.
const store = createTaskFileStore("oga:review-comments", isCommentList, { onSaved: warnWhileUnsaved });

let warningId: number | undefined;

/** Warns once when comments stop being saved, and takes it back when they are again. */
function warnWhileUnsaved(kept: boolean): void {
  if (!kept) {
    warningId ??= toast.error("Couldn't save your comments", {
      description: "They will be lost if you close or reload Oga. Send them first.",
    });
    return;
  }
  if (warningId === undefined) return;
  toast.dismiss(warningId);
  warningId = undefined;
}

function isCommentList(value: unknown): value is ReviewComment[] { // oxlint-disable-line anti-slop/no-unknown-parameters -- localStorage JSON is untrusted input
  return Array.isArray(value) && value.every(isReviewComment);
}

function isReviewComment(value: unknown): value is ReviewComment { // oxlint-disable-line anti-slop/no-unknown-parameters -- localStorage JSON is untrusted input
  // oxlint-disable-next-line anti-slop/no-runtime-typeof -- persisted JSON must be narrowed at this boundary
  if (typeof value !== "object" || value === null) return false;
  // SAFETY: the object check above establishes that this persisted JSON value can be read as a record.
  const comment = value as Partial<ReviewComment>;
  // oxlint-disable-next-line anti-slop/no-runtime-typeof -- persisted JSON field validation
  return typeof comment.id === "string" && typeof comment.body === "string"
    // oxlint-disable-next-line anti-slop/no-runtime-typeof -- persisted JSON field validation
    && typeof comment.attached === "boolean" && typeof comment.comparison === "string"
    && (comment.lines === undefined || isCommentedLines(comment.lines));
}

function isCommentedLines(value: Partial<CommentedLines>): value is CommentedLines {
  return Array.isArray(value.quote) && value.quote.length > 0
    // oxlint-disable-next-line anti-slop/no-runtime-typeof -- persisted JSON field validation
    && value.quote.every((line) => typeof line === "string")
    && (value.side === "new" || value.side === "old" || value.side === "both")
    && Number.isFinite(value.start) && Number.isFinite(value.end) && Number.isFinite(value.laterRemovals);
}

/** Rewrites a task's comments one by one; `undefined` drops the comment. */
function updateComments(taskId: string, change: (comment: ReviewComment) => ReviewComment | undefined): void {
  const next: FileComments = {};
  for (const [path, comments] of Object.entries(store.files(taskId))) {
    const kept = comments.map(change).filter((comment) => comment !== undefined);
    if (kept.length > 0) next[path] = kept;
  }
  store.save(taskId, next);
}

export function addComment(taskId: string, path: string, comment: ReviewComment): void {
  const files = store.files(taskId);
  store.save(taskId, { ...files, [path]: [...(files[path] ?? []), comment] });
}

export function editComment(taskId: string, id: string, body: string): void {
  updateComments(taskId, (comment) => (comment.id === id ? { ...comment, body } : comment));
}

export function deleteComment(taskId: string, id: string): void {
  updateComments(taskId, (comment) => (comment.id === id ? undefined : comment));
}

export function attachComments(taskId: string): void {
  updateComments(taskId, (comment) => (comment.attached ? comment : { ...comment, attached: true }));
}

/** Takes the comments out of the reply box and leaves them on their files. */
export function detachComments(taskId: string): void {
  updateComments(taskId, (comment) => (comment.attached ? { ...comment, attached: false } : comment));
}

/** Clears what a message carried. A comment edited while it was on its way stays. */
export function clearSentComments(taskId: string, sent: ReadonlySet<ReviewComment>): void {
  updateComments(taskId, (comment) => (sent.has(comment) ? undefined : comment));
}

export function useReviewComments(taskId: string): FileComments {
  return React.useSyncExternalStore(store.subscribe, () => store.files(taskId));
}

const unsavedText = new Map<string, string>();

/** The words typed in a comment box that closed before they were saved. */
export function readUnsavedText(key: string): string | undefined {
  return unsavedText.get(key);
}

export function keepUnsavedText(key: string, text: string): void {
  unsavedText.set(key, text);
}

export function dropUnsavedText(key: string): void {
  unsavedText.delete(key);
}

export function resetReviewCommentsForTests(): void {
  store.clear();
  unsavedText.clear();
}
