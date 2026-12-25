/**
 * Release Notes 轻量 Markdown 解析（纯函数，零依赖，不碰 HTML 字符串）。
 *
 * 支持 GitHub 发版说明里用到的结构：
 *   - `#`~`####` 小节标题（去掉 `###`，渲染为纯文字加粗小节标题）
 *   - 无序列表 `- ` / `* ` / `+ ` 与缩进二级圆点（2 空格 = 一级缩进）
 *   - 有序列表 `1. `（保留序号）
 *   - 行内 `**加粗**` 与 `` `行内代码` ``（去掉裸符号）
 *
 * 输出结构化 AST 交给 React 节点渲染（不用 innerHTML，零 XSS 面）。
 */

export type InlineNode =
  | { type: "text"; text: string }
  | { type: "bold"; text: string }
  | { type: "code"; text: string };

export interface ListItemNode {
  /** 缩进层级：0 = 实心圆点，1 = 空心圆点（更深依次递增，上限 3） */
  depth: number;
  /** 有序列表序号（如 "1."），无序为 null */
  marker: string | null;
  inline: InlineNode[];
}

export type BlockNode =
  | { type: "heading"; level: number; text: string }
  | { type: "list"; items: ListItemNode[] }
  | { type: "paragraph"; inline: InlineNode[] };

/** 解析单行内的 `**bold**` 与 `` `code` ``；未闭合的标记原样保留为普通文字，不会崩。 */
export function parseInline(raw: string): InlineNode[] {
  const s = raw.trim();
  if (!s) return [];
  const out: InlineNode[] = [];
  const re = /(\*\*([\s\S]+?)\*\*|`([^`]+?)`)/g;
  let last = 0;
  let m: RegExpExecArray | null;
  while ((m = re.exec(s)) !== null) {
    if (m.index > last) out.push({ type: "text", text: s.slice(last, m.index) });
    if (m[2] !== undefined) out.push({ type: "bold", text: m[2] });
    else if (m[3] !== undefined) out.push({ type: "code", text: m[3] });
    last = re.lastIndex;
  }
  if (last < s.length) out.push({ type: "text", text: s.slice(last) });
  return out.length ? out : [{ type: "text", text: s }];
}

function matchItem(line: string): ListItemNode | null {
  const m = line.match(/^(\s*)(?:(\d+[.)])|([-*+•]))\s+(.*)$/);
  if (!m) return null;
  const indent = (m[1] ?? "").replace(/\t/g, "  ").length;
  const depth = Math.min(3, Math.floor(indent / 2));
  const text = (m[4] ?? "").trim();
  if (!text) return null;
  return {
    depth,
    marker: m[2] ? m[2] : null,
    inline: parseInline(text),
  };
}

function matchHeading(line: string): { level: number; text: string } | null {
  const m = line.match(/^(#{1,4})\s+(.+?)\s*#*\s*$/);
  if (!m) return null;
  const text = (m[2] ?? "").replace(/\*\*/g, "").replace(/`/g, "").trim();
  if (!text) return null;
  return { level: m[1].length, text };
}

/** 把 Release Notes Markdown 文本解析为标题 / 列表组 / 段落块。 */
export function parseReleaseMarkdown(md: string): BlockNode[] {
  if (typeof md !== "string") return [];
  let clean = md.replace(/\r\n?/g, "\n").trim();
  // 兼容线上历史正文开头误写的字面量 `/n`
  if (clean.startsWith("/n")) clean = clean.slice(2).trimStart();

  const lines = clean.split("\n");
  const blocks: BlockNode[] = [];
  let i = 0;

  while (i < lines.length) {
    if (lines[i].trim() === "") {
      i++;
      continue;
    }

    const h = matchHeading(lines[i]);
    if (h) {
      blocks.push({ type: "heading", level: h.level, text: h.text });
      i++;
      continue;
    }

    if (matchItem(lines[i])) {
      const items: ListItemNode[] = [];
      while (i < lines.length) {
        const it = matchItem(lines[i]);
        if (it) {
          items.push(it);
          i++;
          continue;
        }
        // 松散列表：空行后下一非空行仍是列表项时，保持在同一个列表组里，间距更整齐
        if (lines[i].trim() === "") {
          let j = i + 1;
          while (j < lines.length && lines[j].trim() === "") j++;
          if (j < lines.length && matchItem(lines[j])) {
            i = j;
            continue;
          }
        }
        break;
      }
      if (items.length) blocks.push({ type: "list", items });
      continue;
    }

    // 普通段落：连续非标题、非列表、非空行合并
    const para: string[] = [];
    while (i < lines.length && lines[i].trim() !== "") {
      if (matchHeading(lines[i]) || matchItem(lines[i])) break;
      para.push(lines[i].trim());
      i++;
    }
    if (para.length) blocks.push({ type: "paragraph", inline: parseInline(para.join(" ")) });
  }

  return blocks;
}
