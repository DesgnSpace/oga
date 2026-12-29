type TimeValue = Date | string | number;

function asDate(value: TimeValue): Date | undefined {
  const date = value instanceof Date ? new Date(value) : new Date(value);
  return Number.isNaN(date.getTime()) ? undefined : date;
}

const relativeFormatter = new Intl.RelativeTimeFormat(undefined, { numeric: "always", style: "short" });
const shortDateFormatter = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric" });
const absoluteFormatter = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });

function shortRelative(value: number, unit: Intl.RelativeTimeFormatUnit): string {
  return relativeFormatter
    .format(value, unit)
    .replace("min.", "min")
    .replace("hr.", "h")
    .replace(/\bday(s)?\b/, "d");
}

export function absoluteTime(value: TimeValue): string {
  const date = asDate(value);
  return date ? absoluteFormatter.format(date) : String(value);
}

export function relativeTime(value: TimeValue, now: TimeValue = new Date()): string {
  const date = asDate(value);
  const current = asDate(now);
  if (!date || !current) return String(value);

  const seconds = Math.max(Math.floor((current.getTime() - date.getTime()) / 1000), 0);
  if (seconds < 60) return "just now";
  if (seconds < 3_600) return shortRelative(-Math.floor(seconds / 60), "minute");
  if (seconds < 86_400) return shortRelative(-Math.floor(seconds / 3_600), "hour");
  if (seconds < 604_800) return shortRelative(-Math.floor(seconds / 86_400), "day");
  return shortDateFormatter.format(date);
}

const clockFormatter = new Intl.DateTimeFormat("en", { hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
const weekdayFormatter = new Intl.DateTimeFormat("en", { weekday: "short" });
const dayFormatter = new Intl.DateTimeFormat("en", { month: "short", day: "numeric" });

/**
 * A coming reset as "18:20" today, "Fri 18:20" within the week and
 * "Jan 12 18:20" after that, worded like the line a waiting task shows.
 */
export function resetTime(date: Date, now: Date): string {
  const time = clockFormatter.format(date);
  const days = Math.round((startOfDay(date).getTime() - startOfDay(now).getTime()) / 86_400_000);
  if (days === 0) return time;
  const day = days > 0 && days < 7 ? weekdayFormatter.format(date) : dayFormatter.format(date);
  return `${day} ${time}`;
}

function startOfDay(date: Date): Date {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate());
}

const ageFormatter = new Intl.RelativeTimeFormat("en", { numeric: "always" });

/** "10 hours ago" in full words, for a line that reads as a sentence. */
export function spokenAge(date: Date, now: Date): string {
  const minutes = Math.floor((now.getTime() - date.getTime()) / 60_000);
  if (minutes < 1) return "just now";
  if (minutes < 60) return ageFormatter.format(-minutes, "minute");
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return ageFormatter.format(-hours, "hour");
  return ageFormatter.format(-Math.floor(hours / 24), "day");
}
