import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import type { Prerequisite, Task } from "@/bridge/types";
import { RouterProvider } from "@/router";
import { TaskControls } from "./Actions";

function waiting(prerequisites: Prerequisite[] | undefined, waitingOn?: string): Task {
  return {
    id: "serve",
    profileId: "claude",
    model: "opus",
    prompt: "Serve dinner",
    cwd: "/repo",
    state: "pending",
    createdAt: "2026-09-26T10:00:00Z",
    updatedAt: "2026-09-26T10:00:00Z",
    output: "",
    scope: { read: [], write: [] },
    canDelegate: false,
    prerequisites,
    hold: { kind: "dependency", waitingOn, note: `waiting for ${waitingOn} to finish`, expiresAt: "2026-10-26T10:00:00Z" },
  };
}

function notice(task: Task): string | null | undefined {
  render(
    <RouterProvider>
      <TaskControls
        task={task}
        events={[]}
        subagents={[]}
        todos={undefined}
        onChanged={() => {}}
        onFocusRequestConsumed={() => {}}
        onSelectSubagent={() => {}}
      />
    </RouterProvider>,
  );
  return document.querySelector(".waiting-task")?.textContent;
}

describe("a task waiting for other tasks", () => {
  beforeEach(() => window.history.replaceState(null, "", "/tasks/serve"));
  afterEach(cleanup);

  it("names each unfinished one, opens it, and offers no early start", () => {
    const text = notice(waiting([
      { id: "menu", title: "Draft the menu", state: "running" },
      { id: "shop", title: "Buy the food", state: "completed" },
      { id: "table", title: "Set the table", state: "pending" },
    ]));

    expect(text).toBe("Waiting for “Draft the menu” and “Set the table” to finish");
    expect(screen.queryByRole("button", { name: "Continue now" })).toBeNull();
    fireEvent.click(screen.getByRole("link", { name: "“Draft the menu”" }));
    expect(window.location.pathname).toBe("/tasks/menu");
  });

  it("names exactly the ones still awaited when the task is set to run again", () => {
    const menu: Prerequisite = { id: "menu", title: "Draft the menu", state: "completed", awaited: true };
    const shop: Prerequisite = { id: "shop", title: "Buy the food", state: "completed", awaited: false };
    const table: Prerequisite = { id: "table", title: "Set the table", state: "running", awaited: true };

    expect(notice(waiting([menu, shop, table]))).toBe("Waiting for “Draft the menu” and “Set the table” to finish");
    cleanup();
    expect(notice(waiting([menu, shop]))).toBe("Waiting for “Draft the menu” to finish again");
  });

  it("falls back to the wait's own names when every prerequisite finished once", () => {
    expect(notice(waiting([{ id: "menu", title: "Draft the menu", state: "completed" }], "Draft the menu")))
      .toBe("Waiting for Draft the menu to finish again");
  });
});
