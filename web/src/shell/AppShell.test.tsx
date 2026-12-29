import { StrictMode } from "react";
import { afterEach, describe, expect, it } from "bun:test";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { resetFeedsForTests } from "@/bridge/events";
import { setTransport, type Transport } from "@/bridge/transport";
import { EVENT_BATCH_EVENT, type EventBatch, type TaskState } from "@/bridge/types";
import { resetTaskOutcomeViewsForTests } from "@/state/task-outcome-views";
import { clearCachedSettingsState } from "@/screens/settings/state";
import { AppShell } from "./AppShell";

function summaryTask(id: string, preview: string) {
  return { id, profileId: "worker", model: "sonnet", cwd: "/repo", state: id === "three" ? "preparing_checkout" : "running",
    promptPreview: preview, createdAt: "2026-08-31T10:00:00Z", updatedAt: "2026-08-31T10:00:00Z" };
}

function fullTask(id: string, prompt: string) {
  return { id, profileId: "worker", model: "sonnet", prompt, cwd: "/repo", state: id === "three" ? "preparing_checkout" : "running",
    createdAt: "2026-08-31T10:00:00Z", updatedAt: "2026-08-31T10:00:00Z", output: "",
    scope: { read: [], write: [] } };
}

/** A sidebar row's link; home lists the same titles, so the lookup stays in the sidebar. */
async function sidebarRow(text: string) {
  const list = await waitFor(() => {
    const element = document.getElementById("task-list");
    if (!element) throw new Error("the sidebar list has not rendered yet");
    return element;
  });
  return (await within(list).findByText(text)).closest("a")!;
}

/** The task screen's only text box; the sidebar's search is a search box. */
function replyBox() {
  return screen.getByRole("textbox");
}

function replyText() {
  // SAFETY: the reply box is a textarea.
  return (replyBox() as HTMLTextAreaElement).value;
}

async function openTask(row: string, id: string) {
  (await sidebarRow(row)).click();
  await waitFor(() => expect(screen.getAllByText(new RegExp(`prompt for ${id}`)).length).toBeGreaterThan(0), { timeout: 5000 });
  await screen.findByRole("textbox");
}

const transport: Transport = {
  invoke: async (command, args) => {
    if (command === "broker_watch_task") {
      // SAFETY: broker_watch_task requests in this fixture always include a string taskId.
      const id = args?.taskId as string;
      // SAFETY: this fixture returns the broker_watch_task response shape expected by TaskDetail.
      return { task: fullTask(id, `prompt for ${id}`), events: [], cursor: 0, hasEarlier: false } as never;
    }
    if (command === "broker_stream_status") {
      // SAFETY: this fixture returns the broker_stream_status response shape expected by SidebarController.
      return { connected: true, cursor: 0, streamFloor: 0, stale: false } as never;
    }
    if (command !== "broker_call") throw { message: `no handler for ${command}` };
    // SAFETY: broker_call requests in this fixture always include a typed call object.
    const call = args?.call as { call: string; taskId?: string };
    if (call.call === "summary") {
      // SAFETY: this fixture returns the summary response shape expected by SidebarController.
      return { profiles: [], tasks: [summaryTask("one", "first task"), summaryTask("two", "second task"), summaryTask("three", "third task")],
        tasksHasMore: false, profileFailures: [], grants: [], memoryProjects: [] } as never;
    }
    if (call.call === "task") {
      // SAFETY: task calls in this fixture always include taskId.
      return fullTask(call.taskId!, `prompt for ${call.taskId}`) as never;
    }
    if (call.call === "taskEvents") {
      // SAFETY: this fixture returns the taskEvents response shape expected by TaskDetail.
      return { events: [], hasEarlier: false } as never;
    }
    throw { message: `no handler for ${call.call}` };
  },
  listen: () => {},
};

describe("the app shell", () => {
  afterEach(() => {
    cleanup();
    clearCachedSettingsState();
  });

  it("opens the task a sidebar click picks", async () => {
    setTransport(transport);
    window.history.replaceState(null, "", "/");

    render(
      <StrictMode>
        <AppShell />
      </StrictMode>,
    );

    (await sidebarRow("second task")).click();

    await waitFor(() => expect(window.location.pathname).toBe("/tasks/two"));
    await waitFor(() => expect(screen.getAllByText(/prompt for two/).length).toBeGreaterThan(0), { timeout: 5000 });
    await waitFor(() => expect(document.activeElement).toBe(replyBox()));
  });

  it("focuses the newly picked task when switching tasks and when picking the open task", async () => {
    setTransport(transport);
    window.history.replaceState(null, "", "/");
    render(<AppShell />);

    const firstRow = await sidebarRow("first task");
    const secondRow = await sidebarRow("second task");
    firstRow.click();
    const firstReply = await screen.findByRole("textbox");
    await waitFor(() => expect(document.activeElement).toBe(firstReply));

    secondRow.click();
    await waitFor(() => expect(screen.getAllByText(/prompt for two/).length).toBeGreaterThan(0));
    await waitFor(() => expect(document.activeElement).toBe(replyBox()));

    secondRow.click();
    await waitFor(() => expect(document.activeElement).toBe(replyBox()));
  });

  it("does not focus the reply box when a task is opened from its URL or browser history", async () => {
    setTransport(transport);
    window.history.replaceState(null, "", "/tasks/one");
    render(<AppShell />);

    const reply = await screen.findByRole("textbox");
    expect(document.activeElement).not.toBe(reply);

    (await sidebarRow("second task")).click();
    await waitFor(() => expect(screen.getAllByText(/prompt for two/).length).toBeGreaterThan(0));
    await waitFor(() => expect(document.activeElement).toBe(replyBox()));
    (await sidebarRow("first task")).focus();
    window.history.back();
    await waitFor(() => expect(window.location.pathname).toBe("/tasks/one"));
    window.history.forward();
    await waitFor(() => expect(window.location.pathname).toBe("/tasks/two"));
    await waitFor(() => expect(document.activeElement).not.toBe(replyBox()));
  });

  it("leaves focus alone when the selected task has no reply box", async () => {
    setTransport(transport);
    window.history.replaceState(null, "", "/");
    render(<AppShell />);

    const row = await sidebarRow("third task");
    row.focus();
    row.click();
    await waitFor(() => expect(window.location.pathname).toBe("/tasks/three"));
    expect(document.activeElement).toBe(row);
    expect(screen.queryByRole("textbox")).toBeNull();
  });

  it("hides and shows the task list on Cmd+B, focusing the list when it reopens", async () => {
    setTransport(transport);
    window.history.replaceState(null, "", "/");

    // jsdom has no rendering loop, so this test's own rAF stands in for the
    // browser's; the production code only needs it to run after this turn.
    const originalRaf = globalThis.requestAnimationFrame;
    // SAFETY: this stub only needs to accept and invoke a FrameRequestCallback, matching the real signature's call shape.
    globalThis.requestAnimationFrame = ((callback: FrameRequestCallback) => {
      callback(0);
      return 0;
    }) as typeof requestAnimationFrame;

    try {
      render(
        <StrictMode>
          <AppShell />
        </StrictMode>,
      );
      await sidebarRow("second task");
      const sidebar = document.querySelector(".task-sidebar")!;
      expect(sidebar.className).not.toContain("task-sidebar-collapsed");

      fireEvent.keyDown(window, { key: "b", metaKey: true });
      await waitFor(() => expect(sidebar.className).toContain("task-sidebar-collapsed"));

      fireEvent.keyDown(window, { key: "b", metaKey: true });
      await waitFor(() => expect(sidebar.className).not.toContain("task-sidebar-collapsed"));
      expect(document.activeElement?.getAttribute("role")).toBe("option");
    } finally {
      globalThis.requestAnimationFrame = originalRaf;
    }
  });

  it("keeps a finished task read after opening it, until it finishes again", async () => {
    const finishedAt = "2026-08-31T10:05:00Z";
    const finished = (updatedAt: string) => ({ state: "completed", updatedAt, completion: { blocked: false, code: "completed" } });
    const idle = summaryTask("idle", "idle task");
    let listed = [idle, summaryTask("finishing", "finishing task")];
    const opened = { ...fullTask("finishing", "prompt for finishing"), ...finished(finishedAt) };
    let listReads = 0;
    const listeners = new Map<string, (payload: EventBatch) => void>();
    const liveTransport: Transport = {
      invoke: async (command, args) => {
        // SAFETY: broker_call requests always carry a typed call object.
        const call = args?.call as { call: string; taskId?: string; query?: { archived?: string } } | undefined;
        if (call?.call === "summary") {
          // The task screen reads the summary too, for worker profiles; only the list's reads filter by archive.
          if (call.query?.archived !== undefined) listReads += 1;
          // SAFETY: this fixture returns the summary response shape expected by SidebarController.
          return { profiles: [], tasks: listed, tasksHasMore: false, profileFailures: [], grants: [], memoryProjects: [] } as never;
        }
        if (command === "broker_watch_task" && args?.taskId === "finishing") {
          // SAFETY: this fixture returns the broker_watch_task response shape expected by TaskDetail.
          return { task: opened, events: [], cursor: 1, hasEarlier: false } as never;
        }
        if (call?.call === "task" && call.taskId === "finishing") {
          // SAFETY: `opened` is a full task, the shape a task call returns.
          return opened as never;
        }
        return transport.invoke(command, args);
      },
      // SAFETY: the only feed this test drives is the event batch feed.
      listen: (event, handle) => listeners.set(event, handle as (payload: EventBatch) => void),
    };
    const deliver = (cursor: number, state: TaskState, at: string) => act(() =>
      listeners.get(EVENT_BATCH_EVENT)!({ cursor, streamFloor: 0, stale: false, pointers: [
        { id: cursor, cursor, taskId: "finishing", type: state, kind: "lifecycle", state, at, title: "", summary: "" },
      ] }));
    const reread = async (tasks: typeof listed) => {
      listed = tasks;
      const before = listReads;
      act(() => listeners.get(EVENT_BATCH_EVENT)!({ cursor: 0, streamFloor: 0, stale: true, pointers: [] }));
      await waitFor(() => expect(listReads).toBe(before + 1));
      await act(() => new Promise((resolve) => setTimeout(resolve, 0)));
    };
    const finishingRow = () => within(document.getElementById("task-list")!).getByText("finishing task").closest("a")!;

    resetFeedsForTests();
    resetTaskOutcomeViewsForTests();
    setTransport(liveTransport);
    window.history.replaceState(null, "", "/");
    render(<AppShell />);
    await sidebarRow("finishing task");

    deliver(1, "completed", finishedAt);
    await waitFor(() => expect(finishingRow().textContent).toContain("New update"));

    finishingRow().click();
    await waitFor(() => expect(screen.getAllByText(/prompt for finishing/).length).toBeGreaterThan(0));
    within(document.getElementById("task-list")!).getByText("idle task").closest("a")!.click();
    await waitFor(() => expect(window.location.pathname).toBe("/tasks/idle"));
    expect(finishingRow().textContent).toContain("Viewed");

    await reread([idle, { ...summaryTask("finishing", "finishing task"), ...finished(finishedAt) }]);
    expect(finishingRow().textContent).toContain("Viewed");

    const againAt = "2026-08-31T10:09:00Z";
    deliver(2, "running", "2026-08-31T10:07:00Z");
    deliver(3, "completed", againAt);
    await waitFor(() => expect(finishingRow().textContent).toContain("New update"));
    await reread([idle, { ...summaryTask("finishing", "finishing task"), ...finished(againAt) }]);
    expect(finishingRow().textContent).toContain("New update");
  });

  it("keeps each task's unsent reply with that task", async () => {
    setTransport(transport);
    window.history.replaceState(null, "", "/");
    render(<AppShell />);

    await openTask("first task", "one");
    await openTask("second task", "two");
    await openTask("first task", "one");
    fireEvent.change(replyBox(), { target: { value: "for the first" } });

    await openTask("second task", "two");
    expect(replyText()).toBe("");
    fireEvent.change(replyBox(), { target: { value: "for the second" } });

    await openTask("first task", "one");
    expect(replyText()).toBe("for the first");
    await openTask("second task", "two");
    expect(replyText()).toBe("for the second");
    fireEvent.change(replyBox(), { target: { value: "" } });
    await openTask("first task", "one");
    fireEvent.change(replyBox(), { target: { value: "" } });
  });

  it("lets a send that finishes after a task switch clear only the task it was sent from", async () => {
    const sent: string[] = [];
    let deliver = () => {};
    setTransport({
      invoke: async (command, args) => {
        // SAFETY: broker_call requests always carry a typed call object.
        const call = args?.call as { call: string; taskId?: string } | undefined;
        if (call?.call !== "steerTask") return transport.invoke(command, args);
        sent.push(call.taskId!);
        await new Promise<void>((resolve) => { deliver = resolve; });
        // SAFETY: a steer answers with the task it steered.
        return fullTask(call.taskId!, "") as never;
      },
      listen: () => {},
    });
    window.history.replaceState(null, "", "/");
    render(<AppShell />);

    await openTask("second task", "two");
    await openTask("first task", "one");
    fireEvent.change(replyBox(), { target: { value: "for the first" } });
    fireEvent.keyDown(replyBox(), { key: "Enter", metaKey: true });
    await waitFor(() => expect(sent).toEqual(["one"]));

    await openTask("second task", "two");
    expect(replyText()).toBe("");
    fireEvent.change(replyBox(), { target: { value: "for the second" } });

    // Back before it lands: the same message can't go out twice.
    await openTask("first task", "one");
    fireEvent.keyDown(replyBox(), { key: "Enter", metaKey: true });
    await openTask("second task", "two");
    expect(sent).toEqual(["one"]);

    await act(async () => deliver());
    expect(replyText()).toBe("for the second");
    await openTask("first task", "one");
    expect(replyText()).toBe("");
  });

  it("drops a task's Stop confirmation when another task is opened", async () => {
    setTransport(transport);
    window.history.replaceState(null, "", "/");
    render(<AppShell />);
    await openTask("second task", "two");
    await openTask("first task", "one");

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: /Stop/ }));
    expect(screen.getByRole("dialog")).toBeTruthy();

    window.history.back();
    await waitFor(() => expect(window.location.pathname).toBe("/tasks/two"));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("goes back past Settings once it is closed", async () => {
    setTransport(transport);
    window.history.replaceState(null, "", "/");
    render(<AppShell />);
    await openTask("first task", "one");

    fireEvent.keyDown(window, { key: ",", metaKey: true });
    fireEvent.keyDown(window, { key: "u", metaKey: true, shiftKey: true });
    await waitFor(() => expect(window.location.pathname).toBe("/usage"));
    fireEvent.click(screen.getByRole("button", { name: "Close dialog" }));
    await waitFor(() => expect(window.location.pathname).toBe("/tasks/one"));

    window.history.back();
    await waitFor(() => expect(window.location.pathname).toBe("/"));
  });

  it("shows Usage again after another Settings tab was picked, as one step back", async () => {
    setTransport(transport);
    window.history.replaceState(null, "", "/usage");
    render(<AppShell />);
    const entries = window.history.length;
    const tab = (name: string) => screen.getByRole("tab", { name });
    await waitFor(() => expect(tab("Usage").getAttribute("aria-selected")).toBe("true"), { timeout: 5000 });
    fireEvent.click(tab("Appearance"));
    expect(tab("Usage").getAttribute("aria-selected")).toBe("false");

    fireEvent.keyDown(window, { key: "u", metaKey: true, shiftKey: true });

    await waitFor(() => expect(tab("Usage").getAttribute("aria-selected")).toBe("true"));
    expect(window.history.length).toBe(entries);
  });

  it.each(["/settings", "/usage"])("leaves no way back into Settings after closing it when the app opened at %s", async (path) => {
    setTransport(transport);
    window.history.replaceState(null, "", path);
    render(<AppShell />);
    const entries = window.history.length;

    fireEvent.click(screen.getByRole("button", { name: "Close dialog" }));

    await waitFor(() => expect(window.location.pathname).not.toBe(path));
    expect(window.history.length).toBe(entries);
    expect((screen.getByRole("button", { name: "Back" }) as HTMLButtonElement).disabled).toBe(true);
  });
});
