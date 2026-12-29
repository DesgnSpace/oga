// One file's unified patch, which is what the diff viewer parses. Both change
// sources arrive as something less: git hands over a bare hunk body, and the
// event-derived view only has the bounded block model.

import type { ChangedFileView, DiffKind, DiffLine } from "@/domain/changes";

type PatchLine = DiffLine & { kind: Exclude<DiffKind, "skipped"> };

export const LINE_MARKERS = {
  context: " ",
  added: "+",
  removed: "-",
} satisfies Record<PatchLine["kind"], string>;

/** Only feeds language detection: every surface draws its own file header. */
const UNNAMED = "changes";

function header(path: string): string {
  return `--- ${path}\n+++ ${path}\n`;
}

/** Names the file a bare sequence of hunks belongs to. */
export function patchFromBody(path: string, body: string): string {
  return header(path) + body;
}

interface PatchPosition {
  removed: number;
  added: number;
}

/**
 * Writes the block model back out as a patch. Blocks carry no line numbers, so
 * hunks count on from one another to give each line a position of its own.
 * Those are not the file's line numbers and are never shown.
 */
export function patchFromBlocks(path: string | undefined, blocks: DiffLine[][]): string | undefined {
  const hunks: string[] = [];
  const position: PatchPosition = { removed: 0, added: 0 };
  for (const block of blocks) {
    let lines: PatchLine[] = [];
    for (const line of block) {
      if (line.kind === "skipped") {
        pushHunk(hunks, lines, position);
        lines = [];
        continue;
      }
      lines.push({ kind: line.kind, text: line.text });
    }
    pushHunk(hunks, lines, position);
  }
  return hunks.length > 0 ? header(path ?? UNNAMED) + hunks.join("") : undefined;
}

function pushHunk(hunks: string[], lines: PatchLine[], position: PatchPosition): void {
  if (lines.length === 0) return;
  const removed = lines.filter((line) => line.kind !== "added").length;
  const added = lines.filter((line) => line.kind !== "removed").length;
  const body = lines.map((line) => `${LINE_MARKERS[line.kind]}${line.text}`);
  hunks.push(`@@ -${hunkStart(position.removed, removed)} +${hunkStart(position.added, added)} @@\n${body.join("\n")}\n`);
  position.removed += removed;
  position.added += added;
}

/** A side with no lines in the hunk names the line before it, as git does. */
function hunkStart(before: number, count: number): string {
  return `${count === 0 ? before : before + 1},${count}`;
}

/** One line of a patch, with its place on each side it appears on. */
export interface NumberedLine {
  kind: PatchLine["kind"];
  text: string;
  oldLine?: number;
  newLine?: number;
}

const HUNK_HEADER = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/;

export function patchLines(patch: string): NumberedLine[] {
  const lines: NumberedLine[] = [];
  let oldLine = 0;
  let newLine = 0;
  for (const raw of patch.split("\n").slice(patch.startsWith("--- ") ? 2 : 0)) {
    const header = HUNK_HEADER.exec(raw);
    if (header) {
      oldLine = Number(header[1]);
      newLine = Number(header[3]);
      continue;
    }
    const text = raw.slice(1).replace(/\r$/, "");
    if (raw.startsWith("+")) lines.push({ kind: "added", text, newLine: newLine++ });
    else if (raw.startsWith("-")) lines.push({ kind: "removed", text, oldLine: oldLine++ });
    else if (raw.startsWith(" ")) lines.push({ kind: "context", text, oldLine: oldLine++, newLine: newLine++ });
  }
  return lines;
}

const filePatches = new WeakMap<ChangedFileView, string>();
const filePatchLines = new WeakMap<ChangedFileView, NumberedLine[]>();

/** The file's patch, or nothing when there is no text to draw. */
export function filePatch(file: ChangedFileView): string | undefined {
  if (file.patch !== undefined) return file.patch;
  const known = filePatches.get(file);
  if (known !== undefined) return known;
  const patch = patchFromBlocks(file.path, file.change.blocks);
  if (patch !== undefined) filePatches.set(file, patch);
  return patch;
}

export function fileLines(file: ChangedFileView): NumberedLine[] | undefined {
  const known = filePatchLines.get(file);
  if (known !== undefined) return known;
  const patch = filePatch(file);
  if (patch === undefined) return undefined;
  const lines = patchLines(patch);
  filePatchLines.set(file, lines);
  return lines;
}
