import { afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { resetFeedsForTests } from "@/bridge/events";
import { setTransport } from "@/bridge/transport";
import type { Task, TaskDiff, TaskEventView } from "@/bridge/types";
import type { TaskTitleBarInfo } from "@/shell/TitleBar";
import { storeChangesSource, type ChangesSource } from "@/state/changed-files-preferences";
import { resetReviewCommentsForTests } from "@/state/review-comments";
import { resetReviewedFilesForTests } from "@/state/reviewed-files";
import { toast } from "@/state/toast";
import { RunChangeProjection } from "@/domain/changes";
import { RunChangeByTurnProjection } from "@/domain/changes/grouped";
import { ChangedFilesPanel } from "./ChangedFiles";
import { TaskDetail } from "./TaskDetail";

const PATCH = "@@ -40,3 +40,3 @@\n const first = 1;\n-const answer = 41;\n+const answer = 42;\n const last = 3;\n";

function task(id: string, extra: Partial<Task> = {}): Task {
  return {
    id, profileId: "claude", model: "opus", cwd: "/repo", state: "running", prompt: "Answer it", output: "",
    createdAt: "2026-08-31T10:00:00Z", updatedAt: "2026-08-31T10:05:00Z",
    scope: { read: ["**"], write: ["**"] }, canDelegate: false, ...extra,
  };
}

function gitDiff(patch: string): TaskDiff {
  return {
    basis: "working_tree",
    truncated: false,
    files: [
      { path: "src/answer.ts", status: "modified", added: 1, removed: 1, tooLarge: false, patch },
      { path: "src/other.ts", status: "modified", added: 1, removed: 0, tooLarge: false, patch: "@@ -1,0 +1,1 @@\n+const other = 1;\n" },
    ],
  };
}

function edit(id: number, taskId: string, oldText: string, newText: string): TaskEventView {
  return {
    id, taskId, type: "agent.tool_use", title: "Edit", source: "claude", kind: "tool", phase: "completed",
    createdAt: `2026-08-31T10:0${id}:00Z`,
    rawText: JSON.stringify({ tool_input: { file_path: "/repo/src/answer.ts", old_string: oldText, new_string: newText } }),
  };
}

interface Sent {
  call: string;
  text: string;
}

interface Page {
  sent: Sent[];
  /** What the next read of the checkout answers. */
  setPatch: (patch: string) => void;
  /** Fails every send until it is set back. */
  setOffline: (offline: boolean) => void;
}

/** Opens a task page with its changed files showing. */
async function open(current: Task, source: ChangesSource, events: TaskEventView[] = []): Promise<Page> {
  storeChangesSource(source);
  const sent: Sent[] = [];
  let patch = PATCH;
  let offline = false;
  setTransport({
    invoke: async (command: string, args?: Record<string, unknown>) => {
      const page = { task: current, events, cursor: events.length, hasEarlier: false };
      if (command === "broker_watch_task") return page as never;
      if (command !== "broker_call") throw { message: `no handler for ${command}` };
      // SAFETY: broker_call requests always carry a call object.
      const { call, request } = args?.call as { call: string; request?: { answer?: string; instruction?: string; queue?: string } };
      if (call === "task") return current as never;
      if (call === "taskEvents") return page as never;
      if (call === "taskBranches") return { branches: ["main"], default: "main" } as never;
      if (call === "taskDiff") return gitDiff(patch) as never;
      if (["replyTask", "steerTask", "resumeTask"].includes(call)) {
        if (offline) throw { message: "connection refused" };
        sent.push({ call: request?.queue ? "queue" : call, text: request?.answer ?? request?.instruction ?? "" });
        return { id: current.id } as never;
      }
      throw { message: `no handler for ${call}` };
    },
    listen: () => {},
  });
  let header: TaskTitleBarInfo | undefined;
  render(<TaskDetail taskId={current.id} onHeader={(info) => { header = info; }} onFocusRequestConsumed={() => {}} />);
  await waitFor(() => expect(header).toBeTruthy());
  act(() => header!.onToggleChanges());
  await screen.findByTitle("src/answer.ts");
  return {
    sent,
    setPatch: (next) => { patch = next; },
    setOffline: (next) => { offline = next; },
  };
}

function heading(path: string): HTMLElement {
  return screen.getByTitle(path).closest("button")!;
}

/** The code the diff viewer drew, which lives in a shadow root of its own. */
function drawnLines(): HTMLElement[] {
  const root = document.querySelector("diffs-container")?.shadowRoot;
  return [...(root?.querySelectorAll<HTMLElement>("[data-content] [data-line]") ?? [])];
}

async function openDiff(): Promise<void> {
  fireEvent.click(heading("src/answer.ts"));
  await waitFor(() => expect(drawnLines().length).toBeGreaterThan(0), { timeout: 5_000 });
}

/** Points at a line, presses the button that appears beside it, and lets go. */
async function pressCommentButton(text: string, dragTo = text): Promise<void> {
  const lineWith = (words: string) => drawnLines().find((candidate) => candidate.textContent!.includes(words))!;
  const line = lineWith(text);
  const pointer = { bubbles: true, composed: true, pointerType: "mouse", pointerId: 1, button: 0 };
  fireEvent.pointerMove(line, pointer);
  const root = document.querySelector("diffs-container")!.shadowRoot!;
  const button = root.querySelector<HTMLElement>("[aria-label='Comment on this line']")!;
  fireEvent.pointerDown(button, pointer);
  // jsdom lays nothing out, so it cannot say what is under the pointer.
  const released = lineWith(dragTo);
  document.elementFromPoint = () => released;
  Reflect.set(root, "elementFromPoint", () => released);
  fireEvent.pointerUp(button, pointer);
  await screen.findByPlaceholderText("Say what should change…");
}

function commentBox(): HTMLTextAreaElement {
  return screen.getByPlaceholderText<HTMLTextAreaElement>("Say what should change…");
}

function saveComment(text: string): void {
  fireEvent.change(commentBox(), { target: { value: text } });
  fireEvent.keyDown(commentBox(), { key: "Enter", metaKey: true });
}

function replyBox(): HTMLTextAreaElement {
  return document.querySelector<HTMLTextAreaElement>(".composer-input")!;
}

const PREFACE = "Comments on your changes. Lines may have moved since, so find each one by its quote.";

describe("commenting on changed files", () => {
  beforeEach(resetFeedsForTests);
  afterEach(() => {
    act(() => toast.clear());
    cleanup();
    resetReviewCommentsForTests();
    resetReviewedFilesForTests();
    storeChangesSource("run");
  });

  it("sends line and file comments in one message, and keeps them when the send fails", async () => {
    const page = await open(task("send"), "uncommitted");
    await openDiff();
    await pressCommentButton("answer = 42");
    saveComment("Name this constant.");
    fireEvent.click(screen.getByRole("button", { name: "Comment on src/other.ts" }));
    saveComment("Is this file needed?");

    fireEvent.click(screen.getByRole("button", { name: "Add 2 comments to message" }));
    await waitFor(() => expect(document.activeElement).toBe(replyBox()));
    expect(screen.queryByRole("button", { name: /to message$/ })).toBeNull();
    const tray = within(document.querySelector<HTMLElement>(".composer-tray")!);
    expect(tray.getByText("On answer.ts, other.ts")).toBeTruthy();

    page.setOffline(true);
    fireEvent.keyDown(replyBox(), { key: "Enter", metaKey: true });
    await waitFor(() => expect(toast.snapshot.some((record) => record.title.startsWith("Couldn't"))).toBe(true));
    expect(tray.getByText("On answer.ts, other.ts")).toBeTruthy();

    page.setOffline(false);
    fireEvent.change(replyBox(), { target: { value: "Two things:" } });
    fireEvent.keyDown(replyBox(), { key: "Enter", metaKey: true });
    await waitFor(() => expect(page.sent).toEqual([{
      call: "steerTask",
      text: [
        "Two things:", PREFACE,
        "src/answer.ts:41\n> const answer = 42;\n\nName this constant.",
        "src/other.ts (whole file)\n\nIs this file needed?",
      ].join("\n\n"),
    }]));
    await waitFor(() => expect(tray.queryByText("On answer.ts, other.ts")).toBeNull());
    expect(screen.queryByText("Name this constant.")).toBeNull();
  });

  it("says once that comments are not being saved, and takes it back when they are", async () => {
    await open(task("full"), "uncommitted");
    const commentOnFile = (path: string, text: string) => {
      fireEvent.click(screen.getByRole("button", { name: `Comment on ${path}` }));
      saveComment(text);
    };
    const warnings = () => toast.snapshot.filter((record) => record.title === "Couldn't save your comments");
    const full = spyOn(Object.getPrototypeOf(window.localStorage), "setItem").mockImplementation(() => {
      throw new DOMException("The quota has been exceeded.", "QuotaExceededError");
    });
    try {
      commentOnFile("src/other.ts", "Is this file needed?");
      commentOnFile("src/other.ts", "Then delete it.");
      expect(warnings()).toHaveLength(1);
      expect(screen.getByText("Is this file needed?")).toBeTruthy();
    } finally {
      full.mockRestore();
    }

    commentOnFile("src/other.ts", "Or rename it.");

    expect(warnings()).toHaveLength(0);
    const stored = window.localStorage.getItem("oga:review-comments");
    for (const text of ["Is this file needed?", "Then delete it.", "Or rename it."]) expect(stored).toContain(text);
  });

  it("never sends a line number for a diff that has none", async () => {
    const edits = [
      edit(1, "unnumbered", "const a = 1;", "const a = 2;"),
      edit(2, "unnumbered", "const b = 1;", "const b = 2;"),
    ];
    const page = await open(task("unnumbered", { state: "failed" }), "run", edits);
    await openDiff();
    await pressCommentButton("b = 2");
    saveComment("Why 2?");
    expect(document.querySelectorAll(".review-comment")).toHaveLength(1);

    fireEvent.click(screen.getByRole("button", { name: "Add 1 comment to message" }));
    fireEvent.keyDown(replyBox(), { key: "Enter", metaKey: true });
    await waitFor(() => expect(page.sent).toEqual([{
      call: "resumeTask",
      text: `${PREFACE}\n\nsrc/answer.ts\n> const b = 2;\n\nWhy 2?`,
    }]));
  });

  it("keeps a comment on its line as the line moves, and says when the line changed", async () => {
    const page = await open(task("moves"), "uncommitted");
    await openDiff();
    await pressCommentButton("answer = 42");
    saveComment("Name this constant.");

    page.setPatch(PATCH.replace("@@ -40,3 +40,3 @@", "@@ -40,3 +60,3 @@"));
    fireEvent.click(screen.getByRole("button", { name: "Refresh changed files" }));
    await waitFor(() => expect(document.querySelector(".review-comment")?.closest("[slot]")?.getAttribute("slot"))
      .toBe("annotation-additions-61"));
    expect(screen.queryByText("Line has changed")).toBeNull();

    page.setPatch(PATCH.replace("answer = 42", "answer = 43"));
    fireEvent.click(screen.getByRole("button", { name: "Refresh changed files" }));
    await waitFor(() => expect(screen.getByText("Line has changed")).toBeTruthy());
    expect(screen.getByText("Name this constant.")).toBeTruthy();
    expect(screen.getByText("const answer = 42;")).toBeTruthy();
    await waitFor(() => expect(drawnLines().some((line) => line.textContent!.includes("answer = 43"))).toBe(true));
  });

  it("types in the box without setting off review keys, and Escape closes only the box", async () => {
    await open(task("typing"), "uncommitted");
    fireEvent.click(screen.getByRole("button", { name: "Full screen" }));
    const review = within(await screen.findByRole("dialog"));
    const row = review.getAllByTitle("src/answer.ts").map((name) => name.closest("button")!)
      .find((button) => button.hasAttribute("aria-expanded"))!;
    row.focus();
    fireEvent.keyDown(row, { key: "j" });
    fireEvent.keyDown(document.activeElement!, { key: "c" });
    const box = await review.findByPlaceholderText<HTMLTextAreaElement>("Say what should change…");
    expect(document.activeElement).toBe(box);

    fireEvent.change(box, { target: { value: "half a thou" } });
    fireEvent.keyDown(box, { key: "r" });
    expect(review.getByText("0 of 2 reviewed")).toBeTruthy();

    fireEvent.keyDown(box, { key: "Escape" });
    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(review.queryByPlaceholderText("Say what should change…")).toBeNull();

    fireEvent.keyDown(document.activeElement!, { key: "c" });
    expect((await review.findByPlaceholderText<HTMLTextAreaElement>("Say what should change…")).value).toBe("half a thou");
  });

  it("leaves comments out of the answer to an Allow or Refuse question", async () => {
    const asked: TaskEventView = {
      id: 1, taskId: "permission", type: "permission_asked", title: "Waiting", detail: "Allow it?",
      source: "broker", kind: "lifecycle", phase: "info", createdAt: "2026-08-31T10:01:00Z",
    };
    const page = await open(task("permission", { state: "needs_input", question: "Allow it?" }), "uncommitted", [asked]);
    fireEvent.click(screen.getByRole("button", { name: "Comment on src/other.ts" }));
    saveComment("Drop this.");
    fireEvent.click(screen.getByRole("button", { name: "Add 1 comment to message" }));

    fireEvent.change(replyBox(), { target: { value: "yes" } });
    fireEvent.keyDown(replyBox(), { key: "Enter", metaKey: true });
    await waitFor(() => expect(page.sent).toEqual([{ call: "replyTask", text: "yes" }]));
    expect(document.querySelector(".composer-tray")!.textContent).toContain("On other.ts");
  });

  it("leaves comments out of an answer until it is known what the worker asked", async () => {
    const page = await open(task("unknown", { state: "needs_input", question: "Allow it?" }), "uncommitted");
    fireEvent.click(screen.getByRole("button", { name: "Comment on src/other.ts" }));
    saveComment("Drop this.");
    fireEvent.click(screen.getByRole("button", { name: "Add 1 comment to message" }));

    fireEvent.change(replyBox(), { target: { value: "allow" } });
    fireEvent.keyDown(replyBox(), { key: "Enter", metaKey: true });
    await waitFor(() => expect(page.sent).toEqual([{ call: "replyTask", text: "allow" }]));
  });

  it("quotes every line of a dragged range", async () => {
    const page = await open(task("range"), "uncommitted");
    await openDiff();
    await pressCommentButton("answer = 42", "last = 3");
    saveComment("Merge these.");
    fireEvent.click(screen.getByRole("button", { name: "Add 1 comment to message" }));
    fireEvent.keyDown(replyBox(), { key: "Enter", metaKey: true });
    await waitFor(() => expect(page.sent.map(({ text }) => text)).toEqual([
      `${PREFACE}\n\nsrc/answer.ts:41-42\n> const answer = 42;\n> const last = 3;\n\nMerge these.`,
    ]));
  });

  for (const grouped of [false, true]) {
    it(`follows a run that is still editing${grouped ? ", grouped by turn" : ""}`, async () => {
      const turn = (turnId: number, event: TaskEventView) => ({ ...event, turnId });
      const events = [turn(1, edit(1, "live", "const a = 1;", "const a = 2;"))];
      const files = new RunChangeProjection();
      const turns = new RunChangeByTurnProjection();
      const panel = () => (
        <ChangedFilesPanel
          taskId="live" source="run" onSourceChange={() => {}} onBaseChange={() => {}} branches={[]}
          groupByTurn={grouped} onGroupByTurn={() => {}} sort="folder" onSortChange={() => {}} onReload={() => {}}
          changes={files.update(events, "/repo")} turns={grouped ? turns.update(events, "/repo") : undefined}
          loading={false} live hasEarlier={false} loadingEarlier={false} onLoadEarlier={() => {}}
          onCommentsAdded={() => {}} onClose={() => {}} onExpand={() => {}} width={380}
          onResizeStart={() => {}} onResetWidth={() => {}} onResizeStep={() => {}}
        />
      );
      const { rerender } = render(panel());
      await openDiff();
      await pressCommentButton("a = 2");
      saveComment("Why 2?");

      events.push(turn(1, edit(2, "live", "const b = 1;", "const b = 2;")));
      rerender(panel());
      await waitFor(() => expect(drawnLines().some((line) => line.textContent!.includes("b = 2"))).toBe(true));
      expect(screen.queryByText("Line has changed")).toBeNull();

      events.push(turn(grouped ? 2 : 1, edit(3, "live", "const a = 2;", "const a = 3;")));
      rerender(panel());
      await waitFor(() => expect(screen.getByText("Line has changed")).toBeTruthy());
      expect(screen.getAllByText("Why 2?")).toHaveLength(1);
    });
  }
});
