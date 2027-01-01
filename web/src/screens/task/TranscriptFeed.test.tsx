// What a person reads in the activity feed, from recorded events to the rendered page.

import { afterEach, describe, expect, it, setSystemTime } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { Task, TaskAttempt, TaskEventView } from "@/bridge/types";
import { Transcript } from "./Transcript";
import { buildTranscript, WorkSegmentCache, type TranscriptItem } from "./transcriptModel";

const START = Date.parse("2026-10-18T10:00:00Z");
const at = (seconds: number) => new Date(START + seconds * 1_000).toISOString();

function task(overrides: Partial<Task> = {}): Task {
  return {
    id: "menu",
    profileId: "claude",
    model: "sonnet",
    prompt: "Draft the lunch menu",
    cwd: "/kitchen",
    state: "running",
    createdAt: at(0),
    updatedAt: at(0),
    output: "",
    scope: { read: [], write: [] },
    canDelegate: false,
    ...overrides,
  };
}

/** One of Oga's own rows, `id` seconds into the task unless told otherwise. */
function row(id: number, type: string, title: string, extra: Partial<TaskEventView> = {}): TaskEventView {
  return {
    id,
    taskId: "menu",
    source: "broker",
    type,
    kind: "lifecycle",
    phase: "info",
    title,
    createdAt: at(id),
    ...extra,
  };
}

const started = (id: number, turnId = 1) => row(id, "started", "Worker started", { turnId });
const completed = (id: number, turnId = 1) =>
  row(id, "completed", "Task completed", { phase: "completed", turnId });

function command(id: number, line: string, extra: Partial<TaskEventView> = {}): TaskEventView {
  return row(id, "agent.tool_call", "Run command", {
    source: "claude",
    kind: "command",
    phase: "completed",
    detail: line,
    actionId: `call-${id}`,
    turnId: 1,
    ...extra,
  });
}

function says(id: number, text: string, turnId = 1): TaskEventView {
  return row(id, "agent.assistant", "Agent message", { source: "claude", kind: "message", detail: text, turnId });
}

function runSummary(id: number): TaskEventView {
  return row(id, "agent.result", "Run summary", {
    source: "claude",
    kind: "usage",
    phase: "completed",
    turnId: 1,
    presentation: { type: "usage", costUsd: 0.42 },
  });
}

const LIMIT = "You have used all of today's plates · resets 8pm";
const LIMIT_REASON = "This worker's account reached its usage limit. Oga waits for the usage to reset, then runs the task again.";

const retry = (id: number, attempt: number) =>
  row(id, "provider_retry", "Provider error, retrying", {
    actionId: "model-response-recovery",
    detail: `attempt ${attempt} of 2 · ${LIMIT}`,
    rawText: JSON.stringify({ attempt, error: `the agent answered session/prompt with an error: Internal error: ${LIMIT}` }),
    turnId: 1,
  });

const outOfUsage = (id: number) =>
  row(id, "failed", "Task failed", {
    kind: "error",
    phase: "failed",
    detail: LIMIT_REASON,
    rawText: JSON.stringify({ completion: { blocked: true, code: "rate_limit", reason: LIMIT_REASON }, error: LIMIT_REASON }),
    turnId: 1,
  });

const WAIT_NOTE = "Waiting for usage to reset · reset time unknown · next try 14:34";

const usageWait = (id: number) =>
  row(id, "hold_armed", "Usage limit reached", {
    detail: WAIT_NOTE,
    rawText: JSON.stringify({ note: WAIT_NOTE, wait: "rate_limit", resumesAt: at(9_000) }),
  });

/** A run whose provider says the same limit on each try, before the task fails on it. */
const limitedRun = [
  started(1),
  command(2, "ls recipes"),
  says(3, LIMIT),
  retry(4, 1),
  says(5, LIMIT),
  retry(6, 2),
  says(7, LIMIT),
  outOfUsage(8),
];

function show(taskRow: Task, events: TaskEventView[]): TranscriptItem[] {
  const items = buildTranscript(taskRow, events);
  render(<Transcript items={items} />);
  return items;
}

const pageText = () => document.body.textContent ?? "";
const timesShown = (text: string) => pageText().split(text).length - 1;
const headers = () => [...document.querySelectorAll(".transcript-work-toggle")].map((button) => button.textContent ?? "");

function toggleWork(): void {
  const header = document.querySelector(".transcript-work-toggle");
  if (header === null) throw new Error("expected a work header");
  fireEvent.click(header);
}

function openEveryGroup(): void {
  document.querySelectorAll('.transcript-call-group-toggle[aria-expanded="false"]').forEach((toggle) => fireEvent.click(toggle));
}

afterEach(() => {
  cleanup();
  setSystemTime();
});

describe("tool calls and everything else", () => {
  const refused = row(5, "permission_answered", "Command refused", {
    kind: "error",
    phase: "failed",
    detail: "rm -rf pantry",
    turnId: 1,
  });
  const run = [
    started(1),
    command(2, "make soup"),
    command(3, "make bread", { phase: "failed" }),
    command(4, "make tea"),
    refused,
    retry(6, 1),
    completed(9),
  ];

  it("counts the calls that failed and gives a refusal its own line", () => {
    show(task({ state: "completed", output: "Done." }), run);

    expect(screen.getByRole("button", { name: "Ran 3 commands, 1 failed" }).getAttribute("aria-expanded")).toBe("false");
    expect(screen.getByText("Command refused · rm -rf pantry")).toBeTruthy();
  });

  it("does not count a refusal or a retry as a tool in the closed header", () => {
    show(task({ state: "completed", output: "Done." }), run);
    toggleWork();

    expect(headers()[0]).toEndWith("ran 3 commands, 1 failed");
  });

  it("puts lines that follow each other in one section", () => {
    show(task({ state: "completed", output: "Done." }), run);

    expect(screen.getAllByRole("region", { name: "What the worker did" })).toHaveLength(1);
  });
});

describe("a run that ran out of usage", () => {
  it("reads as one line that says what it waits for, not as a failure", () => {
    show(task({ state: "pending", error: LIMIT_REASON }), [...limitedRun, usageWait(9)]);

    expect(screen.getByText(`Usage limit reached · ${WAIT_NOTE}`)).toBeTruthy();
    expect(pageText()).not.toMatch(/failed|retrying/i);
    expect(timesShown(LIMIT)).toBe(0);
  });

  it("still does not read as a failure once the task has gone on", () => {
    const attempts: TaskAttempt[] = [{
      output: "",
      error: LIMIT_REASON,
      completion: { blocked: true, code: "rate_limit", reason: LIMIT_REASON },
      endedAt: at(20),
    }];
    show(task({ state: "completed", output: "The menu is ready.", attempts }), [
      ...limitedRun,
      usageWait(9),
      row(20, "resumed", "Resumed", { detail: "Started without waiting any longer" }),
      started(21, 2),
      command(22, "make soup", { turnId: 2 }),
      completed(23, 2),
    ]);

    expect(pageText()).not.toMatch(/failed/i);
    expect(screen.getByText("The menu is ready.")).toBeTruthy();
  });

  it("says the task failed when no wait follows, with the provider's words once", () => {
    show(task({ state: "failed", error: LIMIT_REASON }), limitedRun);

    expect(screen.getByText(`Task failed · ${LIMIT_REASON}`)).toBeTruthy();
    expect(screen.getAllByText(LIMIT)).toHaveLength(1);
  });

  it("keeps the worker's last words in the feed, since they were not its answer", () => {
    const events = [started(1), says(2, "Soup first, then bread."), retry(3, 1), outOfUsage(4), usageWait(5)];
    show(task({ state: "pending", error: LIMIT_REASON }), events);

    expect(screen.getAllByText("Soup first, then bread.")).toHaveLength(1);
    expect(document.querySelector(".transcript-work-body")?.textContent).toContain("Soup first, then bread.");
  });

  it("closes the waiting run's activity when the next run starts", () => {
    const cache = new WorkSegmentCache();
    const events = [...limitedRun, usageWait(9)];
    buildTranscript(task({ state: "pending", error: LIMIT_REASON }), events, cache);
    const items = buildTranscript(task(), [...events, started(10, 2), command(11, "make soup", { turnId: 2 })], cache);

    const open = items.flatMap((item) => (item.type === "work" ? [item.segment.startsExpanded] : []));
    expect(open).toEqual([false, true]);
  });
});

describe("a task that was cancelled", () => {
  const reason = "cancelled by caller";
  const cancelledRun = [
    started(1),
    command(2, "make soup"),
    says(3, "The soup is on."),
    row(4, "cancelled", "Task cancelled", { kind: "error", phase: "failed", detail: reason, turnId: 1 }),
  ];

  it("says so once and never that it failed, also after it goes on", () => {
    show(task({ state: "cancelled", error: reason }), cancelledRun);
    expect(screen.getByText(`Task cancelled · ${reason}`).closest("article")?.textContent).not.toContain("failed");
    expect(screen.getAllByText("The soup is on.")).toHaveLength(1);
    expect(pageText()).not.toContain("The task failed");
    cleanup();

    const attempts: TaskAttempt[] = [{
      output: "", error: reason, completion: { blocked: true, code: "cancelled", reason }, endedAt: at(20),
    }];
    show(task({ attempts }), [...cancelledRun, row(20, "resumed", "Resumed"), started(21, 2), command(22, "make bread", { turnId: 2 })]);
    expect(pageText()).not.toContain("The task failed");
  });

  it("still shows why a task blocked by another one stopped, which is stored with the same code", () => {
    const blocked = "did not start: Buy the food ended failed";
    const completion = { blocked: true, code: "cancelled" as const, reason: blocked, dependencyBlocked: true };
    show(task({ attempts: [{ output: "", error: blocked, completion, endedAt: at(20) }] }), [
      row(2, "blocked", "Task blocked", { kind: "error", phase: "failed", detail: blocked }),
      row(20, "resumed", "Resumed"),
      started(21, 2),
    ]);
    expect(document.querySelector(".detail-response-error")?.textContent).toContain(blocked);
  });
});

describe("a run that Oga starts again by itself", () => {
  const restarted = "Stopped when Oga restarted.";
  const goesOn = [row(20, "resumed", "Resumed"), started(21, 2), command(22, "make bread", { turnId: 2 })];
  const interrupted = (payload: { attempt?: number }) =>
    row(4, "run_interrupted", "Run interrupted", { detail: restarted, rawText: JSON.stringify({ reason: restarted, ...payload }) });
  const afterAttempt = (error: string): Task =>
    task({ attempts: [{ output: "", error, completion: { blocked: true, code: "worker_error", reason: error }, endedAt: at(20) }] });
  const cooking = [started(1), command(2, "make soup"), says(3, "The soup is on.")];

  it("reads as a pause after an interruption, and keeps the worker's last words", () => {
    show(afterAttempt(restarted), [...cooking, interrupted({ attempt: 1 }), ...goesOn]);
    toggleWork();

    expect(pageText()).not.toContain("The task failed");
    expect(screen.getByText(`Run interrupted · ${restarted}`)).toBeTruthy();
    expect(screen.getAllByText("The soup is on.")).toHaveLength(1);
  });

  it("reads as stopped when the interruption counts no further try", () => {
    show(afterAttempt(restarted), [...cooking, interrupted({}), ...goesOn]);
    expect(screen.getByText("The task failed")).toBeTruthy();
  });

  it("reads as a pause when only the worker's session was lost", () => {
    const lost = "No conversation found with that session";
    show(afterAttempt(lost), [
      ...cooking,
      row(4, "failed", "Task failed", { kind: "error", phase: "failed", detail: lost, turnId: 1 }),
      row(5, "session_rejected", "Previous session unavailable", { detail: "claude could not reopen it; starting fresh" }),
      ...goesOn,
    ]);
    toggleWork();

    expect(pageText()).not.toMatch(/task failed/i);
    expect(screen.getByText("Previous session unavailable · claude could not reopen it; starting fresh")).toBeTruthy();
  });
});

describe("the run's closing line", () => {
  it("says the run is complete only when it completed", () => {
    const cancelled = row(4, "cancelled", "Task cancelled", { kind: "error", phase: "failed", turnId: 1 });
    show(task({ state: "cancelled" }), [started(1), command(2, "make soup"), runSummary(3), cancelled]);
    openEveryGroup();
    expect(pageText()).not.toContain("Run complete");
    expect(screen.getByText("This run · $0.42")).toBeTruthy();
    cleanup();

    show(task({ state: "completed", output: "Done." }), [started(1), command(2, "make soup"), runSummary(3), completed(4)]);
    expect(screen.getByText("Run complete · $0.42")).toBeTruthy();
  });
});

describe("the working clock", () => {
  const minutes = (count: number) => count * 60;

  it("counts on without new events and says when the last one came", async () => {
    setSystemTime(new Date(START + minutes(24) * 1_000));
    const events = [started(0), command(1, "make soup", { createdAt: at(minutes(20)) })];
    show(task(), events);
    expect(headers()).toEqual(["Working · 24 min · last update 4 min ago"]);

    setSystemTime(new Date(START + minutes(30) * 1_000));
    await waitFor(() => expect(headers()).toEqual(["Working · 30 min · last update 10 min ago"]), { timeout: 3_000 });
  });

  it("leaves the wait after a run out of how long it worked", () => {
    const released = row(400, "hold_released", "Continuing", {
      detail: "no longer waiting for usage to reset",
      createdAt: at(minutes(180)),
    });
    show(task({ state: "queued", error: LIMIT_REASON }), [
      started(0),
      command(1, "make soup"),
      { ...outOfUsage(300), createdAt: at(minutes(5)) },
      { ...usageWait(301), createdAt: at(minutes(5)) },
      released,
    ]);

    expect(headers()).toEqual(["Worked · 5 min"]);
  });
});

describe("reading the feed with a screen reader", () => {
  it("names a row by its content and says when it failed", () => {
    show(task({ state: "completed", output: "Done." }), [
      started(1),
      command(2, "make bread", { phase: "failed", rawText: JSON.stringify({ output: "no flour" }), presentation: { type: "command", command: "make bread", text: "make bread" } }),
      completed(3),
    ]);
    fireEvent.click(screen.getByRole("button", { name: "Ran a command, which failed" }));

    const name = screen.getByRole("button", { name: /make bread/ });
    expect(name.textContent).toEndWith("failed");
    expect(screen.getByRole("button", { name: /^Worked/ })).toBeTruthy();
  });
});

describe("an instruction sent while the worker works", () => {
  const steer = (id: number, text: string) => row(id, "steered", "Instruction sent", { detail: text });
  const cook = (id: number, phase: "started" | "completed") => command(id, "bake bread", { phase, actionId: "bake" });

  it("stays inside the work without interrupting it or ending the run", () => {
    const items = show(task(), [started(1), says(2, "Starting with bread."), cook(3, "started"), runSummary(4), steer(5, "Add olives"), cook(6, "completed")]);

    expect(items.map((item) => item.type)).toEqual(["bubble", "work"]);
    expect(screen.getByRole("button", { name: "Ran a command" })).toBeTruthy();
    expect(pageText()).not.toMatch(/interrupted|This run|Run complete/);
    expect(screen.getAllByText("Starting with bread.")).toHaveLength(1);
  });

  it("stays in view when the work is closed", () => {
    show(task(), [started(1), command(2, "make soup"), steer(3, "Add olives"), command(4, "make bread")]);
    toggleWork();

    expect(screen.queryByRole("button", { name: "Ran a command" })).toBeNull();
    expect(screen.getByText("Add olives")).toBeTruthy();
  });

  it("marks the reply that follows it as a response", () => {
    const items = show(task({ state: "completed", output: "Olives added." }), [
      started(1), command(2, "make soup"), steer(3, "Add olives"), command(4, "make bread"), completed(5),
    ]);

    const reply = items.at(-1);
    expect(reply?.type === "response" ? reply.block : undefined).toMatchObject({ text: "Olives added.", marker: "response" });
  });

  it("shows an instruction given with a refused permission once", () => {
    const text = "Use the small oven instead";
    const replied = row(3, "permission_replied", "You refused permission and said what to do instead", { detail: text });
    show(task(), [started(1), command(2, "make soup"), replied, steer(4, text), command(5, "make bread")]);

    expect(screen.getAllByText(text)).toHaveLength(1);
    expect(screen.getByText("You refused permission and said what to do instead")).toBeTruthy();
  });

  it("keeps a queued follow-up in the run, then shows it once where it starts", () => {
    const text = "Then plan dinner";
    const queued = row(3, "follow_up_queued", "Follow-up queued", { detail: text });
    const running = [started(1), command(2, "make soup"), queued, command(4, "make bread")];
    expect(show(task(), running).map((item) => item.type)).toEqual(["bubble", "work"]);
    expect(screen.getAllByText(text)).toHaveLength(1);
    cleanup();

    show(task(), [
      ...running,
      completed(5),
      row(6, "follow_up_started", "Follow-up started", { detail: text }),
      row(7, "resumed", "Resumed", { detail: text }),
      started(8, 2),
      command(9, "plan dinner", { turnId: 2 }),
    ]);
    expect(screen.getAllByText(text)).toHaveLength(1);
  });
});

describe("a follow-up Oga queued for a reason of its own", () => {
  it("shows only what the owner wrote, once", () => {
    const instruction = "Then plan dinner";
    const reason = "the worker is busy";
    show(task(), [
      started(1),
      command(2, "make soup"),
      row(3, "follow_up_queued", "Follow-up queued", { detail: `${instruction} · ${reason}`, rawText: JSON.stringify({ instruction, reason }) }),
      completed(5),
      row(6, "follow_up_started", "Follow-up started", { detail: instruction, rawText: JSON.stringify({ instruction }) }),
      row(7, "resumed", "Resumed", { detail: instruction, rawText: JSON.stringify({ instruction }) }),
      started(8, 2),
    ]);

    expect(timesShown(instruction)).toBe(1);
    expect(timesShown(reason)).toBe(0);
  });
});

describe("a subagent the run left open", () => {
  const launched = row(2, "agent.tool_call", "Subagent", {
    source: "codex",
    kind: "tool",
    phase: "completed",
    actionId: "launch",
    turnId: 1,
    subagents: [{ id: "soup", role: "launch", label: "Taste the soup" }],
  });
  const followUp = row(4, "follow_up_started", "Follow-up started", { detail: "Add a dessert", openSubagents: "unknown" });

  function subagentEnding(items: TranscriptItem[]): string | undefined {
    render(<Transcript items={items} />);
    const card = screen.getByText("Subagent · Taste the soup").closest(".trace-row-main");
    const words = card?.querySelector(".trace-result")?.textContent ?? undefined;
    cleanup();
    return words;
  }

  it("settles once the follow-up that says so arrives, though the feed shows that one as a message", () => {
    const cache = new WorkSegmentCache();
    const events = [started(1), launched, command(3, "ls soup")];
    buildTranscript(task(), events, cache);
    const items = buildTranscript(task(), [...events, followUp, started(5, 2)], cache)
      .map((item) => (item.type === "work" ? { ...item, segment: { ...item.segment, startsExpanded: true } } : item));

    expect(subagentEnding(items)).toBe("No report");
  });
});

describe("an edit of several files", () => {
  it("counts and names every file it changed", () => {
    const patch = (removed: string, added: string) => `@@ -1,1 +1,1 @@\n-${removed}\n+${added}\n`;
    const edit = row(2, "agent.tool_call_update", "Edit files", {
      source: "opencode-2",
      kind: "file",
      phase: "completed",
      verb: "Edited",
      target: "2 files · soup.md, cake.md",
      actionId: "edit",
      turnId: 1,
      presentation: { type: "file", change: "+2 −2" },
      rawText: JSON.stringify({
        files: [
          { path: "/kitchen/menu/soup.md", patch: patch("leek", "pea") },
          { path: "/kitchen/menu/cake.md", patch: patch("plum", "fig") },
        ],
      }),
    });
    render(<Transcript items={buildTranscript(task(), [started(1), edit])} />);
    fireEvent.click(screen.getByRole("button", { name: "Edited 2 files" }));
    fireEvent.click(screen.getByText("2 files · soup.md, cake.md"));

    expect(screen.getByText("menu/soup.md")).toBeDefined();
    expect(screen.getByText("menu/cake.md")).toBeDefined();
  });
});
