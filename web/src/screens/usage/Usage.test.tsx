import { afterEach, describe, expect, it } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { setTransport } from "@/bridge/transport";
import type { ProfileUsage, UsageWindow } from "@/bridge/types";
import UsagePage from "./Usage";

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

const at = (offset: number) => new Date(Date.now() + offset).toISOString();
const zone = Intl.DateTimeFormat().resolvedOptions().timeZone;

function week(usedPercent: number, extra: Partial<UsageWindow> = {}): UsageWindow {
  return { label: "Current week (all models)", kind: "week", usedPercent, ...extra };
}

function account(profile: string, windows: UsageWindow[], extra: Partial<ProfileUsage> = {}): ProfileUsage {
  return { profile, provider: "claude", supported: true, source: "claude-cli", observedAt: at(0), windows, ...extra };
}

function unmeasured(profile: string): ProfileUsage {
  return account(profile, [], { provider: "opencode", supported: false, source: "none", observedAt: undefined, reason: "usage tracking is not supported for opencode" });
}

type Limits = (refresh: boolean) => Promise<ProfileUsage[]>;

function serve(limits: Limits, labels: Record<string, string> = {}) {
  setTransport({
    invoke: async (_command: string, args?: Record<string, unknown>) => {
      const { call, refresh } = args?.call as { call: string; refresh?: boolean };
      if (call === "providerUsage") return (await limits(refresh === true)) as never;
      if (call === "summary") {
        return { profiles: Object.entries(labels).map(([id, label]) => ({ id, label })) } as never;
      }
      if (call === "usage") return { periods: [], currentStreakDays: 0, longestStreakDays: 0 } as never;
      throw { message: `no handler for ${call}` };
    },
    listen: () => {},
  });
}

const meters = () => screen.getAllByRole("meter").map((meter) => meter.getAttribute("aria-label"));
const valueOf = (name: string) => screen.getByRole("meter", { name }).getAttribute("aria-valuetext");

describe("account limits on the Usage page", () => {
  afterEach(cleanup);

  it("lists accounts with room first and says which are nearly or fully used", async () => {
    serve(async () => [account("full", [week(98)]), account("tight", [week(90)]), account("free", [week(65)])], {
      full: "Claude work", tight: "Claude me", free: "Codex",
    });
    render(<UsagePage />);

    await screen.findByText("Codex");
    expect(meters()).toEqual(["Codex, Week", "Claude me, Week", "Claude work, Week"]);
    expect(valueOf("Codex, Week")).toBe("65% used");
    expect(valueOf("Claude me, Week")).toBe("90% used, almost full");
    expect(valueOf("Claude work, Week")).toBe("98% used, full");
  });

  it("names the day of a later reset, from an instant or from Claude's own words", async () => {
    const reset = new Date(Date.now() + 3 * DAY);
    reset.setHours(18, 20, 0, 0);
    const words = `${reset.toLocaleDateString("en-US", { month: "short", day: "numeric" })} at 6:20pm (${zone})`;
    const day = reset.toLocaleDateString("en-US", { weekday: "short" });
    serve(async () => [
      account("codex", [week(10, { resetsAt: reset.toISOString() })]),
      account("claude", [week(20, { resetsText: words })]),
      account("abroad", [week(30, { resetsText: "Jan 2, 2099 at 2am (Mars/Olympus)" })]),
    ]);
    render(<UsagePage />);

    await screen.findByText("codex");
    expect(valueOf("codex, Week")).toBe(`10% used, resets ${day} 18:20`);
    expect(valueOf("claude, Week")).toBe(`20% used, resets ${day} 18:20`);
    expect(valueOf("abroad, Week")).toBe("30% used, resets Jan 2, 2099 at 2am (Mars/Olympus)");
  });

  it("shows how old a reading is and drops the percentage of a limit that has reset since", async () => {
    serve(async () => [
      account("codex", [
        { label: "primary", kind: "session", usedPercent: 97, windowMinutes: 300, resetsAt: at(-5 * HOUR) },
        { label: "secondary", kind: "week", usedPercent: 40, windowMinutes: 10_080, resetsAt: at(3 * DAY) },
      ], { source: "codex-session-log", observedAt: at(-10 * HOUR - 5 * MINUTE) }),
    ]);
    render(<UsagePage />);

    await screen.findByText("Checked 10 hours ago");
    expect(meters()).toEqual(["codex, Week"]);
    expect(screen.getByText("Session · has reset since this check")).toBeTruthy();
    expect(screen.queryByText(/97%/)).toBeNull();
  });

  it("does not count a limit on one model against the whole account", async () => {
    serve(async () => [
      account("other", [week(50)]),
      account("claude", [week(20), week(99, { label: "Current week (Opus)", model: "opus" })]),
    ]);
    render(<UsagePage />);

    await screen.findByText("claude");
    expect(meters()).toEqual(["claude, Week", "claude, Week · Opus only", "other, Week"]);
  });

  it("puts workers without limit data in one line, without the technical reason", async () => {
    serve(async () => [unmeasured("a"), account("claude", [week(5)]), unmeasured("b")], { a: "OpenCode", b: "Pi" });
    render(<UsagePage />);

    await screen.findByText("No limit data for OpenCode or Pi.");
    expect(screen.queryByText(/not supported/)).toBeNull();
  });

  it("shows task costs while limits are still loading, and keeps old limits when a refresh fails", async () => {
    let answer: (rows: ProfileUsage[]) => void = () => {};
    serve((refresh) => refresh
      ? Promise.reject({ message: "offline" })
      : new Promise((resolve) => { answer = resolve; }));
    render(<UsagePage />);

    await screen.findByText("No task usage yet.");
    expect(screen.getByText("Checking account limits…")).toBeTruthy();
    answer([account("claude", [week(65)])]);
    fireEvent.click(await screen.findByRole("button", { name: "Refresh" }));

    expect(within(await screen.findByRole("alert")).getByText(/last limits Oga read/)).toBeTruthy();
    expect(valueOf("claude, Week")).toBe("65% used");
  });

  it("reads an old Claude reading again by itself", async () => {
    serve(async (refresh) => [account("claude", [week(refresh ? 80 : 30)], { observedAt: at(refresh ? 0 : -2 * HOUR) })]);
    render(<UsagePage />);

    await waitFor(() => expect(valueOf("claude, Week")).toBe("80% used"));
    expect(screen.queryByText(/^Checked/)).toBeNull();
  });
});
