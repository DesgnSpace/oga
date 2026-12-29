import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from "bun:test";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { resetFeedsForTests } from "@/bridge/events";
import { setTransport } from "@/bridge/transport";
import { MENU_EVENT, type StateQuery, type TaskState } from "@/bridge/types";
import { clearCachedSettingsState } from "@/screens/settings/state";
import { AppShell } from "./AppShell";

interface Row {
  id: string;
  title: string;
  state: TaskState;
  cwd: string;
  archivedAt?: string;
}

const TIMES = { createdAt: "2026-08-31T10:00:00Z", updatedAt: "2026-08-31T10:00:00Z" };

function row(id: string, title: string, state: TaskState = "completed", extra: Partial<Row> = {}): Row {
  return { id, title, state, cwd: "/work/shop", ...extra };
}

/** Everything the sidebar can list with its filters as they are. */
const LISTED = [row("switch-one", "First task"), row("switch-two", "Second task", "running"), row("switch-ask", "Pick a colour", "needs_input")];

type Search = (query: StateQuery) => Row[] | Promise<Row[]>;

/** Serves the app; `search` answers each read made for typed text. */
function serve(search: Search = () => []) {
  const menuHandlers: ((payload: unknown) => void)[] = [];
  const everyTask = new Map(LISTED.map((task) => [task.id, task]));
  setTransport({
    invoke: async (command: string, args?: Record<string, unknown>) => {
      const taskView = (id: string) => ({
        profileId: "worker", model: "sonnet", prompt: `request of ${id}`, output: "", scope: { read: [], write: [] },
        ...TIMES, ...(everyTask.get(id) ?? row(id, id)),
      });
      if (command === "broker_watch_task") {
        // SAFETY: broker_watch_task requests always include a string taskId.
        return { task: taskView(args?.taskId as string), events: [], cursor: 0, hasEarlier: false } as never;
      }
      if (command === "broker_stream_status") return { connected: true, cursor: 0, streamFloor: 0, stale: false } as never;
      if (command !== "broker_call") throw { message: `no handler for ${command}` };
      // SAFETY: broker_call requests always carry a call object.
      const { call, query, taskId } = args?.call as { call: string; query?: StateQuery; taskId?: string };
      if (call === "summary" && query) {
        const rows = query.search === undefined ? LISTED : await search(query);
        for (const found of rows) everyTask.set(found.id, found);
        const tasks = rows.map((task) => ({ profileId: "worker", model: "sonnet", promptPreview: "", ...TIMES, ...task }));
        return { profiles: [], tasks, tasksHasMore: false, profileFailures: [], grants: [], memoryProjects: [] } as never;
      }
      if (call === "task") return taskView(taskId!) as never;
      if (call === "taskEvents") return { events: [], hasEarlier: false } as never;
      throw { message: `no handler for ${call}` };
    },
    listen: (event, handle) => {
      // SAFETY: the feed under test reads the payload it is given.
      if (event === MENU_EVENT) menuHandlers.push(handle as (payload: unknown) => void);
    },
  });
  return { chooseMenuItem: (command: string) => act(() => menuHandlers.forEach((handle) => handle(command))) };
}

const pressShortcut = () => fireEvent.keyDown(document.activeElement ?? window, { key: "k", metaKey: true });
const field = () => screen.getByRole<HTMLInputElement>("combobox", { name: "Search tasks" });
const type = (value: string) => fireEvent.change(field(), { target: { value } });
const press = (key: string, init = {}) => fireEvent.keyDown(document.activeElement!, { key, ...init });
const options = () => screen.queryAllByRole("option").filter((option) => option.closest("[role=dialog]"));
const titles = () => options().map((option) => option.querySelector("strong")!.textContent);
const highlighted = () => options().filter((option) => option.getAttribute("aria-selected") === "true")
  .map((option) => option.querySelector("strong")!.textContent);

async function openAt(path: string) {
  window.history.replaceState(null, "", path);
  render(<AppShell />);
  if (path !== "/") await screen.findByRole("textbox", {}, { timeout: 5000 });
  await waitFor(() => expect(document.getElementById("task-list")?.textContent).toContain("First task"));
}

describe("the task switcher", () => {
  // jsdom lays nothing out, so without this no element counts as focusable to a dialog.
  const offsetParent = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "offsetParent")!;
  beforeAll(() => {
    Object.defineProperty(HTMLElement.prototype, "offsetParent", { configurable: true, get() { return this.parentNode; } });
  });
  afterAll(() => Object.defineProperty(HTMLElement.prototype, "offsetParent", offsetParent));
  beforeEach(() => {
    window.localStorage.clear();
    resetFeedsForTests();
  });
  afterEach(() => {
    cleanup();
    clearCachedSettingsState();
  });

  it("offers what needs you first without the open task, and Enter opens it ready for a reply", async () => {
    serve();
    await openAt("/tasks/switch-one");

    pressShortcut();
    expect(document.activeElement).toBe(field());
    await waitFor(() => expect(titles()).toEqual(["Pick a colour", "Second task"]));
    expect(highlighted()).toEqual(["Pick a colour"]);
    press("ArrowDown");
    expect(highlighted()).toEqual(["Second task"]);
    expect(field().getAttribute("aria-activedescendant")).toBe(options()[1].id);
    press("ArrowUp");
    press("Enter");

    await waitFor(() => expect(window.location.pathname).toBe("/tasks/switch-ask"));
    expect(screen.queryByRole("dialog")).toBeNull();
    await waitFor(() => expect(document.activeElement).toBe(screen.getByRole("textbox")));
  });

  it("closes when pressed again or on Escape, and gives the focus back", async () => {
    serve();
    await openAt("/tasks/switch-one");
    const reply = screen.getByRole("textbox");
    reply.focus();

    pressShortcut();
    pressShortcut();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.activeElement).toBe(reply);

    pressShortcut();
    press("Escape");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.activeElement).toBe(reply);
  });

  it("opens from the menu, over Settings, and Escape leaves Settings open", async () => {
    const { chooseMenuItem } = serve();
    await openAt("/tasks/switch-one");
    fireEvent.keyDown(window, { key: ",", metaKey: true });
    await screen.findByRole("tab", { name: "Workers" }, { timeout: 5000 });

    await waitFor(() => {
      chooseMenuItem("find-task");
      expect(field()).toBeTruthy();
    });
    press("Escape");

    expect(screen.queryByRole("combobox", { name: "Search tasks" })).toBeNull();
    expect(screen.getByRole("tab", { name: "Workers" })).toBeTruthy();
    expect(window.location.pathname).toBe("/settings");
  });

  it("finds a task the sidebar's filters hide, marks it archived, and unmarks the row left behind", async () => {
    const queries: StateQuery[] = [];
    serve((query) => {
      queries.push(query);
      return [row("old", "Ship the lease", "completed", { cwd: "/work/other", archivedAt: "2026-08-01T10:00:00Z" })];
    });
    await openAt("/tasks/switch-one");
    const marked = () => document.querySelectorAll('#task-list [role="option"][aria-selected="true"]').length;
    await waitFor(() => expect(marked()).toBe(1));

    pressShortcut();
    type("lease");
    await waitFor(() => expect(titles()).toEqual(["Ship the lease"]));
    expect(queries.at(-1)).toMatchObject({ search: "lease", archived: "include", searchRequests: true });
    expect(queries.at(-1)!.project).toBeUndefined();
    expect(within(options()[0]).getByText("Archived")).toBeTruthy();

    fireEvent.click(options()[0]);
    await waitFor(() => expect(window.location.pathname).toBe("/tasks/old"));
    await waitFor(() => expect(marked()).toBe(0));
  });

  it("never lets a slow answer replace a newer one, and Enter waits for the answer to what was typed", async () => {
    const answers = new Map<string, (rows: Row[]) => void>();
    serve((query) => new Promise((resolve) => answers.set(query.search!, resolve)));
    await openAt("/tasks/switch-one");
    pressShortcut();
    await waitFor(() => expect(options()).toHaveLength(2));

    type("pri");
    await waitFor(() => expect(answers.has("pri")).toBe(true));
    type("price");
    press("Enter");
    await waitFor(() => expect(answers.has("price")).toBe(true));
    await act(async () => answers.get("pri")!([row("slow", "Print shop")]));
    expect(titles()).not.toContain("Print shop");
    expect(window.location.pathname).toBe("/tasks/switch-one");

    await act(async () => answers.get("price")!([row("price", "Fix the price")]));
    await waitFor(() => expect(window.location.pathname).toBe("/tasks/price"));
  });

  it("leaves Enter and Escape to an input method that is composing", async () => {
    serve();
    await openAt("/tasks/switch-one");
    pressShortcut();
    await waitFor(() => expect(options()).toHaveLength(2));

    press("Enter", { isComposing: true });
    press("Enter", { keyCode: 229 });
    press("Escape", { isComposing: true });

    expect(field()).toBeTruthy();
    expect(window.location.pathname).toBe("/tasks/switch-one");
  });

  it("says when nothing matches, and recovers from a failed search", async () => {
    let offline = true;
    serve(() => {
      if (offline) throw { message: "connection refused" };
      return [];
    });
    await openAt("/tasks/switch-one");
    pressShortcut();
    type("zebra");

    expect((await screen.findByRole("alert")).textContent).toContain("Couldn't search your tasks");
    expect(options()).toHaveLength(0);
    offline = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByText("No tasks match “zebra”")).toBeTruthy();
    expect(document.activeElement).toBe(field());
  });
});
