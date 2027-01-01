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
  const value = parseRawJson(raw);
  return value === undefined ? [] : onePerFile(search(value, undefined, false));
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

  if ("structuredPatch" in fields) {
    const found = structuredPatch(fields.structuredPatch, path);
    if (found.length > 0) return found;
  }
  const patch = rawString(fields, ["patch"]);
  if (patch !== undefined) {
    const found = unified(patch, path);
    if (found.length > 0) return found;
  }
  const patchText = rawString(fields, ["patchText"]);
  if (patchText !== undefined) {
    const found = applyPatch(patchText, path);
    if (found.length > 0) return found;
  }

  return Object.keys(fields).flatMap((key) => search(fields[key], path, inInput));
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
    let change = this.changes.find(({ path }) => path === this.path);
    if (change === undefined) {
      change = { path: this.path, blocks: [] };
      this.changes.push(change);
    }
    change.blocks.push(collapse(this.lines));
    this.lines = [];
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
      patch.file(line.slice(line.indexOf(": ") + 2).trim() || undefined);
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
    for (const file of this.touched) file.view = runFileView(file.path, file.edits.values());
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
    const raw = event.rawText;
    if (raw === undefined) return;
    const call = event.actionId === undefined ? undefined : this.calls.get(event.actionId);
    const startsAgain = call?.ended === true && event.phase === "started";
    if (call !== undefined && endsCall(event)) call.ended = true;
    if (event.kind === "retry" || (event.kind !== "file" && !fileChangeMayContainEdit(raw))) return;

    const wholeDiffs = codexWholeDiffs(event, raw);
    if (wholeDiffs !== undefined) {
      for (const { path, blocks } of wholeDiffs) this.keepWholeDiff(relativePath(path, cwd), event.id, blocks);
      return;
    }

    const changes = fileChangesFromRaw(raw);
    if (changes.length === 0) {
      const path = namedPath(event);
      if (path !== undefined) this.keep(relativePath(path, cwd), `named:${event.id}`, []);
      return;
    }
    const paths = changes.flatMap(({ path }) => (path === undefined ? [] : [relativePath(path, cwd)]));
    // A resumed session plays back a call that already ended, starting with
    // the edit it asked for; what the call really changed still stands.
    const isPlayback = startsAgain && paths.every((path) => call.paths.includes(path));
    if (isPlayback) return;

    const updates = startsAgain ? undefined : call;
    const edit = updates?.edit ?? `event:${event.id}`;
    if (updates !== undefined) this.withdraw(updates, paths);
    for (const { path, blocks } of changes) {
      if (path === undefined) this.unmatched.add(edit);
      else this.keep(relativePath(path, cwd), edit, blocks);
    }
    this.stale = true;
    if (event.actionId !== undefined) this.calls.set(event.actionId, { edit, paths, ended: endsCall(event) });
  }

  /** Replaces what the same edit was last said to do to the file. */
  private keep(path: string, edit: string, blocks: DiffLine[][]): void {
    let file = this.files.get(path);
    // A file named without its lines belongs in the list, and adds nothing to one that is there.
    if (file !== undefined && blocks.length === 0) return;
    if (file === undefined) {
      file = { path, edits: new Map(), view: runFileView(path, []) };
      this.files.set(path, file);
    }
    file.edits.set(edit, blocks);
    this.touched.add(file);
    this.stale = true;
  }

  /** Keeps a file's diff since its last commit, in place of the earlier one it grew from. */
  private keepWholeDiff(path: string, eventId: number, blocks: DiffLine[][]): void {
    const held = [...(this.files.get(path)?.edits ?? [])].reverse();
    const grownFrom = held.find(([edit, earlier]) => edit.startsWith(CODEX_EDIT) && startsFromSameCommit(earlier, blocks));
    this.keep(path, grownFrom?.[0] ?? `${CODEX_EDIT}${eventId}`, blocks);
  }

  /** Takes back a call's edits to the files its newer row no longer lists. */
  private withdraw({ edit, paths }: EditingCall, kept: string[]): void {
    this.unmatched.delete(edit);
    for (const path of paths) {
      const file = this.files.get(path);
      if (file === undefined || kept.includes(path)) continue;
      file.edits.delete(edit);
      if (file.edits.size === 0) this.files.delete(path);
      this.touched.add(file);
    }
  }
}

function endsCall(event: TaskEventView): boolean {
  return event.phase === "completed" || event.phase === "failed";
}

/** A tool call that changed files, and which files its newest row says those were. */
interface EditingCall {
  edit: string;
  paths: string[];
  ended: boolean;
}

interface RunFile {
  path: string;
  /** What each edit changed in this file, by edit, in the order they were made. */
  edits: Map<string, DiffLine[][]>;
  view: RunFileChanges;
}

function namedPath(event: TaskEventView): string | undefined {
  if (event.kind !== "file" || !CHANGE_TITLES.has(event.title.trim().toLowerCase())) return undefined;
  return event.presentation?.path || undefined;
}

const CODEX_EDIT = "codex:";

/**
 * Whether two diffs of a file count from the same commit. The lines a diff
 * takes out are that commit's own, while a line it adds can be rewritten later.
 */
function startsFromSameCommit(earlier: DiffLine[][], newer: DiffLine[][]): boolean {
  const kind = writtenLines(earlier, "removed").length > 0 ? "removed" : "added";
  const lines = writtenLines(earlier, kind);
  const left = writtenLines(newer, kind);
  let kept = 0;
  for (const line of lines) {
    const at = left.indexOf(line);
    if (at === -1) continue;
    left.splice(at, 1);
    kept += 1;
  }
  return kept * 2 >= lines.length;
}

/** The changed lines of one kind, without the blank ones that match anywhere. */
function writtenLines(blocks: DiffLine[][], kind: DiffKind): string[] {
  return blocks.flat().flatMap((line) => (line.kind === kind && line.text.trim() !== "" ? [line.text] : []));
}

/** The files a Codex edit names, each with its whole diff since the last commit. */
function codexWholeDiffs(event: TaskEventView, raw: string): { path: string; blocks: DiffLine[][] }[] | undefined {
  if (event.source !== "codex") return undefined;
  const payload = parseRawJson(raw);
  const item = isObject(payload) ? payload.item : undefined;
  if (!isObject(item) || item.type !== "file_change" || !Array.isArray(item.changes)) return undefined;
  return item.changes.filter(isObject).flatMap((change) => {
    const path = stringValue(change, PATH_KEYS);
    const patch = rawString(change, ["patch"]) ?? "";
    return path === undefined ? [] : [{ path, blocks: unified(patch, path).flatMap(({ blocks }) => blocks) }];
  });
}

/** One file's diff over a run. Rows can report an edit twice, so a change already drawn is not drawn again. */
function runFileView(path: string, edits: Iterable<DiffLine[][]>): RunFileChanges {
  const view: RunFileChanges = {
    path,
    change: { path, blocks: [] },
    edits: 0,
    added: 0,
    removed: 0,
    hiddenLines: 0,
    shortened: false,
  };
  const drawnBlocks = new Map<string, DiffLine[][]>();
  let drawnLines = 0;
  for (const blocks of edits) {
    const fresh = blocks.filter(
      (block) => !drawnBlocks.get(diffBlockKey(block))?.some((known) => sameChange(known, block)),
    );
    if (fresh.length > 0) view.edits += 1;
    for (const block of fresh) {
      const key = diffBlockKey(block);
      drawnBlocks.set(key, [...(drawnBlocks.get(key) ?? []), block]);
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
