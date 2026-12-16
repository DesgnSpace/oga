import { afterEach, describe, expect, it } from "bun:test";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { ScreenErrorBoundary } from "./ScreenErrorBoundary";

let failing = true;

function Flaky({ label }: { label: string }) {
  if (failing) throw new Error("the transcript could not be read");
  return <p>{label}</p>;
}

afterEach(() => {
  cleanup();
  failing = true;
});

describe("ScreenErrorBoundary", () => {
  it("shows the error in the pane, then draws the pane again on Try Again", () => {
    render(
      <ScreenErrorBoundary resetKey="task-1">
        <Flaky label="Task one" />
      </ScreenErrorBoundary>,
    );
    expect(screen.getByRole("alert").textContent).toContain("the transcript could not be read");
    failing = false;
    fireEvent.click(screen.getByRole("button", { name: "Try Again" }));
    expect(screen.getByText("Task one")).toBeTruthy();
  });

  it("leaves the error behind when the user moves to another screen", () => {
    const { rerender } = render(
      <ScreenErrorBoundary resetKey="task-1">
        <Flaky label="Task one" />
      </ScreenErrorBoundary>,
    );
    failing = false;
    rerender(
      <ScreenErrorBoundary resetKey="task-2">
        <Flaky label="Task two" />
      </ScreenErrorBoundary>,
    );
    expect(screen.getByText("Task two")).toBeTruthy();
  });
});
