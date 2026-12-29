// Which files a reviewer has marked read, per task, kept in their own browser.

import * as React from "react";
import type { ChangedFileView } from "@/domain/changes";
import { createTaskFileStore } from "./task-file-store";

/** By file path, the fingerprint of the diff the reviewer saw. */
const marks = createTaskFileStore(
  "oga:reviewed-files",
  // oxlint-disable-next-line anti-slop/no-runtime-typeof, anti-slop/no-unknown-parameters -- persisted JSON field validation
  (value: unknown): value is string => typeof value === "string",
  { maxTasks: 32 },
);

const fingerprints = new WeakMap<ChangedFileView, string>();

/** A worker's later edit to a file changes this, which is what drops the mark. */
function changeFingerprint(file: ChangedFileView): string {
  const cached = fingerprints.get(file);
  if (cached !== undefined) return cached;
  let hash = 2_166_136_261; // FNV-1a offset basis
  const mix = (text: string) => {
    for (let index = 0; index < text.length; index += 1) {
      hash ^= text.charCodeAt(index);
      hash = Math.imul(hash, 16_777_219); // FNV-1a prime
    }
  };
  if (file.patch !== undefined) {
    mix(file.patch);
  } else {
    for (const block of file.change.blocks) {
      for (const line of block) {
        mix(line.kind);
        mix(line.text);
      }
    }
  }
  mix(`${file.added}:${file.removed}`);
  const fingerprint = (hash >>> 0).toString(36);
  fingerprints.set(file, fingerprint);
  return fingerprint;
}

function mark(taskId: string, file: ChangedFileView): void {
  marks.save(taskId, { ...marks.files(taskId), [file.path]: changeFingerprint(file) });
}

function unmark(taskId: string, file: ChangedFileView): void {
  const next = { ...marks.files(taskId) };
  delete next[file.path];
  marks.save(taskId, next);
}

function isMarked(taskId: string, file: ChangedFileView): boolean {
  return marks.files(taskId)[file.path] === changeFingerprint(file);
}

export interface ReviewedFiles {
  /** Whether the file's diff is still the one the reviewer marked. */
  isReviewed: (file: ChangedFileView) => boolean;
  toggle: (file: ChangedFileView) => void;
  count: (files: readonly ChangedFileView[]) => number;
}

export function useReviewedFiles(taskId: string): ReviewedFiles {
  const files = React.useSyncExternalStore(marks.subscribe, () => marks.files(taskId));
  return React.useMemo(
    () => ({
      isReviewed: (file: ChangedFileView) => isMarked(taskId, file),
      toggle: (file: ChangedFileView) =>
        isMarked(taskId, file) ? unmark(taskId, file) : mark(taskId, file),
      count: (listed: readonly ChangedFileView[]) => listed.filter((file) => isMarked(taskId, file)).length,
    }),
    [taskId, files],
  );
}

export function resetReviewedFilesForTests(): void {
  marks.clear();
}
