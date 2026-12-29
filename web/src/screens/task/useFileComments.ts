// Ties a task's saved comments, and the one being written, to the files on screen.

import * as React from "react";
import type { ChangedFileView } from "@/domain/changes";
import {
  commentedLines,
  placeComments,
  type DiffListing,
  type DiffRange,
  type PlacedComment,
  type ReviewComment,
} from "@/domain/changes/comments";
import { fileLines } from "@/lib/unified-patch";
import {
  addComment,
  attachComments,
  deleteComment,
  dropUnsavedText,
  editComment,
  useReviewComments,
} from "@/state/review-comments";
import { NEW_COMMENT_ID, type CommentActions } from "./ReviewComments";

/** A file as one place in the panel lists it. */
export interface ListedFile {
  file: ChangedFileView;
  /** Set when files are grouped by turn. */
  turn?: string;
}

export interface FileComments {
  /** The comments that belong in one listing of a file. */
  placedIn: (listed: ListedFile) => PlacedComment[];
  /** Comments on files the panel is not showing. */
  unlisted: { path: string; comments: ReviewComment[] }[];
  /** Saved comments not yet in the reply box. */
  waiting: number;
  actions: CommentActions;
  commentOnFile: (listed: ListedFile) => void;
  commentOnLines: (listed: ListedFile, range: DiffRange) => void;
  attachAll: () => void;
}

interface OpenBox {
  path: string;
  comment: ReviewComment;
}

const NONE: PlacedComment[] = [];

function listingKey({ file, turn }: ListedFile): string {
  return turn === undefined ? file.path : `${turn}/${file.path}`;
}

function toListing(listed: ListedFile): DiffListing {
  return {
    key: listingKey(listed),
    turn: listed.turn,
    lines: fileLines(listed.file),
    numbered: listed.file.patch !== undefined,
  };
}

export function useFileComments({
  taskId,
  comparison,
  listed,
  onOpen,
  onClosed,
}: {
  taskId: string;
  comparison: string;
  /** Every listing on screen, newest turn first. */
  listed: ListedFile[];
  onOpen: (path: string) => void;
  onClosed: (path: string) => void;
}): FileComments {
  const saved = useReviewComments(taskId);
  const [box, setBox] = React.useState<OpenBox>();

  const { placed, unlisted } = React.useMemo(() => {
    const byPath = new Map(Object.entries(saved));
    if (box?.comment.id === NEW_COMMENT_ID) {
      byPath.set(box.path, [...(byPath.get(box.path) ?? []), box.comment]);
    }
    const listings = new Map<string, DiffListing[]>();
    for (const entry of listed) {
      const { path } = entry.file;
      if (byPath.has(path)) listings.set(path, [...(listings.get(path) ?? []), toListing(entry)]);
    }
    const placed = new Map<string, PlacedComment[]>();
    const unlisted: FileComments["unlisted"] = [];
    for (const [path, comments] of byPath) {
      const places = listings.get(path);
      if (places === undefined) {
        unlisted.push({ path, comments });
        continue;
      }
      for (const [key, here] of placeComments(comments, places, comparison)) placed.set(key, here);
    }
    return { placed, unlisted };
  }, [box, comparison, listed, saved]);

  const pathOf = (comment: ReviewComment) => Object.keys(saved).find((path) => saved[path].includes(comment));

  const openBox = (path: string, comment: ReviewComment) => {
    setBox({ path, comment });
    onOpen(path);
  };

  const closeBox = () => {
    setBox(undefined);
    if (box) onClosed(box.path);
  };

  const newComment = ({ turn }: ListedFile): ReviewComment => ({
    id: NEW_COMMENT_ID,
    body: "",
    attached: false,
    comparison,
    turn,
  });

  const textKey = (comment: ReviewComment): string => {
    if (comment.id !== NEW_COMMENT_ID) return comment.id;
    const { lines } = comment;
    const place = lines ? `${lines.side}:${lines.start}-${lines.end}` : "file";
    return `${taskId}:${box?.path}:${comment.turn}:${place}`;
  };

  return {
    placedIn: (entry) => placed.get(listingKey(entry)) ?? NONE,
    unlisted,
    waiting: Object.values(saved).flat().filter((comment) => !comment.attached).length,
    actions: {
      openId: box?.comment.id,
      textKey,
      onEdit: (comment) => {
        const path = pathOf(comment);
        if (path !== undefined) setBox({ path, comment });
      },
      onDelete: (comment) => {
        dropUnsavedText(textKey(comment));
        deleteComment(taskId, comment.id);
        const path = pathOf(comment);
        if (path !== undefined) onClosed(path);
      },
      onSave: (comment, body) => {
        if (comment.id !== NEW_COMMENT_ID) editComment(taskId, comment.id, body);
        else if (box) addComment(taskId, box.path, { ...comment, id: crypto.randomUUID(), body });
        closeBox();
      },
      onClose: closeBox,
    },
    commentOnFile: (entry) => openBox(entry.file.path, newComment(entry)),
    commentOnLines: (entry, range) => {
      const places = listed.filter(({ file }) => file.path === entry.file.path).map(toListing);
      const lines = commentedLines(range, toListing(entry), places);
      if (lines) openBox(entry.file.path, { ...newComment(entry), lines });
    },
    attachAll: () => attachComments(taskId),
  };
}
