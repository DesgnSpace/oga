import { readFileSync } from "node:fs";
import { afterAll, afterEach, beforeAll, describe, expect, it } from "bun:test";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { applyTechnicalDetails } from "@/appearance";
import { setTransport, tauriTransport, type Transport } from "@/bridge/transport";
import type { TaskEventView } from "@/bridge/types";
import type { FileChange } from "@/domain/changes";
import type { TraceRow } from "@/domain/trace";
import { expansionFromEvent } from "@/domain/trace";
import { ProfileLabels, resolvePreviewPath, TraceRows } from "./Trace";

// Whether a message row wraps or truncates is a stylesheet decision, not a markup one.
const stylesheet = document.createElement("style");
stylesheet.textContent = readFileSync(new URL("../../oga.css", import.meta.url), "utf8");

beforeAll(() => document.head.append(stylesheet));
afterAll(() => stylesheet.remove());

afterEach(() => {
  cleanup();
  applyTechnicalDetails(false);
});

function fileEvent(id: number): TaskEventView {
  return {
    id,
    taskId: "task",
    source: "claude",
    type: "agent.tool_use",
    kind: "file",
    phase: "completed",
    title: "Read file",
    createdAt: "2026-01-01T00:00:00.000Z",
  };
}

function row(overrides: Partial<TraceRow>): TraceRow {
  return {
    id: 1,
    style: "work",
    state: "done",
    children: [],
    startsExpanded: false,
    isStepStart: false,
    isTechnical: false,
    ...overrides,
  };
}

function proseRow(text: string, kind: "message" | "reasoning" = "message"): TraceRow {
  return row({
    style: "message",
    target: text,
    event: { ...fileEvent(1), kind, title: kind === "reasoning" ? "Reasoning" : "Agent message", detail: text },
    expansion: { type: "prose", text },
  });
}

class TestResizeObserver implements ResizeObserver {
  static current: TestResizeObserver | undefined;
  readonly callback: ResizeObserverCallback;

  constructor(callback: ResizeObserverCallback) {
    this.callback = callback;
    TestResizeObserver.current = this;
  }

  observe(_target: Element) {}
  disconnect() {}
  unobserve(_target: Element) {}
  trigger(target: HTMLElement, height: number) {
    target.getBoundingClientRect = () => ({ height } as DOMRect);
    this.callback([{ target, contentRect: { height } } as unknown as ResizeObserverEntry], this);
  }
}

describe("TraceRows", () => {
  it("shows written tool text in a collapsible card with its raw result", () => {
    const event: TaskEventView = {
      ...fileEvent(9),
      kind: "tool",
      title: "mcp__oga__resume",
      presentation: { type: "tool" },
      rawText: '{"result":{"message":"Continued"}}',
    };
    render(<TraceRows rows={[row({
      target: "resume task",
      event,
      expansion: { type: "content", text: "Please continue from the saved brief.", language: "plain", hiddenLines: 0 },
    })]} />);

    fireEvent.click(screen.getByRole("button", { name: "resume task" }));

    expect(screen.getByText("Used oga: resume")).toBeTruthy();
    expect(screen.getByText("Message:")).toBeTruthy();
    expect(screen.getByText("Please continue from the saved brief.")).toBeTruthy();
    expect(screen.queryByText("Result:")).toBeNull();

    act(() => applyTechnicalDetails(true));
    expect(screen.getByText("Result:")).toBeTruthy();
    expect(screen.getByText(/"message"/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Used oga: resume" }));
    expect(screen.queryByText("Please continue from the saved brief.")).toBeNull();
  });

  it("keeps a long trace bounded to the measured viewport", async () => {
    const rows = Array.from({ length: 1_000 }, (_, index) => row({ id: index + 1, target: `step ${index + 1}` }));
    const root = document.createElement("div");
    Object.defineProperty(root, "clientHeight", { configurable: true, value: 280 });
    Object.defineProperty(root, "scrollTop", { configurable: true, writable: true, value: 0 });
    root.getBoundingClientRect = () => new DOMRect();
    const scrollRoot = { current: root };
    const { container } = render(<TraceRows rows={rows} scrollRoot={scrollRoot} />);
    const panel = container.querySelector(".trace-panel") as HTMLElement;
    panel.getBoundingClientRect = () => ({ top: -root.scrollTop } as DOMRect);
    const mounted = () => container.querySelectorAll(".trace-list-static > .trace-row").length;
    expect(mounted()).toBeGreaterThan(0);
    expect(mounted()).toBeLessThan(rows.length);

    Object.defineProperty(root, "scrollTop", { configurable: true, writable: true, value: rows.length * 28 });
    fireEvent.scroll(root);
    await waitFor(() => expect(container.querySelector('[data-trace-index="999"]')).not.toBeNull());
    expect(mounted()).toBeLessThan(rows.length);

    Object.defineProperty(root, "scrollTop", { configurable: true, writable: true, value: 0 });
    fireEvent.scroll(root);
    await waitFor(() => expect(container.querySelector('[data-trace-index="0"]')).not.toBeNull());
    expect(mounted()).toBeLessThan(rows.length);
  });

  it("moves keyboard focus through rows that are not currently mounted", async () => {
    const root = document.createElement("div");
    Object.defineProperty(root, "clientHeight", { configurable: true, value: 280 });
    Object.defineProperty(root, "scrollTop", { configurable: true, writable: true, value: 0 });
    root.getBoundingClientRect = () => new DOMRect();
    const scrollRoot = { current: root };
    const rows = Array.from({ length: 200 }, (_, index) => row({ id: index + 1, target: `step ${index + 1}` }));
    const { container } = render(<TraceRows rows={rows} scrollRoot={scrollRoot} />);
    const panel = container.querySelector(".trace-panel") as HTMLElement;
    panel.getBoundingClientRect = () => ({ top: -root.scrollTop } as DOMRect);
    panel.focus();

    fireEvent.keyDown(panel, { key: "End" });
    await waitFor(() => expect(document.activeElement?.getAttribute("data-trace-index")).toBe("199"));
    fireEvent.keyDown(document.activeElement as HTMLElement, { key: "ArrowUp" });
    await waitFor(() => expect(document.activeElement?.getAttribute("data-trace-index")).toBe("198"));
    expect(container.querySelectorAll(".trace-list-static > .trace-row").length).toBeLessThan(rows.length);
  });

  it("keeps the reader anchored when a row above expands", async () => {
    const previous = globalThis.ResizeObserver;
    globalThis.ResizeObserver = TestResizeObserver;
    try {
      const root = document.createElement("div");
      Object.defineProperty(root, "clientHeight", { configurable: true, value: 280 });
      Object.defineProperty(root, "scrollTop", { configurable: true, writable: true, value: 0 });
      root.getBoundingClientRect = () => new DOMRect();
      const scrollRoot = { current: root };
      const rows = Array.from({ length: 200 }, (_, index) => row({ id: index + 1, target: `step ${index + 1}` }));
      const { container } = render(<TraceRows rows={rows} scrollRoot={scrollRoot} />);
      const panel = container.querySelector(".trace-panel") as HTMLElement;
      panel.getBoundingClientRect = () => ({ top: -root.scrollTop } as DOMRect);
      Object.defineProperty(root, "scrollTop", { configurable: true, writable: true, value: 1_400 });
      fireEvent.scroll(root);
      await waitFor(() => expect(container.querySelector('[data-trace-index="35"]')).not.toBeNull());
      const target = container.querySelector('[data-trace-index="35"]');
      if (!(target instanceof HTMLElement)) throw new Error("expected an anchored trace row");

      act(() => TestResizeObserver.current?.trigger(target, 180));
      expect(root.scrollTop).toBe(1_554);
    } finally {
      globalThis.ResizeObserver = previous;
      TestResizeObserver.current = undefined;
    }
  });

  it("resolves relative image paths against the task directory", () => {
    expect(resolvePreviewPath(".look-shots/image.png", "/Users/malico/project/")).toBe(
      "/Users/malico/project/.look-shots/image.png",
    );
  });

  // A run group takes its id from the first member it contains, so a shared
  // expansion key would make the two rows open and close together.
  it("keeps a group open when the member sharing its event id is collapsed", () => {
    const group = row({
      id: 7,
      nodeId: "call:0:group",
      verb: "Read",
      target: "3 files",
      children: [
        row({ id: 7, nodeId: "call:0:first", verb: "Read", target: "first.ts", event: fileEvent(7), expansion: { type: "content", text: "a", hiddenLines: 0, language: "plain" } }),
        row({ id: 8, nodeId: "call:0:second", verb: "Read", target: "second.ts" }),
      ],
    });

    render(<TraceRows rows={[group]} />);
    fireEvent.click(screen.getByText("3 files"));
    expect(screen.getByText("first.ts")).toBeDefined();

    fireEvent.click(screen.getByText("first.ts"));
    expect(screen.getByText("second.ts")).toBeDefined();
  });

  it("leaves a group's members collapsed when it opens", () => {
    const group = row({
      id: 7,
      nodeId: "call:0:group",
      verb: "Read",
      target: "3 files",
      children: [
        row({ id: 7, nodeId: "call:0:first", verb: "Read", target: "first.ts", event: fileEvent(7), expansion: { type: "content", text: "body", hiddenLines: 0, language: "plain" } }),
      ],
    });

    render(<TraceRows rows={[group]} />);
    fireEvent.click(screen.getByText("3 files"));
    expect(screen.queryByText("body")).toBeNull();
  });

  it("keeps a call expanded by its node id when an earlier row shifts its parent's anchor id", () => {
    const child = row({
      id: 5,
      nodeId: "call:0:call_a",
      verb: "Read",
      target: "src/app.ts",
      event: fileEvent(5),
      expansion: { type: "content", text: "file contents", hiddenLines: 0, language: "plain" },
    });
    const parentBefore = row({ id: 5, nodeId: "turn:0", target: "Work step", startsExpanded: true, children: [child] });

    const view = render(<TraceRows rows={[parentBefore]} />);
    fireEvent.click(screen.getByText("src/app.ts"));
    expect(screen.getByText("file contents")).toBeDefined();

    // A row streamed in ahead of the child gives the turn heading a new anchor
    // id — the child's own id never changes, so its expansion should not care.
    const parentAfter = row({ id: 2, nodeId: "turn:0", target: "Work step", startsExpanded: true, children: [child] });
    view.rerender(<TraceRows rows={[parentAfter]} />);

    expect(screen.getByText("file contents")).toBeDefined();
  });

  it("opens a row from a remembered expansion map without a click", () => {
    const target = row({ id: 7, nodeId: "call:0:first", verb: "Read", target: "first.ts", event: fileEvent(7), expansion: { type: "content", text: "file contents", hiddenLines: 0, language: "plain" } });

    render(<TraceRows rows={[target]} expansionState={new Map([["call:0:first", true]])} />);

    expect(screen.getByText("file contents")).toBeDefined();
  });

  it("reports every toggle back through onExpansionChange, by row key", () => {
    const target = row({ id: 7, nodeId: "call:0:first", verb: "Read", target: "first.ts", event: fileEvent(7), expansion: { type: "content", text: "file contents", hiddenLines: 0, language: "plain" } });
    const changes: Array<[string, boolean]> = [];

    render(<TraceRows rows={[target]} onExpansionChange={(key, expanded) => changes.push([key, expanded])} />);
    fireEvent.click(screen.getByText("first.ts"));

    expect(changes).toEqual([["call:0:first", true]]);
  });

  it("renders an OpenCode todo payload as checklist items, with raw details behind the setting", () => {
    const event: TaskEventView = {
      ...fileEvent(1),
      source: "opencode",
      kind: "tool",
      title: "Todo list",
      presentation: { type: "todo", completed: 1, total: 3, text: "3 steps" },
      rawText: JSON.stringify({
        type: "tool_use",
        part: {
          tool: "todowrite",
          state: {
            input: {
              todos: [
                { content: "Read the files", status: "completed" },
                { content: "Fix the palette", status: "in_progress" },
                { content: "Run the tests", status: "pending" },
              ],
            },
          },
        },
      }),
    };
    const expansion = expansionFromEvent(event);

    expect(expansion?.type).toBe("todo");
    if (expansion?.type !== "todo") throw new Error("expected todo expansion");
    const { container } = render(<TraceRows rows={[row({ target: "3 steps", event, expansion })]} />);
    fireEvent.click(screen.getByText("3 steps"));

    expect(container.querySelectorAll(".trace-todo-item")).toHaveLength(3);
    expect(screen.getByText("Read the files")).toBeDefined();
    expect(screen.getByText("Fix the palette")).toBeDefined();
    expect(screen.getByText("Run the tests")).toBeDefined();
    expect(screen.queryByText("Show technical details")).toBeNull();

    act(() => applyTechnicalDetails(true));
    expect(container.querySelector(".trace-raw-event")?.hasAttribute("open")).toBe(false);
    fireEvent.click(screen.getByText("Show technical details"));
    expect(container.querySelector(".trace-raw-event")?.hasAttribute("open")).toBe(true);
  });

  it("keeps failed results marked as failed", () => {
    const { container } = render(
      <TraceRows rows={[row({ state: "failed", result: "File not found: Cargo.toml" })]} />,
    );
    const failedRow = container.querySelector(".trace-row");

    expect(failedRow?.classList.contains("trace-state-failed")).toBe(true);
    expect(failedRow?.querySelector(".trace-result")?.textContent).toBe("File not found: Cargo.toml");
  });

  it("marks only running row text for the CSS shimmer", () => {
    const { container } = render(
      <TraceRows rows={[row({ state: "running", target: "cargo test" }), row({ id: 2, target: "done" })]} />,
    );

    expect(container.querySelector('[data-running="true"] .trace-target')?.textContent).toBe("cargo test");
    expect(container.querySelectorAll('[data-running="true"]')).toHaveLength(1);
  });

  it("renders a handoff with the destination emphasized and plain context", () => {
    const { container } = render(
      <TraceRows
        rows={[
          row({
            style: "notice",
            marker: "handoff",
            handoff: {
              fromId: "opencode-go/union-alpha",
              toId: "openrouter/stealth/union-alpha",
              earlierRunCount: 1,
              context: "rebuilt",
              briefTier: "verbatim",
            },
          }),
        ]}
      />,
    );

    const marker = container.querySelector(".trace-handoff-marker");
    expect(marker?.querySelector(".trace-handoff-destination")?.tagName).toBe("STRONG");
    expect(marker?.querySelector(".trace-handoff-destination")?.textContent).toBe("openrouter/stealth/union-alpha");
    expect(marker?.querySelector(".trace-handoff-source")?.textContent).toBe("from opencode-go/union-alpha");
    expect(marker?.querySelector(".trace-handoff-context")?.textContent).toBe(
      "Started with a fresh brief built from 1 earlier run and the earlier run's transcript",
    );
    expect(marker?.textContent).toContain("Handed off to");
    expect(marker?.textContent).not.toContain("verbatim");
    expect(marker?.textContent).not.toContain("chars");
    expect(marker?.textContent).not.toContain("events");
  });

  it("names a handoff's accounts by their label, not their id", () => {
    const labels = new Map([
      ["claude-work", "Claude (work)"],
      ["claude", "Claude"],
    ]);
    const { container } = render(
      <ProfileLabels.Provider value={labels}>
        <TraceRows
          rows={[
            row({
              style: "notice",
              marker: "handoff",
              handoff: { fromId: "claude-work", toId: "claude", earlierRunCount: 1, context: "carried" },
            }),
          ]}
        />
      </ProfileLabels.Provider>,
    );

    const marker = container.querySelector(".trace-handoff-marker");
    expect(marker?.querySelector(".trace-handoff-destination")?.textContent).toBe("Claude");
    expect(marker?.querySelector(".trace-handoff-source")?.textContent).toBe("from Claude (work)");
  });

  it("omits empty handoff context and zero counts", () => {
    const { container } = render(
      <TraceRows
        rows={[
          row({
            style: "notice",
            marker: "handoff",
            handoff: {
              fromId: "old-worker",
              toId: "new-worker",
              earlierRunCount: 0,
            },
          }),
        ]}
      />,
    );

    const marker = container.querySelector(".trace-handoff-marker");
    expect(marker?.querySelector(".trace-handoff-context")).toBeNull();
    expect(marker?.textContent).not.toContain("0");
    expect(marker?.textContent).not.toContain("events");
    expect(marker?.textContent).not.toContain("chars");
  });

  it("renders command output as a terminal with an outcome", () => {
    const commandEvent: TaskEventView = {
      ...fileEvent(1),
      kind: "command",
      phase: "failed",
      title: "Run command",
      presentation: { type: "command", command: "cargo test\n--workspace" },
      rawText: JSON.stringify({ tool_response: { stderr: "error: test failed\n" } }),
    };
    const expansion = expansionFromEvent(commandEvent);
    if (expansion?.type !== "command") throw new Error("expected command expansion");

    const { container } = render(<TraceRows rows={[row({ target: "cargo test", event: commandEvent, expansion })]} />);
    fireEvent.click(container.querySelector(".trace-row-main-toggle") as HTMLElement);

    const terminal = container.querySelector(".trace-terminal");
    expect(terminal).toBeDefined();
    expect(terminal?.querySelector(".trace-terminal-label")?.textContent).toBe("Terminal");
    expect(terminal?.querySelector(".trace-terminal-prompt")?.textContent).toBe("$");
    expect(terminal?.querySelector(".trace-terminal-command code")?.textContent).toBe("cargo test\n--workspace");
    expect(terminal?.querySelector(".trace-terminal-command code")?.getAttribute("data-language")).toBe("shell");
    expect(terminal?.querySelector(".trace-terminal-output")?.textContent).toBe("error: test failed\n");
    expect(terminal?.querySelector(".review-content")).toBeNull();
    expect(terminal?.querySelector(".trace-terminal-outcome")?.textContent).toContain("Failed");
  });

  it("opens output at the bottom and stops following after scrolling up", () => {
    const commandEvent: TaskEventView = {
      ...fileEvent(1),
      kind: "command",
      title: "Run command",
      presentation: { type: "command", command: "cargo test" },
    };
    const expansion = expansionFromEvent(commandEvent);
    if (expansion?.type !== "command") throw new Error("expected command expansion");

    const view = render(
      <TraceRows rows={[row({ target: "cargo test", event: commandEvent, expansion: { ...expansion, output: "first\nsecond" } })]} />,
    );
    fireEvent.click(view.container.querySelector(".trace-row-main-toggle") as HTMLElement);

    const output = view.container.querySelector(".trace-terminal-output") as HTMLPreElement;
    Object.defineProperties(output, {
      clientHeight: { configurable: true, value: 100 },
      scrollHeight: { configurable: true, value: 1000 },
    });
    view.rerender(
      <TraceRows rows={[row({ target: "cargo test", event: commandEvent, expansion: { ...expansion, output: "first\nsecond\nthird" } })]} />,
    );
    expect(output.scrollTop).toBe(1000);

    Object.defineProperty(output, "scrollTop", { configurable: true, writable: true, value: 200 });
    fireEvent.scroll(output);
    view.rerender(
      <TraceRows rows={[row({ target: "cargo test", event: commandEvent, expansion: { ...expansion, output: "first\nsecond\nthird\nfourth" } })]} />,
    );
    expect(output.scrollTop).toBe(200);
  });

  it("formats worker prose labels and list items", () => {
    const { container } = render(<TraceRows rows={[proseRow("- **Tests**: pass\n- **Next**: compare")]} />);

    expect(container.querySelectorAll("ul > li")).toHaveLength(2);
    expect(container.querySelector("strong")?.textContent).toBe("Tests");
    expect(container.querySelectorAll("strong")[1]?.textContent).toBe("Next");
  });

  it("formats reasoning prose through the same path", () => {
    const { container } = render(<TraceRows rows={[proseRow("**Reason**: inspect the result", "reasoning")]} />);

    expect(container.querySelector("strong")?.textContent).toBe("Reason");
  });

  it("keeps fenced code literal inside worker prose", () => {
    const { container } = render(<TraceRows rows={[proseRow("```rust\n**not bold**\n```")]} />);
    const code = container.querySelector("pre");

    expect(code?.getAttribute("data-language")).toBe("rust");
    expect(code?.textContent).toBe("**not bold**");
    expect(code?.querySelector("strong")).toBeNull();
  });

  it("does not parse file diffs as markdown", async () => {
    const change: FileChange = {
      blocks: [[{ kind: "removed", text: "- **old**" }, { kind: "added", text: "+ new" }]],
    };
    const diff = row({
      verb: "Edited",
      target: "src/file.ts",
      event: fileEvent(1),
      expansion: { type: "changes", changes: [change] },
    });

    const { container } = render(<TraceRows rows={[diff]} />);
    fireEvent.click(screen.getByText("src/file.ts"));

    await waitFor(() => expect(container.querySelector(".trace-diff .code-diff")).not.toBeNull());
    expect(container.querySelector(".trace-diff ul")).toBeNull();
  });

  it("leaves a plain worker note as the existing trace text", () => {
    const { container } = render(<TraceRows rows={[proseRow("plain note")]} />);
    const target = container.querySelector(".trace-target");

    expect(target?.tagName).toBe("SPAN");
    expect(target?.textContent).toBe("plain note");
    expect(container.querySelector(".markdown-content")).toBeNull();
  });

  it("does not render transport tags from a wrapped file result", () => {
    const output = [
      "<path>/Users/malico/desgn/oga/web/src/oga.css</path>",
      "<type>file</type>",
      "<content>",
      "2001: font-size: 0.75rem;",
    ].join("\n");
    const event = {
      ...fileEvent(1),
      source: "opencode" as const,
      presentation: { type: "file" as const, path: "/Users/malico/desgn/oga/web/src/oga.css" },
      rawText: JSON.stringify({
        type: "tool_use",
        part: {
          type: "tool",
          tool: "read",
          state: { status: "completed", input: { filePath: "/Users/malico/desgn/oga/web/src/oga.css" }, output },
        },
      }),
    };
    const expansion = expansionFromEvent(event);
    expect(expansion?.type).toBe("content");
    if (expansion?.type !== "content") throw new Error("expected content expansion");
    const { container } = render(
      <TraceRows rows={[row({ target: "oga.css", event, expansion })]} />,
    );
    fireEvent.click(screen.getByText("oga.css"));

    expect(container.textContent).toContain("2001: font-size: 0.75rem;");
    expect(container.textContent).not.toMatch(/<\/?(?:path|type|content)>/);
  });

  it("renders an image written on disk through the desktop bridge", async () => {
    const imagePath = "/Users/malico/desgn/inter/logos/export/logo-192.png";
    const invoke = (async (command, args) => {
      if (command !== "read_image_preview") throw new Error(`unexpected command: ${command}`);
      const bytes = Array.from(await Bun.file(String(args?.path)).bytes());
      return { bytes, mime: "image/png" };
    }) as Transport["invoke"];
    setTransport({ invoke, listen: () => undefined });

    try {
      const event = {
        ...fileEvent(1),
        presentation: { type: "file" as const, path: imagePath },
        rawText: JSON.stringify({ tool_result: { output: "image written" } }),
      };
      const expansion = expansionFromEvent(event);
      if (expansion?.type !== "content") throw new Error("expected content expansion");
      const { container } = render(<TraceRows rows={[row({ target: imagePath, event, expansion })]} />);
      fireEvent.click(screen.getByText(imagePath));

      await waitFor(() => expect(container.querySelector(".trace-file-preview-image img")?.getAttribute("src")).toMatch(/^data:image\/png;base64,/));
      const previewButton = container.querySelector(".trace-file-preview-image");
      expect(previewButton).toBeDefined();
      if (!previewButton) throw new Error("expected image preview button");
      fireEvent.click(previewButton);
      await waitFor(() => expect(container.querySelector(".trace-file-preview-modal-image")?.getAttribute("src")).toMatch(/^data:image\/png;base64,/));
    } finally {
      setTransport(tauriTransport);
    }
  });

  it("shows the shared status indicator on a subagent card, and settles it live with no reload", () => {
    const subagent = row({ id: 1, nodeId: "subagent:one", target: "Subagent · Survey crates", state: "running" });
    const { container, rerender } = render(<TraceRows rows={[subagent]} live />);

    expect(container.querySelector(".task-dot-look-running")).not.toBeNull();

    rerender(<TraceRows rows={[{ ...subagent, state: "done" }]} live />);
    expect(container.querySelector(".task-dot-look-running")).toBeNull();
    expect(container.querySelector(".task-dot-look-settled")).not.toBeNull();
  });

  it("shows how many of a group's subagents are still running, and drops the count once none are", () => {
    const group = row({
      id: 1,
      nodeId: "subagents:batch",
      target: "1 of 2 subagents running",
      state: "running",
      children: [
        row({ id: 1, nodeId: "subagent:one", target: "Subagent · A", state: "running" }),
        row({ id: 2, nodeId: "subagent:two", target: "Subagent · B", state: "done" }),
      ],
    });
    const { container, rerender } = render(<TraceRows rows={[group]} live />);

    expect(screen.getByText("1 of 2 subagents running")).toBeDefined();
    expect(container.querySelector(".task-dot-look-running")).not.toBeNull();

    const settled = {
      ...group,
      target: "2 subagents",
      state: "done" as const,
      children: group.children.map((child) => ({ ...child, state: "done" as const })),
    };
    rerender(<TraceRows rows={[settled]} live />);

    expect(screen.getByText("2 subagents")).toBeDefined();
    expect(container.querySelector(".task-dot-look-running")).toBeNull();
  });
});
