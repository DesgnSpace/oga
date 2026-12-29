// How full each worker's account limits are, read honestly from patchy data:
// a limit that has reset since the reading says nothing about usage now.

import type { ProfileUsage, UsageWindow } from "@/bridge/types";
import { resetTime, spokenAge } from "@/ui/time";

// The same cut-offs that pick a worker, in `oga-routing/src/usage.rs`.
const ALMOST_FULL_PERCENT = 90;
const FULL_PERCENT = 98;

const MINUTE_MS = 60_000;
const DAY_MS = 24 * 60 * MINUTE_MS;
const SESSION_MINUTES = 5 * 60;
const WEEK_MINUTES = 7 * 24 * 60;
/** How long the service keeps a reading before it reads again. */
const FRESH_READING_MS = MINUTE_MS;
const OLD_READING_MS = 5 * MINUTE_MS;

export type Room = "room" | "unknown" | "almostFull" | "full";

const ROOM_ORDER: Record<Room, number> = { room: 0, unknown: 1, almostFull: 2, full: 3 };

export function compareRoom(a: Room, b: Room): number {
  return ROOM_ORDER[a] - ROOM_ORDER[b];
}

export interface Limit {
  /** "Week", or "Week · Opus only" when it covers one model. */
  name: string;
  usedPercent: number;
  room: Room;
  /** Absent when the reset is unknown. */
  resets?: string;
  /** The limit has reset since it was read, so its percentage is out of date. */
  hasReset: boolean;
}

export function limitsOf(usage: ProfileUsage, now: Date): Limit[] {
  return usage.windows.map((window) => ({
    name: limitName(window),
    usedPercent: Math.round(window.usedPercent),
    room: roomAt(window.usedPercent),
    resets: resetLabel(window, usage.observedAt, now),
    hasReset: hasReset(window, usage.observedAt, now),
  }));
}

export interface AccountRoom {
  room: Room;
  /** The last task here failed, which outweighs any reading. */
  failing?: boolean;
  /** The fullest limit that applies. Absent when nothing current is known. */
  usedPercent?: number;
}

/**
 * How much room an account has for `model`, or for any model when none is
 * named. A limit on one model says nothing about the account's other models.
 */
export function accountRoom(usage: ProfileUsage, now: Date, model?: string): AccountRoom {
  const failing = standingFailures(usage, now).some((failure) => !failure.model || failure.model === model);
  if (failing) return { room: "full", failing };
  const used = usage.windows
    .filter((window) => covers(window, model) && !hasReset(window, usage.observedAt, now))
    .map((window) => window.usedPercent);
  if (used.length === 0) return { room: "unknown" };
  const fullest = Math.max(...used);
  return { room: roomAt(fullest), usedPercent: Math.round(fullest) };
}

export interface StandingFailure {
  /** The model that failed. Absent when the whole account did. */
  model?: string;
  failedAt: string;
}

/** Failures no later success or retry time has cleared, whatever their cause. */
export function standingFailures(usage: ProfileUsage, now: Date): StandingFailure[] {
  const failures: Array<StandingFailure & { retryAt?: string }> = [
    ...(usage.accountFailure ? [usage.accountFailure] : []),
    ...(usage.rateLimitsByModel ?? []),
  ];
  return failures.filter((failure) => !failure.retryAt || new Date(failure.retryAt) > now);
}

export function hasLimitData(usage: ProfileUsage): boolean {
  return usage.windows.length > 0;
}

/** Codex readings come from its last session, so asking again rarely changes them. */
export function canReadAgain(usage: ProfileUsage, now: Date): boolean {
  return usage.source === "claude-cli" && readingAgeMs(usage.observedAt, now) > FRESH_READING_MS;
}

/** "10 hours ago" for an old reading, nothing for a fresh one. */
export function oldReadingAge(observedAt: string | undefined, now: Date): string | undefined {
  const observed = validDate(observedAt);
  if (!observed || now.getTime() - observed.getTime() < OLD_READING_MS) return undefined;
  return spokenAge(observed, now);
}

function readingAgeMs(observedAt: string | undefined, now: Date): number {
  const observed = validDate(observedAt);
  return observed ? now.getTime() - observed.getTime() : 0;
}

function roomAt(usedPercent: number): Room {
  if (usedPercent >= FULL_PERCENT) return "full";
  if (usedPercent >= ALMOST_FULL_PERCENT) return "almostFull";
  return "room";
}

function modelFamily(window: UsageWindow): string | undefined {
  return window.model?.replace(/ only$/, "");
}

function covers(window: UsageWindow, model: string | undefined): boolean {
  const family = modelFamily(window);
  if (!family) return true;
  return model?.toLowerCase().includes(family) ?? false;
}

function limitName(window: UsageWindow): string {
  const family = modelFamily(window);
  return family ? `${windowName(window)} · ${capitalize(family)} only` : windowName(window);
}

function windowName(window: UsageWindow): string {
  if (window.kind === "session") return "Session";
  if (window.kind === "week") return "Week";
  if (window.windowMinutes) return windowLength(window.windowMinutes);
  // Codex names its limits by position, which means nothing to a reader.
  if (window.label === "primary" || window.label === "secondary") return "Limit";
  return capitalize(window.label.replace(/^Current /, "").replace(/\s*\([^)]*\)$/, ""));
}

function windowLength(minutes: number): string {
  const hours = Math.round(minutes / 60);
  if (hours < 48) return `${hours} hours`;
  return `${Math.round(hours / 24)} days`;
}

function capitalize(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

function resetLabel(window: UsageWindow, observedAt: string | undefined, now: Date): string | undefined {
  const reset = resetInstant(window, observedAt);
  return reset ? resetTime(reset, now) : window.resetsText;
}

function hasReset(window: UsageWindow, observedAt: string | undefined, now: Date): boolean {
  const reset = resetInstant(window, observedAt);
  if (reset) return reset <= now;
  const minutes = window.windowMinutes ?? knownWindowMinutes(window);
  return minutes !== undefined && readingAgeMs(observedAt, now) >= minutes * MINUTE_MS;
}

function knownWindowMinutes(window: UsageWindow): number | undefined {
  if (window.kind === "session") return SESSION_MINUTES;
  if (window.kind === "week") return WEEK_MINUTES;
  return undefined;
}

function resetInstant(window: UsageWindow, observedAt: string | undefined): Date | undefined {
  const instant = validDate(window.resetsAt);
  if (instant) return instant;
  const observed = validDate(observedAt);
  return window.resetsText && observed ? parseResetText(window.resetsText, observed) : undefined;
}

const RESET_TEXT = /^(?:([A-Z][a-z]{2}) (\d{1,2})(?:, (\d{4}))?(?: at|,) )?(\d{1,2})(?::(\d{2}))?(am|pm)(?: \(([^)]+)\))?$/;
const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/**
 * Reads "Jan 2, 2027 at 2am (Africa/Douala)", "Aug 13 at 11:59pm" and "3pm".
 * Only a time in this machine's own zone is read; any other wording stays as
 * the provider wrote it. A missing year or day is the next one after the reading.
 */
function parseResetText(text: string, observed: Date): Date | undefined {
  const match = RESET_TEXT.exec(text);
  if (!match) return undefined;
  const [, monthName, day, year, hourText, minuteText, half, zone] = match;
  if (zone && zone !== Intl.DateTimeFormat().resolvedOptions().timeZone) return undefined;
  const hour = (Number(hourText) % 12) + (half === "pm" ? 12 : 0);
  const minute = Number(minuteText ?? 0);
  if (!monthName) {
    const reset = new Date(observed);
    reset.setHours(hour, minute, 0, 0);
    if (reset <= observed) reset.setDate(reset.getDate() + 1);
    return reset;
  }
  const month = MONTHS.indexOf(monthName);
  if (month < 0) return undefined;
  const reset = new Date(Number(year ?? observed.getFullYear()), month, Number(day), hour, minute);
  if (!year && observed.getTime() - reset.getTime() > DAY_MS) reset.setFullYear(reset.getFullYear() + 1);
  return reset;
}

function validDate(value: string | undefined): Date | undefined {
  if (!value) return undefined;
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? undefined : date;
}
