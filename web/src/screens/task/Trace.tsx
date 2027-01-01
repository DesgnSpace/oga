// The activity trace panel: flat rows, expansion, and windowing.

import * as React from "react";
import { useShowTechnicalDetails } from "@/appearance";
import type { TaskEventView } from "@/bridge/types";
import { readImagePreview } from "@/bridge";
import { fileChangeAdded, fileChangeRemoved, relativePath, type FileChange } from "@/domain/changes";
import { isToolCall } from "@/domain/activity";
import { MarkdownContent } from "@/domain/markdown";
import { parseBlocks, parseInline } from "@/domain/markdown/parse";
import {
  findRevealTarget,
  stripTransportMarkup,
  traceStateLabel,
  subagentIndicatorState,
  traceRowOffersExpansion,
  turnMarkerLabel,
  type EventExpansion,
  type HandoffPresentation,
  type RevealRequest,
  type TodoItem,
  type TraceRow,
  type TurnMarkerKind,
} from "@/domain/trace";
import { readStorage, writeStorage } from "@/state/storage";
import { CopyButton } from "@/components/atoms/CopyButton";
import { Modal } from "@/components/primitives/Modal";
import { EmptyState } from "@/components/atoms/ListState";
import { TaskStatusDot } from "@/components/atoms/TaskStatusDot";
import {
  ChevronIcon,
  FollowUpIcon,
  HandoffIcon,
  CloseIcon,
  ReplyIcon,
  ResponseIcon,
  SteerIcon,
  ICON_SIZE,
} from "@/ui/icons";
import { SyntaxCode } from "@/components/SyntaxCode";
import { CodeDiff } from "@/components/CodeDiff";
import { ReviewContent } from "./CodeReview";
import { DiffHeader } from "@/components/DiffHeader";
import { patchFromBlocks } from "@/lib/unified-patch";

type ContentExpansion = Extract<EventExpansion, { type: "content" }>;

interface OpenFilePreview {
  path?: string;
  cwd?: string;
  expansion: ContentExpansion;
  imageDataUrl?: string;
}

export function resolvePreviewPath(path: string, cwd?: string): string {
  if (path.startsWith("/") || !cwd) return path;
  return `${cwd.replace(/\/+$/, "")}/${path.replace(/^\/+/, "")}`;
}

function FileChangesBody({ changes, cwd = "" }: { changes: FileChange[]; cwd?: string }) {
  return (
    <div className="trace-diff">
      <DiffHeader />
      {changes.map((change, index) => (
        <FileChangeDiff change={change} named={changes.length > 1} cwd={cwd} key={change.path ?? index} />
      ))}
    </div>
  );
}

/** One file's diff, under its name when the row it belongs to changed several. */
function FileChangeDiff({ change, named, cwd }: { change: FileChange; named: boolean; cwd: string }) {
  const patch = React.useMemo(() => patchFromBlocks(change.path, change.blocks), [change.path, change.blocks]);
  const path = change.path === undefined ? undefined : relativePath(change.path, cwd);
  return (
    <>
      {named && path !== undefined && (
        <p className="trace-diff-file">
          <span className="trace-diff-path" title={path}>{path}</span>
          {change.blocks.length > 0 && (
            <span className="changed-file-count">
              <span className="diff-stat-added">{`+${fileChangeAdded(change)}`}</span>{" "}
              <span className="diff-stat-removed">{`-${fileChangeRemoved(change)}`}</span>
            </span>
          )}
        </p>
      )}
      {patch !== undefined && <CodeDiff patch={patch} />}
    </>
  );
}

function ContentPreviewBody({
  expansion,
  path,
  cwd,
  onOpen,
}: {
  expansion: ContentExpansion;
  path: string | undefined;
  cwd?: string;
  onOpen: (path: string | undefined, imageDataUrl?: string) => void;
}) {
  const [diskImage, setDiskImage] = React.useState<string | null>(null);
  const [imageError, setImageError] = React.useState<string | null>(null);
  const payloadImage = expansion.preview?.kind === "image" ? expansion.preview.dataUrl : undefined;

  React.useEffect(() => {
    if (payloadImage || expansion.preview?.kind !== "image" || !path) return;
    let active = true;
    void readImagePreview(resolvePreviewPath(path, cwd)).then((result) => {
      if (!active) return;
      if (!result.ok) {
        setImageError(result.error.message);
        return;
      }
      const bytes = new Uint8Array(result.value.bytes);
      let binary = "";
      for (let offset = 0; offset < bytes.length; offset += 0x8000) {
        binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
      }
      setDiskImage(`data:${result.value.mime};base64,${btoa(binary)}`);
    });
    return () => {
      active = false;
    };
  }, [cwd, path, payloadImage, expansion.preview?.kind]);

  switch (expansion.preview?.kind) {
    case "image":
      if (imageError) return <p className="trace-file-preview-error" role="alert" title={imageError}>We couldn't open this image.</p>;
      if (!payloadImage && !diskImage) return <p className="trace-file-preview-status" role="status">Loading image…</p>;
      return (
        <button
          type="button"
          className="trace-file-preview trace-file-preview-image"
          aria-label="Open full-size preview"
          onClick={() => onOpen(path, payloadImage ?? diskImage ?? undefined)}
        >
          <img src={payloadImage ?? diskImage ?? ""} alt={path ?? "Image preview"} />
        </button>
      );
    case "markdown":
      return (
        <button type="button" className="trace-file-preview trace-file-preview-markdown" onClick={() => onOpen(path)}>
          <MarkdownContent source={expansion.text} />
        </button>
      );
    default:
      return <ReviewContent source={expansion.text} language={expansion.language} path={path} />;
  }
}

function CommandTerminal({
  command,
  output,
  state,
}: {
  command?: string;
  output?: string;
  state: TraceRow["state"];
}) {
  const failed = state === "failed";
  const outputRef = React.useRef<HTMLPreElement>(null);
  const followOutput = React.useRef(true);

  React.useLayoutEffect(() => {
    const outputElement = outputRef.current;
    if (outputElement && followOutput.current) {
      outputElement.scrollTop = outputElement.scrollHeight;
    }
  }, [output]);

  return (
    <div className={`trace-terminal${failed ? " trace-terminal-failed" : ""}`}>
      <div className="trace-terminal-label">Terminal</div>
      {command !== undefined && (
        <div className="trace-terminal-command">
          <span className="trace-terminal-prompt" aria-hidden="true">
            $
          </span>
          <SyntaxCode source={command} language="shell" />
        </div>
      )}
      {output !== undefined && (
        <pre
          ref={outputRef}
          className="trace-terminal-output"
          onScroll={(event) => {
            const element = event.currentTarget;
            followOutput.current = element.scrollHeight - element.scrollTop - element.clientHeight <= 4;
          }}
        >
          {output}
        </pre>
      )}
      {failed && (
        <div className="trace-terminal-outcome" role="status">
          <CloseIcon size={ICON_SIZE.medium} />
          Failed
        </div>
      )}
    </div>
  );
}

function ExpansionBody({
  expansion,
  path,
  cwd,
  failed,
  onOpenPreview,
}: {
  expansion: EventExpansion;
  path: string | undefined;
  cwd?: string;
  failed: boolean;
  onOpenPreview: (expansion: ContentExpansion, path: string | undefined, imageDataUrl?: string) => void;
}) {
  switch (expansion.type) {
    case "changes":
      return <FileChangesBody changes={expansion.changes} cwd={cwd} />;
    case "command":
      return (
        <div className="trace-expansion-command">
          <CommandTerminal command={expansion.command} output={expansion.output} state={failed ? "failed" : "done"} />
        </div>
      );
    case "skill":
      return <MarkdownContent source={expansion.text} />;
    case "prose":
    case "thinking":
    case "report":
      return <MarkdownContent source={expansion.text} />;
    case "detail":
      return <ReviewContent source={expansion.text} language="markdown" />;
    case "content":
      return (
        <div className="trace-expansion-content">
          <ContentPreviewBody expansion={expansion} path={path} cwd={cwd} onOpen={(p, imageDataUrl) => onOpenPreview(expansion, p, imageDataUrl)} />
          {expansion.hiddenLines > 0 && (
            <small>{`${expansion.hiddenLines} more line${expansion.hiddenLines === 1 ? "" : "s"}`}</small>
          )}
        </div>
      );
      case "todo":
        return (
          <ul className="trace-todo-list">
            {expansion.items.map((item: TodoItem, index: number) => {
              const marker = item.status === "completed" ? "done" : item.status === "in_progress" ? "current" : "pending";
              const markerText = marker === "done" ? "[x]" : marker === "current" ? "[>]" : "[ ]";
              const statusLabel = marker === "done" ? "Done" : marker === "current" ? "In progress" : "To do";
              return (
                <li
                  className={`trace-todo-item trace-todo-${marker}`}
                  aria-label={`${statusLabel}: ${item.text}`}
                  key={index}
                >
                  <span className="trace-todo-marker" aria-hidden="true">
                    {markerText}
                  </span>
                  <span>{item.text}</span>
                </li>
              );
            })}
          </ul>
        );
    case "payload":
      return <ReviewContent source={expansion.text} language="json" />;
  }
}

function containsMarkdown(source: string): boolean {
  const parsed = parseBlocks(source);
  return parsed.truncated || parsed.blocks.some((block) => {
    if (block.type !== "paragraph") return true;
    return parseInline(block.text).some((node) => node.type !== "text");
  });
}

const TURN_MARKER_ICONS = {
  resume: FollowUpIcon,
  reply: ReplyIcon,
  steer: SteerIcon,
  handoff: HandoffIcon,
  response: ResponseIcon,
} satisfies Record<TurnMarkerKind, React.ComponentType<{ size?: number }>>;

function TraceTurnMarker({ kind }: { kind: TurnMarkerKind }) {
  const Icon = TURN_MARKER_ICONS[kind];
  return (
    <span className={`trace-turn-marker trace-turn-marker-${kind}`}>
      <Icon size={ICON_SIZE.medium} />
      {turnMarkerLabel(kind)}
    </span>
  );
}

const HANDOFF_MARKER_STYLE: React.CSSProperties = {
  display: "grid",
  flex: "1 1 auto",
  minWidth: 0,
  gap: "var(--space-1)",
  color: "var(--color-text-muted)",
  fontSize: "var(--text-base)",
  fontWeight: 400,
  lineHeight: 1.5,
};

const HANDOFF_MARKER_LINE_STYLE: React.CSSProperties = {
  display: "flex",
  minWidth: 0,
  alignItems: "baseline",
  flexWrap: "wrap",
  gap: "var(--space-1)",
};

const HANDOFF_ICON_STYLE: React.CSSProperties = {
  flex: "0 0 auto",
  alignSelf: "center",
};

const HANDOFF_ID_STYLE: React.CSSProperties = {
  minWidth: 0,
  color: "var(--color-text)",
  fontWeight: 600,
  overflowWrap: "anywhere",
};

const HANDOFF_SOURCE_STYLE: React.CSSProperties = {
  minWidth: 0,
  color: "var(--color-text-muted)",
  fontWeight: 400,
  overflowWrap: "anywhere",
};

const HANDOFF_CONTEXT_STYLE: React.CSSProperties = {
  marginLeft: `calc(${ICON_SIZE.medium}px + var(--space-1))`,
  color: "var(--color-text-muted)",
  fontSize: "var(--text-base)",
  lineHeight: 1.5,
  overflowWrap: "anywhere",
};

function handoffContextText(handoff: HandoffPresentation): string | undefined {
  const earlierRuns = handoff.earlierRunCount > 0
    ? `${handoff.earlierRunCount} earlier run${handoff.earlierRunCount === 1 ? "" : "s"}`
    : undefined;
  const transcript = handoff.earlierRunCount === 1 ? "the earlier run's transcript" : "the earlier runs' transcripts";
  const parts: string[] = [];

  if (handoff.context === "rebuilt") {
    parts.push(earlierRuns === undefined ? "a fresh brief" : `a fresh brief built from ${earlierRuns}`);
  } else if (handoff.context === "carried") {
    parts.push("the earlier conversation");
  } else if (earlierRuns !== undefined) {
    parts.push(earlierRuns);
  }

  if (earlierRuns !== undefined && handoff.briefTier === "verbatim") {
    parts.push(transcript);
  } else if (earlierRuns !== undefined && handoff.briefTier === "digest") {
    parts.push(`a condensed version of ${transcript}`);
  }

  if (parts.length === 0) return undefined;
  return `${handoff.context === "carried" ? "Continued" : "Started"} with ${parts.join(" and ")}`;
}

/** What the profiles list calls each account, by profile id. */
export const ProfileLabels = React.createContext<ReadonlyMap<string, string>>(new Map());

function TraceHandoffMarker({ handoff }: { handoff: HandoffPresentation }) {
  const labels = React.useContext(ProfileLabels);
  const context = handoffContextText(handoff);
  return (
    <div className="trace-turn-marker trace-handoff-marker" style={HANDOFF_MARKER_STYLE}>
      <div className="trace-handoff-line" style={HANDOFF_MARKER_LINE_STYLE}>
        <HandoffIcon size={ICON_SIZE.medium} style={HANDOFF_ICON_STYLE} />
        <span>Handed off to</span>
        <strong className="trace-handoff-destination" style={HANDOFF_ID_STYLE}>{labels.get(handoff.toId) ?? handoff.toId}</strong>
        <span className="trace-handoff-source" style={HANDOFF_SOURCE_STYLE}>from {labels.get(handoff.fromId) ?? handoff.fromId}</span>
      </div>
      {context !== undefined && (
        <div className="trace-handoff-context" style={HANDOFF_CONTEXT_STYLE}>{context}</div>
      )}
    </div>
  );
}

function TraceTarget({ row }: { row: TraceRow }) {
  const prose = row.expansion?.type === "prose"
    ? row.expansion.text
    : row.event?.kind === "message" ? row.target : undefined;
  const source = prose ?? row.target;
  if (source === undefined) return null;
  const presentationType = row.event?.presentation?.type;
  const technical = presentationType === "file" || presentationType === "command" || row.event?.verb === "Searched";
  const className = `trace-target${technical ? " trace-target-technical" : ""}`;
  if (prose === undefined || !containsMarkdown(source)) {
    return <span className={className} title={source}>{source}</span>;
  }
  return (
    <div className={className}>
      <MarkdownContent source={source} />
    </div>
  );
}

export function RawEventDetails({ source }: { source: string }) {
  const [open, setOpen] = React.useState(false);
  return (
    <details className="trace-raw-event" open={open} onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary>{open ? "Hide technical details" : "Show technical details"}</summary>
      <ReviewContent source={source} language="json" />
    </details>
  );
}

export function EventExpansionView({
  event,
  expansion,
  cwd,
  onOpenPreview,
}: {
  event: TaskEventView;
  expansion: EventExpansion;
  cwd?: string;
  onOpenPreview: (expansion: ContentExpansion, path: string | undefined, imageDataUrl?: string) => void;
}) {
  const showTechnicalDetails = useShowTechnicalDetails();
  const hasPrimaryExpansion = expansion.type !== "payload";
  const raw = hasPrimaryExpansion && showTechnicalDetails ? event.rawText : undefined;
  const humanText = ["skill", "prose", "detail", "report"].includes(expansion.type)
    || (expansion.type === "content" && event.presentation?.type === "tool");
  if (humanText) {
    return (
      <TextDetailCard event={event} expansion={expansion} rawResult={raw}>
        <ExpansionBody
          expansion={expansion}
          path={event.presentation?.path}
          cwd={cwd}
          failed={event.phase === "failed"}
          onOpenPreview={onOpenPreview}
        />
      </TextDetailCard>
    );
  }
  return (
    <div className={`trace-expansion trace-expansion-${event.kind}`}>
      <ExpansionBody
        expansion={expansion}
        path={event.presentation?.path}
        cwd={cwd}
        failed={event.phase === "failed"}
        onOpenPreview={onOpenPreview}
      />
      {raw !== undefined && (
        <RawEventDetails source={stripTransportMarkup(raw)} />
      )}
    </div>
  );
}

function TextDetailCard({ event, expansion, rawResult, children }: { event: TaskEventView; expansion: EventExpansion; rawResult?: string; children: React.ReactNode }) {
  const [open, setOpen] = React.useState(true);
  const [atBottom, setAtBottom] = React.useState(false);
  const [hasOverflow, setHasOverflow] = React.useState(false);
  const contentRef = React.useRef<HTMLDivElement>(null);
  const text = "text" in expansion ? expansion.text : "";
  const title = event.title.replace(/^mcp__oga(?:_\w+)?__(.+)$/i, "oga: $1").replace(/[_-]/g, " ");
  React.useLayoutEffect(() => {
    const element = contentRef.current;
    if (element !== null) setHasOverflow(element.scrollHeight > element.clientHeight + 1);
  }, [open, text]);
  return (
    <div className="trace-text-card copy-host">
      <CopyButton text={text} label="message" />
      <div className="trace-text-card-header">
        <button className="trace-text-card-toggle" type="button" aria-expanded={open} onClick={() => {
          if (!open) setAtBottom(false);
          setOpen((value) => !value);
        }}>
          <span>{isToolCall(event) ? `Used ${title}` : title}</span>
          <span className={`trace-text-card-chevron${open ? " is-open" : ""}`} aria-hidden="true"><ChevronIcon size={ICON_SIZE.medium} /></span>
        </button>
      </div>
      {open && (
        <div className="trace-text-card-content" ref={contentRef} onScroll={(scroll) => {
          const element = scroll.currentTarget;
          setAtBottom(element.scrollHeight - element.scrollTop - element.clientHeight < 8);
          setHasOverflow(element.scrollHeight > element.clientHeight + 1);
        }}>
          <div className="trace-text-card-field">
            <span className="trace-text-card-label">Message:</span>
            <div className="trace-text-card-value">{children}</div>
          </div>
          {rawResult !== undefined && (
            <div className="trace-text-card-result">
              <span className="trace-text-card-label">Result:</span>
              <ReviewContent source={stripTransportMarkup(rawResult)} language="json" />
            </div>
          )}
        </div>
      )}
      {open && hasOverflow && !atBottom && <button
        className="trace-text-card-scroll-bottom"
        type="button"
        aria-label="Scroll to bottom"
        onClick={() => contentRef.current?.scrollTo({ top: contentRef.current.scrollHeight, behavior: "smooth" })}
      ><ChevronIcon size={ICON_SIZE.medium} /></button>}
    </div>
  );
}

interface TraceRowViewProps {
  row: TraceRow;
  /** The row's composing node id, or its event id when it stands for none —
   * stable across re-renders, so expansion state survives the row shifting
   * position as the stream grows. */
  rowKey: string;
  expanded: Map<string, boolean>;
  onToggle: (rowKey: string, startsExpanded: boolean) => void;
  onOpenPreview: (expansion: ContentExpansion, filePath: string | undefined, imageDataUrl?: string) => void;
  cwd?: string;
  insideGroup?: boolean;
  rowRef?: (node: HTMLElement | null) => void;
  traceIndex?: number;
  traceSetSize?: number;
  /** The node id a reveal request just landed on — that one row highlights. */
  flashNodeId?: string;
}

const TraceRowView = React.memo(function TraceRowView({
  row,
  rowKey,
  expanded,
  onToggle,
  onOpenPreview,
  cwd,
  insideGroup = false,
  rowRef,
  traceIndex,
  traceSetSize,
  flashNodeId,
}: TraceRowViewProps) {
  const isOpen = expanded.get(rowKey) ?? row.startsExpanded;
  const hasControl = traceRowOffersExpansion(row);
  const running = row.state === "running";
  const ownsRunningAnimation = running && (!insideGroup || row.children.length > 0);
  // A row's result and output preview wait until it is opened. Failures,
  // rows with nothing to open, and thinking keep theirs in view.
  const showOutcome = isOpen || !hasControl || row.state === "failed" || row.isThinking === true;
  const rowClass = `trace-row trace-row-${row.style} trace-state-${row.state}${
    row.isThinking ? " trace-row-thinking" : ""
  }${row.isStepStart ? " trace-row-step-start" : ""}${row.marker !== undefined ? " trace-row-turn-boundary" : ""}${
    flashNodeId !== undefined && row.nodeId === flashNodeId ? " trace-row-flash" : ""
  }`;
  // Matches both a lone card's `subagent:` id and a batch's `subagents:` id.
  const isSubagentRow = row.nodeId?.startsWith("subagent") ?? false;
  const stateLabel = traceStateLabel(row.state);

  const main = row.marker === "handoff" && row.handoff !== undefined ? (
    <TraceHandoffMarker handoff={row.handoff} />
  ) : (
    <>
      {row.marker !== undefined && <TraceTurnMarker kind={row.marker} />}
      {isSubagentRow && (
        <TaskStatusDot
          state={subagentIndicatorState(row.state)}
          label={stateLabel}
          decorative
        />
      )}
      {row.verb !== undefined && <span className="trace-verb">{row.verb}</span>}
      <TraceTarget row={row} />
      {row.ending !== undefined && <span className="trace-result" title={row.ending}>{row.ending}</span>}
      {showOutcome && row.preview !== undefined && <span className="trace-preview">{row.preview}</span>}
      {showOutcome && row.result !== undefined && <span className="trace-result">{row.result}</span>}
      {row.style !== "message" && row.state !== "done" && row.ending !== stateLabel && (
        <span className="visually-hidden">{`, ${stateLabel.toLowerCase()}`}</span>
      )}
    </>
  );

  return (
    <article
      ref={rowRef}
      className={rowClass}
      data-state={row.state}
      data-node-id={row.nodeId}
      data-running={ownsRunningAnimation ? "true" : undefined}
      data-trace-index={traceIndex}
      role="listitem"
      tabIndex={-1}
      aria-posinset={traceIndex === undefined ? undefined : traceIndex + 1}
      aria-setsize={traceSetSize}
    >
      {hasControl ? (
        <button
          className="trace-row-main trace-row-main-toggle"
          type="button"
          aria-expanded={isOpen}
          onClick={() => onToggle(rowKey, row.startsExpanded)}
        >
          {main}
        </button>
      ) : (
        <div className="trace-row-main">{main}</div>
      )}
      {isOpen && row.expansion && (
        row.event ? (
          <EventExpansionView event={row.event} expansion={row.expansion} cwd={cwd} onOpenPreview={onOpenPreview} />
        ) : (
          <div className="trace-expansion trace-expansion-reasoning">
            <ExpansionBody expansion={row.expansion} path={undefined} cwd={cwd} failed={false} onOpenPreview={onOpenPreview} />
          </div>
        )
      )}
      {isOpen && row.children.length > 0 && (
        <div className="trace-children" role="list">
          {row.children.map((child) => {
            const childKey = child.nodeId ?? String(child.id);
            return (
              <TraceRowView
                row={child}
                rowKey={childKey}
                expanded={expanded}
                onToggle={onToggle}
                onOpenPreview={onOpenPreview}
                cwd={cwd}
                insideGroup
                flashNodeId={flashNodeId}
                key={childKey}
              />
            );
          })}
        </div>
      )}
    </article>
  );
});

function FilePreviewModalBody({ preview }: { preview: OpenFilePreview }) {
  const [diskImage, setDiskImage] = React.useState<string | null>(null);
  const [imageError, setImageError] = React.useState<string | null>(null);
  const content = preview.expansion.preview;
  const image = content?.kind === "image";
  const source = preview.imageDataUrl ?? (content?.kind === "image" ? content.dataUrl : undefined) ?? diskImage;

  React.useEffect(() => {
    if (!image || source || !preview.path) return;
    let active = true;
    void readImagePreview(resolvePreviewPath(preview.path, preview.cwd)).then((result) => {
      if (!active) return;
      if (!result.ok) {
        setImageError(result.error.message);
        return;
      }
      const bytes = new Uint8Array(result.value.bytes);
      let binary = "";
      for (let offset = 0; offset < bytes.length; offset += 0x8000) {
        binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
      }
      setDiskImage(`data:${result.value.mime};base64,${btoa(binary)}`);
    });
    return () => {
      active = false;
    };
  }, [image, preview.cwd, preview.imageDataUrl, preview.path, source]);

  return (
    <div className="trace-file-preview-modal">
      <h2 id="file-preview-modal-title" className="trace-file-preview-modal-title">
        {preview.path ?? "File preview"}
      </h2>
      {image ? (
        imageError ? (
          <p className="trace-file-preview-error" role="alert" title={imageError}>We couldn't open this image.</p>
        ) : source ? (
          <img
            className="trace-file-preview-modal-image"
            src={source}
            alt={preview.path ?? "Image preview"}
          />
        ) : (
          <p className="trace-file-preview-status" role="status">Loading image…</p>
        )
      ) : (
        <MarkdownContent source={preview.expansion.text} />
      )}
    </div>
  );
}

const SHOW_THINKING_KEY = "traceShowThinking";

/**
 * Whether to show what the worker was thinking. Off by default: most readers
 * want the work, and the thinking is longer than all of it put together.
 */
export function useShowThinking(): [boolean, () => void] {
  const [showing, setShowing] = React.useState(() => readStorage(SHOW_THINKING_KEY) === "true");
  const toggle = React.useCallback(() => {
    setShowing((value) => {
      writeStorage(SHOW_THINKING_KEY, String(!value));
      return !value;
    });
  }, []);
  return [showing, toggle];
}

const ESTIMATED_ROW_HEIGHT = 26;
const DEFAULT_VIEWPORT_HEIGHT = 640;
const OVERSCAN_PX = 560;

interface TraceLayout {
  keys: string[];
  offsets: number[];
  total: number;
}

interface TraceViewport {
  top: number;
  height: number;
}

interface TraceRange {
  start: number;
  end: number;
}

interface TraceVirtualization {
  range: TraceRange;
  layout: TraceLayout;
  getRowRef: (key: string) => (node: HTMLElement | null) => void;
  onKeyDown: (event: React.KeyboardEvent<HTMLElement>) => void;
  onFocusCapture: (event: React.FocusEvent<HTMLElement>) => void;
  scrollToIndex: (index: number) => void;
}

function traceKeys(rows: TraceRow[]): string[] {
  const occurrences = new Map<number, number>();
  return rows.map((row) => {
    const occurrence = occurrences.get(row.id) ?? 0;
    occurrences.set(row.id, occurrence + 1);
    return `${row.id}:${occurrence}`;
  });
}

function findScrollParent(node: HTMLElement | null): HTMLElement | null {
  let current = node?.parentElement;
  while (current) {
    const overflow = getComputedStyle(current).overflowY;
    if (overflow === "auto" || overflow === "scroll" || overflow === "overlay") return current;
    current = current.parentElement;
  }
  return null;
}

function findOffsetIndex(offsets: number[], target: number): number {
  let low = 0;
  let high = offsets.length - 1;
  while (low < high) {
    const middle = Math.ceil((low + high) / 2);
    if (offsets[middle] <= target) low = middle;
    else high = middle - 1;
  }
  return Math.max(0, Math.min(low, offsets.length - 2));
}

function focusTraceRow(element: HTMLElement): void {
  (element.querySelector("button") as HTMLElement | null ?? element).focus();
}

function useTraceVirtualization(
  rows: TraceRow[],
  panelRef: React.RefObject<HTMLElement | null>,
  scrollRoot?: React.RefObject<HTMLElement | null>,
): TraceVirtualization {
  const [heights, setHeights] = React.useState<Map<string, number>>(new Map());
  const [viewport, setViewport] = React.useState<TraceViewport>({ top: Number.POSITIVE_INFINITY, height: DEFAULT_VIEWPORT_HEIGHT });
  const heightsRef = React.useRef(heights);
  const viewportRef = React.useRef(viewport);
  const layoutRef = React.useRef<TraceLayout>({ keys: [], offsets: [0], total: 0 });
  const rootRef = React.useRef<HTMLElement | null>(null);
  const rowElements = React.useRef(new Map<string, HTMLElement>());
  const rowRefCallbacks = React.useRef(new Map<string, (node: HTMLElement | null) => void>());
  const resizeObserver = React.useRef<ResizeObserver | null>(null);
  const pendingFocus = React.useRef<number | undefined>(undefined);
  const activeIndex = React.useRef<number | undefined>(undefined);
  const frame = React.useRef<number | undefined>(undefined);

  heightsRef.current = heights;
  viewportRef.current = viewport;

  const layout = React.useMemo<TraceLayout>(() => {
    const keys = traceKeys(rows);
    const offsets = [0];
    let total = 0;
    rows.forEach((row, index) => {
      const key = keys[index];
      total += heights.get(key) ?? ESTIMATED_ROW_HEIGHT;
      offsets.push(total);
    });
    return { keys, offsets, total };
  }, [heights, rows]);
  layoutRef.current = layout;

  const range = React.useMemo<TraceRange>(() => {
    if (rows.length === 0) return { start: 0, end: 0 };
    const top = Number.isFinite(viewport.top) ? viewport.top : Math.max(layout.total - viewport.height, 0);
    const start = findOffsetIndex(layout.offsets, Math.max(0, top - OVERSCAN_PX));
    const end = Math.min(
      rows.length,
      findOffsetIndex(layout.offsets, Math.min(layout.total, top + viewport.height + OVERSCAN_PX)) + 1,
    );
    return { start, end: Math.max(start + 1, end) };
  }, [layout, rows.length, viewport]);

  const panelOffset = React.useCallback((): number => {
    const root = rootRef.current;
    const panel = panelRef.current;
    if (!root || !panel) return 0;
    const rootRect = root.getBoundingClientRect();
    const panelRect = panel.getBoundingClientRect();
    return panelRect.top - rootRect.top + root.scrollTop;
  }, [panelRef]);

  const readViewport = React.useCallback((): TraceViewport => {
    const root = rootRef.current;
    if (!root) return { top: Number.POSITIVE_INFINITY, height: DEFAULT_VIEWPORT_HEIGHT };
    const height = root.clientHeight || DEFAULT_VIEWPORT_HEIGHT;
    return {
      top: Math.max(0, root.scrollTop - panelOffset()),
      height,
    };
  }, [panelOffset]);

  const updateViewport = React.useCallback(() => {
    const next = readViewport();
    viewportRef.current = next;
    setViewport(next);
  }, [readViewport]);

  const scheduleViewport = React.useCallback(() => {
    if (frame.current !== undefined) return;
    const run = () => {
      frame.current = undefined;
      updateViewport();
    };
    if (typeof requestAnimationFrame === "function") frame.current = requestAnimationFrame(run);
    else frame.current = setTimeout(run, 16) as unknown as number;
  }, [updateViewport]);

  React.useLayoutEffect(() => {
    const root = scrollRoot?.current ?? findScrollParent(panelRef.current);
    rootRef.current = root;
    updateViewport();
    if (!root) return;
    root.addEventListener("scroll", scheduleViewport, { passive: true });
    window.addEventListener("resize", scheduleViewport);
    return () => {
      root.removeEventListener("scroll", scheduleViewport);
      window.removeEventListener("resize", scheduleViewport);
      if (frame.current !== undefined) {
        if (typeof cancelAnimationFrame === "function") cancelAnimationFrame(frame.current);
        else clearTimeout(frame.current);
        frame.current = undefined;
      }
    };
  }, [panelRef, scheduleViewport, scrollRoot, updateViewport]);

  const applyHeight = React.useCallback((key: string, height: number) => {
    if (height <= 0) return;
    const oldHeight = heightsRef.current.get(key) ?? ESTIMATED_ROW_HEIGHT;
    if (Math.abs(oldHeight - height) < 1) return;
    const index = layoutRef.current.keys.indexOf(key);
    const currentTop = Number.isFinite(viewportRef.current.top)
      ? viewportRef.current.top
      : Math.max(layoutRef.current.total - viewportRef.current.height, 0);
    if (index >= 0 && layoutRef.current.offsets[index] < currentTop && rootRef.current) {
      rootRef.current.scrollTop += height - oldHeight;
    }
    const next = new Map(heightsRef.current);
    next.set(key, height);
    heightsRef.current = next;
    setHeights(next);
  }, []);

  const measureElement = React.useCallback((key: string, element: HTMLElement) => {
    const height = element.getBoundingClientRect().height || element.offsetHeight;
    applyHeight(key, height);
  }, [applyHeight]);

  const registerRow = React.useCallback((key: string, element: HTMLElement | null) => {
    const previous = rowElements.current.get(key);
    if (element === null) {
      if (previous && resizeObserver.current) resizeObserver.current.unobserve(previous);
      rowElements.current.delete(key);
      return;
    }
    rowElements.current.set(key, element);
    element.dataset.traceKey = key;
    resizeObserver.current?.observe(element);
    measureElement(key, element);
  }, [measureElement]);

  React.useLayoutEffect(() => {
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver((entries) => {
      entries.forEach((entry) => {
        const key = (entry.target as HTMLElement).dataset.traceKey;
        if (key) measureElement(key, entry.target as HTMLElement);
      });
    });
    resizeObserver.current = observer;
    rowElements.current.forEach((element) => observer.observe(element));
    return () => {
      observer.disconnect();
      resizeObserver.current = null;
    };
  }, [measureElement]);

  const getRowRef = React.useCallback((key: string) => {
    const existing = rowRefCallbacks.current.get(key);
    if (existing) return existing;
    const callback = (element: HTMLElement | null) => {
      registerRow(key, element);
      if (element === null) rowRefCallbacks.current.delete(key);
    };
    rowRefCallbacks.current.set(key, callback);
    return callback;
  }, [registerRow]);

  const scrollToIndex = React.useCallback((index: number) => {
    const root = rootRef.current;
    const top = layoutRef.current.offsets[index] ?? 0;
    const bottom = layoutRef.current.offsets[index + 1] ?? top + ESTIMATED_ROW_HEIGHT;
    const current = viewportRef.current;
    const localTop = Number.isFinite(current.top) ? current.top : Math.max(layoutRef.current.total - current.height, 0);
    if (top >= localTop && bottom <= localTop + current.height) return;
    if (root) {
      const next = top < localTop
        ? panelOffset() + top
        : panelOffset() + bottom - current.height;
      root.scrollTop = Math.max(0, next);
      updateViewport();
    } else {
      const nextTop = top < localTop ? top : bottom - current.height;
      const next = { ...current, top: Math.max(0, nextTop) };
      viewportRef.current = next;
      setViewport(next);
    }
  }, [panelOffset, updateViewport]);

  const focusIndex = React.useCallback((index: number) => {
    if (rows.length === 0) return;
    const nextIndex = Math.max(0, Math.min(index, rows.length - 1));
    activeIndex.current = nextIndex;
    pendingFocus.current = nextIndex;
    scrollToIndex(nextIndex);
    const key = layoutRef.current.keys[nextIndex];
    const element = key === undefined ? undefined : rowElements.current.get(key);
    if (element) {
      pendingFocus.current = undefined;
      focusTraceRow(element);
    }
  }, [rows.length, scrollToIndex]);

  React.useLayoutEffect(() => {
    const index = pendingFocus.current;
    if (index === undefined) return;
    const key = layout.keys[index];
    const element = key === undefined ? undefined : rowElements.current.get(key);
    if (!element) return;
    pendingFocus.current = undefined;
    focusTraceRow(element);
  }, [layout, range]);

  const onFocusCapture = React.useCallback((event: React.FocusEvent<HTMLElement>) => {
    const target = event.target instanceof HTMLElement ? event.target.closest<HTMLElement>("[data-trace-index]") : null;
    const index = target?.dataset.traceIndex;
    if (index !== undefined) activeIndex.current = Number(index);
  }, []);

  const onKeyDown = React.useCallback((event: React.KeyboardEvent<HTMLElement>) => {
    const target = event.target instanceof HTMLElement ? event.target.closest<HTMLElement>("[data-trace-index]") : null;
    const current = target?.dataset.traceIndex === undefined
      ? (activeIndex.current ?? range.start)
      : Number(target.dataset.traceIndex);
    let next: number | undefined;
    if (event.key === "ArrowDown") next = current + 1;
    else if (event.key === "ArrowUp") next = current - 1;
    else if (event.key === "Home") next = 0;
    else if (event.key === "End") next = rows.length - 1;
    else if (event.key === "PageDown") next = current + Math.max(1, Math.floor(viewport.height / ESTIMATED_ROW_HEIGHT));
    else if (event.key === "PageUp") next = current - Math.max(1, Math.floor(viewport.height / ESTIMATED_ROW_HEIGHT));
    if (next === undefined) return;
    event.preventDefault();
    focusIndex(next);
  }, [focusIndex, range.start, rows.length, viewport.height]);

  return { range, layout, getRowRef, onKeyDown, onFocusCapture, scrollToIndex };
}

/** The row a reveal request landed on, read off the stable node ids the rows carry. */
function findRowElement(root: ParentNode | null, nodeId: string): HTMLElement | null {
  if (!root) return null;
  const candidates = root.querySelectorAll("[data-node-id]");
  for (const candidate of candidates) {
    if (candidate instanceof HTMLElement && candidate.dataset.nodeId === nodeId) return candidate;
  }
  return null;
}

/** How long a revealed row keeps its highlight. */
const REVEAL_FLASH_MS = 1800;

/** The flat activity trace: every row the run produced, with expand/collapse. */
export function TraceRows({
  rows,
  cwd,
  scrollRoot,
  live = false,
  expansionState,
  onExpansionChange,
  reveal,
}: {
  rows: TraceRow[];
  cwd?: string;
  scrollRoot?: React.RefObject<HTMLElement | null>;
  live?: boolean;
  expansionState?: ReadonlyMap<string, boolean>;
  onExpansionChange?: (rowKey: string, expanded: boolean) => void;
  reveal?: RevealRequest;
}) {
  const [expanded, setExpanded] = React.useState<Map<string, boolean>>(() => new Map(expansionState));
  const [flashNodeId, setFlashNodeId] = React.useState<string | undefined>(undefined);
  const [openPreview, setOpenPreview] = React.useState<OpenFilePreview | null>(null);
  const panelRef = React.useRef<HTMLElement>(null);
  const toggle = React.useCallback((rowKey: string, startsExpanded: boolean) => {
    setExpanded((current) => {
      const next = new Map(current);
      const value = current.get(rowKey) ?? startsExpanded;
      next.set(rowKey, !value);
      onExpansionChange?.(rowKey, !value);
      return next;
    });
  }, [onExpansionChange]);
  const { range, layout, getRowRef, onKeyDown, onFocusCapture, scrollToIndex } = useTraceVirtualization(rows, panelRef, scrollRoot);
  const revealNonce = reveal?.nonce;
  // A reveal opens the rows down to the target, scrolls it into view, and
  // highlights it. Rows outside the virtualized window are not in the DOM
  // yet, so the highlight retries until the scroll brings the row along.
  React.useEffect(() => {
    if (reveal === undefined) return;
    const target = findRevealTarget(rows, reveal.nodeId);
    if (target === undefined) return;
    if (target.ancestors.length > 0) {
      setExpanded((current) => {
        const next = new Map(current);
        let changed = false;
        for (const ancestor of target.ancestors) {
          if (next.get(ancestor) !== true) {
            next.set(ancestor, true);
            changed = true;
          }
        }
        return changed ? next : current;
      });
      for (const ancestor of target.ancestors) onExpansionChange?.(ancestor, true);
    }
    scrollToIndex(target.index);
    let cancelled = false;
    let remaining = 12;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const highlight = () => {
      if (cancelled) return;
      const element = findRowElement(panelRef.current, reveal.nodeId);
      if (element !== null) {
        element.scrollIntoView?.({ block: "nearest" });
        setFlashNodeId(reveal.nodeId);
        return;
      }
      remaining -= 1;
      if (remaining > 0) timer = setTimeout(highlight, 50);
    };
    timer = setTimeout(highlight, 0);
    return () => {
      cancelled = true;
      if (timer !== undefined) clearTimeout(timer);
    };
    // The request carries its own nonce; the rows it read stay as asked.
  }, [revealNonce]);
  React.useEffect(() => {
    if (flashNodeId === undefined) return;
    const timer = setTimeout(() => setFlashNodeId(undefined), REVEAL_FLASH_MS);
    return () => clearTimeout(timer);
  }, [flashNodeId]);
  const openPreviewFile = React.useCallback(
    (expansion: ContentExpansion, filePath: string | undefined, imageDataUrl?: string) => {
      setOpenPreview({ cwd, path: filePath, expansion, imageDataUrl });
    },
    [cwd],
  );

  return (
    <section
      ref={panelRef}
      className="trace-panel"
      aria-label="What the worker did"
      tabIndex={0}
      onKeyDown={onKeyDown}
      onFocusCapture={onFocusCapture}
    >
      {rows.length === 0 ? (
        <EmptyState
          title="No activity yet"
          hint={live ? "The worker is starting up." : "This task finished without recording any steps."}
          className="detail-message"
        />
      ) : (
        <div className="trace-list-static" role="list">
          {range.start > 0 && (
            <div className="trace-list-spacer" style={{ height: layout.offsets[range.start] }} aria-hidden="true" />
          )}
          {rows.slice(range.start, range.end).map((row, offset) => {
            const index = range.start + offset;
            const key = layout.keys[index];
            return (
              <TraceRowView
                row={row}
                rowKey={row.nodeId ?? String(row.id)}
                expanded={expanded}
                onToggle={toggle}
                onOpenPreview={openPreviewFile}
                cwd={cwd}
                rowRef={getRowRef(key)}
                traceIndex={index}
                traceSetSize={rows.length}
                flashNodeId={flashNodeId}
                key={key}
              />
            );
          })}
          {range.end < rows.length && (
            <div className="trace-list-spacer" style={{ height: layout.total - layout.offsets[range.end] }} aria-hidden="true" />
          )}
        </div>
      )}
      <Modal
        open={openPreview !== null}
        onClose={() => setOpenPreview(null)}
        labelledBy="file-preview-modal-title"
        className="modal-dialog-file-preview"
      >
        {openPreview && <FilePreviewModalBody preview={openPreview} />}
      </Modal>
    </section>
  );
}
