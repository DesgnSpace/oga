// Task detail screen: header, transcript, controls, and changed files.

import * as React from "react";
import { broker } from "@/bridge/client";
import type { ProfileView, TaskDiff, TaskEventView } from "@/bridge/types";
import { TaskStatusDot } from "@/components/atoms/TaskStatusDot";
import { runningSubagents } from "@/domain/activity";
import { latestTodoProgress, type RevealRequest } from "@/domain/trace";
import { RunChangeProjection, runChangeSetAdded, runChangeSetRemoved, RUN_CHANGES_EMPTY } from "@/domain/changes";
import { gitChangeSet, RunChangeByTurnProjection } from "@/domain/changes/grouped";
import type { ChangeSort } from "@/domain/changes/ordering";
import { formatCost, formatTokenCount, taskDuration } from "@/lib/format";
import { absoluteTime } from "@/ui/time";
import { copyText } from "@/lib/identifiers";
import { projectName } from "@/state/sidebar-projection";
import { toast } from "@/state/toast";
import { ICON_SIZE, WorktreeIcon } from "@/ui/icons";
import { watchTaskDetail, type TaskDetailState } from "@/state/taskDetail";
import { taskOutcomeKey, taskOutcomeViews } from "@/state/task-outcome-views";
import type { TaskTitleBarInfo } from "@/shell/TitleBar";
import {
  CHANGED_FILES_DEFAULT_WIDTH,
  CHANGED_FILES_MIN_WIDTH,
  clampChangedFilesWidth,
  loadChangesBase,
  loadChangesGrouped,
  loadChangesSort,
  loadChangesSource,
  loadChangedFilesWidth,
  storeChangesBase,
  storeChangesGrouped,
  storeChangesSort,
  storeChangesSource,
  storeChangedFilesWidth,
  type ChangesSource,
} from "@/state/changed-files-preferences";
import { TaskControls, TaskHeaderActions, WaitNotice } from "./Actions";
import { terminalResumeCommand } from "./terminalResume";
import { ChangedFilesFullScreen, ChangedFilesPanel, type ChangedFilesProps } from "./ChangedFiles";
import { usageTotals } from "./contextUsage";
import { effortDisplay, taskStatusLabel } from "./format";
import { ProfileLabels, useShowThinking } from "./Trace";
import { Transcript, transcriptHasThinking } from "./Transcript";
import { activityIsSettled, buildTranscript, currentRunEvents, withoutOpenQuestion, WorkSegmentCache } from "./transcriptModel";

/** Below this, the transcript wraps too tightly to read beside the changed files panel. */
const TRANSCRIPT_MIN_WIDTH = 520;

export const REFRESH_TASK_DETAIL_EVENT = "oga-refresh-task-detail";

const FRAME_MS = 16;

// A busy worker can push more updates than a reader can see per frame.
function useForceUpdate(): () => void {
  const [, setTick] = React.useState(0);
  const scheduled = React.useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  React.useEffect(() => () => clearTimeout(scheduled.current), []);
  return React.useCallback(() => {
    if (scheduled.current !== undefined) return;
    scheduled.current = setTimeout(() => {
      scheduled.current = undefined;
      setTick((tick) => tick + 1);
    }, FRAME_MS);
  }, []);
}

interface GitDiffState {
  loading: boolean;
  diff?: TaskDiff;
  error?: string;
}

// Git diff reads are explicit because each one starts a process.
function useGitDiff(taskId: string, against: string | undefined): GitDiffState & { reload: () => void } {
  const [state, setState] = React.useState<GitDiffState>({ loading: false });
  const [attempt, setAttempt] = React.useState(0);
  const reload = React.useCallback(() => setAttempt((value) => value + 1), []);
  React.useEffect(() => {
    if (against === undefined) return;
    let cancelled = false;
    setState({ loading: true });
    void broker.taskDiff(taskId, against).then((result) => {
      if (cancelled) return;
      setState(result.ok ? { loading: false, diff: result.value } : { loading: false, error: result.error.message });
    });
    return () => {
      cancelled = true;
    };
  }, [taskId, against, attempt]);
  return { ...state, reload };
}

interface BranchChoices {
  loading: boolean;
  branches: string[];
  default?: string;
}

function useTaskBranches(taskId: string, active: boolean): BranchChoices {
  const [state, setState] = React.useState<BranchChoices>({ loading: false, branches: [] });
  React.useEffect(() => {
    if (!active) return;
    let cancelled = false;
    setState({ loading: true, branches: [] });
    void broker.taskBranches(taskId).then((result) => {
      if (cancelled) return;
      setState(
        result.ok
          ? { loading: false, branches: result.value.branches, default: result.value.default }
          : { loading: false, branches: [] },
      );
    });
    return () => {
      cancelled = true;
    };
  }, [taskId, active]);
  return state;
}

function durationTitle(task: NonNullable<TaskDetailState["task"]>): string | undefined {
  const running = !activityIsSettled(task.state);
  if (running) return task.runningSince ? `Started ${absoluteTime(task.runningSince)}` : undefined;
  if (task.durationMs === undefined) return undefined;
  const finishedAt = task.updatedAt;
  const startedAt = new Date(new Date(finishedAt).getTime() - task.durationMs);
  return `Started ${absoluteTime(startedAt)} · Finished ${absoluteTime(finishedAt)}`;
}

// Cost, turns, duration, and tokens, folded into one line for the model
// chip's tooltip instead of sitting in the bar as their own elements.
function taskDetailStatsSummary(task: NonNullable<TaskDetailState["task"]>, events: TaskEventView[]): string {
  const cost = formatCost(task.costUsd, task.costUsdEstimated);
  const { tokensIn, tokensOut, tokensCached } = usageTotals(events);
  const duration = taskDuration(task.durationMs, task.runningSince, !activityIsSettled(task.state));

  const parts: string[] = [];
  if (cost) parts.push(task.costUsdEstimated ? `${cost} (estimated from public pricing)` : cost);
  if (task.turns !== undefined && task.turns > 0) parts.push(`${task.turns} turn${task.turns === 1 ? "" : "s"}`);
  parts.push(duration);
  if (tokensIn > 0) parts.push(`${formatTokenCount(tokensIn)} in`);
  if (tokensOut > 0) parts.push(`${formatTokenCount(tokensOut)} out`);
  if (tokensCached > 0) parts.push(`${formatTokenCount(tokensCached)} cached`);
  const detail = durationTitle(task);
  if (detail) parts.push(detail);
  return parts.join(" · ");
}

async function copyWorktreePath(path: string): Promise<void> {
  try {
    await copyText(path);
    toast.success("Worktree path copied");
  } catch {
    toast.error("Couldn't copy the worktree path");
  }
}

function WorktreeChip({ worktree, label }: { worktree: NonNullable<NonNullable<TaskDetailState["task"]>["worktree"]>; label?: string }) {
  return (
    <button
      className="task-detail-fact task-detail-worktree"
      type="button"
      aria-label={`Copy worktree path: ${worktree.path}`}
      title={`${worktree.path}\nClick to copy`}
      onClick={() => void copyWorktreePath(worktree.path)}
    >
      <WorktreeIcon size={ICON_SIZE.small} />
      <span className="task-detail-model">{label ?? worktree.branch}</span>
    </button>
  );
}

/** The model without its provider prefix: `openai/gpt-5` reads as `gpt-5`. */
function shortModel(model: string): string {
  return model.slice(model.lastIndexOf("/") + 1) || model;
}

// The full path, full model name, cost, duration, and tokens live in the
// tooltip so the task title stays the bar's main text.
function TaskDetailSecondary({
  task,
  workerLabel,
  events,
  onChanged,
}: {
  task: NonNullable<TaskDetailState["task"]>;
  workerLabel: string | undefined;
  events: TaskEventView[];
  onChanged: () => void;
}) {
  const effort = effortDisplay(task);
  const projectPath = task.worktree?.originCwd ?? task.cwd;
  const factTitle = [projectPath, workerLabel, task.model, taskDetailStatsSummary(task, events)].filter(Boolean).join(" · ");
  return (
    <div className="title-bar-secondary-row" aria-label="Task status and usage">
      {task.worktree && <WorktreeChip worktree={task.worktree} label={task.worktreeLabel} />}
      <span className="task-detail-fact" title={factTitle}>
        <span className="task-detail-project">{projectName(projectPath)} · </span>
        {workerLabel && <span className="task-detail-worker">{workerLabel} · </span>}
        <span className="task-detail-model">{shortModel(task.model)}</span>
        {effort && (
          <span className="task-detail-effort" title={effort.title}>
            {" · "}
            {effort.label.charAt(0).toUpperCase() + effort.label.slice(1)}
          </span>
        )}
      </span>
      <span className="title-bar-secondary-spacer" />
      <WaitNotice key={task.id} task={task} onChanged={onChanged} />
    </div>
  );
}

export function TaskDetail({ taskId, onHeader, focusRequest, onFocusRequestConsumed }: {
  taskId: string;
  onHeader: (info: TaskTitleBarInfo | undefined) => void;
  focusRequest?: { taskId: string; nonce: number };
  onFocusRequestConsumed: (nonce: number) => void;
}) {
  const forceUpdate = useForceUpdate();
  const [showingChanges, setShowingChanges] = React.useState(false);
  const [reviewingChanges, setReviewingChanges] = React.useState(false);
  const [changesSource, setChangesSource] = React.useState<ChangesSource>(loadChangesSource);
  const [changesBase, setChangesBase] = React.useState<string | undefined>(loadChangesBase);
  const [groupByTurn, setGroupByTurn] = React.useState(loadChangesGrouped);
  const [changesSort, setChangesSort] = React.useState<ChangeSort>(loadChangesSort);
  const [changedFilesWidth, setChangedFilesWidth] = React.useState(loadChangedFilesWidth);
  const [resizeStart, setResizeStart] = React.useState<{ x: number; width: number } | null>(null);
  const [profiles, setProfiles] = React.useState<ProfileView[] | undefined>(undefined);

  // The widest the panel can be while the transcript keeps its minimum. The
  // docked panel shrinks to fit it; below the panel's own minimum, the panel
  // covers the task instead of squeezing the transcript.
  const detailRef = React.useRef<HTMLDivElement>(null);
  const [panelRoom, setPanelRoom] = React.useState(Number.POSITIVE_INFINITY);
  React.useLayoutEffect(() => {
    const detail = detailRef.current;
    if (!detail) return;
    const observer = new ResizeObserver(([entry]) => {
      const gap = Number.parseFloat(getComputedStyle(detail).columnGap) || 0;
      setPanelRoom(entry.contentRect.width - gap - TRANSCRIPT_MIN_WIDTH);
    });
    observer.observe(detail);
    return () => observer.disconnect();
  }, []);
  const changesFull = showingChanges && panelRoom < CHANGED_FILES_MIN_WIDTH;
  const dockedWidth = Math.min(changedFilesWidth, Math.max(panelRoom, CHANGED_FILES_MIN_WIDTH));

  const applyChangedFilesWidth = React.useCallback((width: number) => {
    const clamped = clampChangedFilesWidth(width);
    setChangedFilesWidth(clamped);
    storeChangedFilesWidth(clamped);
  }, []);

// The panel is dragged from its left edge: right shrinks, left grows.
  React.useEffect(() => {
    if (!resizeStart) return;
    const onMove = (event: PointerEvent) => {
      applyChangedFilesWidth(resizeStart.width - (event.clientX - resizeStart.x));
    };
    const onEnd = () => setResizeStart(null);
    document.addEventListener("pointermove", onMove);
    document.addEventListener("pointerup", onEnd);
    document.addEventListener("pointercancel", onEnd);
    return () => {
      document.removeEventListener("pointermove", onMove);
      document.removeEventListener("pointerup", onEnd);
      document.removeEventListener("pointercancel", onEnd);
    };
  }, [resizeStart, applyChangedFilesWidth]);

  const watched = React.useMemo(() => watchTaskDetail(taskId), [taskId]);
  React.useLayoutEffect(() => {
    taskOutcomeViews.setActiveTask(taskId);
    return () => taskOutcomeViews.clearActiveTask(taskId);
  }, [taskId]);
  React.useEffect(() => {
    const unsubscribe = watched.controller.subscribe(forceUpdate);
    return () => {
      unsubscribe();
      watched.dispose();
    };
  }, [watched, forceUpdate]);

  const state = watched.controller.snapshot;
  const task = state.task;
  const currentOutcome = task ? taskOutcomeKey(task) : undefined;
  const eventRevision = state.revision;
  const viewState = watched.controller.viewState;

  React.useEffect(() => {
    if (task) taskOutcomeViews.markViewed(task);
  }, [task, currentOutcome]);

  // The newest activity is what a reader opens the task for, so the view sits
  // at the end and stays there as activity arrives — until they scroll away,
  // after which it holds their place.
  const contentRef = React.useRef<HTMLDivElement>(null);
  const stickToEnd = React.useRef(true);
  React.useLayoutEffect(() => {
    stickToEnd.current = viewState.stickToEnd;
  }, [taskId, viewState]);
  const trackScroll = (event: React.UIEvent<HTMLDivElement>) => {
    const content = event.currentTarget;
    const atEnd = content.scrollHeight - content.scrollTop - content.clientHeight < 24;
    stickToEnd.current = atEnd;
    watched.controller.setScrollPosition(content.scrollTop, atEnd);
  };

  // The sentinel sits above the transcript; entering view triggers the next
  // page, and the scroll offset is restored afterward so the list doesn't jump.
  const topSentinelRef = React.useRef<HTMLDivElement>(null);
  const loadEarlier = React.useCallback(() => {
    const content = contentRef.current;
    const state = watched.controller.snapshot;
    if (!content || state.loadingEarlier || !state.hasEarlier) return;
    const previousScrollHeight = content.scrollHeight;
    const previousScrollTop = content.scrollTop;
    void watched.controller.loadEarlier().then(() => {
      forceUpdate();
      requestAnimationFrame(() => {
        if (!content) return;
        content.scrollTop = previousScrollTop + (content.scrollHeight - previousScrollHeight);
        watched.controller.setScrollPosition(content.scrollTop, stickToEnd.current);
      });
    });
  }, [watched, forceUpdate]);

  React.useEffect(() => {
    const sentinel = topSentinelRef.current;
    const content = contentRef.current;
    if (!sentinel || !content) return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) loadEarlier();
      },
      { root: content },
    );
    observer.observe(sentinel);
    return () => observer.disconnect();
  }, [loadEarlier, task, state.hasEarlier]);

  const events = watched.controller.withEvents((all) => all);
  const segmentCache = React.useMemo(() => new WorkSegmentCache(), [taskId]);
  const changeProjection = React.useMemo(() => new RunChangeProjection(), [taskId]);
  const changeTurnsProjection = React.useMemo(() => new RunChangeByTurnProjection(), [taskId]);
  const transcriptItems = React.useMemo(
    () => (task ? buildTranscript(task, events, segmentCache) : []),
    [task, eventRevision, events, segmentCache],
  );
  const shownItems = React.useMemo(
    () => (task ? withoutOpenQuestion(transcriptItems, task) : transcriptItems),
    [task, transcriptItems],
  );
  const [showThinking, toggleThinking] = useShowThinking();
  const hasThinking = React.useMemo(() => transcriptHasThinking(transcriptItems), [transcriptItems]);
  // The tray above the composer reads the same work the transcript already
  // composed, so a subagent shows while it runs and leaves once it reports.
  const runningAgents = React.useMemo(
    () =>
      transcriptItems.flatMap((item) =>
        item.type === "work" ? runningSubagents(item.segment.composition) : [],
      ),
    [transcriptItems],
  );
  // The todo list, likewise, comes from the run the task is on rather than the
  // whole stream, so a plan a past run left behind does not sit above the box.
  const todos = React.useMemo(
    () => latestTodoProgress(currentRunEvents(transcriptItems), task !== undefined && !activityIsSettled(task.state)),
    [task, transcriptItems],
  );
  React.useLayoutEffect(() => {
    const content = contentRef.current;
    if (!content) return;
    if (stickToEnd.current) {
      content.scrollTop = content.scrollHeight;
      return;
    }
    const maximum = Math.max(0, content.scrollHeight - content.clientHeight);
    content.scrollTop = Math.min(viewState.scrollTop, maximum);
  }, [taskId, transcriptItems, viewState]);

  const setWorkExpansion = React.useCallback(
    (id: number, expanded: boolean) => watched.controller.setWorkExpansion(id, expanded),
    [watched],
  );
  const setRowExpansion = React.useCallback(
    (key: string, expanded: boolean) => watched.controller.setRowExpansion(key, expanded),
    [watched],
  );
  // Selecting a subagent in the composer tray reveals its row in the
  // transcript. The nonce re-runs the reveal when the same row is picked twice.
  const revealNonce = React.useRef(0);
  const [reveal, setReveal] = React.useState<RevealRequest | undefined>(undefined);
  const revealSubagent = React.useCallback((nodeId: string) => {
    revealNonce.current += 1;
    setReveal({ nodeId, nonce: revealNonce.current });
  }, []);

  const retry = React.useCallback(() => {
    void watched.controller.loadInitial().then(forceUpdate);
  }, [watched, forceUpdate]);
  const refreshDetail = React.useCallback(() => {
    void watched.controller.loadInitial().then(forceUpdate);
  }, [watched, forceUpdate]);

  const changesVisible = showingChanges || reviewingChanges;
  const branches = useTaskBranches(taskId, changesVisible);
  const base = changesBase ?? branches.default;
  const against =
    !changesVisible || changesSource === "run"
      ? undefined
      : changesSource === "uncommitted"
        ? "HEAD"
        : base;
  const git = useGitDiff(taskId, against);
  const showingGit = changesSource !== "run";
  const wasSettledRef = React.useRef<boolean | undefined>(undefined);
  React.useEffect(() => {
    const settled = task !== undefined && activityIsSettled(task.state);
    if (wasSettledRef.current === false && settled) git.reload();
    wasSettledRef.current = settled;
  }, [task?.state, git.reload]);
  const awaitingBranches = changesSource === "branch" && base === undefined;
  const chooseSource = (source: ChangesSource) => {
    setChangesSource(source);
    storeChangesSource(source);
  };
  const chooseBase = (branch: string) => {
    setChangesBase(branch);
    storeChangesBase(branch);
    chooseSource("branch");
  };
  const chooseGrouping = (grouped: boolean) => {
    setGroupByTurn(grouped);
    storeChangesGrouped(grouped);
  };
  const chooseSort = (sort: ChangeSort) => {
    setChangesSort(sort);
    storeChangesSort(sort);
  };
  const cwd = task?.cwd;
  const reportedChanges = React.useMemo(
    () => (cwd !== undefined ? changeProjection.update(events, cwd) : RUN_CHANGES_EMPTY),
    [cwd, eventRevision, events, changeProjection],
  );
  const reportedTurns = React.useMemo(
    () =>
      cwd !== undefined && changesVisible && changesSource === "run" && groupByTurn
        ? changeTurnsProjection.update(events, cwd)
        : undefined,
    [cwd, eventRevision, events, changesVisible, changesSource, groupByTurn, changeTurnsProjection],
  );
  const gitChanges = React.useMemo(
    () => (git.diff ? gitChangeSet(git.diff) : RUN_CHANGES_EMPTY),
    [git.diff],
  );

  // Set when the review hands its comments over, until the reply box takes the focus.
  const [replyFocus, setReplyFocus] = React.useState<{ taskId: string; nonce: number }>();
  const returnToReply = () => {
    setReviewingChanges(false);
    if (changesFull) setShowingChanges(false);
    setReplyFocus({ taskId, nonce: 0 });
  };

  const changedFiles: ChangedFilesProps | undefined = task ? {
    taskId,
    source: changesSource,
    onSourceChange: chooseSource,
    base: changesSource === "branch" ? base : undefined,
    onBaseChange: chooseBase,
    branches: branches.branches,
    groupByTurn,
    onGroupByTurn: chooseGrouping,
    sort: changesSort,
    onSortChange: chooseSort,
    onReload: git.reload,
    changes: showingGit ? gitChanges : reportedChanges,
    turns: showingGit ? undefined : reportedTurns,
    loading: showingGit ? (awaitingBranches ? branches.loading : git.loading) : state.loading,
    error: showingGit ? git.error : undefined,
    truncated: showingGit && git.diff?.truncated === true,
    live: !activityIsSettled(task.state),
    hasEarlier: state.hasEarlier,
    loadingEarlier: state.loadingEarlier,
    onLoadEarlier: loadEarlier,
    onCommentsAdded: returnToReply,
  } : undefined;

  // Profiles name the worker in the header and carry its provider and
  // environment, which the terminal resume command is built from.
  React.useEffect(() => {
    let disposed = false;
    setProfiles(undefined);
    void broker.summary({ compact: true, limit: 1 }).then((result) => {
      if (disposed || !result.ok) return;
      setProfiles(result.value.profiles);
    });
    return () => {
      disposed = true;
    };
  }, [taskId, task?.profileId]);

  const profile = profiles?.find((candidate) => candidate.id === task?.profileId);
  const profileLabels = React.useMemo(
    () => new Map((profiles ?? []).map((candidate) => [candidate.id, candidate.label])),
    [profiles],
  );
  const terminalCommand = React.useMemo(
    () => (task ? (terminalResumeCommand(task, profile) ?? undefined) : undefined),
    [task, profile],
  );

  React.useEffect(() => {
    if (!task) {
      onHeader(undefined);
      return;
    }
    const title = task.title ?? task.tldr ?? task.prompt.split("\n").find((line) => line.trim() !== "") ?? "Untitled task";
    const statusLabel = state.loading
      ? "Updating activity"
      : state.error !== undefined
        ? "Activity update unavailable"
        : taskStatusLabel(task);
    onHeader({
      title,
      diffAdded: runChangeSetAdded(reportedChanges),
      diffRemoved: runChangeSetRemoved(reportedChanges),
      showingChanges,
      onToggleChanges: () => setShowingChanges((value) => !value),
      terminalCommand,
      status: <TaskStatusDot state={task.state} label={statusLabel} />,
      menu: (
        <TaskHeaderActions
          key={task.id}
          task={task}
          events={events}
          thinkingToggle={hasThinking ? { active: showThinking, onToggle: toggleThinking } : undefined}
          onChanged={refreshDetail}
        />
      ),
      secondary: <TaskDetailSecondary task={task} workerLabel={profile?.label} events={events} onChanged={refreshDetail} />,
    });
    return () => onHeader(undefined);
  }, [task, reportedChanges, showingChanges, events, eventRevision, state.loading, state.error, terminalCommand, profile, onHeader, hasThinking, showThinking, toggleThinking]);

  React.useEffect(() => {
    const listener = () => refreshDetail();
    window.addEventListener(REFRESH_TASK_DETAIL_EVENT, listener);
    return () => window.removeEventListener(REFRESH_TASK_DETAIL_EVENT, listener);
  }, [taskId]);

  return (
    <div
      ref={detailRef}
      className={`task-detail${showingChanges && !changesFull ? " task-detail-with-changes" : ""}`}
      // SAFETY: React.CSSProperties permits custom properties at runtime; the type just doesn't model them.
      style={showingChanges ? ({ "--changed-files-width": `${dockedWidth}px` } as React.CSSProperties) : undefined}
    >
      <div className="task-detail-primary" inert={changesFull}>
        {!task ? (
          state.loading ? (
            <p className="detail-message">Loading task activity…</p>
          ) : (
            <div className="detail-message detail-message-error">
              <p>We couldn't load this task. Check the connection and try again.</p>
              <button className="text-button" type="button" onClick={retry}>
                Try again
              </button>
            </div>
          )
        ) : (
          <>
            {state.error !== undefined && (
              <div className="detail-refresh-error" role="alert">
                <span>We couldn't update activity. Try again.</span>
                <button className="text-button" type="button" onClick={retry}>
                  Try again
                </button>
              </div>
            )}
            {state.loading && state.error === undefined && (
              <p className="detail-message" role="status">Updating activity…</p>
            )}
            <div className="task-detail-content-main" ref={contentRef} onScroll={trackScroll}>
              {state.hasEarlier && (
                <div ref={topSentinelRef} className={`transcript-load-earlier${state.loadingEarlier ? " is-loading" : ""}`} role="status">
                  {state.loadingEarlier && (
                    <>
                      <span className="transcript-load-earlier-spinner" />
                      <span className="visually-hidden">Loading earlier activity</span>
                    </>
                  )}
                </div>
              )}
              <ProfileLabels.Provider value={profileLabels}>
                <Transcript
                  key={taskId}
                  items={shownItems}
                  showThinking={showThinking}
                  scrollRoot={contentRef}
                  expansionState={viewState.workExpansion}
                  onExpansionChange={setWorkExpansion}
                  rowExpansionState={viewState.rowExpansion}
                  onRowExpansionChange={setRowExpansion}
                  reveal={reveal}
                />
              </ProfileLabels.Provider>
            </div>
          </>
        )}
        {task && (
          <TaskControls
            key={task.id}
            task={task}
            events={events}
            subagents={runningAgents}
            todos={todos}
            onChanged={refreshDetail}
            onSelectSubagent={revealSubagent}
            focusRequest={replyFocus ?? focusRequest}
            onFocusRequestConsumed={replyFocus ? () => setReplyFocus(undefined) : onFocusRequestConsumed}
          />
        )}
      </div>
      {showingChanges && changedFiles && (
        <ChangedFilesPanel
          key={taskId}
          {...changedFiles}
          full={changesFull}
          onClose={() => setShowingChanges(false)}
          onExpand={() => setReviewingChanges(true)}
          width={dockedWidth}
          onResizeStart={(clientX) => setResizeStart({ x: clientX, width: dockedWidth })}
          onResetWidth={() => applyChangedFilesWidth(CHANGED_FILES_DEFAULT_WIDTH)}
          onResizeStep={(deltaWidth) => applyChangedFilesWidth(dockedWidth + deltaWidth)}
        />
      )}
      {reviewingChanges && !changesFull && changedFiles && (
        <ChangedFilesFullScreen key={`${taskId}/full`} {...changedFiles} onClose={() => setReviewingChanges(false)} />
      )}
    </div>
  );
}
