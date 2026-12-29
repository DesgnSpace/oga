// A small record per file, per task, kept in the reader's own browser.

import { readStorage, writeStorage } from "./storage";

interface TaskRecord<T> {
  files: Record<string, T>;
  touchedAt: number;
}

type StoredRecords<T> = Record<string, TaskRecord<T>>;

export interface TaskFileStoreOptions {
  /** How many tasks keep their records; the least recently touched go first. Every task does when unset. */
  maxTasks?: number;
  /** Hears after each save whether every record would survive a reload. */
  onSaved?: (kept: boolean) => void;
}

export interface TaskFileStore<T> {
  /** By file path. The same object comes back until the task's records change. */
  files: (taskId: string) => Record<string, T>;
  save: (taskId: string, files: Record<string, T>) => void;
  subscribe: (listener: () => void) => () => void;
  /** Empties the store. The next read goes back to storage. */
  clear: () => void;
}

function bounded<T>(records: StoredRecords<T>, maxTasks: number): StoredRecords<T> {
  const entries = Object.entries(records);
  if (entries.length <= maxTasks) return records;
  return Object.fromEntries(
    entries
      .sort(([, left], [, right]) => right.touchedAt - left.touchedAt)
      .slice(0, maxTasks),
  );
}

export function createTaskFileStore<T>(
  key: string,
  isFileRecord: (value: unknown) => value is T, // oxlint-disable-line anti-slop/no-unknown-parameters -- localStorage JSON is untrusted input
  { maxTasks = Infinity, onSaved }: TaskFileStoreOptions = {},
): TaskFileStore<T> {
  const none: Record<string, T> = {};
  const listeners = new Set<() => void>();
  let records: StoredRecords<T> | undefined;

  function isTaskRecord(value: unknown): value is TaskRecord<T> { // oxlint-disable-line anti-slop/no-unknown-parameters -- localStorage JSON is untrusted input
    // oxlint-disable-next-line anti-slop/no-runtime-typeof -- persisted JSON must be narrowed at this boundary
    if (typeof value !== "object" || value === null) return false;
    // SAFETY: the object check above establishes that this persisted JSON value can be read as a record.
    const task = value as Partial<TaskRecord<unknown>>;
    // oxlint-disable-next-line anti-slop/no-runtime-typeof -- persisted JSON field validation
    if (typeof task.touchedAt !== "number" || !Number.isFinite(task.touchedAt)) return false;
    // oxlint-disable-next-line anti-slop/no-runtime-typeof -- persisted JSON field validation
    if (typeof task.files !== "object" || task.files === null) return false;
    return Object.values(task.files).every(isFileRecord);
  }

  function load(): StoredRecords<T> {
    const raw = readStorage(key);
    if (raw === undefined) return {};
    try {
      const parsed: unknown = JSON.parse(raw);
      // oxlint-disable-next-line anti-slop/no-runtime-typeof -- persisted JSON must be narrowed at this boundary
      if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) return {};
      const entries = Object.entries(parsed).filter((entry): entry is [string, TaskRecord<T>] => isTaskRecord(entry[1]));
      return bounded(Object.fromEntries(entries), maxTasks);
    } catch {
      return {};
    }
  }

  function stored(): StoredRecords<T> {
    records ??= load();
    return records;
  }

  function commit(next: StoredRecords<T>): void {
    records = bounded(next, maxTasks);
    const written = writeStorage(key, JSON.stringify(records));
    const empty = Object.keys(records).length === 0;
    onSaved?.(written || empty);
    for (const listener of listeners) listener();
  }

  return {
    files: (taskId) => stored()[taskId]?.files ?? none,
    save: (taskId, files) => {
      const next = { ...stored() };
      if (Object.keys(files).length === 0) delete next[taskId];
      else next[taskId] = { files, touchedAt: Date.now() };
      commit(next);
    },
    subscribe: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    clear: () => {
      commit({});
      records = undefined;
    },
  };
}
