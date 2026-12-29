import { describe, expect, it, mock } from "bun:test";
import { fireEvent } from "@testing-library/react";
import type { Transport } from "@/bridge/transport";
import { MENU_EVENT } from "@/bridge/types";

function fakeTransport() {
  const listeners = new Map<string, Array<(payload: unknown) => void>>();
  const transport: Transport = {
    invoke: mock(),
    listen: mock((event, handle) => {
      const bucket = listeners.get(event) ?? [];
      bucket.push(handle as (payload: unknown) => void);
      listeners.set(event, bucket);
    }),
  };
  return {
    transport,
    emit(event: string, payload: unknown) {
      for (const handle of listeners.get(event) ?? []) handle(payload);
    },
  };
}

// menuCommands.ts imports the module-level event Feed singleton, so each
// test needs a fresh module graph bound to its own fake transport.
async function freshMenuCommands(transport: Transport) {
  const { resetFeedsForTests } = await import("@/bridge/events");
  resetFeedsForTests();
  const { setTransport } = await import("@/bridge/transport");
  setTransport(transport);
  return import("./menuCommands");
}

function fakeSidebar(sidebarCollapsed = false) {
  return {
    toggleSidebar: mock(),
    refresh: mock(),
    clearSelection: mock(),
    snapshot: { sidebarCollapsed },
  };
}

describe("subscribeMenuCommands", () => {
  it("toggles the sidebar on toggle-sidebar", async () => {
    const fake = fakeTransport();
    const { subscribeMenuCommands } = await freshMenuCommands(fake.transport);
    const sidebar = fakeSidebar(false);
    const navigate = mock();
    subscribeMenuCommands(() => ({ sidebar: sidebar as never, route: { kind: "home" }, navigate }));

    fake.emit(MENU_EVENT, "toggle-sidebar");

    expect(sidebar.toggleSidebar).toHaveBeenCalledOnce();
  });

  it("opens the sidebar and focuses the task list on toggle-sidebar when collapsed", async () => {
    const fake = fakeTransport();
    const { subscribeMenuCommands } = await freshMenuCommands(fake.transport);
    const sidebar = fakeSidebar(true);
    const navigate = mock();
    subscribeMenuCommands(() => ({ sidebar: sidebar as never, route: { kind: "home" }, navigate }));

    // jsdom has no rendering loop, so this test's own rAF stands in for the
    // browser's; the production code only needs it to run after this turn.
    const originalRaf = globalThis.requestAnimationFrame;
    // SAFETY: this stub only needs to accept and invoke a FrameRequestCallback, matching the real signature's call shape.
    globalThis.requestAnimationFrame = ((callback: FrameRequestCallback) => {
      callback(0);
      return 0;
    }) as typeof requestAnimationFrame;
    document.body.innerHTML = '<div id="task-list"><a role="option" tabindex="0" aria-selected="true"></a></div>';
    try {
      fake.emit(MENU_EVENT, "toggle-sidebar");
      expect(sidebar.toggleSidebar).toHaveBeenCalledOnce();
      expect(document.activeElement).toBe(document.querySelector('#task-list [role="option"]'));
    } finally {
      globalThis.requestAnimationFrame = originalRaf;
      document.body.innerHTML = "";
    }
  });

  it("refreshes tasks on refresh-tasks", async () => {
    const fake = fakeTransport();
    const { subscribeMenuCommands } = await freshMenuCommands(fake.transport);
    const sidebar = fakeSidebar();
    subscribeMenuCommands(() => ({ sidebar: sidebar as never, route: { kind: "home" }, navigate: mock() }));

    fake.emit(MENU_EVENT, "refresh-tasks");

    expect(sidebar.refresh).toHaveBeenCalledOnce();
  });

  it("clears the selection and navigates home from a task route on clear-selection", async () => {
    const fake = fakeTransport();
    const { subscribeMenuCommands } = await freshMenuCommands(fake.transport);
    const sidebar = fakeSidebar();
    const navigate = mock();
    subscribeMenuCommands(() => ({ sidebar: sidebar as never, route: { kind: "task", id: "t1" }, navigate }));

    fake.emit(MENU_EVENT, "clear-selection");

    expect(sidebar.clearSelection).toHaveBeenCalledOnce();
    expect(navigate).toHaveBeenCalledWith({ kind: "home" });
  });

  it("does not navigate on clear-selection when already home", async () => {
    const fake = fakeTransport();
    const { subscribeMenuCommands } = await freshMenuCommands(fake.transport);
    const sidebar = fakeSidebar();
    const navigate = mock();
    subscribeMenuCommands(() => ({ sidebar: sidebar as never, route: { kind: "home" }, navigate }));

    fake.emit(MENU_EVENT, "clear-selection");

    expect(navigate).not.toHaveBeenCalled();
  });

  it("navigates to settings on open-settings", async () => {
    const fake = fakeTransport();
    const { subscribeMenuCommands } = await freshMenuCommands(fake.transport);
    const sidebar = fakeSidebar();
    const navigate = mock();
    subscribeMenuCommands(() => ({ sidebar: sidebar as never, route: { kind: "home" }, navigate }));

    fake.emit(MENU_EVENT, "open-settings");

    expect(navigate).toHaveBeenCalledWith({ kind: "settings" });
  });

  it("opens Usage from the View menu", async () => {
    const fake = fakeTransport();
    const { subscribeMenuCommands } = await freshMenuCommands(fake.transport);
    const navigate = mock();
    subscribeMenuCommands(() => ({ sidebar: fakeSidebar() as never, route: { kind: "home" }, navigate }));

    fake.emit(MENU_EVENT, "open-usage");

    expect(navigate).toHaveBeenCalledWith({ kind: "settings", tab: "usage" });
  });

  it("handles zoom-in, zoom-out and zoom-reset without a DOM present", async () => {
    const fake = fakeTransport();
    const { subscribeMenuCommands } = await freshMenuCommands(fake.transport);
    const sidebar = fakeSidebar();
    subscribeMenuCommands(() => ({ sidebar: sidebar as never, route: { kind: "home" }, navigate: mock() }));

    expect(() => {
      fake.emit(MENU_EVENT, "zoom-in");
      fake.emit(MENU_EVENT, "zoom-out");
      fake.emit(MENU_EVENT, "zoom-reset");
    }).not.toThrow();
  });

  it("unsubscribes when the returned callback runs", async () => {
    const fake = fakeTransport();
    const { subscribeMenuCommands } = await freshMenuCommands(fake.transport);
    const sidebar = fakeSidebar();
    const unsubscribe = subscribeMenuCommands(() => ({ sidebar: sidebar as never, route: { kind: "home" }, navigate: mock() }));

    unsubscribe();
    fake.emit(MENU_EVENT, "refresh-tasks");

    expect(sidebar.refresh).not.toHaveBeenCalled();
  });

  it("zooms in on Cmd+Shift+=, which has no native menu accelerator of its own", async () => {
    const fake = fakeTransport();
    const { subscribeMenuCommands } = await freshMenuCommands(fake.transport);
    const sidebar = fakeSidebar();
    subscribeMenuCommands(() => ({ sidebar: sidebar as never, route: { kind: "home" }, navigate: mock() }));
    fake.emit(MENU_EVENT, "zoom-reset");
    const before = document.documentElement.style.zoom;

    const notPrevented = fireEvent.keyDown(window, { key: "+", code: "Equal", metaKey: true, shiftKey: true });

    expect(notPrevented).toBe(false);
    expect(document.documentElement.style.zoom).not.toBe(before);
  });

  it("leaves Cmd+= (no Shift) to the native menu accelerator instead of double-zooming", async () => {
    const fake = fakeTransport();
    const { subscribeMenuCommands } = await freshMenuCommands(fake.transport);
    const sidebar = fakeSidebar();
    subscribeMenuCommands(() => ({ sidebar: sidebar as never, route: { kind: "home" }, navigate: mock() }));
    fake.emit(MENU_EVENT, "zoom-reset");
    const before = document.documentElement.style.zoom;

    const notPrevented = fireEvent.keyDown(window, { key: "=", code: "Equal", metaKey: true });

    expect(notPrevented).toBe(true);
    expect(document.documentElement.style.zoom).toBe(before);
  });

  it("opens at actual size on every launch", async () => {
    const fake = fakeTransport();
    const { subscribeMenuCommands } = await freshMenuCommands(fake.transport);
    const sidebar = fakeSidebar();
    subscribeMenuCommands(() => ({ sidebar: sidebar as never, route: { kind: "home" }, navigate: mock() }));
    fake.emit(MENU_EVENT, "zoom-reset");

    expect(document.documentElement.style.zoom).toBe("1");
  });

  it("stops reacting to the Cmd+Shift+= shortcut once unsubscribed", async () => {
    const fake = fakeTransport();
    const { subscribeMenuCommands } = await freshMenuCommands(fake.transport);
    const sidebar = fakeSidebar();
    const unsubscribe = subscribeMenuCommands(() => ({ sidebar: sidebar as never, route: { kind: "home" }, navigate: mock() }));
    fake.emit(MENU_EVENT, "zoom-reset");
    unsubscribe();
    const before = document.documentElement.style.zoom;

    fireEvent.keyDown(window, { key: "+", code: "Equal", metaKey: true, shiftKey: true });

    expect(document.documentElement.style.zoom).toBe(before);
  });
});
