// Turns the reason stored with a stopped task into words for a person.

import type { TaskCompletion } from "@/bridge/types";

const MAX_REASON_CHARS = 180;
const MAX_TITLE_CHARS = 80;

export interface StopWords {
  headline: string;
  /** One line that adds to the headline. */
  reason?: string;
}

/**
 * Says why a task stopped from what was stored with it. `deniedPaths` are the
 * files or folders it would need access to.
 */
export function stopWords(completion: TaskCompletion | undefined, stored: string | undefined, deniedPaths: string[]): StopWords {
  const prerequisite = endedPrerequisite(stored);
  if (completion?.dependencyBlocked) {
    return { headline: `This task didn't start because ${prerequisite ?? "a task it waits for didn't finish"}.` };
  }
  if (prerequisite !== undefined) return { headline: `This task didn't run again because ${prerequisite}.` };

  const interrupted = interruption(stored);
  if (interrupted !== undefined) {
    return { headline: interrupted, reason: readableReason(/^[^.]+\.\s+(.+)$/s.exec(stored ?? "")?.[1]) };
  }

  const written = ogaReason(stored);
  const said = written ? written.cause ?? written.advice : readableReason(stored);
  switch (completion?.code) {
    case undefined:
      return stoppedWithoutRecord(stored, said);
    case "permission_denied":
      return {
        headline: deniedPaths.length === 0
          ? "The worker was stopped before it could reach a file or folder it needed."
          : `The worker was stopped before it could reach ${deniedPaths.join(", ")}.`,
        reason: said,
      };
    case "needs_authority":
      return { headline: "The worker stopped because it needed a decision it could not make on its own.", reason: said };
    case "rate_limit":
      return { headline: "This worker's account is out of usage.", reason: usageResetWords(written ? written.cause : said) };
    case "billing":
      return { headline: "This worker's account is out of usage. Its credit or payment needs attention.", reason: said };
    case "auth":
      return { headline: "This worker needs you to sign in again.", reason: written?.advice ?? said };
    case "network":
      return { headline: written?.lead ?? LOST_CONNECTION_HEADLINE, reason: said };
    case "timeout":
      return { headline: "The worker ran out of time before it could finish." };
    case "unfinished":
      return { headline: written?.lead ?? STOPPED_HEADLINE, reason: said };
    case "worker_error":
      if (namesLostConnection(stored)) return { headline: LOST_CONNECTION_HEADLINE, reason: said };
      if (written) return { headline: written.lead, reason: said };
      if (stored !== undefined && said === undefined) return { headline: "The worker stopped without saying why." };
      return { headline: couldNotStart(stored) ? "This worker couldn't start." : STOPPED_HEADLINE, reason: said };
    default:
      if (stored?.startsWith("held until ")) return { headline: "This task waited too long, so Oga stopped waiting." };
      return { headline: STOPPED_HEADLINE, reason: said };
  }
}

/** Any other wording of a usage limit only repeats the headline. */
function usageResetWords(cause: string | undefined): string | undefined {
  return cause !== undefined && /\bresets?\b|\btry again\b/i.test(cause) ? cause : undefined;
}

const STOPPED_HEADLINE = "The worker stopped before it could finish.";
const LOST_CONNECTION_HEADLINE = "The worker lost its connection before it could finish.";

/** A task that stopped before any run of it was recorded, such as one whose checkout failed. */
function stoppedWithoutRecord(stored: string | undefined, said: string | undefined): StopWords {
  if (stored === undefined) return { headline: "This task stopped unexpectedly, and there's no record of why." };
  if (stored.startsWith("could not prepare checkout")) return { headline: "Oga couldn't prepare this task's checkout.", reason: said };
  return { headline: couldNotStart(stored) ? "This task couldn't start." : "This task stopped unexpectedly.", reason: said };
}

function couldNotStart(stored: string | undefined): boolean {
  return stored !== undefined && /^(?:rearmed run )?could not (?:start|spawn)\b/.test(stored);
}

/** The sentences Oga writes itself: what happened, the provider's own words in brackets, then what to do. */
const OGA_SENTENCE =
  /^(?:(?:The|This) worker|Oga could not|The connection didn't|\S+ (?:needs you to sign in|couldn't connect|can't use this|declined to start))\b/;

interface OgaReason {
  /** What happened, as a sentence of its own. */
  lead: string;
  /** What the provider said about it. */
  cause?: string;
  /** What to do about it. */
  advice?: string;
}

function ogaReason(reason: string | undefined): OgaReason | undefined {
  if (reason === undefined || !OGA_SENTENCE.test(reason)) return undefined;
  const parts = /^([^(.]+)(?:\((.+)\))?\.(?:\s+(.+))?$/s.exec(reason);
  if (!parts) return undefined;
  const lead = parts[1]
    .trim()
    .replace(" over ACP", "")
    .replace(/^\S+(?= (?:needs|couldn't|can't|declined)\b)/, "This worker");
  return { lead: `${lead}.`, cause: readableReason(parts[2]), advice: readableReason(parts[3]) };
}

/** Wording that says how a reason reached Oga rather than what went wrong. */
const TRANSPORT_PREFIXES = [
  /^the agent answered \S+ with an error:\s*/i,
  /^internal error:\s*/i,
  /^error:\s*/i,
  /^provider returned \d+:\s*/i,
  /^could not spawn provider in .+?:\s+/i,
  /^(?:rearmed run )?could not (?:start|prepare checkout):\s*/i,
  /^the agent last wrote:\s*/i,
];

const TRANSPORT_LEFTOVERS = [
  /\(no final message:[^)]*\)/gi,
  /;\s*the agent (?:last wrote:.*|wrote nothing before it stopped)$/is,
  /;\s*could not clean it up:.*$/is,
  /\s*\(os error \d+\)/gi,
];

const EXIT_STATUS = /^exit(?:ed)?(?: with)?(?: code| status)? \d+\.?$/i;

/** The first line of a stored reason that tells a reader something, or nothing when it holds only codes. */
function readableReason(reason: string | undefined): string | undefined {
  if (reason === undefined) return undefined;
  const kept = TRANSPORT_LEFTOVERS.reduce((text, leftover) => text.replace(leftover, ""), reason);
  const line = kept.split("\n").map(withoutTransportPrefix).find(saysSomething);
  if (line === undefined) return undefined;
  return clip(line.charAt(0).toUpperCase() + line.slice(1), MAX_REASON_CHARS);
}

function withoutTransportPrefix(line: string): string {
  const text = line.trim();
  const prefix = TRANSPORT_PREFIXES.find((candidate) => candidate.test(text));
  return prefix === undefined ? text : withoutTransportPrefix(text.replace(prefix, ""));
}

/** Codes such as `HTTP 429 rate_limit_error` hold no word a reader can use. */
function saysSomething(line: string): boolean {
  if (EXIT_STATUS.test(line)) return false;
  return line.split(/\s+/).some((word) => /^[a-z]?[a-z'’]{2,}[.,:;!?]?$/i.test(word) && word !== word.toUpperCase());
}

function clip(text: string, limit: number): string {
  if (text.length <= limit) return text;
  const cut = text.slice(0, limit);
  const lastSpace = cut.lastIndexOf(" ");
  return `${(lastSpace > limit / 2 ? cut.slice(0, lastSpace) : cut).trimEnd()}…`;
}

const PREREQUISITE_ENDINGS = new Map([
  ["failed", "failed"],
  ["cancelled", "was cancelled"],
  ["blocked", "was blocked"],
]);

/** Names the prerequisite that kept a task from starting, and how it ended. */
function endedPrerequisite(reason: string | undefined): string | undefined {
  const match = /^(?:did not start: |prerequisite )(.+?) ended (failed|cancelled|blocked)(?:;|$)/s.exec(reason ?? "");
  if (!match) return undefined;
  const isId = /^[0-9a-f]{8}-[0-9a-f-]{27}$/i.test(match[1]);
  const name = isId ? "a task it waits for" : quotedTitle(match[1]);
  return `${name} ${PREREQUISITE_ENDINGS.get(match[2])}`;
}

export function quotedTitle(title: string): string {
  return `“${clip(title, MAX_TITLE_CHARS)}”`;
}

const LOST_CONNECTION =
  /\bconnection (?:refused|reset|timed out|closed|lost|error)\b|\bnetwork (?:error|request|connection|is)\b|\bno route to host\b|\bfetch failed\b|\bECONN[A-Z]+\b|\bENOTFOUND\b/i;

/** Some workers report a dropped connection as an error of their own. */
function namesLostConnection(reason: string | undefined): boolean {
  return reason !== undefined && LOST_CONNECTION.test(reason);
}

/** What cut the run off from outside, when it was not the worker itself. */
function interruption(reason: string | undefined): string | undefined {
  if (reason === undefined) return undefined;
  if (/^stopped when oga restarted\b|\bbroker restarted\b/i.test(reason)) return "The run was interrupted when Oga restarted.";
  if (/^stopped while this computer was asleep\b/i.test(reason)) return "The run was interrupted while this computer was asleep.";
  return undefined;
}
