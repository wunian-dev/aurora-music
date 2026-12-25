import { AnimatePresence, motion } from "framer-motion";
import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { ChevronRight } from "lucide-react";
import { cn } from "@/lib/utils";
import { useEscLayer } from "@/lib/escStack";

export interface MenuItem {
  label: string;
  icon?: ReactNode;
  danger?: boolean;
  disabled?: boolean;
  onSelect(): void;
  separator?: boolean;
  /**
   * 二级菜单（与 onSelect 二选一）。
   * 例：「添加到歌单」右边展开所有歌单，而不是先弹一个对话框再选。
   * 鼠标移上去 / 键盘聚焦即展开；点父项本身不再触发任何动作。
   */
  children?: MenuItem[];
}

interface ContextMenuState {
  x: number;
  y: number;
  items: MenuItem[];
}

export function useContextMenu() {
  const [state, setState] = useState<ContextMenuState | null>(null);

  const open = (e: React.MouseEvent, items: MenuItem[]) => {
    e.preventDefault();
    e.stopPropagation();
    setState({ x: e.clientX, y: e.clientY, items });
  };
  const close = () => setState(null);

  useEscLayer(Boolean(state), close);

  useEffect(() => {
    if (!state) return;
    const onDown = (e: MouseEvent) => {
      // 二级菜单 portal 到 body（在卡片 DOM 树之外）：靠标记类名识别，点击二级菜单不误关
      const t = e.target as HTMLElement | null;
      if (t?.closest("[data-menu-card]")) return;
      close();
    };
    const onBlur = () => close();
    window.addEventListener("mousedown", onDown);
    window.addEventListener("blur", onBlur);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("blur", onBlur);
    };
  }, [state]);

  const node = <AnimatePresence>{state && <ContextMenuView state={state} onClose={close} />}</AnimatePresence>;

  return { open, close, node };
}

function ContextMenuView({ state, onClose }: { state: ContextMenuState; onClose(): void }) {
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState({ x: state.x, y: state.y });

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    const x = Math.max(8, Math.min(state.x, window.innerWidth - rect.width - 12));
    const y = Math.max(8, Math.min(state.y, window.innerHeight - rect.height - 12));
    setPos({ x, y });
  }, [state]);

  return createPortal(
    <motion.div
      ref={ref}
      style={{ left: pos.x, top: pos.y }}
      initial={{ opacity: 0, scale: 0.96, y: -4 }}
      animate={{ opacity: 1, scale: 1, y: 0 }}
      exit={{ opacity: 0, scale: 0.97 }}
      transition={{ duration: 0.14, ease: [0.22, 1, 0.36, 1] }}
      data-menu-card
      className="fixed z-[10000] min-w-[196px] rounded-[18px] glass p-1.5"
      onMouseDown={(e) => e.stopPropagation()}
      // 子菜单是这张卡片外的 fixed 节点，卡片本身不能 overflow-hidden，
      // 否则展开时会被裁掉（滚动交给内层列表）
    >
      <div
        className="flex flex-col overflow-visible"
        style={{ maxHeight: `calc(100dvh - ${pos.y + 24}px)`, overflowY: "auto" }}
      >
        {state.items.map((item, i) =>
          item.separator ? (
            <div key={`sep-${i}`} className="my-1 h-px bg-[var(--line)]" />
          ) : (
            <MenuRow key={item.label + i} item={item} onDone={onClose} />
          )
        )}
      </div>
    </motion.div>,
    document.body
  );
}

/** 单个菜单项。有 children 时右侧出箭头，悬停展开二级菜单。 */
function MenuRow({ item, onDone }: { item: MenuItem; onDone(): void }) {
  const [openSub, setOpenSub] = useState(false);
  const [subPos, setSubPos] = useState<{ left: number; top: number } | null>(null);
  const subW = 200;
  const rowRef = useRef<HTMLButtonElement>(null);
  const timer = useRef(0);

  const hasSub = Boolean(item.children?.length);

  const placeSub = () => {
    const el = rowRef.current;
    if (!el) return;
    // 注意：rowRef 挂在 **button** 上，不能拿外层 div（带 padding）当参照。
    // 之前用了一个错误的容器量位置，右边界算出 2078px，子菜单直接飞到屏幕外。
    const r = el.getBoundingClientRect();
    const subH = Math.min(320, (item.children?.length ?? 0) * 33 + 16);
    // 贴**一级菜单卡片**的右边缘展开（不是按钮右边缘 —— 卡片有内边距，按钮更窄）。
    // 右侧确实放不下时才翻到左侧，并且必须退到卡片左边缘之外，
    // 否则会和一级菜单叠在一起，看起来像"菜单被替换了"。
    const gap = 8;
    const card = rowRef.current?.closest("[data-menu-card]") as HTMLElement | null;
    const cardRect = card?.getBoundingClientRect() ?? r;
    const fitRight = cardRect.right + gap + subW <= window.innerWidth - 8;
    const left = fitRight
      ? cardRect.right + gap
      : Math.max(8, Math.min(cardRect.left - subW - gap, window.innerWidth - subW - 8));
    // 顶部对齐父项，但不能超出视口底部
    const top = Math.max(8, Math.min(r.top - 6, window.innerHeight - subH - 8));
    setSubPos({ left, top });
  };

  const show = () => {
    window.clearTimeout(timer.current);
    // 先算位置、再延迟显示：鼠标横扫过去时不会一串子菜单闪现。
    // 位置必须在显示前就绪，否则渲染条件 openSub && subPos 会缺一半。
    placeSub();
    timer.current = window.setTimeout(() => setOpenSub(true), 90);
  };
  const hide = () => {
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setOpenSub(false), 220);
  };

  useEffect(() => () => window.clearTimeout(timer.current), []);

  if (hasSub) {
    return (
      <div className="relative" onMouseEnter={show} onMouseLeave={hide}>
        <button
          ref={rowRef}
          type="button"
          disabled={item.disabled}
          onMouseEnter={show}
          onClick={show}
          className={cn(
            "flex w-full items-center gap-2.5 rounded-[11px] px-2.5 py-2 text-left text-[12.5px] font-medium",
            "transition-colors duration-150",
            item.disabled
              ? "opacity-40"
              : cn("text-ink-2 hover:bg-white/70 hover:text-ink", openSub && "bg-white/70 text-ink")
          )}
        >
          {item.icon && <span className="flex h-4 w-4 items-center justify-center opacity-80">{item.icon}</span>}
          <span className="min-w-0 flex-1 truncate">{item.label}</span>
          <ChevronRight size={13} className="shrink-0 opacity-55" />
        </button>

        {openSub && subPos && createPortal(
            <div
              data-menu-card
              style={{ left: subPos.left, top: subPos.top, minWidth: subW }}
              className="submenu-pop fixed z-[10001] max-h-[300px] min-w-[200px] overflow-y-auto rounded-[14px] glass p-1 shadow-[0_24px_50px_-28px_rgba(30,32,80,0.6)]"
              onMouseDown={(e) => e.stopPropagation()}
              onMouseEnter={() => window.clearTimeout(timer.current)}
              onMouseLeave={hide}
            >
              {item.children!.map((c, i) =>
                c.separator ? (
                  <div key={`s-${i}`} className="my-1 h-px bg-[var(--line)]" />
                ) : (
                  <button
                    key={c.label + i}
                    type="button"
                    disabled={c.disabled}
                    onClick={() => {
                      c.onSelect();
                      onDone();
                    }}
                    className={cn(
                      "flex w-full items-center gap-2 rounded-[9px] px-2.5 py-1.5 text-left text-[12px] font-medium",
                      "truncate transition-colors duration-150",
                      c.disabled
                        ? "opacity-40"
                        : c.danger
                          ? "text-[#B71F35] hover:bg-[rgba(240,67,92,0.12)]"
                          : "text-ink-2 hover:bg-white/70 hover:text-ink"
                    )}
                    title={c.label}
                  >
                    {c.icon && <span className="flex h-3.5 w-3.5 shrink-0 items-center justify-center opacity-80">{c.icon}</span>}
                    <span className="min-w-0 flex-1 truncate">{c.label}</span>
                  </button>
                )
              )}
            </div>,
            document.body
        )}
      </div>
    );
  }

  return (
    <button
      type="button"
      disabled={item.disabled}
      onClick={() => {
        item.onSelect();
        onDone();
      }}
      className={cn(
        "flex w-full items-center gap-2.5 rounded-[11px] px-2.5 py-2 text-left text-[12.5px] font-medium",
        "transition-colors duration-150",
        item.disabled
          ? "opacity-40"
          : item.danger
            ? "text-[#B71F35] hover:bg-[rgba(240,67,92,0.12)]"
            : "text-ink-2 hover:bg-white/70 hover:text-ink"
      )}
    >
      {item.icon && <span className="flex h-4 w-4 items-center justify-center opacity-80">{item.icon}</span>}
      {item.label}
    </button>
  );
}
