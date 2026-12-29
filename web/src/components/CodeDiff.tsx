import * as React from "react";
import type { DiffPosition, DiffRange } from "@/domain/changes/comments";

const CodeDiffView = React.lazy(() => import("./CodeDiffView"));

/** Lets a reader comment on the diff's lines. */
export interface DiffComments {
  /** The lines that have something under them, each named once. */
  positions: DiffPosition[];
  renderAt: (position: DiffPosition) => React.ReactNode;
  /** The reader pressed the button beside a line, or dragged it over several. */
  onSelect: (range: DiffRange) => void;
}

export interface CodeDiffProps {
  /** One file's unified patch, headed by its `---` and `+++` lines. */
  patch: string;
  /** Set when the patch's hunk headers carry the file's real line numbers. */
  numbered?: boolean;
  /** Long lines fold instead of scrolling sideways. */
  wrap?: boolean;
  comments?: DiffComments;
}

export function CodeDiff(props: CodeDiffProps) {
  return (
    <React.Suspense fallback={null}>
      <CodeDiffView {...props} />
    </React.Suspense>
  );
}
