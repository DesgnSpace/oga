import { describe, expect, it } from "bun:test";
import type { EventKind, TaskEventView } from "@/bridge/types";
import {
  collectRunChanges,
  RunChangeProjection,
  fileChangeAdded,
  fileChangeFromRaw,
  fileChangeMayContainEdit,
  fileChangeRemoved,
  diffLines,
  relativePath,
  RUN_CHANGES_LINE_LIMIT,
  runChangeSetIsEmpty,
} from "./index";

function event(id: number, kind: EventKind, raw: string): TaskEventView {
  return {
    id,
    taskId: "task",
    source: "claude",
    type: "agent.tool",
    kind,
    phase: "completed",
    title: "Edit",
    rawText: raw,
    createdAt: "2026-08-07T00:00:00Z",
  };
}

function edit(path: string, oldText: string, newText: string): string {
  return JSON.stringify({
    tool_name: "Edit",
    tool_input: { file_path: path, old_string: oldText, new_string: newText },
  });
}

describe("fileChangeFromRaw", () => {
  it("recovers nested edit and diff", () => {
    const change = fileChangeFromRaw(edit("/repo/app.ts", "old", "new"));
    expect(change?.path).toBe("/repo/app.ts");
    expect(fileChangeAdded(change!)).toBe(1);
    expect(fileChangeRemoved(change!)).toBe(1);
  });

  it("keeps each replacement in a multi-edit in order", () => {
    const raw = JSON.stringify({
      tool_name: "MultiEdit",
      tool_input: {
        file_path: "/repo/app.ts",
        edits: [
          { old_string: "let a = 1;", new_string: "let a = 2;" },
          { old_string: "debugger;", new_string: "" },
        ],
      },
    });
    const change = fileChangeFromRaw(raw);
    expect(change?.path).toBe("/repo/app.ts");
    expect(change?.blocks.length).toBe(2);
    expect(fileChangeAdded(change!)).toBe(1);
    expect(fileChangeRemoved(change!)).toBe(2);
  });

  it("treats writes as added and reads as not changes", () => {
    const write = JSON.stringify({ tool_input: { file_path: "new.ts", content: "one\ntwo\n" } });
    const change = fileChangeFromRaw(write);
    expect(fileChangeAdded(change!)).toBe(2);
    const read = JSON.stringify({ tool_input: { file_path: "old.ts" }, tool_response: { content: "one" } });
    expect(fileChangeFromRaw(read)).toBeUndefined();
  });

  it("uses structuredPatch when edit arguments are missing", () => {
    const raw = JSON.stringify({
      tool_response: {
        filePath: "/repo/app.ts",
        structuredPatch: [{ lines: [" const a = 1;", "-const b = 2;", "+const b = 3;", " const c = 4;"] }],
      },
    });
    const change = fileChangeFromRaw(raw);
    expect(change?.path).toBe("/repo/app.ts");
    expect(change?.blocks[0][0].kind).toBe("context");
    expect(change?.blocks[0][1].kind).toBe("removed");
    expect(change?.blocks[0][2].kind).toBe("added");
  });

  it("recovers an edit nested under part.state.input", () => {
    // Shape stored for every provider's tool_use events: the broker normalizes
    // tool calls into `part.state.input` regardless of which CLI produced them.
    const raw = JSON.stringify({
      type: "tool_use",
      part: {
        type: "tool",
        tool: "edit",
        state: {
          status: "completed",
          input: {
            filePath: "/repo/web/src/screens/settings/Settings.tsx",
            oldString: "const enabled = e.target.checked;",
            newString: "const enabled = e.currentTarget.checked;",
          },
        },
      },
    });
    const change = fileChangeFromRaw(raw);
    expect(change?.path).toBe("/repo/web/src/screens/settings/Settings.tsx");
    expect(fileChangeAdded(change!)).toBe(1);
    expect(fileChangeRemoved(change!)).toBe(1);
  });

  it("recovers a Codex apply_patch call from patchText", () => {
    const raw = JSON.stringify({
      type: "tool_use",
      part: {
        type: "tool",
        tool: "apply_patch",
        state: {
          status: "completed",
          input: {
            patchText:
              "*** Begin Patch\n" +
              "*** Update File: /repo/rust/crates/oga-ui/src/state/mod.rs\n" +
              "@@\n" +
              "-#[derive(Debug, Clone, Default, PartialEq, Eq)]\n" +
              "+#[derive(Debug, Clone, PartialEq, Eq)]\n" +
              " pub struct SidebarPreferences {\n" +
              "*** End Patch",
          },
        },
      },
    });
    const change = fileChangeFromRaw(raw);
    expect(change?.path).toBe("/repo/rust/crates/oga-ui/src/state/mod.rs");
    expect(fileChangeRemoved(change!)).toBe(1);
    expect(fileChangeAdded(change!)).toBe(1);
    expect(change?.blocks[0].some((line) => line.kind === "context")).toBe(true);
  });

  it("recovers a Codex apply_patch file addition from patchText", () => {
    const raw = JSON.stringify({
      part: {
        tool: "apply_patch",
        state: {
          input: {
            patchText:
              "*** Begin Patch\n*** Add File: /repo/landing/public/styles.css\n+:root {\n+  --ink: #161616;\n+}\n*** End Patch",
          },
        },
      },
    });
    const change = fileChangeFromRaw(raw);
    expect(change?.path).toBe("/repo/landing/public/styles.css");
    expect(fileChangeAdded(change!)).toBe(3);
    expect(fileChangeRemoved(change!)).toBe(0);
  });

  it("recovers a unified patch from nested result details", () => {
    const raw = JSON.stringify({
      result: {
        details: {
          patch:
            "--- .oga-test/pi-diff.txt\n+++ .oga-test/pi-diff.txt\n@@ -1,1 +1,1 @@\n-status: before\n+status: after\n",
        },
      },
    });
    const change = fileChangeFromRaw(raw);
    expect(change?.path).toBe(".oga-test/pi-diff.txt");
    expect(fileChangeAdded(change!)).toBe(1);
    expect(fileChangeRemoved(change!)).toBe(1);
  });
});

describe("fileChangeMayContainEdit", () => {
  it("matches supported payloads", () => {
    expect(fileChangeMayContainEdit('{"tool_input":{"old_string":"a","new_string":"b"}}')).toBe(true);
    expect(fileChangeMayContainEdit('{"patch":"@@ -1,1 +1,1 @@"}')).toBe(true);
    expect(fileChangeMayContainEdit('{"patchText":"*** Begin Patch\\n*** Update File: a\\n@@\\n-a\\n+b\\n*** End Patch"}')).toBe(
      true,
    );
    expect(fileChangeMayContainEdit('{"tool_input":{"file_path":"/repo/app.ts"}}')).toBe(false);
  });
});

describe("diffLines", () => {
  it("groups removals before additions", () => {
    expect(diffLines("a\nb\nkeep", "x\ny\nkeep").map((line) => line.kind)).toEqual([
      "removed",
      "removed",
      "added",
      "added",
      "context",
    ]);
  });
});

describe("collectRunChanges", () => {
  it("shares a file across repeated edits and ignores duplicate payloads", () => {
    const first = edit("src/a.ts", "one", "ONE");
    const set = collectRunChanges([event(1, "tool", first), event(2, "tool", first)], "/repo");
    expect(set.files.length).toBe(1);
    expect(set.files[0].edits).toBe(1);
    expect(set.files[0].path).toBe("src/a.ts");
  });

  it("merges absolute and relative paths into one file", () => {
    const set = collectRunChanges(
      [
        event(1, "tool", edit("/repo/src/a.ts", "one", "ONE")),
        event(2, "tool", edit("src/a.ts", "two", "TWO")),
      ],
      "/repo",
    );
    expect(set.files[0].path).toBe("src/a.ts");
    expect(set.files[0].edits).toBe(2);
  });

  it("keeps files in first-touch order", () => {
    const set = collectRunChanges(
      [
        event(1, "tool", edit("z.ts", "a", "b")),
        event(2, "tool", edit("a.ts", "c", "d")),
        event(3, "tool", edit("z.ts", "e", "f")),
      ],
      "/repo",
    );
    expect(set.files.map((file) => file.path)).toEqual(["z.ts", "a.ts"]);
  });

  it("does not count retry payloads", () => {
    const raw = edit("src/a.ts", "one", "ONE");
    expect(runChangeSetIsEmpty(collectRunChanges([event(1, "retry", raw)], "/repo"))).toBe(true);
  });

  it("counts changes without paths as unmatched", () => {
    const set = collectRunChanges(
      [
        event(1, "tool", JSON.stringify({ tool_input: { old_string: "x", new_string: "y" } })),
        event(2, "tool", edit("a.ts", "one", "ONE")),
      ],
      "/repo",
    );
    expect(set.unmatched).toBe(1);
    expect(set.files[0].path).toBe("a.ts");
  });

  it("treats whole-file writes as all added", () => {
    const raw = JSON.stringify({ tool_name: "Write", tool_input: { file_path: "src/new.ts", content: "one\ntwo" } });
    const set = collectRunChanges([event(1, "file", raw)], "/repo");
    expect(set.files[0].path).toBe("src/new.ts");
    expect(set.files[0].added).toBe(2);
    expect(set.files[0].removed).toBe(0);
  });

  it("treats deleting all content as all removed", () => {
    const set = collectRunChanges([event(1, "tool", edit("src/gone.ts", "one\ntwo", ""))], "/repo");
    expect(set.files[0].added).toBe(0);
    expect(set.files[0].removed).toBe(2);
  });

  it("flags shortened payloads", () => {
    const raw = edit("src/huge.ts", "before", "after …[truncated: kept 6 of 900000 bytes]");
    const set = collectRunChanges([event(1, "tool", raw)], "/repo");
    expect(set.files[0].shortened).toBe(true);
  });

  it("keeps whole blocks and counts hidden lines for long stacks", () => {
    const events = Array.from({ length: 40 }, (_, id) => {
      const old = Array.from({ length: 20 }, (_, line) => `old ${id}-${line}`).join("\n");
      const next = Array.from({ length: 20 }, (_, line) => `new ${id}-${line}`).join("\n");
      return event(id, "tool", edit("src/big.ts", old, next));
    });
    const set = collectRunChanges(events, "/repo");
    const file = set.files[0];
    const drawn = file.change.blocks.reduce((sum, block) => sum + block.length, 0);
    expect(file.added).toBe(800);
    expect(file.removed).toBe(800);
    expect(drawn + file.hiddenLines).toBe(1600);
    expect(drawn).toBeGreaterThanOrEqual(RUN_CHANGES_LINE_LIMIT);
    expect(drawn).toBeLessThan(RUN_CHANGES_LINE_LIMIT + 40);
  });
});

describe("RunChangeProjection", () => {
  it("matches a full rebuild after an append and renews only the file that changed", () => {
    const events = [
      event(1, "tool", edit("src/a.ts", "one", "ONE")),
      event(3, "tool", edit("src/b.ts", "one", "ONE")),
    ];
    const projection = new RunChangeProjection();
    const first = projection.update(events, "/repo");
    events.push(event(2, "tool", edit("src/a.ts", "two", "TWO")));

    const incremental = projection.update(events, "/repo");
    expect(incremental).toEqual(collectRunChanges(events, "/repo"));
    expect(incremental.files[0]).not.toBe(first.files[0]);
    expect(incremental.files[1]).toBe(first.files[1]);
  });

  it("rebuilds after an earlier page replaces the event array", () => {
    const recent = [event(2, "tool", edit("src/a.ts", "two", "TWO"))];
    const projection = new RunChangeProjection();
    projection.update(recent, "/repo");

    const complete = [event(1, "tool", edit("src/a.ts", "one", "ONE")), ...recent];
    expect(projection.update(complete, "/repo")).toEqual(collectRunChanges(complete, "/repo"));
  });
});

/**
 * Rows recorded from the write probes each provider ran against this repo:
 * every one created a two-line file and then changed one of its lines, so a
 * run that reports its work faithfully projects one file at `+3/-1`.
 */
describe("recorded write probes", () => {
  const PROBE_CWD = "/Users/malico/desgn/oga";

  function acpCall(id: number, title: string, path: string, raw: string): TaskEventView {
    return {
      id,
      taskId: "task",
      source: "claude",
      type: "agent.tool_call_update",
      kind: "file",
      phase: "completed",
      title,
      presentation: { type: "file", path },
      rawText: raw,
      createdAt: "2026-09-17T15:28:00Z",
    };
  }

  it("counts a Claude write and the edit after it once each", () => {
    const path = `${PROBE_CWD}/examples/task-event-probes/claude/event-sample.txt`;
    const set = collectRunChanges(
      [
        // The write: the agent's diff names the new body and nothing it replaced.
        acpCall(1, "Edit file", path, JSON.stringify({
          content: [{ type: "diff", path, newText: "provider=claude\nphase=created\n" }],
          rawInput: { file_path: path, content: "provider=claude\nphase=created\n" },
        })),
        // Its result repeats the body it created, which is the same two lines.
        acpCall(2, "Edit file", path, JSON.stringify({
          _meta: {
            claudeCode: {
              toolResponse: { type: "create", filePath: path, content: "provider=claude\nphase=created\n", structuredPatch: [] },
            },
          },
        })),
        // The edit, as the agent's diff and as the arguments it passed.
        acpCall(3, "Edit file", path, JSON.stringify({
          content: [{ type: "diff", path, oldText: "phase=created", newText: "phase=updated" }],
          rawInput: { file_path: path, old_string: "phase=created", new_string: "phase=updated" },
        })),
        // The same edit again, wrapped in a line it did not touch.
        acpCall(4, "Edit file", path, JSON.stringify({
          content: [
            { type: "diff", path, oldText: "provider=claude\nphase=created", newText: "provider=claude\nphase=updated" },
          ],
          _meta: {
            claudeCode: {
              toolResponse: {
                filePath: path,
                oldString: "phase=created",
                newString: "phase=updated",
                structuredPatch: [{ lines: [" provider=claude", "-phase=created", "+phase=updated"] }],
              },
            },
          },
        })),
      ],
      PROBE_CWD,
    );

    expect(set.files.map((file) => file.path)).toEqual(["examples/task-event-probes/claude/event-sample.txt"]);
    expect(set.files[0].added).toBe(3);
    expect(set.files[0].removed).toBe(1);
  });

  it("reads a Claude write off its result when the row carrying the diff is gone", () => {
    const path = `${PROBE_CWD}/examples/task-event-probes/claude/event-sample.txt`;
    const set = collectRunChanges(
      [
        acpCall(1, "Edit file", path, JSON.stringify({
          _meta: {
            claudeCode: {
              toolResponse: { type: "create", filePath: path, content: "provider=claude\nphase=created\n", structuredPatch: [] },
            },
          },
        })),
      ],
      PROBE_CWD,
    );

    expect(set.files[0].added).toBe(2);
    expect(set.files[0].removed).toBe(0);
  });

  it("leaves a file Claude only read out of the list, body and all", () => {
    const path = `${PROBE_CWD}/rust/Cargo.toml`;
    const set = collectRunChanges(
      [
        acpCall(1, "Read file", path, JSON.stringify({
          _meta: {
            claudeCode: {
              toolResponse: { type: "text", file: { filePath: path, content: '[workspace]\nresolver = "2"\n', totalLines: 2 } },
            },
          },
        })),
      ],
      PROBE_CWD,
    );

    expect(runChangeSetIsEmpty(set)).toBe(true);
  });

  it("keeps an OpenCode write at one file when its patch and its diff agree", () => {
    const path = `${PROBE_CWD}/examples/task-event-probes/opencode/event-sample.txt`;
    const set = collectRunChanges(
      [
        acpCall(1, "Edit file", path, JSON.stringify({
          rawInput: {
            patchText:
              "*** Begin Patch\n*** Add File: examples/task-event-probes/opencode/event-sample.txt\n+provider=opencode\n+phase=created\n*** End Patch",
          },
        })),
        acpCall(2, "Edit file", path, JSON.stringify({
          rawOutput: {
            metadata: {
              diff: `--- ${path}\n+++ ${path}\n@@ -0,0 +1,2 @@\n+provider=opencode\n+phase=created\n`,
            },
          },
        })),
        acpCall(3, "Edit file", path, JSON.stringify({
          rawInput: {
            patchText:
              "*** Begin Patch\n*** Update File: examples/task-event-probes/opencode/event-sample.txt\n@@\n-phase=created\n+phase=updated\n*** End Patch",
          },
        })),
      ],
      PROBE_CWD,
    );

    expect(set.files.length).toBe(1);
    expect(set.files[0].added).toBe(3);
    expect(set.files[0].removed).toBe(1);
  });

  it("lists a file an Antigravity or Codex run names without its lines", () => {
    const antigravity = `${PROBE_CWD}/examples/task-event-probes/antigravity/event-sample.txt`;
    const codex = `${PROBE_CWD}/examples/task-event-probes/codex/event-sample.txt`;
    const set = collectRunChanges(
      [
        acpCall(1, "Edit file", antigravity, JSON.stringify({ rawInput: { file_path: antigravity } })),
        acpCall(2, "Edit file", antigravity, JSON.stringify({ rawOutput: "Create event sample file" })),
        acpCall(3, "Edit file", codex, JSON.stringify({
          type: "item.completed",
          item: { id: "item_1", type: "file_change", changes: [{ path: codex, kind: "add" }] },
        })),
      ],
      PROBE_CWD,
    );

    expect(set.files.map((file) => file.path)).toEqual([
      "examples/task-event-probes/antigravity/event-sample.txt",
      "examples/task-event-probes/codex/event-sample.txt",
    ]);
    expect(set.files.every((file) => file.added === 0 && file.removed === 0)).toBe(true);
    expect(set.files[0].edits).toBe(1);
  });

  it("reads a Pi write from the arguments it passed", () => {
    const path = "examples/task-event-probes/pi/event-sample.txt";
    const set = collectRunChanges(
      [
        acpCall(1, "Write file", path, JSON.stringify({
          type: "tool_execution_start",
          toolName: "write",
          args: { path, content: "provider=pi\nphase=created\n" },
        })),
      ],
      PROBE_CWD,
    );

    expect(set.files[0].path).toBe(path);
    expect(set.files[0].added).toBe(2);
    expect(set.files[0].removed).toBe(0);
  });

  it("leaves a file a run only read out of the list", () => {
    const path = `${PROBE_CWD}/examples/task-event-probes/pi/event-sample.txt`;
    const set = collectRunChanges(
      [
        acpCall(1, "Read file", path, JSON.stringify({
          type: "tool_execution_start",
          toolName: "read",
          args: { path },
        })),
      ],
      PROBE_CWD,
    );

    expect(runChangeSetIsEmpty(set)).toBe(true);
  });
});

describe("relativePath", () => {
  it("does not confuse sibling directories", () => {
    expect(relativePath("/repo-backup/a", "/repo")).toBe("/repo-backup/a");
    expect(relativePath("/repo/a", "/repo/")).toBe("a");
  });
});
