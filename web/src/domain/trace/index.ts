// Flat, readable rows for the task activity trace. Syntax highlighting lives
// in `@/domain/review`; this module only composes the rows and their
// expansions.

import type { TaskState, TaskEventView } from "@/bridge/types";
import { fileChangesFromRaw, type FileChange } from "@/domain/changes";
import {
  ActivityBlock,
  ActivityNode,
  ActivitySegment,
  ActivityStatus,
  ActivitySubagent,
  ActivityTurn,
  callDurationMs,
  isToolCall,
  memberLink,
  nodesCallCount,
  nodesDurationMs,
  ReasoningPulse,
  subagentDurationMs,
  turnDurationMs,
  type ActivityCall,
  type ActivityComposition,
  type HandoffBoundary,
  type HandoffBriefTier,
} from "@/domain/activity";
import { ogaResultText } from "@/domain/oga";
import { parseRawJson } from "@/lib/raw-json";

export type TraceStyle = "work" | "message" | "notice";
export type TraceState = "running" | "needs-input" | "failed" | "interrupted" | "unknown" | "done";

/**
 * The shared task status indicator only knows `TaskState`, so a subagent row
 * borrows the task state whose look already matches what it means here. One
 * that was stopped, or whose end nobody reported, did not fail and did not
 * succeed, so it takes the neutral look of a cancelled task.
 */
const INDICATOR_STATE_BY_TRACE_STATE = {
  running: "running",
  "needs-input": "needs_input",
  failed: "failed",
  interrupted: "cancelled",
  unknown: "cancelled",
  done: "completed",
} satisfies Record<TraceState, TaskState>;

export function subagentIndicatorState(state: TraceState): TaskState {
  return INDICATOR_STATE_BY_TRACE_STATE[state];
}

const INDICATOR_LABEL_BY_TRACE_STATE = {
  running: "Running",
  "needs-input": "Needs input",
  failed: "Failed",
  interrupted: "Interrupted",
  unknown: "Ended",
  done: "Done",
} satisfies Record<TraceState, string>;

export function traceStateLabel(state: TraceState): string {
  return INDICATOR_LABEL_BY_TRACE_STATE[state];
}

export interface HandoffPresentation {
  fromId: string;
  toId: string;
  earlierRunCount: number;
  context?: "carried" | "rebuilt";
  briefTier?: HandoffBriefTier;
}

/** What kind of turn a row opens or closes: a resumed run, an answer to a
 * question, a mid-run steer, a handoff to another profile, or the worker's
 * own reply to any of those. */
export type TurnMarkerKind = "resume" | "reply" | "steer" | "handoff" | "response";

const TURN_MARKER_LABELS = {
  resume: "Follow-up",
  reply: "Reply",
  steer: "Instruction",
  handoff: "Handed off",
  response: "Response",
} satisfies Record<TurnMarkerKind, string>;

export function turnMarkerLabel(kind: TurnMarkerKind): string {
  return TURN_MARKER_LABELS[kind];
}

/** The turn boundary a raw event announces, read off the same titles the
 * broker already gives these events — nothing new to track. */
export function turnMarkerForEvent(event: TaskEventView): TurnMarkerKind | undefined {
  switch (event.title) {
    case "Follow-up queued":
    case "Follow-up started":
    case "Resumed":
      return "resume";
    case "Question answered":
      return "reply";
    case "Instruction sent":
      return "steer";
    case "Handed off":
      return "handoff";
    default:
      return undefined;
  }
}

export type TodoItemStatus = "pending" | "in_progress" | "completed";

export interface TodoItem {
  text: string;
  status: TodoItemStatus;
}

/** A minimal language tag for the code an expansion carries — enough to pick a
 * class name; syntax highlighting itself is rendering, not domain logic. */
export type CodeLanguage =
  | "plain"
  | "rust"
  | "typescript"
  | "tsx"
  | "javascript"
  | "json"
  | "markdown"
  | "yaml"
  | "toml"
  | "shell"
  | "python"
  | "css"
  | "html"
  | "sql"
  | "swift"
  | "go"
  | "ruby"
  | "java"
  | "kotlin"
  | "php"
  | "c"
  | "cpp"
  | "csharp";

export function codeLanguageFromPath(path: string | undefined): CodeLanguage {
  const name = path?.split("/").pop();
  const extension = name?.includes(".") ? name.slice(name.lastIndexOf(".") + 1).toLowerCase() : undefined;
  switch (extension) {
    case "rs":
      return "rust";
    case "ts":
      return "typescript";
    case "tsx":
      return "tsx";
    case "js":
    case "mjs":
    case "cjs":
      return "javascript";
    case "jsx":
      return "tsx";
    case "json":
    case "jsonl":
      return "json";
    case "md":
    case "markdown":
      return "markdown";
    case "yml":
    case "yaml":
      return "yaml";
    case "toml":
      return "toml";
    case "sh":
    case "bash":
    case "zsh":
    case "fish":
      return "shell";
    case "py":
      return "python";
    case "css":
    case "scss":
      return "css";
    case "html":
    case "htm":
      return "html";
    case "sql":
      return "sql";
    case "swift":
      return "swift";
    case "go":
      return "go";
    case "rb":
      return "ruby";
    case "java":
      return "java";
    case "kt":
    case "kts":
      return "kotlin";
    case "php":
      return "php";
    case "c":
    case "h":
      return "c";
    case "cc":
    case "cpp":
    case "cxx":
    case "hh":
    case "hpp":
    case "hxx":
      return "cpp";
    case "cs":
      return "csharp";
    default:
      return "plain";
  }
}

/** A file preview needs more than syntax highlighting: an image renders as
 * an image, a markdown file renders as prose. Everything else keeps the
 * plain-text treatment `content` already had. */
export type ContentPreview = { kind: "image"; dataUrl?: string } | { kind: "markdown" };

const IMAGE_EXTENSIONS = new Set(["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "ico"]);
const MARKDOWN_EXTENSIONS = new Set(["md", "markdown", "mdx"]);

function previewKindFromPath(path: string | undefined): "image" | "markdown" | undefined {
  const name = path?.split("/").pop();
  const extension = name?.includes(".") ? name.slice(name.lastIndexOf(".") + 1).toLowerCase() : undefined;
  if (extension && IMAGE_EXTENSIONS.has(extension)) return "image";
  if (extension && MARKDOWN_EXTENSIONS.has(extension)) return "markdown";
  return undefined;
}

export type EventExpansion =
  | { type: "changes"; changes: FileChange[] }
  | { type: "command"; command?: string; output?: string }
  | { type: "skill"; text: string }
  | { type: "prose"; text: string }
  | { type: "thinking"; text: string }
  | { type: "report"; text: string }
  | { type: "detail"; text: string }
  | { type: "content"; text: string; hiddenLines: number; language: CodeLanguage; preview?: ContentPreview }
  | { type: "todo"; items: TodoItem[] }
  | { type: "payload"; text: string };

export function expansionFromEvent(event: TaskEventView): EventExpansion | undefined {
  const raw = event.rawText;
  if (isProse(event)) {
    const text = eventText(event);
    return text !== undefined ? { type: "prose", text } : undefined;
  }

  if (event.presentation?.type === "todo" && raw) {
    const items = todoItems(raw);
    if (items) return { type: "todo", items };
  }

  if (raw) {
    const ogaResult = ogaResultText(raw);
    if (ogaResult) {
      return {
        type: "content",
        hiddenLines: ogaResult.hiddenLines,
        language: "plain",
        text: ogaResult.text,
        preview: undefined,
      };
    }

    if (event.kind === "tool" && event.title === "Load skill") {
      const instructions = findText(raw, ["output"]);
      if (instructions !== undefined) return { type: "skill", text: instructions };
    }

    const changes = fileChangesFromRaw(raw);
    if (changes.length > 0) return { type: "changes", changes };
  }

  // A search that ran as a shell command keeps its line, so it opens onto the
  // same terminal as any other command.
  const command = event.presentation?.command;
  const ranAsCommand = event.kind === "command" || (event.kind === "tool" && command !== undefined);
  if (ranAsCommand && raw) {
    const output = commandOutput(raw);
    if (command !== undefined || output !== undefined) {
      return { type: "command", command, output };
    }
  } else if (event.kind === "command" && command !== undefined) {
    return { type: "command", command, output: undefined };
  }

  if (
    (event.kind === "error" || event.kind === "lifecycle") &&
    event.detail !== undefined &&
    (event.title === "Resumed" || isLong(event.detail))
  ) {
    return { type: "detail", text: event.detail };
  }

  if (raw) {
    const isSearch = event.verb === "Searched" || event.verb === "Found";
    let text = returnedText(event, raw);
    if (isSearch && (text === undefined || text.trim() === "")) {
      const nothing = event.verb === "Found" ? "No files found." : "No matches found.";
      text = foundNothing(event, raw) ? nothing : undefined;
    }
    // A read that failed returns its reason, which is not the file's own text.
    const path = event.phase === "failed" ? undefined : event.presentation?.path;
    const previewKind = event.kind === "file" ? previewKindFromPath(path) : undefined;
    const imageDataUrl = previewKind === "image" ? imageDataUrlFromRaw(raw) : undefined;
    const imageReadFailed = previewKind === "image" && imageDataUrl === undefined && /"status"\s*:\s*"error"/.test(raw);
    if (text !== undefined || imageDataUrl !== undefined || (previewKind === "image" && !imageReadFailed)) {
      const preview: ContentPreview | undefined = previewKind === "image"
        ? { kind: "image", dataUrl: imageDataUrl }
        : previewKind === "markdown" && text !== undefined
          ? { kind: "markdown" }
          : undefined;
      const shown = text !== undefined ? firstLines(text, 200) : { text: "", hidden: 0 };
      return {
        type: "content",
        hiddenLines: shown.hidden,
        language: codeLanguageFromPath(path),
        text: shown.text,
        preview,
      };
    }
  }

  const failure = failureText(event);
  if (failure !== undefined && isLong(failure)) return { type: "detail", text: failure };

  if (raw && raw !== "" && event.kind === "raw") {
    return { type: "payload", text: stripTransportMarkup(raw) };
  }
  return undefined;
}

export function expansionOffers(expansion: EventExpansion, event: TaskEventView): boolean {
  if (event.kind === "lifecycle" && (event.title === "Retrying" || event.title.startsWith("Retry "))) {
    return false;
  }
  switch (expansion.type) {
    case "changes":
    case "content":
    case "todo":
      return true;
    case "command": {
      const failure = failureText(event);
      return (
        event.presentation?.text !== undefined ||
        expansion.output !== undefined ||
        (expansion.command !== undefined && expansion.command.includes("\n")) ||
        (failure !== undefined && isLong(failure))
      );
    }
    case "skill":
      return true;
    // Prose is the message itself; the row shows it whole rather than hiding it
    // behind a truncated copy of its own first line.
    case "prose":
      return false;
    case "thinking":
    case "report":
      return true;
    case "detail":
      return event.title === "Resumed" || isLong(expansion.text);
    case "payload":
      return true;
  }
}

/** A todo list as the tray reads it: the steps, how many are done, and the
 * one being worked on. */
export interface TodoProgress {
  items: TodoItem[];
  done: number;
  total: number;
  /** The step marked as in progress, when the list names one. */
  current?: string;
}

/**
 * The list the run is working from now: the newest one its events carry, so a
 * plan the worker rewrote replaces the one before it. Nothing when the run
 * never wrote a list, and nothing once every step is done on a run that has
 * settled — that plan is finished, and the transcript still holds it.
 */
export function latestTodoProgress(events: TaskEventView[], live: boolean): TodoProgress | undefined {
  const items = newestTodoItems(events);
  if (items === undefined) return undefined;
  const done = items.filter((item) => item.status === "completed").length;
  if (done === items.length && !live) return undefined;
  const current = items.find((item) => item.status === "in_progress")?.text;
  return { items, done, total: items.length, current };
}

function newestTodoItems(events: TaskEventView[]): TodoItem[] | undefined {
  for (let at = events.length - 1; at >= 0; at -= 1) {
    const event = events[at];
    if (event?.presentation?.type !== "todo" || event.rawText === undefined) continue;
    if (memberLink(event) !== undefined) continue;
    const items = todoItems(event.rawText);
    if (items !== undefined) return items;
  }
  return undefined;
}

export interface TraceRow {
  id: number;
  /** The composing node's own stable id (`turn:<n>`, `call:<turn>:<action>`, …),
   * set whenever this row stands for one — the key expansion state survives on
   * as the stream grows, unlike a row's numeric event id or its position. */
  nodeId?: string;
  style: TraceStyle;
  verb?: string;
  target?: string;
  result?: string;
  /** How a subagent ended when it did not simply finish. It stays in view while its row is closed. */
  ending?: string;
  state: TraceState;
  event?: TaskEventView;
  expansion?: EventExpansion;
  preview?: string;
  children: TraceRow[];
  startsExpanded: boolean;
  isStepStart: boolean;
  isTechnical: boolean;
  /** Set on the rows "Show thinking" governs. */
  isThinking?: boolean;
  /** Set on rows that open or close a turn boundary — a follow-up, a reply,
   * a steer, a handoff, or the worker's response to one. */
  marker?: TurnMarkerKind;
  handoff?: HandoffPresentation;
}

/** A request to bring one row into view: its stable node id, with a nonce so
 * asking twice still runs twice. */
export interface RevealRequest {
  nodeId: string;
  nonce: number;
}

export function traceRowWeight(row: TraceRow): number {
  return 1 + row.children.reduce((sum, child) => sum + traceRowWeight(child), 0);
}

export function traceRowOffersExpansion(row: TraceRow): boolean {
  if (row.children.length > 0) return true;
  if (!row.expansion) return false;
  // A stretch of thinking or a subagent's report is folded from many events,
  // so it has no single one of its own to judge.
  if (row.expansion.type === "thinking" || row.expansion.type === "report") return true;
  if (!row.event) return false;
  return expansionOffers(row.expansion, row.event);
}

/** Drops the thinking rows, including any nested under a group or chapter. */
export function withoutThinking(rows: TraceRow[]): TraceRow[] {
  return rows
    .filter((row) => row.isThinking !== true)
    .map((row) => (row.children.length > 0 ? { ...row, children: withoutThinking(row.children) } : row));
}

/**
 * Where a reveal request lands: the top-level row holding it, and the keys to
 * open from that row down to it — empty when the row itself is the target.
 */
export function findRevealTarget(
  rows: TraceRow[],
  nodeId: string,
): { index: number; ancestors: string[] } | undefined {
  for (let index = 0; index < rows.length; index += 1) {
    const ancestors = revealPath(rows[index], nodeId);
    if (ancestors !== undefined) return { index, ancestors };
  }
  return undefined;
}

function revealPath(row: TraceRow, nodeId: string): string[] | undefined {
  if (row.nodeId === nodeId) return [];
  for (const child of row.children) {
    const path = revealPath(child, nodeId);
    if (path !== undefined) return [row.nodeId ?? String(row.id), ...path];
  }
  return undefined;
}

export function traceRowIsEmpty(row: TraceRow): boolean {
  return (
    !row.target &&
    !row.verb &&
    !row.result &&
    !row.preview &&
    !row.handoff &&
    row.children.length === 0 &&
    !traceRowOffersExpansion(row)
  );
}

export const TraceRowBuilder = {
  rows(blocks: ActivityBlock[], cwd: string, live: boolean): TraceRow[] {
    // One turn needs no heading of its own: the rows are already the run.
    const nested = blocks.filter((block) => block.type === "turn").length > 1;
    return blocks.flatMap((block, index) => {
      const rows = blockRows(block, cwd, live, nested)
        .map((row) => dropEmpty(row))
        .filter((row): row is TraceRow => row !== undefined);
      if (index > 0 && rows[0]) rows[0] = { ...rows[0], isStepStart: true };
      return rows;
    });
  },
  nodeRows(node: ActivityNode, cwd: string, live: boolean): TraceRow[] {
    return [nodeRow(node, cwd, live)];
  },
};

function blockRows(block: ActivityBlock, cwd: string, live: boolean, nested: boolean): TraceRow[] {
  switch (block.type) {
    case "turn":
      return turnRows(block.turn, cwd, live, nested);
    case "receipt":
      return [receiptRow(block)];
    case "handoff":
      return [handoffRow(block.boundary)];
  }
}

/**
 * A run with more than one turn folds each into a collapsed heading over the
 * work it did, labelled with the worker's own opening words. A run with one
 * turn has nothing to distinguish, so its rows stand on their own.
 */
function turnRows(turn: ActivityTurn, cwd: string, live: boolean, nested: boolean): TraceRow[] {
  if (!nested) {
    return turn.segments.flatMap((segment) => segmentRows(segment, cwd, live));
  }
  // The heading already says what the worker opened with; showing that same
  // message again underneath it would say it twice.
  const rows = turn.segments.flatMap((segment) =>
    segmentRows(
      segment.lead?.id === turn.titleFrom
        ? { ...segment, lead: undefined, nodes: segment.nodes.slice(1) }
        : { ...segment, nodes: segment.nodes.filter((node) => !(node.type === "call" && node.call.event.id === turn.titleFrom)) },
      cwd,
      live,
    ),
  );
  const nodes = turn.segments.flatMap((segment) => segment.nodes);
  return [{
    ...blankRow(nodes.map(nodeAnchorId).find((id) => id !== undefined) ?? 0),
    nodeId: turn.id,
    style: "notice",
    target: turn.title ?? "Work step",
    result: formatDuration(turnDurationMs(turn)),
    state: topState(turn.status, live),
    children: rows,
  }];
}

/**
 * A stretch the worker announced becomes one collapsed row over the work that
 * followed it. A single call needs no heading of its own: the words the worker
 * said label that one row instead of nesting it.
 */
function segmentRows(segment: ActivitySegment, cwd: string, live: boolean): TraceRow[] {
  const rows = segment.nodes.map((node) => looseSubagentRow(node) ?? nodeRow(node, cwd, live));
  if (segment.lead === undefined) return rows;
  const [head, ...rest] = rows;
  if (head === undefined || rest.length === 0) return rows;
  // The row already shows the whole message; opening it reveals the work
  // under it, not a second copy of the words.
  return [{
    ...head,
    expansion: head.expansion?.type === "prose" ? undefined : head.expansion,
    result: nodesSummary(segment.nodes.slice(1)),
    state: rowsState(rest, live),
    children: rest,
  }];
}

/**
 * What a subagent said or thought while its launch is not loaded. It must not
 * read as the worker's own words.
 */
function looseSubagentRow(node: ActivityNode): TraceRow | undefined {
  if (node.type === "thinking") {
    const author = node.events[0] && memberLink(node.events[0]);
    if (author === undefined) return undefined;
    const row = thinkingRow(node.pulse);
    return { ...row, nodeId: node.id, target: `${subagentTitle(author.label)} · ${row.target}` };
  }
  if (node.type !== "message") return undefined;
  const author = memberLink(node.event);
  const text = eventText(node.event);
  if (author === undefined || text === undefined) return undefined;
  return {
    ...blankRow(node.event.id),
    nodeId: node.id,
    target: subagentTitle(author.label),
    expansion: { type: "report", text },
  };
}

function nodesSummary(nodes: ActivityNode[], durationMs = nodesDurationMs(nodes)): string | undefined {
  const calls = nodesCallCount(nodes);
  const duration = formatDuration(durationMs);
  const parts = [calls > 0 ? `${calls} call${calls === 1 ? "" : "s"}` : undefined, duration];
  const summary = parts.filter((part): part is string => part !== undefined).join(" · ");
  return summary !== "" ? summary : undefined;
}

function rowsState(rows: TraceRow[], live: boolean): TraceState {
  if (rows.some((row) => row.state === "needs-input")) return "needs-input";
  if (rows.some((row) => row.state === "failed")) return "failed";
  return live && rows.some((row) => row.state === "running") ? "running" : "done";
}

function nodeRow(node: ActivityNode, cwd: string, live: boolean): TraceRow {
  switch (node.type) {
    case "call":
      return callRow(node.call, cwd, live);
    case "message":
      return { ...workRow(node.event, cwd, live), nodeId: node.id };
    case "notice":
      return { ...eventRow(node.event, cwd, live), nodeId: node.id };
    case "thinking":
      return { ...thinkingRow(node.pulse), nodeId: node.id };
    case "subagents":
      return subagentsRow(node, cwd, live);
  }
}

function nodeAnchorId(node: ActivityNode): number | undefined {
  switch (node.type) {
    case "call":
      return node.call.event.id;
    case "message":
    case "notice":
      return node.event.id;
    case "thinking":
      return node.pulse.id;
    case "subagents":
      return node.subagents[0]?.events[0]?.id;
  }
}

function callRow(call: ActivityCall, cwd: string, live: boolean): TraceRow {
  const row = eventRow(call.event, cwd, live);
  return {
    ...row,
    nodeId: call.id,
    state: callState(call, live),
    result: row.result ?? formatDuration(callDurationMs(call)),
    children: call.children.map((child) => callRow(child, cwd, live)),
  };
}

function callState(call: ActivityCall, live: boolean): TraceState {
  if (call.status === "failed") return "failed";
  if (call.status === "interrupted") return "interrupted";
  return call.status === "running" && live ? "running" : "done";
}

/** Subagents launched back to back sit under one row; a lone one stands alone. */
function subagentsRow(node: Extract<ActivityNode, { type: "subagents" }>, cwd: string, live: boolean): TraceRow {
  const rows = node.subagents.map((subagent) => subagentRow(subagent, cwd, live));
  const [only] = rows;
  if (only !== undefined && rows.length === 1) return only;
  const runningCount = rows.filter((row) => row.state === "running").length;
  return {
    ...blankRow(rows[0]?.id ?? 0),
    nodeId: node.id,
    target: runningCount > 0 ? `${runningCount} of ${rows.length} subagents running` : `${rows.length} subagents`,
    result: formatDuration(nodesDurationMs([node])),
    state: subagentsState(rows, live),
    children: rows,
  };
}

function subagentsState(rows: TraceRow[], live: boolean): TraceState {
  const state = rowsState(rows, live);
  if (state !== "done") return state;
  return (["interrupted", "unknown"] as const).find((end) => rows.some((row) => row.state === end)) ?? "done";
}

/** Opens onto the subagent's own calls when its provider sent them, and onto its report. */
function subagentRow(subagent: ActivitySubagent, cwd: string, live: boolean): TraceRow {
  const children = subagent.nodes
    .map((node) => dropEmpty(nodeRow(node, cwd, live)))
    .filter((row): row is TraceRow => row !== undefined);
  return {
    ...blankRow(subagent.events[0]?.id ?? 0),
    nodeId: subagent.id,
    target: subagentTitle(subagent.label),
    result: nodesSummary(subagent.nodes, subagentDurationMs(subagent)),
    ending: subagentEnding(subagent),
    state: topState(subagent.status, live),
    expansion: subagent.report !== undefined ? { type: "report", text: subagent.report } : undefined,
    children,
  };
}

function subagentTitle(label: string | undefined): string {
  return label !== undefined ? `Subagent · ${label}` : "Subagent";
}

function subagentEnding(subagent: ActivitySubagent): string | undefined {
  switch (subagent.status) {
    case "failed":
      return subagent.reason ?? traceStateLabel("failed");
    case "interrupted":
      return traceStateLabel("interrupted");
    case "unknown":
      return subagent.report === undefined ? "No report" : undefined;
    default:
      return undefined;
  }
}

function blankRow(id: number): TraceRow {
  return {
    id,
    style: "notice",
    verb: undefined,
    target: undefined,
    result: undefined,
    state: "done",
    event: undefined,
    expansion: undefined,
    preview: undefined,
    children: [],
    startsExpanded: false,
    isStepStart: false,
    isTechnical: false,
  };
}

function eventRow(event: TaskEventView, cwd: string, live: boolean): TraceRow {
  return isNotice(event) ? noticeRow(event, cwd, live) : workRow(event, cwd, live);
}

/** Whether a row reports what happened to the run rather than what the worker said or did. */
function isNotice(event: TaskEventView): boolean {
  return event.kind === "error" || event.kind === "lifecycle" || event.presentation?.type === "signal";
}

export const TraceVisibility = {
  interleavedRows,
};

function interleavedRows(composition: ActivityComposition, cwd: string, live: boolean): TraceRow[] {
  const main = TraceRowBuilder.rows(composition.blocks, cwd, live);
  const technical = composition.technical
    .map((event) => dropEmpty(workRow(event, cwd, false)))
    .filter((row): row is TraceRow => row !== undefined)
    .map((row) => ({ ...row, isTechnical: true, isStepStart: false }));
  return [...main, ...technical].sort((left, right) => left.id - right.id);
}


export const ActivityFormat = {
  count(value: number): string {
    if (value >= 999_500) return `${(value / 1_000_000).toFixed(1)}M`;
    if (value >= 1_000) return `${Math.round(value / 1_000)}k`;
    return String(value);
  },
  cost(value: number): string {
    if (value === 0) return "$0.00";
    if (value < 0.0001) return "~$0";
    if (value >= 0.01) return `$${value.toFixed(2)}`;
    return `$${value.toFixed(4)}`;
  },
  /** For durations already measured in whole seconds — no false decimal. */
  seconds(value: number): string {
    return value < 10 ? `${value}s` : ActivityFormat.duration(value * 1_000);
  },
  duration(milliseconds: number): string {
    if (milliseconds < 1_000) return `${milliseconds}ms`;
    const seconds = milliseconds / 1_000;
    if (seconds < 60) {
      return seconds < 10 ? `${seconds.toFixed(1)}s` : `${Math.round(seconds)}s`;
    }
    const minutes = Math.trunc(seconds / 60);
    if (minutes < 60) return `${minutes}m ${Math.trunc(seconds) % 60}s`;
    return `${Math.trunc(minutes / 60)}h ${minutes % 60}m`;
  },
};

export type ExpansionScope = "row" | "group";

export interface ExpansionKey {
  scope: ExpansionScope;
  id: number;
}

function workRow(event: TaskEventView, cwd: string, live: boolean): TraceRow {
  const expansion = expansionFromEvent(event);
  const verb = inferVerb(event);
  const state = eventState(event, live);
  let style: TraceStyle;
  let target: string | undefined;
  let result: string | undefined;
  let preview: string | undefined;

  if (event.kind === "message") {
    style = "message";
    target = eventText(event);
    result = undefined;
    preview = undefined;
  } else if (event.kind === "command") {
    style = "work";
    const presentation = event.presentation?.type === "command" ? event.presentation : undefined;
    const output = expansion?.type === "command" ? expansion.output : undefined;
    preview = state !== "failed" ? (output !== undefined ? previewLine(output) : undefined) : undefined;
    // The command the run actually issued, not the shell around it — the whole
    // line is one click away in the terminal below.
    const subject =
      presentation?.text ??
      presentation?.command ??
      event.target ??
      event.detail ??
      (event.title.trim() !== "" ? event.title : undefined);
    target = subject !== undefined ? relativePaths(subject, cwd) : undefined;
    result = workResult(event, cwd, expansion);
  } else if (event.kind === "file" || event.kind === "retry") {
    style = "work";
    const path = event.presentation?.path ?? event.target ?? event.detail;
    target = path !== undefined ? relative(path, cwd) : undefined;
    result = workResult(event, cwd, expansion) ?? fileChange(event);
    preview = undefined;
  } else {
    style = "work";
    const text = event.presentation?.text ?? event.target ?? event.detail ?? (event.title.trim() !== "" ? event.title : undefined);
    target = text !== undefined ? relativePaths(rowText(text, expansion), cwd) : undefined;
    result = workResult(event, cwd, expansion);
    preview = undefined;
  }

  return {
    id: event.id,
    style,
    verb,
    target,
    result,
    state,
    event,
    expansion,
    preview,
    children: [],
    startsExpanded: false,
    isStepStart: false,
    isTechnical: false,
    marker: turnMarkerForEvent(event),
  };
}

function thinkingRow(pulse: ReasoningPulse): TraceRow {
  const label = pulse.seconds !== undefined ? `Thought for ${ActivityFormat.seconds(pulse.seconds)}` : "Thinking";
  const first = pulse.text?.split("\n").find((line) => line.trim() !== "")?.trim();
  return {
    id: pulse.id,
    style: "message",
    verb: undefined,
    target: label,
    result: pulse.tokens !== undefined ? `~${ActivityFormat.count(pulse.tokens)} tokens` : undefined,
    state: "done",
    event: undefined,
    expansion: pulse.text !== undefined ? { type: "thinking", text: pulse.text } : undefined,
    preview: first,
    children: [],
    startsExpanded: false,
    isStepStart: false,
    isTechnical: false,
    isThinking: true,
  };
}

function noticeRow(event: TaskEventView, cwd: string, live: boolean): TraceRow {
  const expansion = expansionFromEvent(event);
  return {
    ...blankRow(event.id),
    target: relativePaths(noticeText(event, expansion), cwd),
    state: noticeState(event, live),
    event,
    expansion,
    marker: turnMarkerForEvent(event),
  };
}

function noticeState(event: TaskEventView, live: boolean): TraceState {
  // The server files a cancelled task under errors, though someone chose to stop it.
  if (event.type === "cancelled") return "done";
  return event.presentation?.level === "error" ? "failed" : eventState(event, live);
}

/** What happened and the detail behind it, such as "Usage limit reached · resumes 18:20". */
function noticeText(event: TaskEventView, expansion: EventExpansion | undefined): string {
  const said = event.presentation?.text ?? event.target ?? event.detail ?? "";
  const detail = rowText(said, expansion).trim();
  if (detail === "") return event.title;
  if (isToolCall(event)) return detail;
  return detail.toLowerCase().startsWith(event.title.toLowerCase()) ? detail : `${event.title} · ${detail}`;
}

function receiptRow({ event, completed, thinkingTokens, usageWindow }: Extract<ActivityBlock, { type: "receipt" }>): TraceRow {
  const presentation = event.presentation;
  const stats: string[] = [];
  if (presentation) {
    if (presentation.costUsd !== undefined) stats.push(ActivityFormat.cost(presentation.costUsd));
    if (presentation.turns !== undefined) {
      stats.push(`${presentation.turns} turn${presentation.turns === 1 ? "" : "s"}`);
    }
    if (presentation.durationMs !== undefined) stats.push(ActivityFormat.duration(presentation.durationMs));
    if (presentation.tokensOut !== undefined) stats.push(`${presentation.tokensOut.toLocaleString()} tokens out`);
    if (thinkingTokens > 0) stats.push(`~${thinkingTokens.toLocaleString()} thinking`);
  }
  if (usageWindow !== undefined) stats.push(usageWindow);
  // A run that did not complete says what it used, and its own closing row says how it ended.
  const saysNothing = !completed && stats.length === 0;
  return {
    ...blankRow(event.id),
    target: saysNothing ? undefined : [completed ? "Run complete" : "This run", ...stats].join(" · "),
  };
}

function handoffRow(boundary: HandoffBoundary): TraceRow {
  const hops = boundary.earlierRuns.flatMap((run) => run.endedBy ? [run.endedBy] : []);
  const firstHop = hops[0];
  const lastHop = hops[hops.length - 1];
  const handoff = firstHop && lastHop
    ? {
        fromId: firstHop.fromId,
        toId: lastHop.toId,
        earlierRunCount: boundary.earlierRuns.length,
        context: handoffContext(lastHop.context),
        briefTier: boundary.briefTier,
      }
    : undefined;
  return {
    id: 0,
    style: "notice",
    verb: undefined,
    target: handoff === undefined ? boundary.chain : undefined,
    result: undefined,
    state: "done",
    event: undefined,
    expansion: undefined,
    preview: undefined,
    children: [],
    startsExpanded: false,
    isStepStart: true,
    isTechnical: false,
    marker: "handoff",
    handoff,
  };
}

function handoffContext(value: string | undefined): HandoffPresentation["context"] {
  if (value === "conversation carried") return "carried";
  if (value === "rebuilt brief") return "rebuilt";
  return undefined;
}

function dropEmpty(row: TraceRow): TraceRow | undefined {
  const children = row.children.map(dropEmpty).filter((child): child is TraceRow => child !== undefined);
  const next = { ...row, children };
  return traceRowIsEmpty(next) ? undefined : next;
}

function topState(status: ActivityStatus, live: boolean): TraceState {
  if (status === "running" && live) return "running";
  if (status === "needs_input") return "needs-input";
  if (status === "failed") return "failed";
  if (status === "interrupted" || status === "unknown") return status;
  return "done";
}

function eventState(event: TaskEventView, live: boolean): TraceState {
  if (event.phase === "failed") return "failed";
  if (event.phase === "started" && live) return "running";
  return "done";
}

function formatDuration(durationMs: number | undefined): string | undefined {
  return durationMs !== undefined ? ActivityFormat.duration(durationMs) : undefined;
}

function inferVerb(event: TaskEventView): string | undefined {
  if (event.verb === "Ran" && event.kind !== "command" && event.presentation?.type !== "command") return undefined;
  return event.verb !== undefined && event.verb !== "" ? event.verb : undefined;
}

function eventText(event: TaskEventView): string | undefined {
  const text = event.presentation?.text ?? event.detail;
  return text !== undefined && text.trim() !== "" ? text : undefined;
}

/**
 * The one clean line a row's trailing summary shows: any wrapping code
 * fence and its language tag stripped, any leading line number stripped,
 * first non-empty line only. A tool's raw result routinely arrives as a
 * fenced, line-numbered file dump; the row has room for one line, not that.
 */
// Terminal colour and cursor codes (ESC [ … letter) that command output carries.
const ANSI_ESCAPE = /\u001b\[[0-9;?]*[A-Za-z]/g;

function previewLine(text: string): string | undefined {
  const unwrapped = unfenced(text.replace(ANSI_ESCAPE, "").trim());
  const firstLine = unwrapped
    .split("\n")
    .map((entry) => entry.trim())
    .find((entry) => entry !== "");
  if (firstLine === undefined) return undefined;
  const cleaned = firstLine
    .replace(/^```[\w+-]*\s*/, "")
    .replace(/^\d+[\t:]\s*/, "")
    .trim();
  return cleaned !== "" ? cleaned : undefined;
}

function workResult(event: TaskEventView, cwd: string, expansion: EventExpansion | undefined): string | undefined {
  if (event.phase === "failed") {
    const text = event.result ?? event.presentation?.outcome ?? event.detail;
    return text !== undefined ? relativePaths(rowText(text, expansion), cwd) : undefined;
  }
  if (event.kind === "command") return undefined;
  const outcome = event.result ?? event.presentation?.outcome;
  if (outcome === undefined) return undefined;
  const cleaned = previewLine(outcome);
  if (cleaned === undefined || defaultSuccess(cleaned)) return undefined;
  return relativePaths(cleaned, cwd);
}

/** How big a file change was ("3 lines", "+4 −1"), once the call has landed. A before → after pair is the edit itself, not its size. */
function fileChange(event: TaskEventView): string | undefined {
  if (event.phase !== "completed") return undefined;
  const change = event.presentation?.change;
  return change !== undefined && !change.includes("→") ? change : undefined;
}

function defaultSuccess(value: string): boolean {
  const normalized = value.trim().replace(/\.+$/, "").toLowerCase();
  return [
    "",
    "completed",
    "success",
    "succeeded",
    "ok",
    "edit applied successfully",
    "wrote file successfully",
    "successfully edited",
    "done",
    "no result reported",
  ].includes(normalized);
}

function isProse(event: TaskEventView): boolean {
  return event.kind === "message";
}

function failureText(event: TaskEventView): string | undefined {
  if (event.phase !== "failed") return undefined;
  const text = event.result ?? event.presentation?.outcome ?? event.detail;
  return text !== undefined && text !== "" ? text : undefined;
}

function isLong(text: string): boolean {
  const lines = text.split("\n");
  return lines.length > 1 || Array.from(lines[0] ?? text).length > 140;
}

/** `text` shown on the row itself, shortened to its first line whenever it is
 * the very string a `detail` expansion also carries — otherwise the "+" would
 * open onto the exact text already printed above it. */
function rowText(text: string, expansion: EventExpansion | undefined): string {
  if (expansion?.type !== "detail" || expansion.text !== text || !isLong(text)) return text;
  return middleTruncated(text.split("\n")[0] ?? text, 140);
}

function stringValue(value: unknown): string | undefined {
  if (typeof value === "string") return value !== "" ? value : undefined;
  if (Array.isArray(value)) {
    const parts = value
      .map((entry) => {
        if (typeof entry === "string") return entry;
        if (typeof entry === "object" && entry !== null) return stringValue((entry as Record<string, unknown>).text);
        return undefined;
      })
      .filter((entry): entry is string => entry !== undefined);
    return parts.length > 0 ? parts.join("\n") : undefined;
  }
  return undefined;
}

function findValue(value: unknown, keys: string[]): unknown {
  if (Array.isArray(value)) {
    for (const entry of value) {
      const found = findValue(entry, keys);
      if (found !== undefined) return found;
    }
    return undefined;
  }
  if (typeof value === "object" && value !== null) {
    const object = value as Record<string, unknown>;
    for (const key of keys) {
      if (key in object) return object[key];
    }
    for (const child of Object.values(object)) {
      const found = findValue(child, keys);
      if (found !== undefined) return found;
    }
  }
  return undefined;
}

function findText(raw: string, keys: string[]): string | undefined {
  const value = parseRawJson(raw);
  if (value === undefined) return undefined;
  const text = stringValue(findValue(value, keys));
  return text !== undefined ? stripTransportWrappers(text) : undefined;
}

interface TaggedSection {
  attributes: boolean;
  start: number;
  contentStart: number;
  contentEnd: number;
  end: number;
}

interface TagToken {
  name: string;
  closing: boolean;
  selfClosing: boolean;
  attributes: boolean;
  start: number;
  end: number;
}

function stripTransportWrappers(text: string): string {
  const sections = topLevelSections(text);
  if (sections.length === 0) return text;

  if (sections.length > 1) {
    const section = sections[sections.length - 1];
    return trimWrapperBoundary(text.slice(section.contentStart, section.contentEnd));
  }

  const section = sections[0];
  const spansText = text.slice(0, section.start).trim() === "" && text.slice(section.end).trim() === "";
  if (!spansText || (!section.attributes && hasTag(text.slice(section.contentStart, section.contentEnd)))) return text;
  return trimWrapperBoundary(text.slice(section.contentStart, section.contentEnd));
}

function topLevelSections(text: string): TaggedSection[] {
  const sections: TaggedSection[] = [];
  let cursor = text.search(/\S/);
  while (cursor !== -1 && cursor < text.length) {
    const opening = tagAt(text, cursor);
    if (!opening || opening.closing) break;
    const closing = opening.selfClosing ? undefined : matchingTag(text, opening);
    const contentEnd = opening.selfClosing ? opening.end : closing?.start ?? text.length;
    const end = opening.selfClosing ? opening.end : closing?.end ?? text.length;
    sections.push({
      attributes: opening.attributes,
      start: opening.start,
      contentStart: opening.end,
      contentEnd,
      end,
    });
    if (opening.selfClosing || !closing) break;
    const next = text.slice(end).search(/\S/);
    cursor = next === -1 ? -1 : end + next;
  }
  return sections;
}

function tagAt(text: string, start: number): TagToken | undefined {
  if (text.charAt(start) !== "<") return undefined;
  let end = start + 1;
  let quote: string | undefined;
  while (end < text.length) {
    const character = text.charAt(end);
    if (quote !== undefined) {
      if (character === quote) quote = undefined;
    } else if (character === '"' || character === "'") {
      quote = character;
    } else if (character === ">") {
      break;
    }
    end++;
  }
  if (end >= text.length) return undefined;
  const body = text.slice(start + 1, end).trim();
  if (body === "" || body.startsWith("!") || body.startsWith("?")) return undefined;
  const closing = body.startsWith("/");
  const source = closing ? body.slice(1).trim() : body;
  const selfClosing = !closing && source.endsWith("/");
  const withoutSlash = selfClosing ? source.slice(0, -1).trim() : source;
  const match = /^[A-Za-z][A-Za-z0-9_.:-]*/.exec(withoutSlash);
  if (!match) return undefined;
  return {
    name: match[0],
    closing,
    selfClosing,
    attributes: !closing && withoutSlash.slice(match[0].length).trim() !== "",
    start,
    end: end + 1,
  };
}

function matchingTag(text: string, opening: TagToken): TagToken | undefined {
  const stack = [opening.name];
  let cursor = opening.end;
  while (cursor < text.length) {
    const start = text.indexOf("<", cursor);
    if (start === -1) return undefined;
    const token = tagAt(text, start);
    if (!token) {
      cursor = start + 1;
      continue;
    }
    if (token.closing) {
      if (stack[stack.length - 1] === token.name) stack.pop();
      if (stack.length === 0) return token;
    } else if (!token.selfClosing) {
      stack.push(token.name);
    }
    cursor = token.end;
  }
  return undefined;
}

function hasTag(text: string): boolean {
  for (let cursor = text.indexOf("<"); cursor !== -1; cursor = text.indexOf("<", cursor + 1)) {
    if (tagAt(text, cursor)) return true;
  }
  return false;
}

function trimWrapperBoundary(text: string): string {
  return text.replace(/^(?:\r\n|\n)/, "").replace(/(?:\r\n|\n)$/, "");
}

export function stripTransportMarkup(text: string): string {
  let result = "";
  let cursor = 0;
  while (cursor < text.length) {
    const start = text.indexOf("<", cursor);
    if (start === -1) return result + text.slice(cursor);
    const token = tagAt(text, start);
    if (!token) {
      result += text.slice(cursor, start + 1);
      cursor = start + 1;
      continue;
    }
    result += text.slice(cursor, start);
    cursor = token.end;
  }
  return result;
}

/** A provider's tool result for reading an image embeds the bytes right in
 * the event payload as a base64 content block — the same payload the row's
 * raw-event viewer already renders. That is the only place image bytes are
 * available; nothing here reaches back out to disk. */
function findImageDataUrl(value: unknown): string | undefined {
  if (Array.isArray(value)) {
    for (const entry of value) {
      const found = findImageDataUrl(entry);
      if (found !== undefined) return found;
    }
    return undefined;
  }
  if (typeof value === "object" && value !== null) {
    const object = value as Record<string, unknown>;
    const source = object.source as Record<string, unknown> | undefined;
    if (
      object.type === "image" &&
      source?.type === "base64" &&
      isBase64(source.data) &&
      typeof source.media_type === "string"
    ) {
      return `data:${source.media_type};base64,${source.data}`;
    }
    // Claude Code's hook payload carries the same bytes in its own shape: the
    // tool response holds a file with its own base64 and mime type rather than
    // an API content block.
    const file = object.file as Record<string, unknown> | undefined;
    if (object.type === "image" && isBase64(file?.base64) && typeof file?.type === "string") {
      return `data:${file.type};base64,${file.base64}`;
    }
    for (const child of Object.values(object)) {
      const found = findImageDataUrl(child);
      if (found !== undefined) return found;
    }
  }
  return undefined;
}

/**
 * Stored payloads cap long strings with an ellipsis, so a large image arrives
 * as a cut base64 body that no browser can decode. Only a whole body is
 * usable; anything else falls back to reading the file from disk.
 */
function isBase64(value: unknown): value is string {
  return typeof value === "string" && /^[A-Za-z0-9+/]*={0,2}$/.test(value);
}

function imageDataUrlFromRaw(raw: string): string | undefined {
  const value = parseRawJson(raw);
  if (value === undefined) return undefined;
  return findImageDataUrl(value);
}

/** What a tool other than a shell returned, from whichever field its provider reports it in. */
function returnedText(event: TaskEventView, raw: string): string | undefined {
  const reported = acpContentText(raw) ?? webResultsText(raw) ?? streamsText(raw) ?? piResultText(raw);
  if (reported !== undefined) return reported;
  if (event.kind === "file") return findText(raw, ["content", "text", "file_text", "fileText", "output", "result"]);
  // A hook-driven tool call nests its output one level down, under
  // `tool_response`; only fall back to that wrapper itself once none of the
  // keys before it turned up anywhere inside it.
  return findText(raw, ["stdout", "result", "output", "matches", "content", "message"]) ?? findText(raw, ["tool_response"]);
}

/** Whether a search reports a count of zero or an empty output field. One that sends neither has not said what it found. */
function foundNothing(event: TaskEventView, raw: string): boolean {
  if (event.phase !== "completed") return false;
  const count = /^(\d+)\+? (?:file|match)/.exec(event.result ?? event.presentation?.outcome ?? "")?.[1];
  if (count !== undefined) return Number(count) === 0;

  const payload = parseRawJson(raw);
  const output = findValue(payload, ["stdout", "combinedOutput", "result", "output", "content"]);
  const hits = findValue(payload, ["matches", "results"]);
  const isOutputEmpty = typeof output === "string" && output.trim() === "";
  const isHitListEmpty = Array.isArray(hits) && hits.length === 0;
  return isOutputEmpty || isHitListEmpty;
}

/** The pages a Codex web search or page visit returned, one per line. */
function webResultsText(raw: string): string | undefined {
  const item = objectValue(objectValue(parseRawJson(raw))?.item);
  if (item?.type !== "web_search" || !Array.isArray(item.results)) return undefined;
  const lines = item.results.map(webResultLine).filter((line) => line !== "");
  return lines.length > 0 ? lines.join("\n") : undefined;
}

function webResultLine(result: unknown): string {
  const page = objectValue(result);
  return [page?.title, page?.url, page?.snippet]
    .filter(hasText)
    .map((part) => part.replace(/\s+/g, " ").trim())
    .join(" · ");
}

/** Pi wraps a tool's text blocks in its `result`. */
function piResultText(raw: string): string | undefined {
  const content = objectValue(objectValue(parseRawJson(raw))?.result)?.content;
  return Array.isArray(content) ? stringValue(content) : undefined;
}

function objectValue(value: unknown): Record<string, unknown> | undefined {
  // SAFETY: parsed JSON that is an object and not an array is keyed by strings.
  return typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, unknown>) : undefined;
}

function hasText(value: unknown): value is string {
  return typeof value === "string" && value.trim() !== "";
}

function commandOutput(raw: string): string | undefined {
  return (
    streamsText(raw) ??
    piResultText(raw) ??
    findText(raw, ["stdout", "stderr", "output", "rawOutput", "aggregated_output"]) ??
    acpContentText(raw) ??
    findText(raw, ["tool_response"])
  );
}

/**
 * A result that keeps what a command wrote and what it complained about apart
 * reads as both, errors last. Antigravity joins the two itself, and Cursor
 * gives only the error for a call that could not run.
 */
function streamsText(raw: string): string | undefined {
  const output = objectValue(objectValue(parseRawJson(raw))?.rawOutput);
  if (output === undefined) return undefined;
  const streams = [output.stdout, output.stderr].filter(hasText);
  const parts = [...(streams.length > 0 ? streams : [output.combinedOutput]), output.error].filter(hasText);
  return parts.length > 0 ? parts.map((part) => part.replace(/\s+$/, "")).join("\n") : undefined;
}

/**
 * An ACP call reports its result as `content` blocks, each wrapping a text
 * block; a shell result usually arrives fenced as a console block.
 */
function acpContentText(raw: string): string | undefined {
  const value = parseRawJson(raw);
  if (typeof value !== "object" || value === null || !("content" in value)) return undefined;
  const blocks = (value as { content: unknown }).content;
  if (!Array.isArray(blocks)) return undefined;
  const texts: string[] = [];
  for (const block of blocks) {
    if (typeof block !== "object" || block === null) continue;
    const inner = (block as { type?: unknown; content?: unknown }).content;
    if ((block as { type?: unknown }).type !== "content" || typeof inner !== "object" || inner === null) continue;
    const text = (inner as { type?: unknown; text?: unknown }).text;
    if ((inner as { type?: unknown }).type === "text" && typeof text === "string") texts.push(text);
  }
  if (texts.length === 0) return undefined;
  return unfenced(texts.join("\n"));
}

function unfenced(text: string): string {
  const match = /^```[^\n]*\n([\s\S]*?)\n?```\s*$/.exec(text.trim());
  return match?.[1] ?? text;
}

function todoItems(raw: string): TodoItem[] | undefined {
  const find = (value: unknown): TodoItem[] | undefined => {
    if (Array.isArray(value)) {
      const items: TodoItem[] = [];
      let allMatched = true;
      for (const entry of value) {
        if (typeof entry !== "object" || entry === null) {
          allMatched = false;
          break;
        }
        const object = entry as Record<string, unknown>;
        const text = ["content", "text", "description", "activeForm"]
          .map((key) => stringValue(object[key]))
          .find((candidate) => candidate !== undefined);
        if (text === undefined) {
          allMatched = false;
          break;
        }
        const status: TodoItemStatus =
          object.status === "completed"
            ? "completed"
            : object.status === "in_progress"
              ? "in_progress"
              : object.completed === true
                ? "completed"
                : "pending";
        items.push({ text, status });
      }
      if (allMatched && items.length > 0) return items;
      for (const entry of value) {
        const found = find(entry);
        if (found) return found;
      }
      return undefined;
    }
    if (typeof value === "object" && value !== null) {
      for (const child of Object.values(value as Record<string, unknown>)) {
        const found = find(child);
        if (found) return found;
      }
    }
    return undefined;
  };
  const value = parseRawJson(raw);
  return value === undefined ? undefined : find(value);
}

/** The first `limit` lines of the text, and how many lines follow them. */
function firstLines(value: string, limit: number): { text: string; hidden: number } {
  let end = -1;
  for (let line = 0; line < limit; line += 1) {
    end = value.indexOf("\n", end + 1);
    if (end === -1) return { text: value, hidden: 0 };
  }
  let hidden = 0;
  for (let at = end; at !== -1; at = value.indexOf("\n", at + 1)) hidden += 1;
  return { text: value.slice(0, end), hidden };
}

function relative(path: string, cwd: string): string {
  const root = cwd.replace(/\/+$/, "");
  if (path === root) return ".";
  const prefix = `${root}/`;
  return path.startsWith(prefix) ? path.slice(prefix.length) : path;
}

export function relativePaths(text: string, cwd: string): string {
  const root = cwd.replace(/\/+$/, "");
  if (root === "" || root === "/") return text;
  if (text === root) return ".";
  return text.split(`${root}/`).join("");
}

export function middleTruncated(text: string, maxChars: number): string {
  const chars = Array.from(text);
  if (maxChars <= 2 || chars.length <= maxChars) return text;
  const usable = maxChars - 1;
  const head = Math.ceil(usable / 2);
  const tail = Math.floor(usable / 2);
  const prefix = chars.slice(0, head).join("");
  const suffix = chars.slice(chars.length - tail).join("");
  return `${prefix}…${suffix}`;
}
