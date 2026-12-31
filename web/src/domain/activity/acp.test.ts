// Rows a worker streams itself, as the activity story reads them.

import { describe, expect, it } from "bun:test";
import type { TaskEventView } from "@/bridge/types";
import { ActivityStory, compositionCalls, normalizeAntigravityEvents, withoutDuplicateHookCalls } from "./index";
import { TraceVisibility, expansionFromEvent, withoutThinking, type TraceRow } from "@/domain/trace";

/** The settled row of every call a composition holds, in the order they opened. */
function callRows(events: TaskEventView[]): TaskEventView[] {
  return compositionCalls(ActivityStory.compose(events).blocks).map((call) => call.event);
}

function agentCall(id: number, callId: string, complete: boolean, turnId = 1): TaskEventView {
  return {
    id,
    taskId: "task",
    source: "claude",
    type: complete ? "agent.tool_call_update" : "agent.tool_call",
    kind: "file",
    phase: complete ? "completed" : "started",
    title: "Edit file",
    detail: "src/main.rs",
    verb: "Edited",
    target: "src/main.rs",
    presentation: { type: "file", path: "src/main.rs" },
    createdAt: `2026-09-17T10:00:0${id}Z`,
    turnId,
    actionId: callId,
    sourceId: callId,
    complete,
  };
}

/** A command call that opens unnamed and is titled only by its update. */
function commandCall(id: number, callId: string, named: boolean, complete: boolean): TaskEventView {
  const command = "bun -e 'console.log(1)'";
  return {
    id,
    taskId: "task",
    source: "claude",
    type: complete ? "agent.tool_call_update" : "agent.tool_call",
    kind: "command",
    phase: complete ? "completed" : "started",
    title: "Run command",
    verb: complete ? "Ran" : "Running",
    target: named ? command : undefined,
    result: complete ? '{"id":1,"result":{"value":"output"}}' : undefined,
    presentation: named
      ? { type: "command", text: command, command }
      : { type: "command" },
    createdAt: `2026-09-17T10:00:0${id}Z`,
    turnId: 1,
    actionId: callId,
    sourceId: callId,
    complete,
  };
}

/** An attempt at a failing model provider, as the events crate maps one. */
function recoveryRow(id: number, title: string, detail: string, phase: "info" | "failed"): TaskEventView {
  return {
    id,
    taskId: "task",
    source: "claude",
    type: "agent.session_info_update",
    kind: "lifecycle",
    phase,
    title,
    detail,
    createdAt: `2026-09-17T10:00:0${id}Z`,
    turnId: 1,
    actionId: "model-response-recovery",
    sourceId: "model-response-recovery",
  };
}

function callEnded(id: number, callId: string, outcome: string, turnId = 1): TaskEventView {
  return {
    id,
    taskId: "task",
    source: "claude",
    type: "agent.tool_call_update",
    kind: "tool",
    phase: "completed",
    title: "Run command",
    verb: "Ran",
    result: outcome,
    presentation: { type: "tool", outcome },
    createdAt: `2026-09-17T10:00:0${id}Z`,
    turnId,
    actionId: callId,
    sourceId: callId,
    complete: true,
  };
}

function runningCall(id: number, callId: string, turnId = 1): TaskEventView {
  return {
    id,
    taskId: "task",
    source: "claude",
    type: "agent.tool_call",
    kind: "command",
    phase: "started",
    title: "Run command",
    detail: "cargo test",
    verb: "Running",
    target: "cargo test",
    presentation: { type: "command", command: "cargo test", text: "cargo test" },
    createdAt: `2026-09-17T10:00:0${id}Z`,
    turnId,
    actionId: callId,
    sourceId: callId,
    complete: false,
  };
}

function hookCall(id: number, callId: string, turnId = 1): TaskEventView {
  return {
    id,
    taskId: "task",
    source: "claude",
    type: "agent.hook",
    kind: "file",
    phase: "completed",
    title: "Edit file",
    detail: "src/main.rs",
    verb: "Edited",
    target: "src/main.rs",
    presentation: { type: "file", path: "src/main.rs" },
    createdAt: `2026-09-17T10:00:0${id}Z`,
    turnId,
    actionId: callId,
    sourceId: callId,
    complete: true,
  };
}

function sessionStartHook(id: number, turnId = 1): TaskEventView {
  return {
    id,
    taskId: "task",
    source: "claude",
    type: "agent.hook",
    kind: "lifecycle",
    phase: "info",
    title: "SessionStart",
    detail: "startup",
    createdAt: `2026-09-17T10:00:0${id}Z`,
    turnId,
  };
}

describe("a turn the worker narrates itself", () => {
  it("keeps one row per call instead of the hook copy beside it", () => {
    const events = [agentCall(1, "call_1", false), hookCall(2, "toolu_1"), agentCall(3, "call_1", true)];

    const kept = withoutDuplicateHookCalls(events);

    expect(kept.map((event) => event.id)).toEqual([1, 3]);
  });

  it("keeps the hooks that are not about a call", () => {
    const events = [sessionStartHook(1), agentCall(2, "call_1", true)];

    expect(withoutDuplicateHookCalls(events).map((event) => event.id)).toEqual([1, 2]);
  });

  it("leaves a command-line turn's hooks alone", () => {
    const events = [sessionStartHook(1), hookCall(2, "toolu_1")];

    expect(withoutDuplicateHookCalls(events)).toEqual(events);
  });

  it("drops a hook posted without a turn when the worker reported that same call", () => {
    const events = [
      agentCall(1, "toolu_1", false, 4),
      { ...hookCall(2, "toolu_1"), turnId: undefined },
      { ...hookCall(3, "toolu_9"), turnId: undefined },
      agentCall(4, "toolu_1", true, 4),
    ];

    expect(withoutDuplicateHookCalls(events).map((event) => event.id)).toEqual([1, 3, 4]);
  });

  it("keeps a hook posted without a turn when only another turn has its call id", () => {
    const events = [agentCall(1, "toolu_1", true, 4), { ...hookCall(2, "toolu_2"), turnId: undefined }, agentCall(3, "toolu_2", true, 5)];

    expect(withoutDuplicateHookCalls(events).map((event) => event.id)).toEqual([1, 2, 3]);
  });

  it("only drops hooks from the turns the worker narrated", () => {
    const events = [hookCall(1, "toolu_1", 1), agentCall(2, "call_1", true, 2), hookCall(3, "toolu_2", 2)];

    expect(withoutDuplicateHookCalls(events).map((event) => event.id)).toEqual([1, 2]);
  });

  it("keeps a provider failing over and over on one row that counts the attempts", () => {
    const rows = callRows([
      recoveryRow(1, "Provider unavailable", "Provider unavailable · retrying, attempt 1 of 3", "info"),
      recoveryRow(2, "Provider unavailable", "Provider unavailable · retrying, attempt 2 of 3", "info"),
      recoveryRow(3, "Provider unavailable", "Provider unavailable · retrying, attempt 3 of 3", "info"),
      recoveryRow(4, "Rate limited", "Rate limited · stopped after 3 attempts", "failed"),
    ]);

    expect(rows).toHaveLength(1);
    expect(rows[0]?.detail).toBe("Rate limited · stopped after 3 attempts");
    expect(rows[0]?.phase).toBe("failed");
  });

  it("settles an open call into one row when its update arrives", () => {
    const rows = callRows([agentCall(1, "call_1", false), agentCall(2, "call_1", true)]);

    expect(rows.map((event) => event.phase)).toEqual(["completed"]);
  });

  it("folds a replayed call back into the row it already has", () => {
    const replayed = { ...agentCall(3, "call_1", true), id: 3 };
    expect(callRows([agentCall(1, "call_1", false), agentCall(2, "call_1", true), replayed])).toHaveLength(1);
  });
  it("patches a settled call from an update that names nothing of its own", () => {
    // A page boundary separates an update from its opening row, so it arrives
    // carrying only its own content and no status to settle on.
    const partial: TaskEventView = {
      ...agentCall(3, "call_1", false),
      type: "agent.tool_call_update",
      title: "Activity",
      verb: "Using",
      kind: "tool",
      detail: undefined,
      target: undefined,
      presentation: { type: "tool" },
      rawText: JSON.stringify({ sessionUpdate: "tool_call_update", toolCallId: "call_1", rawOutput: "done" }),
    };
    const events = callRows([agentCall(1, "call_1", false), agentCall(2, "call_1", true), partial]);

    expect(events).toHaveLength(1);
    expect(events[0]?.title).toBe("Edit file");
    expect(events[0]?.presentation?.path).toBe("src/main.rs");
    expect(events[0]?.phase).toBe("completed");
    expect(events[0]?.complete).toBe(true);
  });

  it("keeps the diff an edit streamed once a status-only update closes it", () => {
    // Claude sends an edit's diff in a middle update and closes the call with
    // an update that carries nothing but its status.
    const diff = {
      sessionUpdate: "tool_call_update",
      toolCallId: "call_1",
      content: [{ type: "diff", path: "src/main.rs", oldText: "a\n", newText: "b\n" }],
    };
    const streamed: TaskEventView = {
      ...agentCall(2, "call_1", false),
      type: "agent.tool_call_update",
      presentation: { type: "file", path: "src/main.rs", change: "+1 -1" },
      rawText: JSON.stringify(diff),
    };
    const closed: TaskEventView = {
      ...agentCall(3, "call_1", true),
      rawText: JSON.stringify({ sessionUpdate: "tool_call_update", toolCallId: "call_1", status: "completed" }),
    };
    const [row] = callRows([agentCall(1, "call_1", false), streamed, closed]);

    expect(row?.phase).toBe("completed");
    expect(row?.rawText).toBe(JSON.stringify(diff));
    expect(row?.presentation?.change).toBe("+1 -1");
  });

  it("settles a call that reported only how it ended, keeping its subject", () => {
    const events = callRows([runningCall(1, "call_2"), callEnded(2, "call_2", "2 tests passed")]);

    expect(events).toHaveLength(1);
    expect(events[0]?.phase).toBe("completed");
    expect(events[0]?.complete).toBe(true);
    expect(events[0]?.verb).toBe("Ran");
    expect(events[0]?.presentation?.command).toBe("cargo test");
    expect(events[0]?.presentation?.outcome).toBe("2 tests passed");
  });
});

describe("a run that tidies up after it speaks", () => {
  function row(id: number, overrides: Partial<TaskEventView>): TaskEventView {
    return {
      id,
      taskId: "task",
      source: "claude",
      type: "agent.agent_message_chunk",
      kind: "message",
      phase: "info",
      title: "Agent message",
      createdAt: `2026-09-17T15:28:${String(id).padStart(2, "0")}Z`,
      turnId: 1,
      ...overrides,
    };
  }

  const answer = row(10, { detail: "## TL;DR\n- The probe file is written." });
  const context = row(11, {
    type: "agent.usage_update",
    kind: "usage",
    title: "Context",
    presentation: { type: "usage", tokensIn: 39_344, total: 1_000_000 },
    minor: true,
  });
  const done = row(14, { type: "completed", source: "broker", kind: "lifecycle", phase: "completed", title: "Task completed" });

  function answerStaysInTheTrace(events: TaskEventView[]): boolean {
    return ActivityStory.composeWithState(events, true, undefined, true).blocks.some(
      (block) =>
        block.type === "turn" &&
        block.turn.segments.some((segment) =>
          segment.nodes.some((node) => node.type === "message" && node.event.id === answer.id),
        ),
    );
  }

  it("shows the closing answer once, whatever bookkeeping follows it", () => {
    const stderr = row(13, {
      type: "worker_stderr",
      source: "broker",
      kind: "lifecycle",
      phase: "started",
      title: "Worker stderr",
      detail: "[session/create] phase=validate-cwd",
    });

    expect(answerStaysInTheTrace([answer, context, done])).toBe(false);
    expect(answerStaysInTheTrace([answer, context, stderr, done])).toBe(false);
  });

  it("keeps the answer in place when the run failed after saying it", () => {
    const failure = row(13, { type: "agent.error", kind: "error", phase: "failed", title: "Error", detail: "the agent stopped" });

    expect(answerStaysInTheTrace([answer, context, failure, done])).toBe(true);
  });
});

describe("recorded runs", () => {
  async function recorded(name: string): Promise<TaskEventView[]> {
    // SAFETY: the fixture is rows the broker's own presenter wrote for these runs, keyed by run.
    const runs = (await Bun.file(new URL("./fixtures/probe-rows.json", import.meta.url)).json()) as Record<string, TaskEventView[]>;
    return runs[name];
  }

  const workRows = callRows;

  it("keeps an OpenCode read naming its file after an update that leaves the kind out", async () => {
    const calls = workRows(await recorded("opencodeAcpRead")).filter((event) => event.actionId !== undefined);

    expect(calls).toHaveLength(1);
    expect(calls[0]?.title).toBe("Read file");
    expect(calls[0]?.presentation?.path).toBe("/repo/rust/Cargo.toml");
    expect(calls[0]?.phase).toBe("completed");
    expect(calls[0]?.presentation?.outcome).toStartWith("[workspace]");
  });

  it("keeps an Antigravity read naming its file when it ends with only a status", async () => {
    const calls = workRows(await recorded("antigravityAcpRead")).filter((event) => event.actionId === "call_860659");

    expect(calls).toHaveLength(1);
    expect(calls[0]?.title).toBe("Read file");
    expect(calls[0]?.verb).toBe("Read");
    expect(calls[0]?.presentation?.path).toBe("/repo/rust/Cargo.toml");
    expect(calls[0]?.phase).toBe("completed");
  });

  it("reads an Antigravity response streamed in pieces as one answer", async () => {
    const events = await recorded("antigravityCliResponse");
    const messages = normalizeAntigravityEvents(events).filter((event) => event.kind === "message");

    expect(messages).toHaveLength(1);
    expect(messages[0]?.complete).toBe(true);
    expect(ActivityStory.responseEvent(events)?.presentation?.text).toBe(
      "- PROBE_OK\n- First nonempty line: [workspace]\n- Workspace members: 2\n- Tool used: view_file\n",
    );
  });

  it("shows a Claude call once when its transcript repeats a start its hooks already ended", async () => {
    const calls = workRows(await recorded("claudeCliHooksThenTranscript")).filter(
      (event) => event.actionId === "toolu_01LcGnWSJx4ZXjmkM4QGSVmn",
    );

    expect(calls.map((event) => event.phase)).toEqual(["completed"]);
  });
});

/**
 * Whole runs as the daemon served them, captured with
 * `bun scripts/dump-task-events.ts <task id> <fixture name>`.
 */
describe("whole runs, as the daemon served them", () => {
  async function run(name: string): Promise<TaskEventView[]> {
    // SAFETY: the fixture is this task's own `TaskEventView[]`, written by the script above.
    return (await Bun.file(new URL(`./fixtures/${name}.json`, import.meta.url)).json()) as TaskEventView[];
  }

  function storyRows(events: TaskEventView[]): TraceRow[] {
    const composition = ActivityStory.composeWithState(events, true, undefined, true);
    return TraceVisibility.interleavedRows(composition, "/Users/malico/desgn/oga", false).filter(
      (row) => !row.isTechnical,
    );
  }

  it("reads an Antigravity probe as the three calls it made and nothing else", async () => {
    const events = await run("antigravity-acp-probe");
    const composition = ActivityStory.composeWithState(events, true, undefined, true);
    const calls = compositionCalls(composition.blocks);

    // Both edits carry the same file and the same title; only their call ids
    // tell them apart, and a reader has to see both.
    expect(calls.map((call) => call.event.title)).toEqual(["Edit file", "Edit file", "Read file"]);
    expect(new Set(calls.map((call) => call.actionId)).size).toBe(3);

    // The worker's log and the broker's own bookkeeping are not the story.
    const bookkeeping = ["worker_stderr", "created", "started", "worker_spawned", "session_captured", "completed"];
    expect(composition.technical.map((event) => event.type).sort()).toEqual([...bookkeeping].sort());
    expect(storyRows(events).flatMap((row) => (row.event ? [row.event.type] : []))).not.toContain("worker_stderr");
  });

  it("reads every command in a resumed Claude run as one call under its final name", async () => {
    const events = await run("claude-acp-resumed");
    const calls = compositionCalls(ActivityStory.composeWithState(events, true, undefined, true).blocks);
    const commands = calls.filter((call) => call.event.kind === "command");
    const streamed = new Set(
      events.filter((event) => event.kind === "command" && event.actionId !== undefined).map((event) => event.actionId),
    );

    expect(commands.length).toBe(streamed.size);
    // Every one of them opened as "Terminal" and was renamed to the command it
    // ran; a call that reached an end keeps the name it ended with.
    expect(commands.every((call) => call.event.title === "Run command")).toBe(true);
    expect(commands.filter((call) => call.event.target === "Terminal").map((call) => call.status)).toEqual([
      "interrupted",
    ]);
  });

  it("keeps a finished command's output on the call it settles", async () => {
    const events = await run("claude-acp-resumed");
    const calls = compositionCalls(ActivityStory.composeWithState(events, true, undefined, true).blocks);
    const finished = calls.filter((call) => call.event.kind === "command" && call.status === "done");

    expect(finished.length).toBeGreaterThan(0);
    for (const call of finished) {
      const expansion = expansionFromEvent(call.event);
      expect(expansion?.type).toBe("command");
      expect(expansion?.type === "command" && expansion.output).toBeTruthy();
    }
  });
});

describe("a Command Code run", () => {
  async function rows(): Promise<TraceRow[]> {
    // SAFETY: the fixture is the Rust mapper's `TaskEventView[]` for a recorded run.
    const events = (await Bun.file(new URL("./fixtures/command-code.json", import.meta.url)).json()) as TaskEventView[];
    const composition = ActivityStory.composeWithState(events, true, undefined, true);
    return TraceVisibility.interleavedRows(composition, "/Users/malico/desgn/oga", false).filter(
      (row) => !row.isTechnical,
    );
  }

  it("reads its eighteen task calls as one list with every step done", async () => {
    const lists = (await rows()).filter((row) => row.event?.presentation?.type === "todo");

    expect(lists.length).toBe(1);
    expect(lists[0].target).toBe("7 steps");
    expect(lists[0].result).toBe("all done");
    const expansion = lists[0].expansion;
    expect(expansion?.type === "todo" && expansion.items.map((item) => item.status)).toEqual(
      Array(7).fill("completed"),
    );
  });

  it("reads a test run that printed its failure as failed, with the failing line", async () => {
    const all = await rows();
    const tests = all.filter((row) => row.target?.startsWith("cargo test -p oga-routing"));

    expect(tests.map((row) => row.state)).toEqual(["failed"]);
    expect(tests[0].result).toContain("test result: FAILED. 36 passed; 4 failed");
    const passing = all.filter((row) => row.target?.startsWith("cargo test -p oga-http"));
    expect(passing.map((row) => row.state)).toEqual(["done"]);
  });

  it("shows an edit's size once, not its path again", async () => {
    const edits = (await rows()).filter((row) => row.event?.title === "Edit file");

    expect(edits.length).toBeGreaterThan(0);
    for (const row of edits) expect(row.result ?? "").not.toContain("/");
  });

  it("opens an edit onto its diff, not the note that ended it", async () => {
    const edits = (await rows()).filter((row) => row.event?.title === "Edit file");

    expect(edits.length).toBeGreaterThan(0);
    expect(edits.map((row) => row.expansion?.type)).toEqual(edits.map(() => "changes"));
  });
});

describe("a Cursor run", () => {
  async function rows(): Promise<TraceRow[]> {
    // SAFETY: the fixture is the Rust mapper's `TaskEventView[]` for a recorded run.
    const events = (await Bun.file(new URL("./fixtures/cursor.json", import.meta.url)).json()) as TaskEventView[];
    const composition = ActivityStory.composeWithState(events, true, undefined, true);
    const flat = (row: TraceRow): TraceRow[] => [row, ...row.children.flatMap(flat)];
    return TraceVisibility.interleavedRows(composition, "/home/dev/desgn/oga", false)
      .flatMap(flat)
      .filter((row) => !row.isTechnical);
  }

  it("does not say a search found nothing when it reported a count", async () => {
    const search = (await rows()).find((row) => row.event?.title === "Search code");

    expect(search?.result).toBe("694+ matches");
    expect(JSON.stringify(search?.expansion ?? null)).not.toContain("No matches found");
  });

  it("shows a failed command's errors in its output", async () => {
    const failed = (await rows()).find((row) => row.event?.title === "Run command" && row.state === "failed");

    expect(failed?.expansion?.type).toBe("command");
    const output = failed?.expansion?.type === "command" ? failed.expansion.output : undefined;
    expect(output).toContain("error: route 5");
  });
});

describe("an agent call whose updates bring it in parts", () => {
  function part(id: number, over: Partial<TaskEventView>, payload: Record<string, unknown>): TaskEventView {
    return { ...agentCall(id, "call_1", over.phase !== "started"), result: undefined, ...over, rawText: JSON.stringify(payload) };
  }

  it("opens an Antigravity command onto the output its last update brought", () => {
    const shell = { kind: "command", title: "Run command", target: "ls menu", detail: "ls menu" } as const;
    const presentation = { type: "command", command: "ls menu", text: "ls menu" } as const;
    const [row] = callRows([
      part(1, { ...shell, presentation, phase: "started" }, { kind: "execute", rawInput: { CommandLine: "ls menu" } }),
      part(2, { ...shell, presentation, phase: "completed" }, {
        status: "completed",
        rawOutput: { commandLine: "ls menu", exitCode: 0, combinedOutput: "soups.md\nsalads.md\n" },
      }),
    ]);

    expect(expansionFromEvent(row)).toEqual({ type: "command", command: "ls menu", output: "soups.md\nsalads.md" });
  });

  it("names a call by the tool that arrives after a stand-in title", () => {
    const named = (title: string) => ({
      kind: "tool" as const,
      title,
      target: title,
      detail: title,
      presentation: { type: "tool" as const, text: title },
    });
    const [row] = callRows([
      part(1, { ...named("MCP: tool"), verb: "Using", phase: "started" }, { title: "MCP: tool", rawInput: {} }),
      part(2, { ...named("recipes: search"), verb: "Using", phase: "started", complete: false }, { title: "recipes: search" }),
      part(3, { ...named("recipes: search"), verb: "Used", phase: "completed" }, { status: "completed", rawOutput: { success: true } }),
    ]);

    expect(row.title).toBe("recipes: search");
    expect(row.target).toBe("recipes: search");
    expect(row.presentation?.text).toBe("recipes: search");
    expect(row.verb).toBe("Used");
  });
});

describe("a command named only by its update", () => {
  it("shows the command, not the output it printed", () => {
    const [row] = callRows([
      commandCall(1, "call_1", false, false),
      commandCall(2, "call_1", true, true),
    ]);

    expect(row.target).toBe("bun -e 'console.log(1)'");
    expect(row.presentation?.command).toBe("bun -e 'console.log(1)'");
    expect(row.verb).toBe("Ran");
    expect(row.result).toBe('{"id":1,"result":{"value":"output"}}');
  });
});

describe("a Claude shell call titled only \"Terminal\"", () => {
  const ran = "grep -v '^#' /tmp/bub.txt | grep -v '^$' | wc -l;";

  async function events(): Promise<TaskEventView[]> {
    // SAFETY: the fixture is the Rust mapper's `TaskEventView[]` for a recorded run.
    return (await Bun.file(new URL("./fixtures/claude-acp-terminal.json", import.meta.url)).json()) as TaskEventView[];
  }

  function rows(events: TaskEventView[]): TraceRow[] {
    const composition = ActivityStory.composeWithState(events, true, undefined, true);
    return TraceVisibility.interleavedRows(composition, "/home/dev/desgn/oga", false).filter((row) => !row.isTechnical);
  }

  function commandRow(all: TraceRow[], callId: string): TraceRow | undefined {
    return all.find((row) => row.event?.actionId === callId);
  }

  it("names the step by the command its update brought, on the header and the $ line", async () => {
    const row = commandRow(rows(await events()), "toolu_01AFbRDHENCmaTrS2E6qLP6u");

    expect(row?.verb).toBe("Ran");
    expect(row?.target).toStartWith(ran);
    expect(row?.expansion?.type).toBe("command");
    const command = row?.expansion?.type === "command" ? row.expansion.command : undefined;
    expect(command).toStartWith(ran);
    expect(command).toEndWith("/api/go.mod");
    // The completing update carries only the output, which never becomes the label.
    expect(row?.target).not.toContain("542");
  });

  it("falls back to the title while no command has arrived", async () => {
    const opened = (await events()).filter((event) => event.id === 1112634);
    const row = commandRow(rows(opened), "toolu_01AFbRDHENCmaTrS2E6qLP6u");

    expect(row?.target).toBe("Terminal");
    expect(row?.expansion?.type === "command" ? row.expansion.command : undefined).toBe("Terminal");
  });
});

// Rows the events crate made from real Claude calls, one of each kind. Claude
// opens every call with no input, then sends it in updates that do not repeat
// the call's kind.
describe("a Claude run while it works", () => {
  const read = "toolu_01HqQLrjjERFcRxb2a58ugj7";
  const search = "toolu_01FVDVjRpRD4UN6z2SEczLZB";
  const command = "toolu_01QPjfGKem9fxK4NcxTTKUTz";
  const edit = "toolu_01AnMUMdXTh6dLS7PZdi8QAJ";
  const write = "toolu_01QDXywP3vMkCHVUTyKQY3Tr";
  const launch = "toolu_01ECzHqAKwbzoRxHu14bJcZB";

  async function recorded(): Promise<TaskEventView[]> {
    // SAFETY: the fixture is `event_views` output, serialized from `TaskEventView`.
    return (await Bun.file(new URL("./fixtures/claude-acp-calls.json", import.meta.url)).json()) as TaskEventView[];
  }

  /** The panel's rows while the run is live, from the events so far. */
  function liveRows(events: TaskEventView[]): TraceRow[] {
    const composition = ActivityStory.composeWithState(events, false, undefined);
    return withoutThinking(TraceVisibility.interleavedRows(composition, "/repo", true).filter((row) => !row.isTechnical));
  }

  function summary(row: TraceRow | undefined) {
    return row && { title: row.event?.title, verb: row.verb, target: row.target, state: row.state, opens: row.expansion?.type };
  }

  it("names each call's target while the call is still running", async () => {
    const events = await recorded();
    const whileRunning = (callId: string) => {
      const own = events.filter((event) => event.actionId === callId && event.phase === "started");
      return summary(liveRows(own).find((row) => row.event?.actionId === callId));
    };

    expect(whileRunning(read)).toMatchObject({ title: "Read file", target: "src/page.go", state: "running" });
    expect(whileRunning(search)).toMatchObject({ target: "bun test timeout flag", state: "running" });
    expect(whileRunning(command)).toMatchObject({ title: "Run command", target: "rg -n 'viewportDevice' src/components | head", state: "running" });
    expect(whileRunning(edit)).toMatchObject({ title: "Edit file", target: "src/components/docs/LiveExample.astro", state: "running", opens: "changes" });
    expect(whileRunning(write)).toMatchObject({ title: "Edit file", target: "src/components/docs/CodeText.astro", state: "running", opens: "changes" });
  });

  it("keeps the target and opens onto a preview once the call ends", async () => {
    const rows = liveRows(await recorded());
    const ended = (callId: string) => summary(rows.find((row) => row.event?.actionId === callId));

    expect(ended(read)).toMatchObject({ verb: "Read", target: "src/page.go", state: "done", opens: "content" });
    expect(ended(search)).toMatchObject({ verb: "Searched", target: "bun test timeout flag", state: "done", opens: "content" });
    expect(ended(command)).toMatchObject({ verb: "Ran", state: "done", opens: "command" });
    expect(ended(edit)).toMatchObject({ target: "src/components/docs/LiveExample.astro", state: "done", opens: "changes" });
    expect(ended(write)).toMatchObject({ target: "src/components/docs/CodeText.astro", state: "done", opens: "changes" });
  });

  it("shows a background subagent as running, with its own calls under it", async () => {
    const row = liveRows(await recorded()).find((candidate) => candidate.nodeId === `subagent:${launch}`);

    expect(row).toMatchObject({ target: "Subagent · Review group A components", state: "running" });
    expect(row?.children.map((child) => child.verb)).toEqual(["Ran"]);
  });

  it("does not call a background subagent interrupted when its work all ended", async () => {
    const composition = ActivityStory.composeWithState(await recorded(), true, undefined);
    const row = TraceVisibility.interleavedRows(composition, "/repo", false)
      .find((candidate) => candidate.nodeId === `subagent:${launch}`);

    expect(row?.state).toBe("done");
  });
});
