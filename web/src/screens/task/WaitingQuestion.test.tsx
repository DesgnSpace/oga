import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { resetFeedsForTests } from "@/bridge/events";
import { setTransport } from "@/bridge/transport";
import type { Task, TaskEventView } from "@/bridge/types";
import { TaskDetail } from "./TaskDetail";

const QUESTION = "Unlock 1Password and tell me to continue.";
const REPORT = "The build passes. Two files changed.";

function waitingTask(id: string, extra: Partial<Task> = {}): Task {
  return {
    id, profileId: "claude", model: "opus", cwd: "/repo", state: "needs_input", prompt: "Publish the package",
    question: QUESTION, output: `OGA_NEEDS_INPUT: ${QUESTION}\n\n${REPORT}`,
    createdAt: "2026-08-31T10:00:00Z", updatedAt: "2026-08-31T10:05:00Z",
    scope: { read: ["**"], write: ["**"] }, canDelegate: false, ...extra,
  };
}

function event(id: number, taskId: string, type: string, title: string, detail: string, extra: Partial<TaskEventView> = {}): TaskEventView {
  return {
    id, taskId, type, title, detail, source: "broker", kind: "lifecycle", phase: "info",
    createdAt: `2026-08-31T10:0${id}:00Z`, ...extra,
  };
}

function closingMessage(id: number, taskId: string, text: string): TaskEventView {
  return event(id, taskId, "agent.assistant", "Agent message", text, {
    source: "claude", kind: "message", presentation: { type: "message", text },
  });
}

function asked(taskId: string): TaskEventView[] {
  return [
    closingMessage(1, taskId, `OGA_NEEDS_INPUT: ${QUESTION}\n\n${REPORT}`),
    event(2, taskId, "needs_input", "Worker needs input", QUESTION),
  ];
}

/** Opens a task page and returns the replies it sends. */
function open(task: Task, events: TaskEventView[], note?: string): unknown[] {
  const replies: unknown[] = [];
  setTransport({
    invoke: async (command: string, args?: Record<string, unknown>) => {
      const page = { task, events, cursor: events.length, hasEarlier: false };
      if (command === "broker_watch_task") return page as never;
      if (command !== "broker_call") throw { message: `no handler for ${command}` };
      // SAFETY: broker_call requests always carry a call object.
      const { call, request } = args?.call as { call: string; request?: unknown };
      if (call === "task") return task as never;
      if (call === "taskEvents") return page as never;
      if (call === "replyTask") {
        replies.push(request);
        return { id: task.id, note } as never;
      }
      throw { message: `no handler for ${call}` };
    },
    listen: () => {},
  });
  render(<TaskDetail taskId={task.id} onHeader={() => {}} onFocusRequestConsumed={() => {}} />);
  return replies;
}

function transcript() {
  return within(document.querySelector<HTMLElement>(".transcript")!);
}

describe("a task waiting for an answer", () => {
  beforeEach(resetFeedsForTests);
  afterEach(cleanup);

  it("shows the question once, above the reply box, and keeps the rest of the report", async () => {
    open(waitingTask("once"), asked("once"));

    await waitFor(() => expect(screen.getByText(REPORT)).toBeTruthy());
    expect(document.body.textContent!.split(QUESTION)).toHaveLength(2);
    expect(document.querySelector(".pinned-question")!.textContent).toContain(QUESTION);
    expect(document.body.textContent).not.toContain("OGA_NEEDS_INPUT");
  });

  it("keeps the answered question in the transcript, with one copy of the report", async () => {
    const task = waitingTask("answered", {
      state: "running", question: undefined, output: "",
      attempts: [{ output: `OGA_NEEDS_INPUT: ${QUESTION}\n\n${REPORT}`, endedAt: "2026-08-31T10:03:00Z" }],
    });
    open(task, [...asked("answered"), event(3, "answered", "answered", "Question answered", "Done, continue")]);

    await waitFor(() => expect(transcript().getByText(QUESTION)).toBeTruthy());
    expect(transcript().getAllByText(REPORT)).toHaveLength(1);
    expect(transcript().getByText("Done, continue")).toBeTruthy();
    expect(document.querySelector(".pinned-question")).toBeNull();
  });

  it("drops a question asked in plain words from the report, choices included", async () => {
    const question = "Which branch should I use?\nA: main\nB: develop";
    const report = "All tests pass.\n\n**Which branch should I use?**\n- A: main\n- B: develop\n\nI left the migration out.";
    open(waitingTask("choices", { question, output: report }), [
      closingMessage(1, "choices", report),
      event(2, "choices", "needs_input", "Worker needs input", question),
    ]);

    await waitFor(() => expect(transcript().getByText("All tests pass.")).toBeTruthy());
    expect(transcript().getByText("I left the migration out.")).toBeTruthy();
    expect(transcript().queryByText(/Which branch should I use/)).toBeNull();
    expect(transcript().queryByText(/develop/)).toBeNull();
  });

  it("answers in one click and leaves the draft in the reply box", async () => {
    const replies = open(waitingTask("draft"), asked("draft"));
    const box = await screen.findByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "also bump the version" } });

    const button = await screen.findByRole("button", { name: "Done, continue" });
    fireEvent.click(button);

    await waitFor(() => expect(replies).toEqual([{ answer: "Done, continue", scope: { read: ["**"], write: ["**"] } }]));
    await waitFor(() => expect(document.querySelector(".task-controls")!.getAttribute("aria-busy")).toBe("false"));
    expect(box.value).toBe("also bump the version");
    fireEvent.click(button);
    expect(replies).toHaveLength(1);
  });

  it("offers only Allow and Refuse for a step the worker asks to take, and keeps what it said before asking", async () => {
    const question = "Allow the worker to read /etc/hosts?";
    const said = "I need the host list to go on.";
    open(waitingTask("permission", { question, output: "" }), [
      closingMessage(1, "permission", said),
      event(2, "permission", "permission_asked", "Waiting for your go-ahead", question),
    ]);

    await screen.findByRole("button", { name: "Allow" });
    expect(screen.getByRole("button", { name: "Refuse" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Done, continue" })).toBeNull();
    expect(document.body.textContent!.split(question)).toHaveLength(2);
    expect(transcript().getByText(said)).toBeTruthy();
  });

  it("says when more than a plain yes refused the step", async () => {
    const note = "This step was refused.";
    const replies = open(waitingTask("worded"), asked("worded"), note);
    const box = await screen.findByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "allow, but only this file" } });
    fireEvent.keyDown(box, { key: "Enter", metaKey: true });

    await waitFor(() => expect(replies).toHaveLength(1));
    await waitFor(() => expect(screen.getByText(note)).toBeTruthy());
  });

  it("holds the one-click answer back until it knows what is being asked", async () => {
    open(waitingTask("unknown"), []);

    await waitFor(() => expect(document.querySelector(".pinned-question")).toBeTruthy());
    expect(screen.queryByRole("button", { name: "Done, continue" })).toBeNull();
    expect(screen.getByText(REPORT)).toBeTruthy();
  });
});
