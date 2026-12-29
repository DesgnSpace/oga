import { afterEach, describe, expect, it } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { setTransport } from "@/bridge/transport";
import type { ModelSettingsModel, ModelSettingsSnapshot, ProfileUsage, Task, WorkerSettings } from "@/bridge/types";
import { TaskControls, TaskHeaderActions, WaitNotice } from "./Actions";

const task = {
  id: "task-1",
  profileId: "claude",
  model: "opus",
  cwd: "/repo",
  state: "running",
  prompt: "Tidy the parser",
  createdAt: "2026-09-26T10:00:00Z",
  updatedAt: "2026-09-26T10:00:00Z",
} as Task;

function model(id: string, label: string): ModelSettingsModel {
  return {
    id,
    label,
    enabled: true,
    preferred: false,
    capabilities: [],
  };
}

function worker(id: string, label: string, models: ModelSettingsModel[]): WorkerSettings {
  return {
    id,
    label,
    provider: "claude",
    enabled: true,
    configured: true,
    models,
  };
}

const enabledModels: ModelSettingsSnapshot = {
  revision: "r1",
  love: [],
  workers: [
    worker("claude", "Claude", [model("sonnet", "Sonnet")]),
    worker("codex", "Codex", [model("gpt-5", "GPT-5"), model("gpt-5-mini", "GPT-5 mini")]),
    worker("spare", "Claude spare", [model("opus", "Opus"), model("sonnet", "Sonnet")]),
  ],
};

function serve(calls: string[], requests: unknown[] = [], limits?: () => Promise<ProfileUsage[]>) {
  setTransport({
    invoke: async (command: string, args?: Record<string, unknown>) => {
      if (command !== "broker_call") throw { message: `no handler for ${command}` };
      const { call, request } = args?.call as { call: string; request?: unknown };
      calls.push(call);
      if (call === "handoffTask") {
        requests.push(request);
        return undefined as never;
      }
      if (call === "summary") {
        return {
          profiles: [
            { id: "claude", label: "Claude", provider: "claude", model: "sonnet", enabled: true, env: {}, capabilities: [] },
            { id: "codex", label: "Codex", provider: "codex", model: "gpt-5", enabled: true, env: {}, capabilities: [] },
            { id: "spare", label: "Claude spare", provider: "claude", model: "opus", enabled: true, env: {}, capabilities: [] },
          ],
          tasks: [],
          tasksHasMore: false,
          profileFailures: [],
          grants: [],
          memoryProjects: [],
        } as never;
      }
      if (call === "providerUsage" && limits) return (await limits()) as never;
      if (call === "enabledModels") return enabledModels as never;
      throw { message: `no handler for ${call}` };
    },
    listen: () => {},
  });
}

describe("the handoff dialog", () => {
  afterEach(cleanup);

  it("offers the workers and models from the enabled-model read", async () => {
    const calls: string[] = [];
    serve(calls);

    render(<TaskHeaderActions task={task} events={[]} onChanged={() => {}} />);
    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(await screen.findByText("Handoff"));

    const workerSelect = await screen.findByLabelText("Worker");
    expect(within(workerSelect).getAllByRole("option").map((option) => option.textContent)).toEqual([
      "Claude",
      "Codex",
      "Claude spare",
    ]);
    expect((workerSelect as HTMLSelectElement).value).toBe("codex");
    const modelSelect = screen.getByLabelText("Model");
    expect(within(modelSelect).getAllByRole("option").map((option) => option.textContent)).toEqual([
      "GPT-5",
      "GPT-5 mini",
    ]);
    expect(screen.getByText("Current: Claude / opus")).toBeTruthy();
    expect(calls).not.toContain("modelSettings");
  });

  it("hands off with the chosen effort, and with only a new effort on the same model", async () => {
    const requests: unknown[] = [];
    serve([], requests);

    render(<TaskHeaderActions task={{ ...task, profileId: "codex", model: "gpt-5", effort: "low" } as Task} events={[]} onChanged={() => {}} />);
    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(await screen.findByText("Handoff"));

    fireEvent.change(await screen.findByLabelText("Worker"), { target: { value: "codex" } });
    fireEvent.change(screen.getByLabelText("Model"), { target: { value: "gpt-5" } });
    const submit = screen.getByRole("button", { name: "Hand off" });
    expect(submit.hasAttribute("disabled")).toBe(true);

    fireEvent.change(screen.getByLabelText("Effort"), { target: { value: "high" } });
    expect(submit.hasAttribute("disabled")).toBe(false);
    fireEvent.click(submit);

    await waitFor(() => expect(requests).toEqual([{ profile: "codex", model: "gpt-5", effort: "high" }]));
  });
});

function account(profile: string, usedPercent: number, extra: Partial<ProfileUsage> = {}): ProfileUsage {
  return {
    profile,
    provider: "claude",
    supported: true,
    source: "claude-cli",
    observedAt: new Date().toISOString(),
    windows: [{ label: "Current week (all models)", kind: "week", usedPercent }],
    ...extra,
  };
}

const outOfUsage = {
  ...task,
  state: "failed",
  scope: { read: [], write: [] },
  completion: { blocked: true, code: "rate_limit", reason: "429" },
} as Task;

const waitingForUsage = {
  ...task,
  state: "pending",
  hold: {
    kind: "profile_available",
    note: "Waiting for usage to reset · resumes Fri 18:20",
    expiresAt: "2099-01-01T00:00:00Z",
  },
} as Task;

function controls(shown: Task) {
  render(
    <TaskControls
      task={shown}
      events={[]}
      subagents={[]}
      todos={undefined}
      onChanged={() => {}}
      onFocusRequestConsumed={() => {}}
      onSelectSubagent={() => {}}
    />,
  );
}

async function openHandoff() {
  fireEvent.click(screen.getByRole("button", { name: "Hand off to another worker…" }));
  return (await screen.findByLabelText("Worker")) as HTMLSelectElement;
}

const optionsOf = (select: HTMLElement) =>
  within(select).getAllByRole("option").map((option) => option.textContent);

describe("handing off a task from an account with no usage", () => {
  afterEach(cleanup);

  it("says the account is out of usage and offers the handoff first, completion last", () => {
    controls(outOfUsage);

    expect(screen.getByText("This worker's account is out of usage.")).toBeTruthy();
    const actions = screen.getAllByRole("button").map((button) => button.textContent);
    expect(actions.slice(0, 3)).toEqual(["Hand off to another worker…", "Continue as-is", "Mark as completed"]);
  });

  it("does not suggest a handoff, or completion first, on any other failure", () => {
    controls({ ...outOfUsage, completion: { blocked: true, code: "worker_error" } } as Task);

    expect(screen.queryByRole("button", { name: "Hand off to another worker…" })).toBeNull();
    expect(screen.getAllByRole("button")[0].textContent).toBe("Continue as-is");
  });

  it("hands off a waiting task to the worker with room, with each worker's usage in the list", async () => {
    const requests: unknown[] = [];
    serve([], requests, async () => [account("claude", 100), account("codex", 98), account("spare", 65)]);
    render(<WaitNotice task={waitingForUsage} onChanged={() => {}} />);

    const select = await openHandoff();
    await waitFor(() => expect(select.value).toBe("spare"));
    expect(optionsOf(select)).toEqual(["Claude · out of usage", "Codex · 98% used, full", "Claude spare · 65% used"]);
    fireEvent.click(screen.getByRole("button", { name: "Hand off" }));

    await waitFor(() => expect(requests).toEqual([{ profile: "spare", model: "opus", effort: undefined }]));
  });

  it("suggests a model whose own limit has room", async () => {
    const opusFull = account("spare", 20);
    opusFull.windows.push({ label: "Current week (Opus)", kind: "week", usedPercent: 99, model: "opus" });
    serve([], [], async () => [account("codex", 95), opusFull]);
    render(<WaitNotice task={waitingForUsage} onChanged={() => {}} />);

    const select = await openHandoff();
    await waitFor(() => expect(select.value).toBe("spare"));
    expect((screen.getByLabelText("Model") as HTMLSelectElement).value).toBe("sonnet");
    fireEvent.change(screen.getByLabelText("Model"), { target: { value: "opus" } });
    expect(optionsOf(select)).toContain("Claude spare · 99% used, full");
  });

  it("opens before usage arrives and leaves a choice already made alone", async () => {
    let answer: (rows: ProfileUsage[]) => void = () => {};
    serve([], [], () => new Promise((resolve) => { answer = resolve; }));
    render(<WaitNotice task={waitingForUsage} onChanged={() => {}} />);

    const select = await openHandoff();
    expect(optionsOf(select)).toEqual(["Claude · out of usage", "Codex", "Claude spare"]);
    fireEvent.change(select, { target: { value: "codex" } });
    answer([account("codex", 99), account("spare", 10)]);

    await waitFor(() => expect(optionsOf(select)).toContain("Claude spare · 10% used"));
    expect(select.value).toBe("codex");
  });
});
