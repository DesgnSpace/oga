import { afterEach, describe, expect, it } from "bun:test";
import { cleanup, renderHook } from "@testing-library/react";
import { addComment, resetReviewCommentsForTests, useReviewComments } from "./review-comments";

const KEY = "oga:review-comments";

function commentOn(taskId: string): void {
  addComment(taskId, "src/answer.ts", { id: taskId, body: `Note for ${taskId}`, attached: false, comparison: "run" });
}

function savedBody(taskId: string): string | undefined {
  return renderHook(() => useReviewComments(taskId)).result.current["src/answer.ts"]?.[0]?.body;
}

/** Drops what the page holds in memory and leaves only what storage kept. */
function reload(): void {
  const kept = window.localStorage.getItem(KEY);
  resetReviewCommentsForTests();
  if (kept !== null) window.localStorage.setItem(KEY, kept);
}

describe("unsent review comments", () => {
  afterEach(() => {
    cleanup();
    resetReviewCommentsForTests();
  });

  it("keeps the first task's comments after many other tasks get theirs, and after a reload", () => {
    const tasks = Array.from({ length: 60 }, (_, index) => `task-${index}`);
    tasks.forEach(commentOn);
    expect(savedBody("task-0")).toBe("Note for task-0");

    reload();

    expect(tasks.filter((taskId) => savedBody(taskId) === undefined)).toEqual([]);
  });
});
