// Comments on changed files: where each one belongs in the diff on screen, and
// how a set of them reads in the message a worker gets.

import { LINE_MARKERS, type NumberedLine } from "@/lib/unified-patch";

/** Which side of the diff a comment quotes; `both` spans removed and new lines. */
export type CommentSide = "new" | "old" | "both";

/** The lines a comment is about, with enough around them to find them again. */
export interface CommentedLines {
  side: CommentSide;
  quote: string[];
  before?: string;
  after?: string;
  /** Where the quote sat in the diff. The file's own line numbers only when `numbered`. */
  start: number;
  end: number;
  numbered: boolean;
  /** How often later edits had already removed one of these lines. */
  laterRemovals: number;
}

export interface ReviewComment {
  id: string;
  body: string;
  /** Set once the comment waits in the reply box, to go with the next message. */
  attached: boolean;
  /** What the diff compared when the comment was written. */
  comparison: string;
  /** The turn whose diff was commented on, when files were grouped by turn. */
  turn?: string;
  /** Absent for a comment on the whole file. */
  lines?: CommentedLines;
}

/** One line of a diff, named the way the diff viewer names it. */
export interface DiffPosition {
  side: "additions" | "deletions";
  lineNumber: number;
}

export interface DiffRange {
  start: DiffPosition;
  end: DiffPosition;
}

/** One place a file is listed: once, or once per turn that touched it. */
export interface DiffListing {
  key: string;
  turn?: string;
  /** Absent when the diff has no text to show. */
  lines?: NumberedLine[];
  numbered: boolean;
}

export interface PlacedComment {
  comment: ReviewComment;
  /** The line the comment sits under. Without one it sits above the diff. */
  position?: DiffPosition;
  /** `missing` means this diff does not show the line, which may be unchanged. */
  state: "current" | "changed" | "missing";
}

interface Placement {
  key: string;
  placed: PlacedComment;
}

function isOnSide(line: NumberedLine, side: CommentSide): boolean {
  if (side === "both") return true;
  return line.kind !== (side === "new" ? "removed" : "added");
}

/** Only a quote that mixes the two sides needs the marks that tell them apart. */
function quoted(line: NumberedLine, side: CommentSide): string {
  return side === "both" ? LINE_MARKERS[line.kind] + line.text : line.text;
}

function lineNumber(line: NumberedLine, side: CommentSide): number | undefined {
  return side === "old" ? line.oldLine : line.newLine;
}

function numberSpan(lines: NumberedLine[], side: CommentSide): Pick<CommentedLines, "start" | "end"> {
  const numbers = lines.map((line) => lineNumber(line, side)).filter((number) => number !== undefined);
  return { start: numbers[0] ?? 0, end: numbers[numbers.length - 1] ?? 0 };
}

function positionOf(line: NumberedLine): DiffPosition {
  return line.newLine === undefined
    ? { side: "deletions", lineNumber: line.oldLine ?? 0 }
    : { side: "additions", lineNumber: line.newLine };
}

function indexAt(lines: NumberedLine[], { side, lineNumber }: DiffPosition): number {
  return lines.findIndex((line) => (side === "deletions" ? line.oldLine : line.newLine) === lineNumber);
}

function sideOfSelection(selected: NumberedLine[], range: DiffRange): CommentSide {
  if (range.start.side !== range.end.side) {
    if (selected.every((line) => line.kind === "removed")) return "old";
    return selected.some((line) => line.kind === "removed") ? "both" : "new";
  }
  if (range.start.side === "additions") return "new";
  return selected.every((line) => line.kind === "context") ? "new" : "old";
}

/** This run's diffs keep every edit, so a line a later edit took out is still drawn. */
function removalsAfter(quote: string[], last: NumberedLine, edits: NumberedLine[]): number {
  const wording = new Set(quote.filter(hasWording));
  let count = 0;
  for (let index = edits.indexOf(last) + 1; index < edits.length; index += 1) {
    if (edits[index].kind === "removed" && wording.has(edits[index].text)) count += 1;
  }
  return count;
}

function editsInOrder(listings: DiffListing[]): NumberedLine[] {
  return [...listings].reverse().flatMap((listing) => listing.lines ?? []);
}

/** Takes the lines a reader selected in one listing of a file. */
export function commentedLines(
  range: DiffRange,
  listing: DiffListing,
  listings: DiffListing[],
): CommentedLines | undefined {
  const { lines = [], numbered } = listing;
  const ends = [indexAt(lines, range.start), indexAt(lines, range.end)];
  if (ends.includes(-1)) return undefined;
  const first = Math.min(...ends);
  const last = Math.max(...ends);
  const side = sideOfSelection(lines.slice(first, last + 1), range);
  const selected = lines.slice(first, last + 1).filter((line) => isOnSide(line, side));
  const before = lines.slice(0, first).filter((line) => isOnSide(line, side)).at(-1);
  const after = lines.slice(last + 1).find((line) => isOnSide(line, side));
  const quote = selected.map((line) => quoted(line, side));
  return {
    side,
    quote,
    before: before && quoted(before, side),
    after: after && quoted(after, side),
    ...numberSpan(selected, side),
    numbered,
    laterRemovals: numbered ? 0 : removalsAfter(quote, selected[selected.length - 1], editsInOrder(listings)),
  };
}

/** A lone brace or a blank line is everywhere, so on its own it identifies nothing. */
function hasWording(text: string): boolean {
  return /\w/.test(text);
}

/** The last of the commented lines, where this diff still shows them. */
function findLines(target: CommentedLines, listing: DiffListing): NumberedLine | undefined {
  const shown = (listing.lines ?? []).filter((line) => isOnSide(line, target.side));
  const texts = shown.map((line) => quoted(line, target.side));
  const size = target.quote.length;
  const matches: { last: NumberedLine; neighbours: number; distance: number }[] = [];
  for (let start = 0; start + size <= texts.length; start += 1) {
    if (!target.quote.every((text, offset) => texts[start + offset] === text)) continue;
    const sameBefore = target.before !== undefined && texts[start - 1] === target.before;
    const sameAfter = target.after !== undefined && texts[start + size] === target.after;
    matches.push({
      last: shown[start + size - 1],
      neighbours: Number(sameBefore) + Number(sameAfter),
      distance: Math.abs(numberSpan(shown.slice(start, start + size), target.side).start - target.start),
    });
  }
  matches.sort((a, b) => b.neighbours - a.neighbours || a.distance - b.distance);
  const best = matches.at(0);
  if (best === undefined) return undefined;
  const isOnlyMatch = matches.length === 1 && target.quote.some(hasWording);
  const isSameLine = best.neighbours > 0 || best.distance === 0 || isOnlyMatch;
  return isSameLine ? best.last : undefined;
}

function placeOnLines(
  comment: ReviewComment,
  target: CommentedLines,
  listings: DiffListing[],
  comparison: string,
): Placement {
  // The turn commented on comes first: an unchanged line can show in several.
  const ownFirst = [...listings].sort((a, b) => Number(b.turn === comment.turn) - Number(a.turn === comment.turn));
  for (const listing of ownFirst) {
    const last = findLines(target, listing);
    if (last === undefined) continue;
    const removed = !listing.numbered && !target.numbered
      && removalsAfter(target.quote, last, editsInOrder(listings)) > target.laterRemovals;
    return {
      key: listing.key,
      placed: { comment, position: positionOf(last), state: removed ? "changed" : "current" },
    };
  }
  const [listing] = ownFirst;
  const isSameDiff = listing.numbered && listing.lines !== undefined && comparison === comment.comparison;
  return { key: listing.key, placed: { comment, state: isSameDiff ? "changed" : "missing" } };
}

function placeOnFile(comment: ReviewComment, listings: DiffListing[]): Placement {
  const listing = listings.find(({ turn }) => turn === comment.turn) ?? listings[0];
  return { key: listing.key, placed: { comment, state: "current" } };
}

/** Sorts one file's comments into the listings that show it, newest turn first. */
export function placeComments(
  comments: readonly ReviewComment[],
  listings: DiffListing[],
  comparison: string,
): Map<string, PlacedComment[]> {
  const byListing = new Map<string, PlacedComment[]>();
  if (listings.length === 0) return byListing;
  for (const comment of comments) {
    const { key, placed } = comment.lines === undefined
      ? placeOnFile(comment, listings)
      : placeOnLines(comment, comment.lines, listings, comparison);
    const known = byListing.get(key);
    if (known === undefined) byListing.set(key, [placed]);
    else known.push(placed);
  }
  return byListing;
}

/** Long enough to recognise a line by, short enough to keep a minified one out. */
const QUOTE_LINE_LIMIT = 300;

function quoteLine(text: string): string {
  return `> ${text.length > QUOTE_LINE_LIMIT ? `${text.slice(0, QUOTE_LINE_LIMIT)}…` : text}`.trimEnd();
}

function commentPlace(path: string, lines: CommentedLines | undefined): string {
  if (lines === undefined) return `${path} (whole file)`;
  const removed = lines.side === "old";
  if (!lines.numbered) return removed ? `${path} (removed)` : path;
  const numbers = lines.start === lines.end ? `${lines.start}` : `${lines.start}-${lines.end}`;
  return removed ? `${path}:${numbers} (removed, line number from before the change)` : `${path}:${numbers}`;
}

/** What the worker reads: each comment's place, the lines it quotes, then its words. */
export function commentsMessage(files: { path: string; comments: readonly ReviewComment[] }[]): string {
  const entries = files.flatMap(({ path, comments }) =>
    [...comments]
      .sort((a, b) => (a.lines?.start ?? 0) - (b.lines?.start ?? 0))
      .map(({ body, lines }) =>
        [commentPlace(path, lines), ...(lines?.quote.map(quoteLine) ?? []), "", body].join("\n"),
      ),
  );
  if (entries.length === 0) return "";
  return [
    "Comments on your changes. Lines may have moved since, so find each one by its quote.",
    ...entries,
  ].join("\n\n");
}
