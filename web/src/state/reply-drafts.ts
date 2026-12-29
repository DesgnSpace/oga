// Unsent replies, one per task, kept for as long as the app is open.

import * as React from "react";

export interface ReplyDraft {
  text: string;
  /** A send from this task is still in flight. */
  sending: boolean;
}

const EMPTY: ReplyDraft = { text: "", sending: false };
const drafts = new Map<string, ReplyDraft>();
const listeners = new Set<() => void>();

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function updateReplyDraft(taskId: string, change: Partial<ReplyDraft>): void {
  const next = { ...(drafts.get(taskId) ?? EMPTY), ...change };
  if (next.text === "" && !next.sending) drafts.delete(taskId);
  else drafts.set(taskId, next);
  for (const listener of listeners) listener();
}

export function useReplyDraft(taskId: string): ReplyDraft {
  return React.useSyncExternalStore(subscribe, () => drafts.get(taskId) ?? EMPTY);
}
