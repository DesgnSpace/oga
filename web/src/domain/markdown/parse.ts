export const MAX_MARKDOWN_CHARS = 20_000;
export const MAX_BLOCKS = 400;

export type Inline =
  | { type: "text"; text: string }
  | { type: "bold"; text: string }
  | { type: "italic"; text: string }
  | { type: "strike"; text: string }
  | { type: "code"; text: string }
  | { type: "link"; text: string; href: string };

/** `null` means the column carries no explicit alignment. */
export type ColumnAlign = "left" | "center" | "right" | null;

export type ListItem = {
  text: string;
  /** `null` outside a task list; otherwise the checkbox state. */
  checked: boolean | null;
  children: NestedList | null;
};

export type NestedList = { ordered: boolean; items: ListItem[] };

/** Link destinations by normalised label, collected from `[label]: url` lines. */
export type ReferenceMap = ReadonlyMap<string, string>;

export type ParsedMarkdown = {
  blocks: Block[];
  truncated: boolean;
  refs: ReferenceMap;
};

export type Block =
  | { type: "heading"; level: number; text: string }
  | { type: "paragraph"; text: string }
  | { type: "bulletList"; items: ListItem[] }
  | { type: "orderedList"; items: ListItem[] }
  | { type: "blockquote"; text: string }
  | { type: "codeBlock"; language: string | null; code: string }
  | { type: "thematicBreak" }
  | { type: "table"; align: ColumnAlign[]; header: string[]; rows: string[][] };

export type CodeLanguage =
  | "plain"
  | "rust"
  | "typescript"
  | "tsx"
  | "javascript"
  | "json"
  | "markdown"
  | "yaml"
  | "toml"
  | "shell"
  | "python"
  | "css"
  | "html"
  | "sql"
  | "swift"
  | "go"
  | "ruby"
  | "java"
  | "kotlin"
  | "php"
  | "c"
  | "cpp"
  | "csharp";

export function sanitizeHref(raw: string): string | null {
  const trimmed = raw.trim();
  if (trimmed.length === 0) return null;
  const lower = trimmed.toLowerCase();
  if (
    lower.startsWith("javascript:") ||
    lower.startsWith("data:") ||
    lower.startsWith("vbscript:")
  ) {
    return null;
  }
  return trimmed;
}

const ESCAPABLE = "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~";

/**
 * The entities worth resolving in model and repository prose: the five that
 * markup reserves, plus the typography and symbols that actually turn up.
 * Anything else stays literal rather than guessing.
 */
const NAMED_ENTITIES = new Map([
  ["amp", "&"],
  ["lt", "<"],
  ["gt", ">"],
  ["quot", '"'],
  ["apos", "'"],
  ["nbsp", "\u00a0"],
  ["mdash", "\u2014"],
  ["ndash", "\u2013"],
  ["hellip", "\u2026"],
  ["lsquo", "\u2018"],
  ["rsquo", "\u2019"],
  ["ldquo", "\u201c"],
  ["rdquo", "\u201d"],
  ["copy", "\u00a9"],
  ["reg", "\u00ae"],
  ["trade", "\u2122"],
  ["deg", "\u00b0"],
  ["times", "\u00d7"],
  ["rarr", "\u2192"],
  ["larr", "\u2190"],
  ["le", "\u2264"],
  ["ge", "\u2265"],
  ["ne", "\u2260"],
]);

const ENTITY = /^&(#[0-9]{1,7}|#[xX][0-9a-fA-F]{1,6}|[a-zA-Z][a-zA-Z0-9]{1,31});/;

function codePointText(code: number): string | null {
  if (!Number.isInteger(code) || code <= 0 || code > 0x10ffff) return null;
  if (code >= 0xd800 && code <= 0xdfff) return null;
  return String.fromCodePoint(code);
}

function entityAt(text: string, start: number): { text: string; end: number } | null {
  const match = ENTITY.exec(text.slice(start));
  if (!match) return null;
  const body = match[1];
  const decoded =
    body[0] === "#"
      ? codePointText(
          body[1] === "x" || body[1] === "X"
            ? Number.parseInt(body.slice(2), 16)
            : Number.parseInt(body.slice(1), 10),
        )
      : (NAMED_ENTITIES.get(body) ?? null);
  if (decoded === null) return null;
  return { text: decoded, end: start + match[0].length };
}

/**
 * Resolves backslash escapes and character entities into the literal text they
 * stand for. The result is never markup: it reaches the DOM as a text node, so
 * a decoded `<` stays a `<` the reader sees.
 */
function decodeText(raw: string): string {
  if (!raw.includes("\\") && !raw.includes("&")) return raw;
  let out = "";
  let i = 0;
  while (i < raw.length) {
    if (raw[i] === "\\" && i + 1 < raw.length && ESCAPABLE.includes(raw[i + 1])) {
      out += raw[i + 1];
      i += 2;
      continue;
    }
    if (raw[i] === "&") {
      const entity = entityAt(raw, i);
      if (entity) {
        out += entity.text;
        i = entity.end;
        continue;
      }
    }
    out += raw[i];
    i += 1;
  }
  return out;
}

function normalizeLabel(label: string): string {
  return label.trim().toLowerCase().split(/\s+/).join(" ");
}

export function languageFromFence(info: string): CodeLanguage {
  const lang = info.trim().toLowerCase();
  const first = lang.split(/\s+/)[0] ?? "";
  switch (first) {
    case "rs":
    case "rust":
      return "rust";
    case "ts":
    case "typescript":
      return "typescript";
    case "tsx":
    case "jsx":
      return "tsx";
    case "js":
    case "mjs":
    case "cjs":
    case "javascript":
      return "javascript";
    case "json":
    case "jsonl":
      return "json";
    case "yml":
    case "yaml":
      return "yaml";
    case "toml":
      return "toml";
    case "sh":
    case "bash":
    case "zsh":
    case "fish":
    case "shell":
      return "shell";
    case "py":
    case "python":
      return "python";
    case "css":
    case "scss":
      return "css";
    case "html":
    case "htm":
      return "html";
    case "sql":
      return "sql";
    case "swift":
      return "swift";
    case "go":
      return "go";
    case "rb":
    case "ruby":
      return "ruby";
    case "java":
      return "java";
    case "kt":
    case "kts":
    case "kotlin":
      return "kotlin";
    case "php":
      return "php";
    case "c":
      return "c";
    case "cpp":
    case "c++":
    case "cc":
    case "cxx":
      return "cpp";
    case "cs":
    case "csharp":
      return "csharp";
    case "md":
    case "markdown":
      return "markdown";
    case "":
      return "plain";
    default:
      return "plain";
  }
}

/**
 * The characters that can open an inline token, plus a bare URL. The scanner
 * jumps straight to the next one instead of asking at every position, which is
 * what keeps a formatting-free paragraph a single pass.
 */
const INLINE_CANDIDATE = /[`[*_~\\]|https?:\/\//gi;
const AUTOLINK = /https?:\/\/[^\s<]+/iy;
const AUTOLINK_TRAILING = ".,)>";

export function parseInline(text: string, refs?: ReferenceMap): Inline[] {
  const out: Inline[] = [];
  const length = text.length;
  let i = 0;

  function pushText(plain: string) {
    if (plain.length === 0) return;
    const last = out[out.length - 1];
    if (last && last.type === "text") last.text += plain;
    else out.push({ type: "text", text: plain });
  }

  function autolinkAt(index: number): { href: string; end: number } | null {
    AUTOLINK.lastIndex = index;
    const match = AUTOLINK.exec(text);
    if (match === null) return null;

    let end = index + match[0].length;
    while (end > index && AUTOLINK_TRAILING.includes(text[end - 1])) end -= 1;
    if (end === index) return null;
    return { href: text.slice(index, end), end };
  }

  while (i < length) {
    // backslash escape \*
    if (i + 1 < length && text[i] === "\\" && ESCAPABLE.includes(text[i + 1])) {
      pushText(text[i + 1]);
      i += 2;
      continue;
    }

    // inline code `code`
    if (text[i] === "`") {
      const close = text.indexOf("`", i + 1);
      if (close !== -1) {
        out.push({ type: "code", text: text.slice(i + 1, close) });
        i = close + 1;
        continue;
      }
    }

    const autolink = autolinkAt(i);
    if (autolink) {
      out.push({ type: "link", text: autolink.href, href: autolink.href });
      i = autolink.end;
      continue;
    }

    // link [text](url)
    if (text[i] === "[") {
      const textEnd = text.indexOf("]", i + 1);
      if (textEnd !== -1) {
        if (textEnd + 1 < length && text[textEnd + 1] === "(") {
          const closeParen = text.indexOf(")", textEnd + 2);
          if (closeParen !== -1) {
            const linkText = text.slice(i + 1, textEnd);
            const hrefRaw = text.slice(textEnd + 2, closeParen);
            const href = sanitizeHref(decodeText(hrefRaw));
            if (href !== null) {
              out.push({ type: "link", text: decodeText(linkText), href });
              i = closeParen + 1;
              continue;
            }
          }
        }

        // reference link [text][label], or [text][] reusing the text as label
        if (textEnd + 1 < length && text[textEnd + 1] === "[") {
          const closeRef = text.indexOf("]", textEnd + 2);
          if (closeRef !== -1) {
            const linkText = text.slice(i + 1, textEnd);
            const labelRaw = text.slice(textEnd + 2, closeRef);
            const label = normalizeLabel(
              labelRaw.length === 0 ? linkText : labelRaw,
            );
            const target = refs?.get(label);
            const href =
              target === undefined ? null : sanitizeHref(decodeText(target));
            if (href !== null) {
              out.push({ type: "link", text: decodeText(linkText), href });
              i = closeRef + 1;
              continue;
            }
          }
        }
      }
    }

    // bold ** or __
    if (
      i + 1 < length &&
      ((text[i] === "*" && text[i + 1] === "*") ||
        (text[i] === "_" && text[i + 1] === "_" && !isWordChar(text[i - 1])))
    ) {
      const delim = text[i];
      const found = findDoubled(text, i + 2, delim);
      if (found !== -1) {
        const inner = text.slice(i + 2, found);
        if (inner.length !== 0 && !inner.includes("\n")) {
          out.push({ type: "bold", text: decodeText(inner) });
          i = found + 2;
          continue;
        }
      }
    }

    // strikethrough ~~
    if (i + 1 < length && text[i] === "~" && text[i + 1] === "~") {
      const found = findDoubled(text, i + 2, "~");
      if (found !== -1) {
        const inner = text.slice(i + 2, found);
        if (inner.length !== 0 && !inner.includes("\n")) {
          out.push({ type: "strike", text: decodeText(inner) });
          i = found + 2;
          continue;
        }
      }
    }

    // italic * or _
    if (text[i] === "*" || (text[i] === "_" && !isWordChar(text[i - 1]))) {
      const delim = text[i];
      const found = findSingle(text, i + 1, delim);
      if (found !== -1) {
        const inner = text.slice(i + 1, found);
        if (inner.length !== 0 && !inner.includes("\n")) {
          out.push({ type: "italic", text: decodeText(inner) });
          i = found + 1;
          continue;
        }
      }
    }

    // plain text: keep the character that opened nothing, then run to the
    // next candidate in one search
    const start = i;
    i += 1;
    INLINE_CANDIDATE.lastIndex = i;
    const next = INLINE_CANDIDATE.exec(text);
    i = next === null ? length : next.index;
    pushText(decodeText(text.slice(start, i)));
  }

  return out;
}

const WORD_CHAR = /[\p{L}\p{N}]/u;

/** An underscore touching a letter or digit on that side is part of a word, as in `snake_case`, not emphasis. */
function isWordChar(c: string | undefined): boolean {
  return c !== undefined && WORD_CHAR.test(c);
}

/**
 * Finds where a doubled delimiter closes, as `**` and `~~` are written.
 * A backslash escapes the delimiter that follows it.
 */
function findDoubled(text: string, from: number, delim: string): number {
  const limit = text.length - 1;
  let j = from;
  while (j < limit) {
    const c = text[j];
    if (c === "\\") {
      j += 2;
      continue;
    }
    if (c === delim && text[j + 1] === delim && !(delim === "_" && isWordChar(text[j + 2]))) return j;
    j += 1;
  }
  return -1;
}

/**
 * Finds where a single delimiter closes. It refuses one that is half of a
 * doubled pair, so `**bold**` never reads as emphasis, and gives up at a
 * newline, so a stray `*` cannot reach across a line.
 */
function findSingle(text: string, from: number, delim: string): number {
  const length = text.length;
  let j = from;
  while (j < length) {
    const c = text[j];
    if (c === "\\") {
      j += 2;
      continue;
    }
    if (c === delim) {
      const prevIsSame = j > 0 && text[j - 1] === delim;
      const nextIsSame = j + 1 < length && text[j + 1] === delim;
      const insideWord = delim === "_" && isWordChar(text[j + 1]);
      if (!prevIsSame && !nextIsSame && !insideWord) return j;
    } else if (c === "\n") {
      return -1;
    }
    j += 1;
  }
  return -1;
}

function headingLevel(line: string): { level: number; text: string } | null {
  const trimmed = line.trimStart();
  let count = 0;
  for (const c of trimmed) {
    if (c === "#" && count < 6) count += 1;
    else break;
  }
  if (count === 0) return null;
  const rest = trimmed.slice(count);
  if (rest.startsWith(" ") || rest.startsWith("\t")) {
    return { level: count, text: rest.trimStart() };
  }
  if (rest.length === 0) {
    return { level: count, text: "" };
  }
  return null;
}

/**
 * A run of `=` or `-` under a paragraph underlines it into a heading. Only a
 * bare run counts, so `- - -` stays the thematic break it looks like.
 */
function setextLevel(line: string): number | null {
  const t = line.trim();
  if (t.length === 0) return null;
  const marker = t[0];
  if (marker !== "=" && marker !== "-") return null;
  for (const c of t) {
    if (c !== marker) return null;
  }
  return marker === "=" ? 1 : 2;
}

function isThematicBreak(line: string): boolean {
  const t = line.trim();
  if (t.length < 3) return false;
  const marker = t[0];
  if (marker !== "-" && marker !== "*" && marker !== "_") return false;
  let count = 0;
  for (const c of t) {
    if (c === marker) count += 1;
    else if (c !== " " && c !== "\t") return false;
  }
  return count >= 3;
}

type ListMarker = {
  indent: number;
  ordered: boolean;
  text: string;
  checked: boolean | null;
};

function listMarker(line: string): ListMarker | null {
  let indent = 0;
  let i = 0;
  while (i < line.length) {
    if (line[i] === " ") indent += 1;
    else if (line[i] === "\t") indent += 4;
    else break;
    i += 1;
  }
  const rest = line.slice(i);

  let body: string | null = null;
  let ordered = false;
  if (rest.startsWith("- ") || rest.startsWith("* ") || rest.startsWith("+ ")) {
    body = rest.slice(2);
  } else {
    let digits = 0;
    for (const c of rest) {
      if (c >= "0" && c <= "9") digits += 1;
      else break;
    }
    if (digits !== 0 && digits <= 9 && rest.slice(digits).startsWith(". ")) {
      ordered = true;
      body = rest.slice(digits + 2);
    }
  }
  if (body === null) return null;

  const task = taskMarker(body);
  if (task) return { indent, ordered, text: task.text, checked: task.checked };
  return { indent, ordered, text: body, checked: null };
}

function taskMarker(body: string): { checked: boolean; text: string } | null {
  const match = /^\[([ xX])\](?:\s+|$)/.exec(body);
  if (!match) return null;
  return { checked: match[1] !== " ", text: body.slice(match[0].length) };
}

/**
 * Reads one run of list lines into a tree, nesting a line under the item above
 * it when it is indented further. A run ends at the first line that is not a
 * list item, or where a marker of the other kind starts a sibling list.
 */
function parseList(lines: string[], start: number, first: ListMarker) {
  const root: NestedList = { ordered: first.ordered, items: [] };
  const openLists: { indent: number; list: NestedList }[] = [
    { indent: first.indent, list: root },
  ];
  let i = start;
  let count = 0;

  while (i < lines.length && count < MAX_BLOCKS) {
    const marker = listMarker(lines[i]);
    if (marker === null) break;

    while (
      openLists.length > 1 &&
      marker.indent < openLists[openLists.length - 1].indent
    ) {
      openLists.pop();
    }
    const top = openLists[openLists.length - 1];
    const item: ListItem = {
      text: marker.text,
      checked: marker.checked,
      children: null,
    };
    const parent = top.list.items[top.list.items.length - 1];

    if (marker.indent > top.indent && parent !== undefined) {
      const child: NestedList = { ordered: marker.ordered, items: [item] };
      parent.children = child;
      openLists.push({ indent: marker.indent, list: child });
    } else {
      if (marker.ordered !== top.list.ordered) break;
      top.list.items.push(item);
    }

    count += 1;
    i += 1;
  }

  return { list: root, next: i };
}

function tableCells(line: string): string[] {
  let s = line.trim();
  if (s.startsWith("|")) s = s.slice(1);
  if (s.endsWith("|") && !s.endsWith("\\|")) s = s.slice(0, -1);

  const cells: string[] = [];
  let cell = "";
  for (let i = 0; i < s.length; i += 1) {
    if (s[i] === "\\" && s[i + 1] === "|") {
      cell += "|";
      i += 1;
    } else if (s[i] === "|") {
      cells.push(cell.trim());
      cell = "";
    } else {
      cell += s[i];
    }
  }
  cells.push(cell.trim());
  return cells;
}

function delimiterRow(line: string): ColumnAlign[] | null {
  if (!line.includes("-")) return null;
  const align: ColumnAlign[] = [];
  for (const cell of tableCells(line)) {
    const left = cell.startsWith(":");
    const right = cell.length > 1 && cell.endsWith(":");
    const dashes = cell.slice(left ? 1 : 0, right ? cell.length - 1 : cell.length);
    if (dashes.length === 0) return null;
    for (const c of dashes) {
      if (c !== "-") return null;
    }
    if (left && right) align.push("center");
    else if (right) align.push("right");
    else if (left) align.push("left");
    else align.push(null);
  }
  return align;
}

function isBlockquote(line: string): string | null {
  const t = line.trimStart();
  if (t.startsWith("> ")) return t.slice(2);
  if (t === ">") return "";
  return null;
}

/**
 * A pipe table is only a table once the row under the header is a delimiter
 * row with the same number of columns, so a lone line of prose containing a
 * pipe stays prose.
 */
function tableAt(
  lines: string[],
  start: number,
): { block: Block; next: number } | null {
  const headerLine = lines[start];
  if (headerLine === undefined || !headerLine.includes("|")) return null;
  const delimiterLine = lines[start + 1];
  if (delimiterLine === undefined || !delimiterLine.includes("|")) return null;

  const align = delimiterRow(delimiterLine);
  if (align === null) return null;
  const header = tableCells(headerLine);
  if (header.length !== align.length) return null;

  const rows: string[][] = [];
  let i = start + 2;
  while (i < lines.length && rows.length < MAX_BLOCKS) {
    const line = lines[i];
    if (line.trim().length === 0 || !line.includes("|")) break;
    const cells = tableCells(line);
    while (cells.length < header.length) cells.push("");
    rows.push(cells.slice(0, header.length));
    i += 1;
  }

  return { block: { type: "table", align, header, rows }, next: i };
}

/**
 * The offset just past the first `limit` code points, so a long source can be
 * cut without expanding the whole string into an array of characters first.
 */
function codePointLimit(text: string, limit: number): number {
  let at = 0;
  let seen = 0;
  while (at < text.length && seen < limit) {
    const unit = text.charCodeAt(at);
    const paired =
      unit >= 0xd800 &&
      unit <= 0xdbff &&
      at + 1 < text.length &&
      text.charCodeAt(at + 1) >= 0xdc00 &&
      text.charCodeAt(at + 1) <= 0xdfff;
    at += paired ? 2 : 1;
    seen += 1;
  }
  return at;
}

const REFERENCE_DEFINITION = /^ {0,3}\[([^\]]+)\]:\s*(\S+)\s*(?:["'(].*)?$/;

/**
 * Lifts `[label]: url` lines out of the source into a lookup, blanking them so
 * they never render as prose of their own.
 */
function takeReferences(lines: string[]): ReferenceMap {
  const refs = new Map<string, string>();
  let fenced = false;
  for (let i = 0; i < lines.length; i += 1) {
    if (lines[i].trim().startsWith("```")) {
      fenced = !fenced;
      continue;
    }
    if (fenced) continue;
    const match = REFERENCE_DEFINITION.exec(lines[i]);
    if (!match) continue;
    const label = normalizeLabel(match[1]);
    let target = match[2];
    if (target.startsWith("<") && target.endsWith(">")) {
      target = target.slice(1, -1);
    }
    if (label.length !== 0 && !refs.has(label)) refs.set(label, target);
    lines[i] = "";
  }
  return refs;
}

export function parseBlocks(source: string): ParsedMarkdown {
  let truncated = false;
  let limited = source;
  if (source.length > MAX_MARKDOWN_CHARS) {
    const cut = codePointLimit(source, MAX_MARKDOWN_CHARS);
    truncated = cut < source.length;
    if (truncated) limited = source.slice(0, cut);
  }
  const lines = limited.includes("\r")
    ? limited.split(/\r?\n/)
    : limited.split("\n");
  // A trailing newline would otherwise leave an empty final line to parse.
  if (limited.endsWith("\n") && lines[lines.length - 1] === "") {
    lines.pop();
  }

  const refs = takeReferences(lines);
  const blocks: Block[] = [];
  let i = 0;
  while (i < lines.length && blocks.length < MAX_BLOCKS) {
    const line = lines[i];
    const trimmed = line.trim();
    if (trimmed.length === 0) {
      i += 1;
      continue;
    }

    // fenced code
    if (trimmed.startsWith("```")) {
      const infoRaw = trimmed.slice(3);
      const info = infoRaw.trim();
      const language = info.length === 0 ? null : info;
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length) {
        if (lines[i].trim().startsWith("```")) {
          i += 1;
          break;
        }
        codeLines.push(lines[i]);
        i += 1;
      }
      blocks.push({ type: "codeBlock", language, code: codeLines.join("\n") });
      continue;
    }

    const heading = headingLevel(line);
    if (heading) {
      blocks.push({ type: "heading", level: heading.level, text: heading.text });
      i += 1;
      continue;
    }

    if (isThematicBreak(line)) {
      blocks.push({ type: "thematicBreak" });
      i += 1;
      continue;
    }

    const bq = isBlockquote(line);
    if (bq !== null) {
      const parts: string[] = [bq];
      i += 1;
      while (i < lines.length) {
        const nxt = isBlockquote(lines[i]);
        if (nxt !== null) {
          parts.push(nxt);
          i += 1;
        } else break;
      }
      blocks.push({ type: "blockquote", text: parts.join("\n") });
      continue;
    }

    const marker = listMarker(line);
    if (marker !== null) {
      const { list, next } = parseList(lines, i, marker);
      blocks.push({
        type: list.ordered ? "orderedList" : "bulletList",
        items: list.items,
      });
      i = next;
      continue;
    }

    const table = tableAt(lines, i);
    if (table) {
      blocks.push(table.block);
      i = table.next;
      continue;
    }

    // paragraph: collect consecutive non-block lines
    const para: string[] = [line.trim()];
    i += 1;
    let underlined: number | null = null;
    while (i < lines.length) {
      const nxt = lines[i];
      const level = setextLevel(nxt);
      if (level !== null) {
        underlined = level;
        i += 1;
        break;
      }
      if (
        nxt.trim().length === 0 ||
        headingLevel(nxt) !== null ||
        nxt.trim().startsWith("```") ||
        isThematicBreak(nxt) ||
        isBlockquote(nxt) !== null ||
        listMarker(nxt) !== null ||
        tableAt(lines, i) !== null
      ) {
        break;
      }
      para.push(nxt.trim());
      i += 1;
    }
    const text = para.join(" ");
    blocks.push(
      underlined === null
        ? { type: "paragraph", text }
        : { type: "heading", level: underlined, text },
    );
  }

  return { blocks, truncated, refs };
}
