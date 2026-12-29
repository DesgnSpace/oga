// The broker, as the web view sees it. Every method returns a typed result.

import { getTransport } from "./transport";
import type {
  AdvisorSettings,
  AppearanceSettings,
  AttributionSettings,
  BrokerCall,
  GlobalMemoryChange,
  BrokerCallResult,
  BridgeError,
  BridgeResult,
  CompletionRequest,
  CleanupSettings,
  HandoffRequest,
  McpInstallResult,
  ModelSettingsUpdate,
  ProfileCreate,
  ProfilePatch,
  ProfileView,
  PromptWrite,
  ReplyRequest,
  ResumeRequest,
  StateQuery,
  SteerRequest,
  StreamStatus,
  TaskEventsQuery,
  TaskSnapshot,
  WaitSettings,
} from "./types";

export interface ImagePreview {
  bytes: number[];
  mime: string;
}

async function call<C extends BrokerCall["call"]>(
  request: Extract<BrokerCall, { call: C }>,
): Promise<BridgeResult<BrokerCallResult[C]>> {
  try {
    const value = await getTransport().invoke<BrokerCallResult[C]>("broker_call", {
      call: request,
    });
    return { ok: true, value };
  } catch (error) {
    return { ok: false, error: error as BridgeError };
  }
}

async function command<T>(
  name: string,
  args?: Record<string, unknown>,
): Promise<BridgeResult<T>> {
  try {
    const value = await getTransport().invoke<T>(name, args);
    return { ok: true, value };
  } catch (error) {
    return { ok: false, error: error as BridgeError };
  }
}

export const broker = {
  health: () => call({ call: "health" }),

  summary: (query: StateQuery) => call({ call: "summary", query }),

  usage: (tzOffset: number) => call<"usage">({ call: "usage", tzOffset }),

  providerUsage: (refresh = false) => call({ call: "providerUsage", refresh }),

  task: (taskId: string) => call({ call: "task", taskId }),

  taskEvents: (taskId: string, query: TaskEventsQuery) =>
    call({ call: "taskEvents", taskId, query }),

  taskDiff: (taskId: string, against?: string) => call({ call: "taskDiff", taskId, against }),

  taskBranch: (taskId: string) => call({ call: "taskBranch", taskId }),

  taskBranches: (taskId: string) => call({ call: "taskBranches", taskId }),

  openTaskFile: (taskId: string, path: string) =>
    call<"openTaskFile">({ call: "openTaskFile", taskId, path }),

  globalMemories: () => call({ call: "globalMemories" }),
  changeGlobalMemory: (request: GlobalMemoryChange) => call({ call: "changeGlobalMemory", request }),
  memories: (cwd: string) => call({ call: "memories", cwd }),

  callerPrompt: () => call({ call: "callerPrompt" }),

  putCallerPrompt: (request: PromptWrite) => call({ call: "putCallerPrompt", request }),

  modelSettings: (refresh = false) => call({ call: "modelSettings", refresh }),

  enabledModels: () => call({ call: "enabledModels" }),

  cleanup: () => call({ call: "cleanup" }),

  putCleanup: (settings: CleanupSettings) => call({ call: "putCleanup", settings }),

  runCleanup: () => call({ call: "runCleanup" }),

  waiting: () => call({ call: "waiting" }),

  putWaiting: (settings: WaitSettings) => call({ call: "putWaiting", settings }),
  attribution: () => call({ call: "attribution" }),
  putAttribution: (settings: AttributionSettings) => call({ call: "putAttribution", settings }),
  advisor: () => call({ call: "advisor" }),
  putAdvisor: (settings: AdvisorSettings) => call({ call: "putAdvisor", settings }),
  appearance: () => call({ call: "appearance" }),
  putAppearance: (settings: AppearanceSettings) => call({ call: "putAppearance", settings }),

  putModelSettings: (request: ModelSettingsUpdate) => call({ call: "putModelSettings", request }),

  resetModelSettings: (revision?: string) => call({ call: "resetModelSettings", revision }),

  createProfile: (profile: ProfileCreate) => call({ call: "createProfile", profile }),

  updateProfile: (profileId: string, patch: ProfilePatch) =>
    call({ call: "updateProfile", profileId, patch }),

  deleteProfile: (profileId: string) => call({ call: "deleteProfile", profileId }),

  archiveTask: (taskId: string, archived: boolean, deleteBranch = false) =>
    call<"archiveTask">({ call: "archiveTask", taskId, archived, deleteBranch }),

  cancelTask: (taskId: string) => call({ call: "cancelTask", taskId }),

  resumeTask: (taskId: string, request: ResumeRequest) => call({ call: "resumeTask", taskId, request }),

  replyTask: (taskId: string, request: ReplyRequest) => call({ call: "replyTask", taskId, request }),

  steerTask: (taskId: string, request: SteerRequest) => call({ call: "steerTask", taskId, request }),

  handoffTask: (taskId: string, request: HandoffRequest) => call({ call: "handoffTask", taskId, request }),

  completeTask: (taskId: string, request: CompletionRequest) =>
    call({ call: "completeTask", taskId, request }),

  removeFollowUp: (taskId: string, index: number) => call({ call: "removeFollowUp", taskId, index }),

};

export function streamStatus(): Promise<BridgeResult<StreamStatus>> {
  return command<StreamStatus>("broker_stream_status");
}

export function mainWindowVisible(): Promise<BridgeResult<boolean>> {
  return command<boolean>("main_window_visible");
}

/**
 * Asks the shell to follow a task, and reads back everything needed to draw
 * it. From then on the shell pushes only what changes, over `onTaskDelta`.
 * Asking again for a task already being followed resynchronises it.
 */
export function watchTask(taskId: string, events: number): Promise<BridgeResult<TaskSnapshot>> {
  return command<TaskSnapshot>("broker_watch_task", { taskId, events });
}

export function unwatchTask(taskId: string): Promise<BridgeResult<void>> {
  return command<void>("broker_unwatch_task", { taskId });
}

export function installMcpConfigs(
  profiles: ProfileView[],
): Promise<BridgeResult<McpInstallResult[]>> {
  return command<McpInstallResult[]>("install_mcp_configs", { profiles });
}

export function readImagePreview(path: string): Promise<BridgeResult<ImagePreview>> {
  return command<ImagePreview>("read_image_preview", { path });
}

export function readTaskAttachment(taskId: string, index: number): Promise<BridgeResult<ImagePreview>> {
  return command<ImagePreview>("read_task_attachment", { taskId, index });
}

export function openAttachment(taskId: string, index: number): Promise<BridgeResult<void>> {
  return command<void>("open_attachment", { taskId, index });
}

export function setTaskNotifications(enabled: boolean): Promise<BridgeResult<void>> {
  return command<void>("set_task_notifications", { enabled });
}

export function setMenuItemEnabled(id: string, enabled: boolean): Promise<BridgeResult<void>> {
  return command<void>("set_menu_item_enabled", { id, enabled });
}
