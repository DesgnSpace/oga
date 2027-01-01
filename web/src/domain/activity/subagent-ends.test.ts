// What a reader learns about each subagent: how it ended, what it said, and
// which words were its own rather than the worker's.

import { describe, expect, it } from "bun:test";
import type { SubagentLink, TaskEventView } from "@/bridge/types";
import { subagentIndicatorState, TraceRowBuilder, type TraceRow } from "@/domain/trace";
import { type ActivityComposition, ActivityStory, runningSubagents } from "./index";

function row(id: number, extra: Partial<TaskEventView>): TaskEventView {
  return {
    id,
    taskId: "garden",
    source: "opencode-2",
    type: "agent.tool_call",
    kind: "tool",
    phase: "completed",
    title: "Row",
    createdAt: new Date(Date.parse("2026-10-18T10:00:00Z") + id * 1_000).toISOString(),
    turnId: 1,
    ...extra,
  };
}

const launch = (id: number, session: string, link: Partial<SubagentLink> = {}, extra: Partial<TaskEventView> = {}) =>
  row(id, {
    title: "Subagent",
    actionId: `launch-${id}`,
    subagents: [{ id: session, role: "launch", label: `Plant ${session}`, ...link }],
    ...extra,
  });

const member = (session: string, link: Partial<SubagentLink> = {}): SubagentLink[] => [
  { id: session, role: "member", ...link },
];

/** One whole message a subagent sent. */
const message = (id: number, session: string, text: string) =>
  chunk(id, text, { subagents: member(session, { report: text }) });

const chunk = (id: number, text: string, extra: Partial<TaskEventView> = {}) =>
  row(id, {
    type: "agent.agent_message_chunk",
    kind: "message",
    phase: "info",
    title: "Agent message",
    detail: text,
    ...extra,
  });

const thought = (id: number, text: string, extra: Partial<TaskEventView> = {}) =>
  chunk(id, text, { type: "agent.agent_thought_chunk", kind: "reasoning", title: "Thinking", ...extra });

const command = (id: number, line: string, session?: string) =>
  row(id, {
    kind: "command",
    title: "Run command",
    detail: line,
    actionId: `call-${id}`,
    subagents: session === undefined ? undefined : member(session),
  });

const runEnded = (id: number, openSubagents?: TaskEventView["openSubagents"], type = "completed") =>
  row(id, { source: "broker", type, kind: "lifecycle", phase: "info", title: "Task completed", openSubagents });

function flat(rows: TraceRow[]): TraceRow[] {
  return rows.flatMap((entry) => [entry, ...flat(entry.children)]);
}

function rowsOf(composition: ActivityComposition, live = false): TraceRow[] {
  return TraceRowBuilder.rows(composition.blocks, "/garden", live);
}

function cards(events: TaskEventView[], settled = true): TraceRow[] {
  return flat(rowsOf(ActivityStory.composeWithState(events, settled), !settled)).filter((entry) =>
    entry.nodeId?.startsWith("subagent:"),
  );
}

const reportOf = (card: TraceRow | undefined) =>
  card?.expansion?.type === "report" ? card.expansion.text : undefined;

describe("how a subagent ended", () => {
  it("does not call one failed or stopped when nobody said how it ended", () => {
    const [card] = cards([launch(1, "beans"), command(2, "ls beans", "beans"), runEnded(3, "unknown")]);

    expect(card?.state).toBe("unknown");
    expect(card?.ending).toBe("No report");
    expect(subagentIndicatorState(card!.state)).not.toBe("failed");
  });

  it("does not mark one as failed because its run was stopped", () => {
    const [card] = cards([launch(1, "beans"), runEnded(2, "interrupted", "cancelled")]);

    expect(card?.state).toBe("interrupted");
    expect(subagentIndicatorState(card!.state)).not.toBe("failed");
  });

  it("shows why one failed on its closed row", () => {
    const reason = "The model is not available";
    const [card] = cards([launch(1, "beans", { end: "failed", reason }, { phase: "failed" }), runEnded(2, "unknown")]);

    expect(card?.state).toBe("failed");
    expect(card?.ending).toBe(reason);
  });

  it("goes by the first row that speaks for all of them, hidden ones included, but not over one's own end", () => {
    const counted = row(4, { minor: true, kind: "lifecycle", openSubagents: "done" });
    const states = cards([
      launch(1, "beans"),
      launch(2, "peas", { end: "failed" }),
      counted,
      launch(5, "corn"),
      runEnded(6, "unknown"),
    ]).map((card) => card.state);

    expect(states).toEqual(["done", "failed", "unknown"]);
  });

  it("keeps one running when a wait for several comes back without it", () => {
    const wait = row(3, {
      title: "Wait for subagents",
      actionId: "wait",
      subagents: [
        { id: "beans", role: "report", report: "Ten rows.", end: "done" },
        { id: "peas", role: "report" },
      ],
    });
    const running = runningSubagents(ActivityStory.composeWithState([launch(1, "beans"), launch(2, "peas"), wait], false));

    expect(running.map((subagent) => subagent.label)).toEqual(["Plant peas"]);
  });
});

describe("what a subagent reported", () => {
  const talk = [launch(1, "beans"), message(2, "beans", "Reading the seed list."), message(3, "beans", "Ten rows fit.")];

  it("is its last message when its launch carries no report, told once", () => {
    const [card] = cards([...talk, runEnded(4, "unknown")]);

    expect(reportOf(card)).toBe("Ten rows fit.");
    expect(card?.ending).toBeUndefined();
    expect(card?.children.map((child) => child.target)).toEqual(["Reading the seed list."]);
  });

  it("is not taken from a message while the subagent still works", () => {
    const [card] = cards(talk, false);

    expect(card?.state).toBe("running");
    expect(reportOf(card)).toBeUndefined();
    expect(card?.children).toHaveLength(2);
  });

  it("goes to the nearest launch above when the same session is launched again", () => {
    const again = cards([
      launch(1, "beans", { end: "done", report: "Ten rows." }),
      command(2, "ls beans", "beans"),
      chunk(3, "Now the trellis."),
      launch(4, "beans", { end: "done", report: "Trellis is up." }),
      command(5, "ls trellis", "beans"),
      runEnded(6),
    ]);

    expect(again.map((card) => card.children.map((child) => child.target))).toEqual([["ls beans"], ["ls trellis"]]);
    expect(again.map(reportOf)).toEqual(["Ten rows.", "Trellis is up."]);
    expect(new Set(again.map((card) => card.nodeId)).size).toBe(2);
  });
});

describe("whose words they are", () => {
  it("joins the worker's text around a subagent's, never with it", () => {
    const rows = rowsOf(
      ActivityStory.composeWithState(
        [
          launch(1, "beans"),
          chunk(2, "The bed is ready for"),
          chunk(3, "Digging the", { subagents: member("beans") }),
          chunk(4, " planting."),
          chunk(5, " first row.", { subagents: member("beans") }),
          command(6, "water bed"),
        ],
        false,
      ),
      true,
    );
    const said = flat(rows).filter((entry) => entry.style === "message").map((entry) => entry.target);

    expect(said.sort()).toEqual(["Digging the first row.", "The bed is ready for planting."]);
  });

  it("keeps a subagent's thinking apart from the worker's", () => {
    const [card, ...rest] = flat(
      rowsOf(
        ActivityStory.composeWithState(
          [
            launch(1, "beans"),
            thought(2, "Wait for the beans."),
            thought(3, "Count the seeds.", { subagents: member("beans") }),
          ],
          false,
        ),
        true,
      ),
    );
    const read = (entry: TraceRow | undefined) => (entry?.expansion?.type === "thinking" ? entry.expansion.text : undefined);

    expect(card?.children.map(read)).toEqual(["Count the seeds."]);
    expect(rest.map(read)).toContain("Wait for the beans.");
  });

  it("names the turn and closes it with the worker's own words", () => {
    const events = [
      launch(1, "beans", { end: "done", report: "Ten rows." }),
      message(2, "beans", "Reading the seed list."),
      chunk(3, "Planting the beds."),
      command(4, "plant"),
      chunk(5, "Both beds are planted."),
      message(6, "beans", "One more look at the soil."),
      command(7, "ls soil", "beans"),
      runEnded(8),
    ];
    const composition = ActivityStory.composeWithState(events, true);
    const [turn] = composition.blocks.flatMap((block) => (block.type === "turn" ? [block.turn] : []));

    expect(turn?.title).toBe("Planting the beds.");
    expect(ActivityStory.responseEvent(events)?.id).toBe(5);
    // The closing answer is shown under the work, so the work leaves it out.
    expect(flat(rowsOf(composition)).map((entry) => entry.target)).not.toContain("Both beds are planted.");
  });

  it("does not pass off a subagent's message as the worker's when its launch is not loaded", () => {
    const [loose] = rowsOf(
      ActivityStory.composeWithState([message(1, "beans", "Ten rows fit."), command(2, "water bed")], false),
      true,
    );

    expect(loose?.style).not.toBe("message");
    expect(loose?.target).toBe("Subagent");
    expect(reportOf(loose)).toBe("Ten rows fit.");
  });
});
