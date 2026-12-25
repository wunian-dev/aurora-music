import { useMemo } from "react";
import {
  parseReleaseMarkdown,
  type BlockNode,
  type InlineNode,
  type ListItemNode,
} from "@/lib/releaseMarkdown";
import { cn } from "@/lib/utils";

/**
 * 更新说明排版组件：把 Markdown 渲染成「小节加粗标题 + 一级实心圆点 / 二级空心圆点 + 加粗小标题」
 * 截图式层级排版，折行严格悬挂对齐（用定宽圆点列 flex 实现，而不是空格缩进）。
 * 颜色全部用主题语义令牌（text-ink / text-ink-2 / text-ink-3），玻璃浅色与暗黑主题都自适应。
 */
export function ReleaseNotesMarkdown({
  text,
  compact = false,
  className,
}: {
  text: string;
  /** 小弹窗（标题栏更新提示）紧凑模式 */
  compact?: boolean;
  className?: string;
}) {
  const blocks = useMemo(() => parseReleaseMarkdown(text), [text]);

  return (
    <div
      className={cn(
        compact
          ? "text-[11.5px] leading-[1.65] text-ink-2"
          : "text-[12.5px] leading-[1.75] text-ink-2",
        className
      )}
    >
      {blocks.map((b, i) => renderBlock(b, i, compact))}
    </div>
  );
}

function renderInline(nodes: InlineNode[]) {
  return nodes.map((n, i) => {
    if (n.type === "bold") {
      return (
        <strong key={i} className="font-semibold text-ink">
          {n.text}
        </strong>
      );
    }
    if (n.type === "code") {
      return (
        <code
          key={i}
          className="rounded bg-black/5 px-1 py-0.5 font-mono text-[0.92em] text-ink-2"
        >
          {n.text}
        </code>
      );
    }
    return <span key={i}>{n.text}</span>;
  });
}

function renderItem(item: ListItemNode, idx: number, compact: boolean) {
  const step = compact ? 14 : 18;
  // 一级圆点 •（实心），二级圆点 ◦（空心），与参考图一致
  const bullet = item.marker ?? (item.depth === 0 ? "•" : "◦");
  return (
    <div
      key={idx}
      className="flex items-start"
      style={{ paddingLeft: item.depth * step }}
    >
      <span
        className={cn(
          "w-4 shrink-0 select-none text-center text-ink-3",
          item.depth === 0 && "text-ink-2"
        )}
      >
        {bullet}
      </span>
      <div className="min-w-0 flex-1">{renderInline(item.inline)}</div>
    </div>
  );
}

function renderBlock(b: BlockNode, idx: number, compact: boolean) {
  if (b.type === "heading") {
    return (
      <div
        key={idx}
        className={cn(
          "font-semibold text-ink",
          compact ? "mb-1 mt-2.5 text-[12px] first:mt-0" : "mb-1.5 mt-4 text-[13.5px] first:mt-0"
        )}
      >
        {b.text}
      </div>
    );
  }
  if (b.type === "list") {
    return (
      <div key={idx} className="my-1 space-y-1 first:mt-0 last:mb-0">
        {b.items.map((it, j) => renderItem(it, j, compact))}
      </div>
    );
  }
  return (
    <p key={idx} className="my-1.5 first:mt-0 last:mb-0">
      {renderInline(b.inline)}
    </p>
  );
}
