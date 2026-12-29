// The ⌘K dialog: recent tasks at first, then every task that matches what is typed.

import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { broker } from "@/bridge/client";
import type { BrokerSummaryState, StateQuery, TaskSummary } from "@/bridge/types";
import { LoadingState } from "@/components/atoms/ListState";
import { TaskStatusDot } from "@/components/atoms/TaskStatusDot";
import { Modal } from "@/components/primitives/Modal";
import { InlineMarkdown } from "@/domain/markdown";
import { taskStatusLabel } from "@/screens/task/format";
import { displayLabel, projectId } from "@/state/sidebar-projection";
import { needsYou } from "@/state/sidebar-state";
import { projectLabel, projectParents } from "@/state/task-labels";
import { SearchIcon } from "@/ui/icons";
import { absoluteTime, relativeTime } from "@/ui/time";

const RECENT_COUNT = 8;
const MATCH_LIMIT = 50;
/** Lets a word being typed settle, so each letter does not start its own search. */
const TYPING_PAUSE_MS = 80;

const TITLE_ID = "task-switcher-title";
const LIST_ID = "task-switcher-list";

function optionId(task: TaskSummary): string {
  return `task-switcher-${task.id}`;
}

interface Results {
  /** What was searched for; empty for the recent tasks. */
  term: string;
  tasks: TaskSummary[];
  hasMore: boolean;
}

function queryFor(term: string): StateQuery {
  const base = { compact: true, skipSummaryAggregates: true };
  // One more than shown, because the open task is left out.
  if (term === "") return { ...base, limit: RECENT_COUNT + 1, includeNeedsYou: true };
  return { ...base, limit: MATCH_LIMIT, archived: "include", search: term, searchRequests: true };
}

function recentTasks(tasks: TaskSummary[], openTaskId: string | undefined): TaskSummary[] {
  const others = tasks.filter((task) => task.id !== openTaskId);
  return [...others.filter(needsYou), ...others.filter((task) => !needsYou(task))].slice(0, RECENT_COUNT);
}

function resultsFor(term: string, summary: BrokerSummaryState, openTaskId: string | undefined): Results {
  if (term === "") return { term, tasks: recentTasks(summary.tasks, openTaskId), hasMore: false };
  return { term, tasks: summary.tasks, hasMore: summary.tasksHasMore ?? false };
}

/** Safari ends a composition before it sends the Enter that confirmed it, marked only by this key code. */
const COMPOSING_KEY_CODE = 229;

function isComposing(event: globalThis.KeyboardEvent): boolean {
  return event.isComposing || event.keyCode === COMPOSING_KEY_CODE;
}

export interface TaskSwitcherProps {
  /** The task already on screen, left out of the recent ones. */
  openTaskId: string | undefined;
  onOpenTask: (id: string) => void;
  onClose: () => void;
}

export function TaskSwitcher({ openTaskId, onOpenTask, onClose }: TaskSwitcherProps) {
  const [text, setText] = useState("");
  const [results, setResults] = useState<Results>();
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [activeIndex, setActiveIndex] = useState(0);
  // Enter pressed before the search came back opens its first result.
  const openFirst = useRef(false);
  const fieldRef = useRef<HTMLInputElement>(null);
  const onOpenTaskRef = useRef(onOpenTask);
  onOpenTaskRef.current = onOpenTask;

  const term = text.trim();
  const upToDate = results?.term === term && !failed;
  const tasks = results?.tasks ?? [];
  const active = tasks[activeIndex];

  useEffect(() => {
    let superseded = false;
    setFailed(false);
    const search = async () => {
      const answer = await broker.summary(queryFor(term));
      if (superseded) return;
      if (!answer.ok) {
        setFailed(true);
        return;
      }
      const next = resultsFor(term, answer.value, openTaskId);
      setResults(next);
      setActiveIndex(0);
      if (openFirst.current && next.tasks.length > 0) onOpenTaskRef.current(next.tasks[0].id);
      openFirst.current = false;
    };
    const timer = setTimeout(() => void search(), term === "" ? 0 : TYPING_PAUSE_MS);
    return () => {
      superseded = true;
      clearTimeout(timer);
      openFirst.current = false;
    };
  }, [term, openTaskId, attempt]);

  // Read before every other key handler, so Escape closes this dialog and
  // leaves the dialog, form, or menu under it alone.
  useEffect(() => {
    const onEscape = (event: globalThis.KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.stopPropagation();
      if (isComposing(event)) return;
      event.preventDefault();
      onClose();
    };
    window.addEventListener("keydown", onEscape, true);
    return () => window.removeEventListener("keydown", onEscape, true);
  }, [onClose]);

  const activeId = active && optionId(active);
  useEffect(() => {
    if (activeId) document.getElementById(activeId)?.scrollIntoView({ block: "nearest" });
  }, [activeId]);

  const handleKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (isComposing(event.nativeEvent)) return;
    if (event.key === "Enter") {
      event.preventDefault();
      if (!upToDate) openFirst.current = !failed;
      else if (active) onOpenTask(active.id);
      return;
    }
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
    event.preventDefault();
    if (failed || tasks.length === 0) return;
    const step = event.key === "ArrowDown" ? 1 : -1;
    setActiveIndex((activeIndex + step + tasks.length) % tasks.length);
  };

  const listed = !failed && tasks.length > 0 ? results : undefined;
  return (
    <Modal open onClose={onClose} labelledBy={TITLE_ID} className="task-switcher" overlayClassName="task-switcher-overlay" hideClose>
      <h2 id={TITLE_ID} className="visually-hidden">Go to a task</h2>
      <div className="task-switcher-field">
        <SearchIcon />
        <input
          ref={fieldRef}
          type="text"
          role="combobox"
          aria-label="Search tasks"
          aria-autocomplete="list"
          aria-expanded={listed !== undefined}
          aria-controls={LIST_ID}
          aria-activedescendant={listed && activeId}
          placeholder="Search tasks"
          autoComplete="off"
          autoCorrect="off"
          autoCapitalize="off"
          spellCheck={false}
          value={text}
          onChange={(event) => setText(event.target.value)}
          onKeyDown={handleKeyDown}
        />
      </div>
      <Outcome
        term={term}
        results={results}
        failed={failed}
        onRetry={() => {
          fieldRef.current?.focus();
          setAttempt((count) => count + 1);
        }}
      />
      {listed && (
        <TaskOptions
          results={listed}
          busy={!upToDate}
          activeIndex={activeIndex}
          onActivate={setActiveIndex}
          onOpenTask={onOpenTask}
        />
      )}
    </Modal>
  );
}

/** What the dialog says when it has no tasks to list. */
function Outcome({ term, results, failed, onRetry }: {
  term: string;
  results: Results | undefined;
  failed: boolean;
  onRetry: () => void;
}) {
  if (failed) {
    return (
      <div className="list-state" role="alert">
        <strong>{term === "" ? "Couldn't load your tasks" : "Couldn't search your tasks"}</strong>
        <p>Check that Oga is running, then try again.</p>
        <div className="list-state-action">
          <button className="text-button" type="button" onClick={onRetry}>Try again</button>
        </div>
      </div>
    );
  }
  if (!results) return <LoadingState label="Loading tasks…" />;
  if (results.tasks.length > 0) return null;
  return (
    <div className="list-state" role="status">
      <strong>{results.term === "" ? "No other tasks yet" : `No tasks match “${results.term}”`}</strong>
    </div>
  );
}

function TaskOptions({ results, busy, activeIndex, onActivate, onOpenTask }: {
  results: Results;
  /** The list answers an earlier search while the next one runs. */
  busy: boolean;
  activeIndex: number;
  onActivate: (index: number) => void;
  onOpenTask: (id: string) => void;
}) {
  const { term, tasks, hasMore } = results;
  const parents = useMemo(() => projectParents(tasks.map(projectId)), [tasks]);
  return (
    // Pressing a row must not take the focus out of the field.
    <div className="task-switcher-results" onMouseDown={(event) => event.preventDefault()}>
      {term === "" && <p className="task-switcher-label" aria-hidden="true">Recent</p>}
      <ul id={LIST_ID} role="listbox" aria-label={term === "" ? "Recent tasks" : "Matching tasks"} aria-busy={busy}>
        {tasks.map((task, index) => (
          <li
            key={task.id}
            id={optionId(task)}
            className="task-switcher-option"
            role="option"
            aria-selected={index === activeIndex}
            // Not on enter: a list scrolled by the arrow keys passes under a still pointer.
            onPointerMove={() => {
              if (index !== activeIndex) onActivate(index);
            }}
            onClick={() => onOpenTask(task.id)}
          >
            <TaskStatusDot state={task.state} label={taskStatusLabel(task)} decorative />
            <span className="task-switcher-text">
              <strong title={displayLabel(task)}><InlineMarkdown source={displayLabel(task)} /></strong>
              <small>{`${taskStatusLabel(task)} · ${projectLabel(projectId(task), parents)}`}</small>
            </span>
            {task.archivedAt !== undefined && <span className="task-switcher-tag">Archived</span>}
            <time dateTime={task.updatedAt} title={absoluteTime(task.updatedAt)}>{relativeTime(task.updatedAt)}</time>
          </li>
        ))}
      </ul>
      {hasMore && <p className="task-switcher-label">{`Showing the first ${tasks.length} tasks. Type more to narrow them down.`}</p>}
    </div>
  );
}
