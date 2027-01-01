import { describe, expect, test } from "bun:test";
import {
  archiveBranchSuccess,
  archiveSuccess,
  canCancel,
  canComplete,
  canHandoff,
  canPause,
  canResume,
  explainBlocked,
} from "./Actions";
import { openRequest } from "./transcriptModel";
import type { ArchiveTaskResponse, Task, TaskCompletion, TaskScope } from "@/bridge/types";

function scope(read: string[], write: string[]): TaskScope {
  return { read, write };
}

function completion(
  code: TaskCompletion["code"],
  reason: string | undefined,
  suggestedScope: TaskScope | undefined,
): TaskCompletion {
  return { blocked: true, code, reason, suggestedScope };
}

describe("canCancel / canComplete", () => {
  test("every unfinished state can be marked completed", () => {
    const states: Task["state"][] = [
      "queued",
      "pending",
      "running",
      "needs_input",
      "answered",
      "blocked",
      "failed",
      "cancelled",
    ];
    for (const state of states) {
      expect(canComplete({ state })).toBe(true);
    }
    expect(canComplete({ state: "completed" })).toBe(false);
  });

  test("cancellable states exclude answered and completed", () => {
    expect(canCancel({ state: "running" })).toBe(true);
    expect(canCancel({ state: "answered" })).toBe(false);
    expect(canCancel({ state: "completed" })).toBe(false);
  });
});

describe("canPause / canResume", () => {
  test("only a running task can be paused", () => {
    expect(canPause({ state: "running" })).toBe(true);
    expect(canPause({ state: "queued" })).toBe(false);
    expect(canPause({ state: "cancelled" })).toBe(false);
    expect(canPause({ state: "completed" })).toBe(false);
  });

  test("only a paused (cancelled) task can be resumed", () => {
    expect(canResume({ state: "cancelled" })).toBe(true);
    expect(canResume({ state: "running" })).toBe(false);
    expect(canResume({ state: "completed" })).toBe(false);
    expect(canResume({ state: "failed" })).toBe(false);
  });
});

describe("canHandoff", () => {
  test("allows every unfinished task while keeping completed tasks settled", () => {
    for (const state of ["queued", "pending", "running", "needs_input", "answered", "blocked", "failed", "cancelled"] as const) {
      expect(canHandoff({ state })).toBe(true);
    }
    expect(canHandoff({ state: "completed" })).toBe(false);
  });
});

describe("openRequest", () => {
  const events = (...types: string[]) => types.map((type, id) => ({ id, type }));

  test("offers allow and refuse only while the worker waits on the step it asked about", () => {
    expect(openRequest({ state: "needs_input" }, events("agent.tool_call", "permission_asked"))?.kind).toBe("permission");
    expect(openRequest({ state: "running" }, events("permission_asked", "permission_replied"))).toBeUndefined();
  });

  test("a question from a run that has since stopped is answered with words, not buttons", () => {
    expect(openRequest({ state: "needs_input" }, events("permission_asked", "permission_replied", "needs_input"))?.kind).toBe("question");
    expect(openRequest({ state: "needs_input" }, events("permission_asked", "run_interrupted"))?.kind).toBe("question");
    expect(openRequest({ state: "needs_input" }, events("needs_input"))?.kind).toBe("question");
  });
});

describe("explainBlocked", () => {
  test("a permission denial names only the newly-suggested write scope", () => {
    const current = scope(["**"], ["src/**"]);
    const suggested = scope(["**"], ["src/**", "docs/**"]);
    const explanation = explainBlocked({ completion: completion("permission_denied", undefined, suggested), scope: current });
    expect(explanation.deniedPaths).toEqual(["docs/**"]);
    expect(explanation.suggestedScope).toEqual(suggested);
    expect(explanation.headline).not.toContain("permission_denied");
  });

  test("a task that never started says which prerequisite ended, not that a worker stopped", () => {
    const { headline, reason } = explainBlocked({
      completion: { ...completion("cancelled", "did not start: Draft the menu ended cancelled", undefined), dependencyBlocked: true },
    });
    expect(headline).toBe("This task didn't start because “Draft the menu” was cancelled.");
    expect(reason).toBeUndefined();
  });

  test("a prerequisite with no title is not named by its id", () => {
    const { headline } = explainBlocked({
      completion: {
        ...completion("cancelled", "prerequisite 0b7f3c1e-5a52-4f0e-9d3a-6f2f1f1c9a10 ended failed; waiting for it to finish", undefined),
        dependencyBlocked: true,
      },
    });
    expect(headline).toBe("This task didn't start because a task it waits for failed.");
  });

  test("a failed checkout, which leaves only an error, still says why", () => {
    const explanation = explainBlocked({ error: "could not prepare checkout: branch 'menu' is already in use" });
    expect(explanation.headline).toContain("checkout");
    expect(explanation.reason).toBe("Branch 'menu' is already in use");
  });

  test("a restart is named as the cause, with what Oga tried since", () => {
    const explanation = explainBlocked({
      completion: completion(
        "worker_error",
        "Stopped when Oga restarted. Picked up 3 times without getting any further, so Oga stopped trying.",
        undefined,
      ),
    });
    expect(explanation.headline).toBe("The run was interrupted when Oga restarted.");
    expect(explanation.reason).toBe("Picked up 3 times without getting any further, so Oga stopped trying.");
  });

  const wrapped = (cause: string) =>
    `The worker stopped partway through (${cause}). Some of the work may already be done, so Oga didn't start it over; resume the task to continue.`;

  test.each([
    [wrapped("the agent answered session/prompt with an error: Internal error: the oven model is busy"), "The oven model is busy"],
    ["could not spawn provider in /repo/kitchen: No such file or directory (os error 2)", "No such file or directory"],
    ["the agent last wrote: pan not found", "Pan not found"],
    ["(no final message: the provider stream carried no assistant text)", undefined],
    ["exit 1", undefined],
    ["HTTP 500 internal_server_error", undefined],
  ])("shows the useful part of %p and keeps the rest as technical detail", (stored, reason) => {
    const explanation = explainBlocked({ completion: completion("worker_error", stored, undefined) });
    expect(explanation.reason).toBe(reason);
    expect(explanation.rawReason).toBe(stored);
  });

  test("a dropped connection reads as one when the worker reports it as its own error", () => {
    const lost = explainBlocked({
      completion: completion("worker_error", wrapped("the agent answered session/prompt with an error: Connection reset by peer"), undefined),
    });
    expect(lost.headline).toBe(explainBlocked({ completion: completion("network", undefined, undefined) }).headline);
    expect(lost.reason).toBe("Connection reset by peer");
  });

  test.each([
    ["auth", "This worker needs you to sign in again (login expired). Sign in to that account, then resume the task."],
    ["unfinished", "The worker ended its run without a reply, so Oga can't tell whether the task is done. Resume the task so it can finish."],
    ["rate_limit", "This worker's account reached its usage limit. Oga waits for the usage to reset, then runs the task again."],
    ["timeout", "provider run timed out"],
  ] as const)("%s does not say the same thing twice", (code, stored) => {
    const { headline, reason } = explainBlocked({ completion: completion(code, stored, undefined) });
    expect(headline).not.toBe("The worker stopped before it could finish.");
    expect(reason ?? "").not.toContain(headline.replace(/\.$/, ""));
    expect(reason ?? "").not.toMatch(/usage|timed out|sign in again/);
  });

  test("a long reason is one short line, with the full text kept", () => {
    const stored = `The whisk service refused the order ${"because the kitchen is closed ".repeat(20)}\nstack line`;
    const { reason, rawReason } = explainBlocked({ completion: completion("worker_error", stored, undefined) });
    expect(reason?.length).toBeLessThanOrEqual(181);
    expect(reason).not.toContain("stack line");
    expect(rawReason).toBe(stored.trim());
  });
});

describe("archiveBranchSuccess", () => {
  test("does not claim branch deletion when the reply has no branch status", () => {
    expect(archiveBranchSuccess({ title: "Build the widget" }, undefined)).toBe(
      '"Build the widget" archived; branch status unavailable',
    );
  });

  test("explains why Git kept a branch", () => {
    const response: ArchiveTaskResponse = {
      id: "task",
      state: "completed",
      branchOutcome: "kept",
      branchReason: "branch has unmerged commits",
    };

    expect(archiveBranchSuccess({ title: "Build the widget" }, response)).toBe(
      '"Build the widget" archived; branch kept: branch has unmerged commits',
    );
  });
});

describe("archiveSuccess", () => {
  test("says why a checkout was kept", () => {
    const response: ArchiveTaskResponse = {
      id: "task",
      state: "completed",
      checkout: "kept: it still has uncommitted changes",
    };

    expect(archiveSuccess({ title: "Build the widget" }, true, response)).toBe(
      '"Build the widget" archived; checkout kept: it still has uncommitted changes',
    );
  });

  test("says a checkout was removed", () => {
    const response: ArchiveTaskResponse = { id: "task", state: "completed", checkout: "removed" };

    expect(archiveSuccess({ title: "Build the widget" }, true, response)).toBe(
      '"Build the widget" archived; checkout removed',
    );
  });

  test("a restore says restored and nothing about a checkout", () => {
    expect(archiveSuccess({ title: "Build the widget" }, false, undefined)).toBe(
      '"Build the widget" restored',
    );
  });
});
