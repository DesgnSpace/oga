// Changed-file derivation and the bounded diff model used by the task detail UI.

import type { TaskDiffFileStatus, TaskEventView } from "@/bridge/types";
import { parseRawJson } from "@/lib/raw-json";

export type DiffKind = "context" | "added" | "removed" | "skipped";

export interface DiffLine {
  kind: DiffKind;
  text: string;
}

export interface FileChange {
  path?: string;
  blocks: DiffLine[][];
}

const ALIGN_LIMIT = 400;
const MARGIN = 3;
const BLOCK_LIMIT = 200;

const PATH_KEYS = ["file_path", "filePath", "path"];
const OLD_KEYS = ["old_string", "oldString", "old_text", "oldText"];
const NEW_KEYS = ["new_string", "newString", "new_text", "newText"];
const CONTENT_KEYS = ["content", "text"];
const INPUT_KEYS = ["tool_input", "input", "arguments", "args"];

// A read names a file too, so only these titles count as a change.
const CHANGE_TITLES = new Set([
  "edit file",
  "edit files",
  "write file",
  "write files",
  "create file",
  "delete file",
  "move file",
  "apply patch",
]);

const EDIT_MARKER_KEYS = [
  "old_string",
  "oldString",
  "old_text",
  "oldText",
  "new_string",
  "newString",
  "new_text",
  "newText",
  "structuredPatch",
  "@@ -",
  "*** Begin Patch",
];

export function fileChangeMayContainEdit(raw: string): boolean {
  return EDIT_MARKER_KEYS.some((key) => raw.includes(key));
}

/** What a stored payload changed, one entry per file, in the order it names them. */
export function fileChangesFromRaw(raw: string): FileChange[] {
  const files = changedFiles(raw);
  return files.some(hasLines) ? files : [];
}

/** Like `fileChangesFromRaw`, and also when no file comes with its lines, such as a deleted one. */
function changedFiles(raw: string): FileChange[] {
  return onePerFile(search(parseRawJson(raw), undefined, false));
}

/** Only the patches a call returned: a failed one still repeats the edit it was asked for. */
function returnedPatches(raw: string): FileChange[] {
  return onePerFile(searchPatches(parseRawJson(raw), undefined));
}

function hasLines(change: FileChange): boolean {
  return change.blocks.length > 0;
}

export function countDiffLines(change: FileChange, kind: DiffKind): number {
  let count = 0;
  for (const block of change.blocks) {
    for (const line of block) {
      if (line.kind === kind) count += 1;
    }
  }
  return count;
}

export function fileChangeAdded(change: FileChange): number {
  return countDiffLines(change, "added");
}

export function fileChangeRemoved(change: FileChange): number {
  return countDiffLines(change, "removed");
}

export function diffLines(oldText: string, newText: string): DiffLine[] {
  const before = splitLines(oldText);
  const after = splitLines(newText);
  const shorter = Math.min(before.length, after.length);
  let opening = 0;
  while (opening < shorter && before[opening] === after[opening]) opening += 1;
  let closing = 0;
  while (closing < shorter - opening && before[before.length - 1 - closing] === after[after.length - 1 - closing]) {
    closing += 1;
  }
  return collapse([
    ...drawn("context", before.slice(0, opening)),
    ...changedMiddle(before.slice(opening, before.length - closing), after.slice(opening, after.length - closing)),
    ...drawn("context", before.slice(before.length - closing)),
  ]);
}

/** Aligning costs the product of both lengths, so a rewrite past the limit reads as all out, all in. */
function changedMiddle(before: string[], after: string[]): DiffLine[] {
  if (before.length > ALIGN_LIMIT || after.length > ALIGN_LIMIT) {
    return [...drawn("removed", before), ...drawn("added", after)];
  }
  return group(align(before, after));
}

function drawn(kind: DiffKind, lines: string[]): DiffLine[] {
  return lines.map((text) => ({ kind, text }));
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function search(value: unknown, inheritedPath: string | undefined, inInput: boolean): FileChange[] {
  if (Array.isArray(value)) {
    return value.flatMap((item) => search(item, inheritedPath, inInput));
  }
  if (!isObject(value)) return [];

  const fields = value;
  const path = stringValue(fields, PATH_KEYS) ?? inheritedPath;

  const old = rawString(fields, OLD_KEYS);
  const next = rawString(fields, NEW_KEYS);
  if (old !== undefined && next !== undefined && (old !== "" || next !== "")) {
    return [{ path, blocks: [diffLines(old, next)] }];
  }
  if (old === undefined && next !== undefined && next !== "") return [addedWholeFile(path, next)];

  for (const key of INPUT_KEYS) {
    if (key in fields) {
      const found = search(fields[key], path, true);
      if (found.length > 0) return found;
    }
  }

  // A body in a tool input or create event is a write; a file read can carry a body too.
  if ((inInput || fields.type === "create") && path !== undefined) {
    const content = stringValue(fields, CONTENT_KEYS);
    if (content !== undefined) return [addedWholeFile(path, content)];
  }

  const patched = patchIn(fields, path);
  if (patched.length > 0) return patched;
  const patchText = rawString(fields, ["patchText"]);
  if (patchText !== undefined) {
    const found = applyPatch(patchText, path);
    if (found.length > 0) return found;
  }

  return [...listedFiles(fields.metadata), ...Object.keys(fields).flatMap((key) => search(fields[key], path, inInput))];
}

function searchPatches(value: unknown, inheritedPath: string | undefined): FileChange[] {
  if (Array.isArray(value)) return value.flatMap((item) => searchPatches(item, inheritedPath));
  if (!isObject(value)) return [];
  const path = stringValue(value, PATH_KEYS) ?? inheritedPath;
  const patched = patchIn(value, path);
  if (patched.length > 0) return patched;
  return Object.keys(value)
    .filter((key) => key !== "rawInput" && !INPUT_KEYS.includes(key))
    .flatMap((key) => searchPatches(value[key], path));
}

function patchIn(fields: Record<string, unknown>, path: string | undefined): FileChange[] {
  const structured = structuredPatch(fields.structuredPatch, path);
  if (structured.length > 0) return structured;
  return unified(rawString(fields, ["patch"]) ?? "", path);
}

/** Every file OpenCode says a call changed. A deleted one can come without a patch. */
function listedFiles(metadata: unknown): FileChange[] {
  if (!isObject(metadata) || !Array.isArray(metadata.files)) return [];
  return metadata.files.filter(isObject).flatMap((file) => {
    const path = stringValue(file, ["file", ...PATH_KEYS]);
    return path === undefined ? [] : [{ path, blocks: [] }];
  });
}

function addedWholeFile(path: string | undefined, body: string): FileChange {
  return { path, blocks: [collapse(drawn("added", splitLines(body)))] };
}

function stringValue(fields: Record<string, unknown>, keys: string[]): string | undefined {
  const value = rawString(fields, keys);
  return value === "" ? undefined : value;
}

function rawString(fields: Record<string, unknown>, keys: string[]): string | undefined {
  for (const key of keys) {
    const value = fields[key];
    if (typeof value === "string") return value;
  }
  return undefined;
}

function structuredPatch(value: unknown, path: string | undefined): FileChange[] {
  if (!Array.isArray(value)) return [];
  const blocks: DiffLine[][] = [];
  for (const item of value) {
    if (!isObject(item) || !Array.isArray(item.lines)) continue;
    const parsed: DiffLine[] = [];
    for (const line of item.lines) {
      if (typeof line !== "string") continue;
      parsed.push(patchLine(line));
    }
    if (parsed.length > 0) blocks.push(collapse(parsed));
  }
  return blocks.length > 0 ? [{ path, blocks }] : [];
}

function patchLine(line: string): DiffLine {
  const marker = line[0];
  if (marker === "+") return { kind: "added", text: line.slice(1) };
  if (marker === "-") return { kind: "removed", text: line.slice(1) };
  if (marker === " ") return { kind: "context", text: line.slice(1) };
  return { kind: "context", text: line };
}

class PatchReader {
  readonly changes: FileChange[] = [];
  private lines: DiffLine[] = [];

  constructor(private path: string | undefined) {}

  file(path: string | undefined): void {
    this.endHunk();
    this.path = path ?? this.path;
  }

  line(line: string): void {
    const marker = line[0];
    if (marker === "+" || marker === "-" || marker === " ") this.lines.push(patchLine(line));
  }

  endHunk(): void {
    if (this.lines.length === 0) return;
    this.list().blocks.push(collapse(this.lines));
    this.lines = [];
  }

  /** The file being read, in the list even when no lines follow. */
  list(): FileChange {
    const listed = this.changes.find(({ path }) => path === this.path);
    if (listed !== undefined) return listed;
    const change: FileChange = { path: this.path, blocks: [] };
    this.changes.push(change);
    return change;
  }
}

function unified(text: string, inheritedPath: string | undefined): FileChange[] {
  if (!text.includes("@@")) return [];
  const patch = new PatchReader(inheritedPath);
  const lines = text.split("\n");
  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index];
    // Both headers together name a file; alone, either can be a changed line
    // whose own text starts with dashes or pluses.
    if (line.startsWith("--- ") && lines[index + 1]?.startsWith("+++ ")) {
      const named = headerPath(lines[index + 1]) ?? headerPath(line);
      const alreadyNamed = inheritedPath !== undefined && named !== undefined && endsWithPath(inheritedPath, named);
      patch.file(alreadyNamed ? inheritedPath : named);
      index += 1;
    } else if (line.startsWith("@@")) {
      patch.endHunk();
    } else {
      patch.line(line);
    }
  }
  patch.endHunk();
  return patch.changes;
}

/**
 * Codex's `apply_patch` tool call: a custom envelope, not a unified diff —
 * `*** Begin Patch`, one `*** Update File:` / `*** Add File:` / `*** Delete
 * File:` marker per file, `@@` hunk separators with no line numbers, then
 * +/-/space lines, closed by `*** End Patch`.
 */
function applyPatch(text: string, inheritedPath: string | undefined): FileChange[] {
  if (!text.includes("*** Begin Patch")) return [];
  const patch = new PatchReader(inheritedPath);
  for (const line of text.split("\n")) {
    if (line.startsWith("*** Update File: ") || line.startsWith("*** Add File: ") || line.startsWith("*** Delete File: ")) {
      const path = line.slice(line.indexOf(": ") + 2).trim();
      patch.file(path || undefined);
      if (path !== "" && line.startsWith("*** Delete File: ")) patch.list();
    } else if (line.startsWith("*** ") || line.startsWith("@@")) {
      patch.endHunk();
    } else {
      patch.line(line);
    }
  }
  patch.endHunk();
  return patch.changes;
}

function headerPath(line: string): string | undefined {
  const value = line.slice(4).trim();
  if (value === "" || value === "/dev/null") return undefined;
  if (value.startsWith("a/") || value.startsWith("b/")) return value.slice(2);
  return value;
}

/**
 * A payload can name one file by its full path and again from the project
 * folder, and can repeat an edit without saying which file it was.
 */
function onePerFile(found: FileChange[]): FileChange[] {
  const byPath = new Map<string | undefined, FileChange>();
  for (const { path, blocks } of found) {
    const file = byPath.get(path) ?? { path, blocks: [] };
    byPath.set(path, file);
    addNewBlocks(file, blocks);
  }
  for (const file of byPath.values()) {
    const fullPath = [...byPath.keys()]
      .filter((path) => path !== undefined && file.path !== undefined && endsWithPath(path, file.path))
      .sort((left, right) => (left?.length ?? 0) - (right?.length ?? 0))[0];
    const known = fullPath === undefined ? undefined : byPath.get(fullPath);
    if (known === undefined) continue;
    addNewBlocks(known, file.blocks);
    byPath.delete(file.path);
  }
  const unnamed = byPath.get(undefined);
  if (unnamed === undefined) return [...byPath.values()];
  byPath.delete(undefined);
  const named = [...byPath.values()];
  if (named.length === 1) {
    addNewBlocks(named[0], unnamed.blocks);
    return named;
  }
  const rest = unnamed.blocks.filter((block) => !named.some((file) => hasBlock(file, block)));
  return rest.length > 0 ? [...named, { blocks: rest }] : named;
}

function endsWithPath(fullPath: string, path: string): boolean {
  return fullPath.startsWith("/") && !path.startsWith("/") && fullPath.endsWith(`/${path}`);
}

function hasBlock(file: FileChange, block: DiffLine[]): boolean {
  return file.blocks.some((known) => sameChange(known, block));
}

function addNewBlocks(file: FileChange, blocks: DiffLine[][]): void {
  file.blocks.push(...blocks.filter((block) => !hasBlock(file, block)));
}

function blocksEqual(a: DiffLine[], b: DiffLine[]): boolean {
  return a.length === b.length && a.every((line, index) => line.kind === b[index].kind && line.text === b[index].text);
}

/**
 * The lines a block actually changed, which is what identifies the edit. A
 * worker reports one edit several ways — its own diff, the arguments it
 * passed, the patch its tool returned — each wrapping a different amount of
 * untouched context, and counting them all says it edited the file twice.
 */
function changedLines(block: DiffLine[]): DiffLine[] {
  const changed = block.filter((line) => line.kind === "added" || line.kind === "removed");
  return changed.length > 0 ? changed : block;
}

function sameBlocks(a: DiffLine[][], b: DiffLine[][]): boolean {
  return a.length === b.length && a.every((block, index) => sameChange(block, b[index]));
}

function sameChange(a: DiffLine[], b: DiffLine[]): boolean {
  return blocksEqual(changedLines(a), changedLines(b));
}

function splitLines(value: string): string[] {
  if (value === "") return [];
  const normalized = value.replace(/\r\n/g, "\n");
  const lines = normalized.split("\n");
  if (lines.length > 1 && lines[lines.length - 1] === "") lines.pop();
  return lines;
}

function align(before: string[], after: string[]): DiffLine[] {
  if (before.length === 0) return drawn("added", after);
  if (after.length === 0) return drawn("removed", before);

  const numbers = new Map<string, number>();
  const number = (line: string): number => {
    let value = numbers.get(line);
    if (value === undefined) {
      value = numbers.size;
      numbers.set(line, value);
    }
    return value;
  };
  const left = before.map(number);
  const right = after.map(number);
  const width = right.length + 1;
  const table = new Array<number>((left.length + 1) * width).fill(0);
  for (let i = left.length - 1; i >= 0; i -= 1) {
    for (let j = right.length - 1; j >= 0; j -= 1) {
      const index = i * width + j;
      table[index] =
        left[i] === right[j]
          ? table[(i + 1) * width + j + 1] + 1
          : Math.max(table[(i + 1) * width + j], table[i * width + j + 1]);
    }
  }

  const result: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < left.length && j < right.length) {
    if (left[i] === right[j]) {
      result.push({ kind: "context", text: before[i] });
      i += 1;
      j += 1;
    } else if (table[(i + 1) * width + j] >= table[i * width + j + 1]) {
      result.push({ kind: "removed", text: before[i] });
      i += 1;
    } else {
      result.push({ kind: "added", text: after[j] });
      j += 1;
    }
  }
  for (; i < before.length; i += 1) result.push({ kind: "removed", text: before[i] });
  for (; j < after.length; j += 1) result.push({ kind: "added", text: after[j] });
  return result;
}

function group(lines: DiffLine[]): DiffLine[] {
  const result: DiffLine[] = [];
  let run: DiffLine[] = [];
  const flush = () => {
    result.push(...run.filter((line) => line.kind === "removed"));
    result.push(...run.filter((line) => line.kind === "added"));
    run = [];
  };
  for (const line of lines) {
    if (line.kind === "context") {
      flush();
      result.push(line);
    } else {
      run.push(line);
    }
  }
  flush();
  return result;
}

function collapse(lines: DiffLine[]): DiffLine[] {
  if (lines.length === 0) return lines;
  const keep = new Array<boolean>(lines.length).fill(false);
  lines.forEach((line, index) => {
    if (line.kind !== "context") {
      const start = Math.max(0, index - MARGIN);
      const end = Math.min(lines.length - 1, index + MARGIN);
      for (let value = start; value <= end; value += 1) keep[value] = true;
    }
  });
  if (!keep.some(Boolean)) return capped(lines);

  const result: DiffLine[] = [];
  let index = 0;
  while (index < lines.length) {
    if (keep[index]) {
      result.push(lines[index]);
      index += 1;
      continue;
    }
    const start = index;
    while (index < lines.length && !keep[index]) index += 1;
    const skipped = index - start;
    if (skipped > 3) {
      result.push({ kind: "skipped", text: `${skipped} unchanged lines` });
    } else {
      result.push(...lines.slice(start, index));
    }
  }
  return capped(result);
}

function capped(lines: DiffLine[]): DiffLine[] {
  if (lines.length <= BLOCK_LIMIT) return lines;
  const rest = lines.length - BLOCK_LIMIT;
  const result = lines.slice(0, BLOCK_LIMIT);
  result.push({ kind: "skipped", text: `${rest} more line${rest === 1 ? "" : "s"}` });
  return result;
}

/** One file's diff as the changes panel draws it, whichever source produced it. */
export interface ChangedFileView {
  path: string;
  change: FileChange;
  /** The file's ready-to-render unified patch, when git reported one. */
  patch?: string;
  added: number;
  removed: number;
  hiddenLines: number;
  shortened: boolean;
  /** How git classified the file. Absent in the event-derived view. */
  status?: TaskDiffFileStatus;
  /** Set when the source left the diff body out because it was too big. */
  tooLarge?: boolean;
}

export interface ChangedFileSet {
  files: ChangedFileView[];
  unmatched: number;
}

export interface RunFileChanges extends ChangedFileView {
  edits: number;
}

export interface RunChangeSet extends ChangedFileSet {
  files: RunFileChanges[];
}

export function runChangeSetAdded(set: ChangedFileSet): number {
  return set.files.reduce((sum, file) => sum + file.added, 0);
}

export function runChangeSetRemoved(set: ChangedFileSet): number {
  return set.files.reduce((sum, file) => sum + file.removed, 0);
}

export function runChangeSetIsEmpty(set: ChangedFileSet): boolean {
  return set.files.length === 0 && set.unmatched === 0;
}

export const RUN_CHANGES_EMPTY: RunChangeSet = { files: [], unmatched: 0 };

/** A run's diffs are bounded to this many lines before the rest counts as hidden. */
export const RUN_CHANGES_LINE_LIMIT = 600;

/**
 * Folds a task's reported edits without rescanning earlier events on append.
 * The event array is stable while the task stream appends; a replay, overlap,
 * earlier page, or cwd change supplies a new array and takes the exact rebuild
 * path instead. A changed file gets a new view and the set a new identity, and
 * every other file keeps the view it had.
 */
export class RunChangeProjection {
  private source: TaskEventView[] | undefined;
  private cwd: string | undefined;
  private length = 0;
  private result: RunChangeSet = { files: [], unmatched: 0 };
  private files = new Map<string, RunFile>();
  private calls = new Map<string, EditingCall>();
  private touched = new Set<RunFile>();
  /** The edits that named no file. */
  private unmatched = new Set<string>();
  private stale = false;

  update(events: TaskEventView[], cwd: string): RunChangeSet {
    const canAppend = this.source === events && this.cwd === cwd && events.length >= this.length;
    if (!canAppend) this.reset(cwd);

    for (let index = canAppend ? this.length : 0; index < events.length; index += 1) {
      this.consume(events[index], cwd);
    }
    this.publish();
    this.source = events;
    this.cwd = cwd;
    this.length = events.length;
    return this.result;
  }

  private publish(): void {
    if (!this.stale) return;
    for (const file of this.touched) {
      for (const [edit, patch] of file.unread) file.edits.set(edit, unified(patch, file.path).flatMap(({ blocks }) => blocks));
      file.unread.clear();
      file.view = runFileView(file.path, file.edits);
    }
    this.touched.clear();
    this.stale = false;
    this.result = { files: [...this.files.values()].map((file) => file.view), unmatched: this.unmatched.size };
  }

  private reset(cwd: string): void {
    this.cwd = cwd;
    this.length = 0;
    this.files = new Map();
    this.calls = new Map();
    this.touched.clear();
    this.unmatched = new Set();
    this.stale = false;
    this.result = { files: [], unmatched: 0 };
  }

  private consume(event: TaskEventView, cwd: string): void {
    const known = event.actionId === undefined ? undefined : this.calls.get(event.actionId);
    const startsOver = known !== undefined && (isInAnotherTurn(known, event) || (known.ended && event.phase === "started"));
    const call = startsOver ? undefined : known;
    if (call !== undefined && endsCall(event)) call.ended = true;
    // What a failed call asked for never happened, so a later call may still do it.
    if (call !== undefined && event.phase === "failed") call.opening = [];

    const raw = event.rawText;
    const failed = event.phase === "failed" || event.kind === "retry";
    if (raw === undefined || event.kind === "retry") {
      if (failed && call !== undefined) this.record(call, [], cwd);
      return;
    }

    const wholeDiffs = codexWholeDiffs(event, raw);
    if (wholeDiffs !== undefined) {
      this.consumeCodex(event, wholeDiffs, call, failed, cwd);
      return;
    }
    const mayHoldEdit = event.kind === "file" || fileChangeMayContainEdit(raw);
    if (failed) {
      const patches = mayHoldEdit ? returnedPatches(raw) : [];
      if (call !== undefined) this.record(call, patches, cwd);
      else if (patches.length > 0) this.open(event, patches, cwd);
      return;
    }
    if (!mayHoldEdit) return;

    const changes = changedFiles(raw);
    if (changes.some(hasLines)) {
      // A resumed session plays back calls that already ended.
      if (startsOver && this.holds(known, changes, cwd)) return;
      if (call !== undefined) this.record(call, changes, cwd);
      else this.open(event, changes, cwd);
      return;
    }
    const named = namedFiles(event, changes);
    if (named.length === 0) return;
    if (call === undefined) this.open(event, named, cwd);
    else for (const { path } of named) this.name(call, path, cwd);
  }

  private consumeCodex(event: TaskEventView, diffs: WholeDiff[], call: EditingCall | undefined, failed: boolean, cwd: string): void {
    const changed = failed ? diffs.filter(({ patch }) => patch !== "") : diffs;
    const paths = changed.map(({ path }) => relativePath(path, cwd));
    if (failed && call !== undefined) this.withdraw(call, paths);
    changed.forEach(({ patch }, index) => this.keepWholeDiff(paths[index], event.id, patch));
    if (event.actionId === undefined || call !== undefined) return;
    this.calls.set(event.actionId, { ...newCall(event, `${CODEX_EDIT}${event.id}`, []), paths });
  }

  private open(event: TaskEventView, changes: FileChange[], cwd: string): void {
    const call = newCall(event, `event:${event.id}`, changes);
    if (event.actionId !== undefined) this.calls.set(event.actionId, call);
    this.record(call, changes, cwd);
  }

  /** Puts what a call's newest row says it changed in place of what its earlier rows said. */
  private record(call: EditingCall, changes: FileChange[], cwd: string): void {
    const paths = changes.flatMap(({ path }) => (path === undefined ? [] : [relativePath(path, cwd)]));
    this.withdraw(call, paths);
    for (const { path, blocks } of changes) {
      if (path === undefined) this.unmatched.add(call.edit);
      else this.keep(relativePath(path, cwd), call.edit, blocks);
    }
    call.paths = paths;
    this.stale = true;
  }

  /** Lists a file a later row names without its lines. */
  private name(call: EditingCall, path: string | undefined, cwd: string): void {
    if (path === undefined) return;
    const relative = relativePath(path, cwd);
    this.keep(relative, call.edit, []);
    if (!call.paths.includes(relative)) call.paths.push(relative);
  }

  /** Whether a call already said it makes these changes, as it opened or as it last stands. */
  private holds(call: EditingCall, changes: FileChange[], cwd: string): boolean {
    return changes.every(({ path, blocks }) => {
      const relative = path === undefined ? undefined : relativePath(path, cwd);
      const opening = call.opening.find((change) => change.path === path)?.blocks;
      const current = relative === undefined ? undefined : this.files.get(relative)?.edits.get(call.edit);
      return [opening, current].some((known) => known !== undefined && sameBlocks(known, blocks));
    });
  }

  /** Replaces what the same edit was last said to do to the file. */
  private keep(path: string, edit: string, blocks: DiffLine[][]): RunFile {
    let file = this.files.get(path);
    // A file named without its lines belongs in the list, and takes no lines from an edit that has them.
    if (file !== undefined && blocks.length === 0) {
      if (!file.edits.has(edit)) file.edits.set(edit, blocks);
      return file;
    }
    if (file === undefined) {
      file = { path, edits: new Map(), unread: new Map(), view: runFileView(path, new Map()) };
      this.files.set(path, file);
    }
    file.edits.set(edit, blocks);
    this.touched.add(file);
    this.stale = true;
    return file;
  }

  /** Keeps a file's diff since its last commit, in place of the last one unless a commit came between them. */
  private keepWholeDiff(path: string, eventId: number, patch: string): void {
    const ownEdit = `${CODEX_EDIT}${eventId}`;
    const file = this.keep(path, ownEdit, []);
    if (patch === "") return;
    const last = file.lastWholeDiff;
    const edit = last !== undefined && startsFromSameCommit(last.patch, patch) ? last.edit : ownEdit;
    file.lastWholeDiff = { edit, patch };
    file.unread.set(edit, patch);
    this.touched.add(file);
    this.stale = true;
  }

  /** Takes back a call's edits to the files its newer row no longer lists. */
  private withdraw({ edit, paths }: EditingCall, kept: string[]): void {
    if (this.unmatched.delete(edit)) this.stale = true;
    for (const path of paths) {
      const file = this.files.get(path);
      if (file === undefined || kept.includes(path)) continue;
      file.edits.delete(edit);
      if (file.edits.size === 0) this.files.delete(path);
      this.touched.add(file);
      this.stale = true;
    }
  }
}

function endsCall(event: TaskEventView): boolean {
  return event.phase === "completed" || event.phase === "failed";
}

function isInAnotherTurn(call: EditingCall, event: TaskEventView): boolean {
  return call.turnId !== undefined && event.turnId !== undefined && call.turnId !== event.turnId;
}

interface EditingCall {
  edit: string;
  turnId?: number;
  /** What its first row said it would change. */
  opening: FileChange[];
  /** The files its newest row says it changed. */
  paths: string[];
  ended: boolean;
}

function newCall(event: TaskEventView, edit: string, opening: FileChange[]): EditingCall {
  return { edit, turnId: event.turnId, opening, paths: [], ended: endsCall(event) };
}

interface RunFile {
  path: string;
  /** What each edit changed in this file, by edit, in the order they were made. */
  edits: Map<string, DiffLine[][]>;
  lastWholeDiff?: { edit: string; patch: string };
  /** Whole diffs by edit, parsed only once no newer one replaces them. */
  unread: Map<string, string>;
  view: RunFileChanges;
}

/** The files a row that holds no lines still says it changed. */
function namedFiles(event: TaskEventView, listed: FileChange[]): FileChange[] {
  if (event.kind !== "file" || !CHANGE_TITLES.has(event.title.trim().toLowerCase())) return [];
  const path = event.presentation?.path;
  return listed.length > 0 || !path ? listed : [{ path, blocks: [] }];
}

const CODEX_EDIT = "codex:";

interface WholeDiff {
  path: string;
  patch: string;
}

interface ChangedLine {
  kind: "removed" | "added";
  text: string;
  /** Where it stands in the commit the diff starts from. */
  number: number;
}

function* changedLinesIn(patch: string): Generator<ChangedLine> {
  let number: number | undefined;
  for (let start = 0; start < patch.length; ) {
    const newline = patch.indexOf("\n", start);
    const end = newline === -1 ? patch.length : newline;
    const line = patch.slice(start, end);
    start = end + 1;
    const hunk = line.startsWith("@@") ? /^@@ -(\d+)/.exec(line)?.[1] : undefined;
    if (hunk !== undefined) number = Number(hunk);
    else if (number === undefined) continue;
    else if (line[0] === "+") yield { kind: "added", text: line.slice(1), number };
    else if (line[0] === "-") yield { kind: "removed", text: line.slice(1), number: number++ };
    else if (line[0] === " ") number += 1;
  }
}

/** Enough lines to recognise a diff by, so that a long one is not read through for each edit. */
const SAMPLE_SIZE = 40;

/**
 * Whether no commit came between two diffs. The lines a diff removes are the
 * commit's own, while a line it adds can be rewritten before the next commit.
 */
function startsFromSameCommit(earlier: string, newer: string): boolean {
  const kind = earlier.includes("\n-", earlier.indexOf("@@")) ? "removed" : "added";
  const key = (line: ChangedLine) => `${line.number}:${line.text}`;
  const wanted = new Set<string>();
  for (const line of changedLinesIn(earlier)) {
    if (line.kind === kind) wanted.add(key(line));
    if (wanted.size === SAMPLE_SIZE) break;
  }
  const enough = wanted.size / 2;
  for (const line of changedLinesIn(newer)) {
    if (line.kind === kind) wanted.delete(key(line));
    if (wanted.size <= enough) return true;
  }
  return wanted.size === 0;
}

/** The files a Codex edit names, each with its whole diff since the last commit. */
function codexWholeDiffs(event: TaskEventView, raw: string): WholeDiff[] | undefined {
  if (event.source !== "codex") return undefined;
  const payload = parseRawJson(raw);
  const item = isObject(payload) ? payload.item : undefined;
  if (!isObject(item) || item.type !== "file_change" || !Array.isArray(item.changes)) return undefined;
  return item.changes.filter(isObject).flatMap((change) => {
    const path = stringValue(change, PATH_KEYS);
    return path === undefined ? [] : [{ path, patch: rawString(change, ["patch"]) ?? "" }];
  });
}

/**
 * One file's diff over a run. Rows can report an edit twice, so a change already
 * drawn is not drawn again, except between two Codex edits, which never overlap.
 */
function runFileView(path: string, edits: Map<string, DiffLine[][]>): RunFileChanges {
  const view: RunFileChanges = {
    path,
    change: { path, blocks: [] },
    edits: 0,
    added: 0,
    removed: 0,
    hiddenLines: 0,
    shortened: false,
  };
  const drawnBlocks = new Map<string, { block: DiffLine[]; isCodex: boolean }[]>();
  let drawnLines = 0;
  for (const [edit, blocks] of edits) {
    const isCodex = edit.startsWith(CODEX_EDIT);
    const fresh = blocks.filter(
      (block) =>
        !drawnBlocks.get(diffBlockKey(block))?.some((known) => !(isCodex && known.isCodex) && sameChange(known.block, block)),
    );
    if (fresh.length > 0) view.edits += 1;
    for (const block of fresh) {
      const key = diffBlockKey(block);
      const alike = drawnBlocks.get(key) ?? [];
      alike.push({ block, isCodex });
      drawnBlocks.set(key, alike);
      view.added += countBlockLines(block, "added");
      view.removed += countBlockLines(block, "removed");
      view.shortened ||= block.some((line) => line.text.includes("…[truncated: kept "));
      if (drawnLines >= RUN_CHANGES_LINE_LIMIT) {
        view.hiddenLines += block.length;
      } else {
        drawnLines += block.length;
        view.change.blocks.push(block);
      }
    }
  }
  // A file named without its lines was still edited.
  view.edits = Math.max(view.edits, 1);
  return view;
}

const blockKeys = new WeakMap<DiffLine[], string>();

function diffBlockKey(block: DiffLine[]): string {
  const known = blockKeys.get(block);
  if (known !== undefined) return known;
  const key = hashedLines(changedLines(block));
  blockKeys.set(block, key);
  return key;
}

function hashedLines(lines: DiffLine[]): string {
  let hash = 2_166_136_261;
  for (const line of lines) {
    hash ^= line.kind.charCodeAt(0);
    hash = Math.imul(hash, 16_777_619);
    for (let index = 0; index < line.text.length; index += 1) {
      hash ^= line.text.charCodeAt(index);
      hash = Math.imul(hash, 16_777_619);
    }
  }
  return `${lines.length}:${hash >>> 0}`;
}

function countBlockLines(block: DiffLine[], kind: DiffKind): number {
  return block.reduce((count, line) => count + (line.kind === kind ? 1 : 0), 0);
}

export function collectRunChanges(events: TaskEventView[], cwd: string): RunChangeSet {
  return new RunChangeProjection().update(events, cwd);
}

export function relativePath(path: string, cwd: string): string {
  const trimmedPath = path.replace(/\/+$/, "");
  const trimmedCwd = cwd.replace(/\/+$/, "");
  if (trimmedCwd !== "") {
    if (trimmedPath === trimmedCwd) return ".";
    const prefix = `${trimmedCwd}/`;
    if (trimmedPath.startsWith(prefix)) return trimmedPath.slice(prefix.length);
  }
  return trimmedPath;
}
