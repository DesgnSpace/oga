// Turns the flat activity stream into a conversation transcript.

import type { SubagentEnd, Task, TaskAttempt, TaskCompletion, TaskEventView, TaskState } from "@/bridge/types";
import {
  ActivityStory,
  ActivityStoryProjection,
  deriveTurnIds,
  endOfOpenSubagents,
  rawString,
  runEnding,
  type ActivityComposition,
} from "@/domain/activity";
import type { TurnMarkerKind } from "@/domain/trace";

/** Sentinel id for the request bubble, which has no event of its own. */
export const REQUEST_ID = -1;

/** What opened the turn a bubble carries — absent on the original request. */
export type BubbleKind = Exclude<TurnMarkerKind, "handoff" | "response">;

export interface Bubble {
  id: number;
  text: string;
  at: string;
  kind?: BubbleKind;
  rawText?: string;
  attachments?: { taskId: string; paths: string[] };
}

export interface WorkSegment {
  id: number;
  composition: ActivityComposition;
  cwd: string;
  live: boolean;
  startsExpanded: boolean;
  startedAt?: string;
  /** When the run closed, or its newest event while it is still open. */
  lastEventAt?: string;
}

export interface ResponseBlock {
  id: number;
  /** `undefined` means settled with nothing to show — "No response yet". */
  text?: string;
  error: boolean;
  /** An error run that stopped on something only a person can settle, rather than on a failure. */
  awaitingDecision?: boolean;
  /** Set when this reply follows a follow-up, an answer, a steer, or a
   * handoff — never on the response to the original request. */
  marker?: "response";
}

export type TranscriptItem =
  | { type: "bubble"; bubble: Bubble }
  | { type: "work"; segment: WorkSegment }
  | { type: "response"; block: ResponseBlock }
  | { type: "question"; block: ResponseBlock };

const SETTLED_STATES: TaskState[] = ["needs_input", "answered", "blocked", "completed", "failed", "cancelled"];

export function activityIsSettled(state: TaskState): boolean {
  return SETTLED_STATES.includes(state);
}

/** No worker holds the task yet: its earlier activity is past, not in progress. */
const WAITING_STATES: TaskState[] = ["queued", "pending"];

/** What a waiting task last asked: a step to allow or refuse, or a question to answer in words. */
export interface OpenRequest {
  kind: "permission" | "question";
  eventId: number;
}

/** `undefined` until the activity that says which kind of request is open has loaded. */
export function openRequest(
  task: Pick<Task, "state">,
  events: Pick<TaskEventView, "id" | "type">[],
): OpenRequest | undefined {
  if (task.state !== "needs_input") return undefined;
  for (let index = events.length - 1; index >= 0; index -= 1) {
    const { id, type } = events[index];
    if (type === "permission_asked") return { kind: "permission", eventId: id };
    if (type === "needs_input" || type === "run_interrupted") return { kind: "question", eventId: id };
    if (type === "permission_replied") return undefined;
  }
  return undefined;
}

/** The question or message from the owner that opened the run the task is on. */
function latestExchange(items: TranscriptItem[]): Extract<TranscriptItem, { type: "bubble" | "question" }> | undefined {
  for (let at = items.length - 1; at >= 0; at -= 1) {
    const item = items[at];
    if (item?.type === "bubble" || item?.type === "question") return item;
  }
  return undefined;
}

/** Leaves out the question the reply box already shows while it waits for an answer. */
export function withoutOpenQuestion(items: TranscriptItem[], task: Task): TranscriptItem[] {
  if (task.state !== "needs_input") return items;
  const open = latestExchange(items);
  if (open?.type !== "question" || open.block.text !== task.question) return items;
  return items.filter((item) => item !== open);
}

/**
 * Builds the transcript from the task row and its full activity stream.
 *
 * A resumed task keeps its events in one continuous stream, but each past
 * attempt's own reply lives on `task.attempts`, not in the stream — so the
 * stream is first cut at each attempt's `endedAt`, oldest first, and every
 * attempt gets its own walk: a follow-up or an answer becomes a bubble on
 * its own, "Worker needs input" ends the run in progress and surfaces the
 * question, and everything else accumulates into the run's collapsed
 * activity until one of those markers — or the attempt's own end — closes
 * it out with that attempt's reply. An instruction sent to a working worker
 * closes nothing: it stays inside the activity it arrived in. What's left
 * after the last attempt is the run still in progress, or the one the task
 * last settled on.
 */
export function buildTranscript(task: Task, events: TaskEventView[], cache = new WorkSegmentCache()): TranscriptItem[] {
  cache.begin(events);
  const items: TranscriptItem[] = [
    { type: "bubble", bubble: { id: REQUEST_ID, text: task.prompt, at: task.createdAt, attachments: task.attachments && { taskId: task.id, paths: task.attachments } } },
  ];

  let remaining = withoutStartedQueue(events);
  (task.attempts ?? []).forEach((attempt, index) => {
    const [ownEvents, rest] = splitAtAttemptEnd(remaining, attempt.endedAt);
    remaining = rest;
    const report = { id: attemptResponseId(index), text: attempt.output };
    const segment = walkRun(ownEvents, items, task, cache, report);
    // The report of a run that ended on a question already sits above it.
    if (segment.length === 0 && !attempt.error && items[items.length - 1]?.type === "question") return;
    flushRun(segment, items, task, cache, attemptResolver(attempt, index));
  });

  const segment = walkRun(remaining, items, task, cache, { id: REQUEST_ID, text: task.output });
  flushFinal(segment, items, task, cache);
  cache.settle();
  return items;
}

/**
 * The events of the run the task is on, oldest first: the work since the last
 * follow-up, answer or question, since one of those opens a new run. A plan the
 * worker wrote in an earlier run does not belong to this one.
 */
export function currentRunEvents(items: TranscriptItem[]): TaskEventView[] {
  const events: TaskEventView[] = [];
  for (let at = items.length - 1; at >= 0; at -= 1) {
    const item = items[at];
    if (item?.type === "bubble" || item?.type === "question") break;
    if (item?.type !== "work") continue;
    events.unshift(...turnEvents(item.segment.composition));
  }
  return events;
}

function turnEvents(composition: ActivityComposition): TaskEventView[] {
  return composition.blocks.flatMap((block) => (block.type === "turn" ? block.turn.events : []));
}

/**
 * Keeps the work segments a previous build produced, so a build that follows
 * new activity re-composes only the turns that activity touched. A segment is
 * reused whole, which is also what lets the view skip re-deriving its rows.
 */
export class WorkSegmentCache {
  private held = new Map<string, CachedSegment>();
  private built = new Map<string, CachedSegment>();
  private source: TaskEventView[] | undefined;
  private sourceLength = 0;
  private activeSource: TaskEventView[] | undefined;
  /** The rows of the whole stream that say how the subagents above them ended. */
  private subagentEnds: TaskEventView[] = [];

  begin(source: TaskEventView[]): void {
    this.activeSource = source;
    this.subagentEnds = source.filter((event) => event.openSubagents !== undefined);
  }

  /** The segment for this turn, composed only if the last build did not have it unchanged. */
  reuse(
    key: string,
    turn: TaskEventView[],
    options: { settled: boolean; startsExpanded: boolean },
    compose: (composition: ActivityComposition) => WorkSegment,
  ): WorkSegment {
    const previous = this.held.get(key);
    // The row that says how a turn's subagents ended can sit in a later turn,
    // or be one the transcript shows as a bubble or a question.
    const lastEvent = turn[turn.length - 1];
    const laterEnd = lastEvent && endOfOpenSubagents(this.subagentEnds, lastEvent.id);
    const activeSource = this.activeSource;
    const append =
      previous !== undefined &&
      activeSource !== undefined &&
      activeSource === this.source &&
      this.sourceLength <= activeSource.length &&
      turn.length > previous.turn.length &&
      turn[0] === previous.turn[0] &&
      turn[previous.turn.length - 1] === previous.turn[previous.turn.length - 1];
    const sameEventsAsPrevious = previous !== undefined &&
      ((activeSource === this.source &&
        turn.length === previous.turn.length &&
        turn[0] === previous.turn[0] &&
        turn[turn.length - 1] === previous.turn[previous.turn.length - 1]) ||
        sameEvents(previous.turn, turn));
    const unchanged = previous !== undefined &&
      append === false &&
      sameEventsAsPrevious &&
      previous.settled === options.settled &&
      previous.laterEnd === laterEnd &&
      previous.segment.startsExpanded === options.startsExpanded;
    const entry = unchanged
      ? previous
      : (() => {
          const projection = previous?.projection ?? new ActivityStoryProjection();
          return {
            turn,
            segment: compose(projection.update(turn, options.settled, options.settled, laterEnd)),
            projection,
            settled: options.settled,
            laterEnd,
          };
        })();
    this.built.set(key, entry);
    return entry.segment;
  }

  /** Drops what this build did not ask for, so a long task cannot grow it forever. */
  settle(): void {
    this.held = this.built;
    this.built = new Map();
    this.source = this.activeSource;
    this.sourceLength = this.source?.length ?? 0;
    this.activeSource = undefined;
  }
}

interface CachedSegment {
  turn: TaskEventView[];
  segment: WorkSegment;
  projection: ActivityStoryProjection;
  settled: boolean;
  laterEnd?: SubagentEnd;
}

/** Merging replaces a revised event with a new object, so identity is the test. */
function sameEvents(left: TaskEventView[], right: TaskEventView[]): boolean {
  if (left.length !== right.length) return false;
  return left.every((event, index) => event === right[index]);
}

const QUEUED_FOLLOW_UP_TITLE = "Follow-up queued";
const STARTED_FOLLOW_UP_TITLE = "Follow-up started";
const STEER_TITLE = "Instruction sent";

/** What kind of message from the owner an event is. */
function bubbleKind(title: string): BubbleKind | undefined {
  switch (title) {
    case QUEUED_FOLLOW_UP_TITLE:
    case STARTED_FOLLOW_UP_TITLE:
    case "Resumed":
      return "resume";
    case "Question answered":
      return "reply";
    case STEER_TITLE:
      return "steer";
    default:
      return undefined;
  }
}

/** `undefined` for an event in which the owner did not write to the worker. */
export function ownerBubble(event: TaskEventView): Bubble | undefined {
  const kind = bubbleKind(event.title);
  if (kind === undefined) return undefined;
  return { id: event.id, text: instructionOf(event) ?? bubbleFallback(kind), at: event.createdAt, kind, rawText: event.rawText };
}

/** What the owner wrote. The detail can add Oga's reason for queueing it after the words. */
function instructionOf(event: TaskEventView): string | undefined {
  return rawString(event, "instruction") ?? event.detail;
}

/** Whether a message reached a worker mid-run, which goes on with the same work. */
function arrivesMidRun(event: TaskEventView): boolean {
  return event.title === STEER_TITLE || event.title === QUEUED_FOLLOW_UP_TITLE;
}

/** Leaves out each queued follow-up that has started, since the run it opened shows it. */
function withoutStartedQueue(events: TaskEventView[]): TaskEventView[] {
  const queued: TaskEventView[] = [];
  const started = new Set<TaskEventView>();
  for (const event of events) {
    if (event.title === QUEUED_FOLLOW_UP_TITLE) queued.push(event);
    if (event.title !== STARTED_FOLLOW_UP_TITLE) continue;
    const instruction = instructionOf(event);
    const source = queued.find((waiting) => instructionOf(waiting) === instruction && !started.has(waiting));
    if (source !== undefined) started.add(source);
  }
  return started.size === 0 ? events : events.filter((event) => !started.has(event));
}

/** Whether a run already in progress was opened by a follow-up, an answer, a
 * steer, or a handoff — the response to it is marked; the response to the
 * original request is not. */
function hasMarkedTurn(items: TranscriptItem[]): boolean {
  return items.some((item) => {
    if (item.type === "bubble") return item.bubble.id !== REQUEST_ID;
    if (item.type !== "work") return false;
    const { composition } = item.segment;
    return composition.blocks.some((block) => block.type === "handoff") || turnEvents(composition).some(arrivesMidRun);
  });
}

/** What a run left on its task row, for when its closing message is not among the loaded events. */
interface StoredReport {
  id: number;
  text: string;
}

/** Walks one run's events, peeling off bubbles and questions as they occur, and returns what's left to flush. */
function walkRun(
  events: TaskEventView[],
  items: TranscriptItem[],
  task: Task,
  cache: WorkSegmentCache,
  report: StoredReport,
): TaskEventView[] {
  let segment: TaskEventView[] = [];
  for (const event of events) {
    const bubble = ownerBubble(event);
    const joinsRun = segment.length > 0 && arrivesMidRun(event);
    if (bubble !== undefined && !joinsRun) {
      flushRun(segment, items, task, cache);
      segment = [];
      if (!repeatsLastBubble(bubble, items)) items.push({ type: "bubble", bubble });
    } else if (event.title === "Worker needs input") {
      const question = event.detail ?? "";
      flushRun(segment, items, task, cache, (run) => reportWithoutQuestion(question, run, report));
      segment = [];
      items.push({
        type: "question",
        block: { id: event.id, text: event.detail ?? "Needs your input to continue.", error: false },
      });
    } else {
      segment.push(event);
    }
  }
  return segment;
}

/** A queued follow-up is recorded twice as it starts: once as the follow-up, once as the task going on. */
function repeatsLastBubble(bubble: Bubble, items: TranscriptItem[]): boolean {
  const last = items[items.length - 1];
  return last?.type === "bubble" && last.bubble.kind === bubble.kind && last.bubble.text === bubble.text;
}

/**
 * Splits events at an attempt's own end: everything before it is that
 * attempt's, the rest carries on. An attempt is closed by the resume that
 * follows it, so the "Resumed" event shares its `endedAt` and belongs to the
 * next run — counting it here would close the attempt twice.
 */
function splitAtAttemptEnd(events: TaskEventView[], endedAt: string): [TaskEventView[], TaskEventView[]] {
  const cutoff = Date.parse(endedAt);
  if (Number.isNaN(cutoff)) return [[], events];
  const index = events.findIndex((event) => Date.parse(event.createdAt) >= cutoff);
  return index === -1 ? [events, []] : [events.slice(0, index), events.slice(index)];
}

function bubbleFallback(kind: BubbleKind): string {
  if (kind === "resume") return "Sent a follow-up.";
  if (kind === "reply") return "Answered.";
  return "Sent an instruction.";
}

/** The worker's closing message without the question, which the transcript shows on its own. */
function reportWithoutQuestion(question: string, segment: TaskEventView[], stored: StoredReport): ResponseBlock | undefined {
  const { id, text } = messageResponse(segment) ?? stored;
  const report = withoutQuestion(text ?? "", question);
  return report === "" ? undefined : { id, text: report, error: false };
}

const QUESTION_MARKER = /^(?:OGA_)?NEEDS_INPUT\s*:/i;
const LINE_DECORATION = /^[\s#>*\-_~`"'()[\]{}]+|[\s#>*\-_~`"'()[\]{}]+$/g;

/** A line's words alone: the broker trims the same marks when it reads a question out of a report. */
function lineWords(line: string): string {
  return line.replace(LINE_DECORATION, "").replace(QUESTION_MARKER, "").replace(LINE_DECORATION, "");
}

/** Drops the lines of `report` that ask `question`, choices included. */
function withoutQuestion(report: string, question: string): string {
  const asked = question.split("\n").map(lineWords).filter((line) => line !== "");
  if (asked.length === 0) return report.trim();
  const lines = report.split("\n");
  const worded = lines.flatMap((line, index) => {
    const words = lineWords(line);
    return words === "" ? [] : [{ index, words }];
  });
  const dropped = new Set<number>();
  for (let start = 0; start + asked.length <= worded.length; start += 1) {
    const match = worded.slice(start, start + asked.length);
    if (match.every((line, offset) => line.words === asked[offset])) match.forEach((line) => dropped.add(line.index));
  }
  return lines.filter((_, index) => !dropped.has(index)).join("\n").trim();
}

/** Reads a past attempt's reply off the attempt row itself, since that is the one place its curated answer lives. */
function attemptResolver(attempt: TaskAttempt, index: number): (segment: TaskEventView[]) => ResponseBlock | undefined {
  return (segment) => {
    if (wasCancelled(attempt, segment)) return undefined;
    if (attempt.error) {
      return {
        id: attemptResponseId(index),
        text: attempt.error,
        error: true,
        awaitingDecision: awaitsDecision(attempt.completion),
      };
    }
    if (attempt.output !== "") return { id: attemptResponseId(index), text: attempt.output, error: false };
    return messageResponse(segment);
  };
}

/** The feed says it was cancelled. A task blocked before it could start is stored with the same code. */
function wasCancelled(attempt: TaskAttempt, segment: TaskEventView[]): boolean {
  return attempt.completion?.code === "cancelled" && runEnding(segment)?.type !== "blocked";
}

/** A run stopped on a permission or an authority the worker never held is waiting on a person, not broken. */
function awaitsDecision(completion: TaskCompletion | undefined): boolean {
  return completion?.code === "permission_denied" || completion?.code === "needs_authority";
}

/** Sentinel ids for past-attempt responses: negative and below `REQUEST_ID`, never a real event id. */
function attemptResponseId(index: number): number {
  return -1000 - index;
}

/** Closes a run that ended mid-stream — its response, if it left one, is read straight off its own events by default. */
function flushRun(
  segment: TaskEventView[],
  items: TranscriptItem[],
  task: Task,
  cache: WorkSegmentCache,
  resolveResponse: (segment: TaskEventView[]) => ResponseBlock | undefined = messageResponse,
): void {
  const response = ActivityStory.pausedToWait(segment) ? undefined : resolveResponse(segment);
  if (segment.length === 0 && !response) return;
  if (segment.length > 0) pushWork(segment, items, false, false, task, cache);
  if (response) items.push({ type: "response", block: { ...response, marker: hasMarkedTurn(items) ? "response" : undefined } });
}

/**
 * Closes the run in progress — the one the task is still on, or the one it
 * last settled on. Its response, when there is one, is read off the task row
 * first, since that is the one place a curated final answer lives.
 */
function flushFinal(
  segment: TaskEventView[],
  items: TranscriptItem[],
  task: Task,
  cache: WorkSegmentCache,
): void {
  const live = !activityIsSettled(task.state) && !WAITING_STATES.includes(task.state);
  const request = openRequest(task, segment);
  // The reply box shows the step a worker waits on, so its row stays out until it is answered.
  const work = request?.kind === "permission" ? segment.filter((event) => event.id !== request.eventId) : segment;
  if (work.length > 0) {
    pushWork(work, items, live, true, task, cache);
  }
  if (task.state === "needs_input") {
    flushOpenRequest(work, items, task, request);
    return;
  }
  const response = finalResponse(task, segment, live);
  if (response) items.push({ type: "response", block: { ...response, marker: hasMarkedTurn(items) ? "response" : undefined } });
}

/** Keeps what the worker said before it asked on screen, when nothing above shows it yet. */
function flushOpenRequest(
  segment: TaskEventView[],
  items: TranscriptItem[],
  task: Task,
  request: OpenRequest | undefined,
): void {
  if (latestExchange(items)?.type === "question") return;
  const stored = { id: REQUEST_ID, text: request?.kind === "permission" ? "" : task.output };
  const report = reportWithoutQuestion(task.question ?? "", segment, stored);
  if (report === undefined || currentRunEvents(items).some((event) => event.id === report.id)) return;
  items.push({ type: "response", block: { ...report, marker: hasMarkedTurn(items) ? "response" : undefined } });
}

function pushWork(
  segment: TaskEventView[],
  items: TranscriptItem[],
  live: boolean,
  openLast: boolean,
  task: Task,
  cache: WorkSegmentCache,
): void {
  const turns = splitByTurn(segment);
  turns.forEach((turn, index) => {
    const isLast = index === turns.length - 1;
    const id = turn[0]?.id ?? REQUEST_ID;
    const isLive = live && isLast;
    const startsExpanded = openLast && isLast;
    const key = turnKey(turn, task.cwd);
    items.push({
      type: "work",
      segment: cache.reuse(
        key,
        turn,
        { settled: !isLive, startsExpanded },
        (composition) => ({
          id,
          composition,
          cwd: task.cwd,
          live: isLive,
          startsExpanded,
          startedAt: turn[0]?.createdAt,
          lastEventAt: (runEnding(turn) ?? turn[turn.length - 1])?.createdAt,
        }),
      ),
    });
  });
}

function turnKey(turn: TaskEventView[], cwd: string): string {
  return `${turn[0]?.id ?? REQUEST_ID}-${cwd}`;
}

/**
 * Splits a run's events at turn boundaries, so "Worked for..." reports one
 * turn's duration instead of the whole run's. Events without a turn id (a
 * provider that never sent one, or an older run recorded before turns were
 * tracked) stay in one chunk together — the same single "Worked for..." block
 * shown before turn splitting existed.
 */
function splitByTurn(events: TaskEventView[]): TaskEventView[][] {
  if (events.length === 0) return [events];
  const withTurns = deriveTurnIds(events);
  const chunks: TaskEventView[][] = [];
  let current: TaskEventView[] = [];
  let currentTurn: number | undefined;
  withTurns.forEach((event, index) => {
    if (current.length > 0 && event.turnId !== undefined && event.turnId !== currentTurn) {
      chunks.push(current);
      current = [];
    }
    current.push(events[index]);
    if (event.turnId !== undefined) currentTurn = event.turnId;
  });
  if (current.length > 0) chunks.push(current);
  return chunks;
}

function messageResponse(segment: TaskEventView[]): ResponseBlock | undefined {
  const event = ActivityStory.responseEvent(segment);
  if (!event) return undefined;
  const text = eventText(event);
  return text !== undefined ? { id: event.id, text, error: false } : undefined;
}

function finalResponse(task: Task, segment: TaskEventView[], live: boolean): ResponseBlock | undefined {
  if (live || task.state === "blocked" || task.state === "failed") return undefined;
  if (ActivityStory.pausedToWait(segment)) return undefined;
  if (task.error !== undefined && task.error !== "") {
    // A waiting task goes on by itself, and the feed says when one was cancelled.
    if (WAITING_STATES.includes(task.state) || task.state === "cancelled") return undefined;
    return { id: REQUEST_ID, text: task.error, error: true };
  }
  if (task.output !== "") {
    return { id: REQUEST_ID, text: task.output, error: false };
  }
  const response = messageResponse(segment);
  if (response) return response;
  return !live ? { id: REQUEST_ID, text: undefined, error: false } : undefined;
}

/** The title labels the event; it is not something the worker said. A response
    with no body is not a response. */
function eventText(event: TaskEventView): string | undefined {
  const text = event.presentation?.text ?? event.detail;
  return text !== undefined && text.trim() !== "" ? text : undefined;
}
