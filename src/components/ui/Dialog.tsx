import { X } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { cn } from "@/lib/utils";
import { useEscLayer } from "@/lib/escStack";
import { ScrollBody } from "./ScrollBody";

// 叠层弹窗栈：只让最顶层弹窗响应 Esc，且 z-index 按打开顺序递增（避免后开的详情被主面板盖住）
const openDialogStack: symbol[] = [];
let dialogStackVersion = 0;
const dialogStackListeners = new Set<() => void>();
function bumpDialogStack() {
  dialogStackVersion++;
  for (const fn of dialogStackListeners) fn();
}
function subscribeDialogStack(fn: () => void) {
  dialogStackListeners.add(fn);
  return () => { dialogStackListeners.delete(fn); };
}
function getDialogStackVersion() {
  return dialogStackVersion;
}

interface DialogProps {
  open: boolean;
  onClose(): void;
  title?: ReactNode;
  description?: ReactNode;
  children?: ReactNode;
  footer?: ReactNode;
  width?: number;
  /** 固定高度（CSS 长度）。给了就把外框锁死，正文区自适应填充并滚动 */
  height?: string;
  /** 追加到正文区容器的类（例如固定高度弹窗要 `flex flex-col` 才能让子块沉底） */
  bodyClassName?: string;
  className?: string;
  /**
   * 触发按钮（或它内部的元素）。
   *
   * 给了就从**按钮中心**长出来、收回时往按钮方向缩回去 ——
   * 和音效弹窗（AnchorPopover）完全一致的"液体感"。
   * 不给则退化为从视口中心缩放。
   */
  anchor?: HTMLElement | null;
}

export function Dialog({
  open,
  onClose,
  title,
  description,
  children,
  footer,
  width = 520,
  height,
  bodyClassName,
  className,
  anchor,
}: DialogProps) {
  /**
   * 挂载状态 + 动画阶段的组合，照 `AnchorPopover` 的模式。
   *
   * · `mounted`：是否在 DOM 里（由 transitionend 驱动卸载）
   * · `phase`：'in' 展开 / 'out' 收起，写到 data-phase 上交给 CSS
   *
   * 🔴 为什么不用 framer-motion 的 AnimatePresence：
   *    它的 exit 动画依赖自己的动画循环。只要循环没跑完（主线程被音频设备
   *    重建占住 2-8 秒是常态），弹窗就永久残留，盖住整个界面、吃掉所有点击。
   *    症状：界面完全点不动，但窗口边缘还能拖（OS 管，不走 WebView）。
   *
   * 🔴 为什么不能用 el.remove() 兜底直删：
   *    会让 React 虚拟 DOM 与真实 DOM 失配 —— React 以为节点还在、
   *    下次不再重建，表现为「按钮点了没反应」。
   *
   * 这里的做法：动画结束后由 transitionend 主动通知卸载。
   * 时长写在 CSS 里，改动画不用改 JS；而且**一定会结束**（CSS transition
   * 不依赖 JS 主循环，主线程被占也能跑完）。
   */
  const [mounted, setMounted] = useState(false);
  const [phase, setPhase] = useState<"in" | "out">("out");
  const phaseRef = useRef<"in" | "out">("out");
  phaseRef.current = phase;
  const panelRef = useRef<HTMLDivElement>(null);
  const idRef = useRef<symbol>(Symbol("dialog"));
  useSyncExternalStore(subscribeDialogStack, getDialogStackVersion, getDialogStackVersion);
  const openRef = useRef(open);
  openRef.current = open;

  // 登记叠层顺序（弹窗开着或收起动画期间保留层级）
  useEffect(() => {
    if (!mounted) return;
    const id = idRef.current;
    if (!openDialogStack.includes(id)) {
      openDialogStack.push(id);
      bumpDialogStack();
    }
    return () => {
      const idx = openDialogStack.indexOf(id);
      if (idx >= 0) openDialogStack.splice(idx, 1);
      bumpDialogStack();
    };
  }, [mounted]);

  useEscLayer(open, onClose);

  /**
   * 状态机 —— 完全照 `AnchorPopover` 的写法。
   *
   * 拆成两段，各自负责一件事，避免竞态：
   *   ① 开关 → 挂载/收起（这个 effect）
   *   ② 挂载 → 展开（下面的 useLayoutEffect，双 rAF 后才切 in）
   *
   * 🔴 为什么展开必须等两帧：
   *    浏览器要先把 `phase='out'`（scale 0.62 / opacity 0）**真实渲染一帧**，
   *    再切成 'in' 才有起始值可过渡。如果两帧合并在同一次渲染里，
   *    浏览器只会看到最终状态，transition 直接不触发 —— 表现就是「直接闪出来」。
   *    之前用单个 useEffect + 单 rAF，就踩了这个坑。
   */
  useEffect(() => {
    if (!open) {
      // 触发收起动画，等 transitionend 再卸载
      if (mounted) setPhase("out");
      return;
    }
    if (!mounted) {
      setMounted(true);
      return; // 展开交给下面的 useLayoutEffect
    }
    // 收起动画还没播完又被点开：反转回 in，别停在缩小状态
    if (phaseRef.current === "out") {
      const id = requestAnimationFrame(() => setPhase("in"));
      return () => cancelAnimationFrame(id);
    }
  }, [open, mounted]);

  useEffect(() => {
    phaseRef.current = phase;
  }, [phase]);

  /**
   * 展开：挂载后等两帧再切 in。
   * 第一帧让浏览器把 out 态画出来（建立 transition 的起始值），
   * 第二帧再改成 in，transition 才会真正跑起来。
   */
  useLayoutEffect(() => {
    if (!mounted || !open) return;
    let inner = 0;
    const outer = requestAnimationFrame(() => {
      inner = window.requestAnimationFrame(() => {
        if (openRef.current) setPhase("in");
      });
    });
    return () => {
      cancelAnimationFrame(outer);
      if (inner) cancelAnimationFrame(inner);
    };
  }, [mounted, open]);

  /**
   * 🔴 保险丝（最后一道）。
   * 正常由 transitionend 卸载；万一它没触发（元素被移出可视区、
   * 浏览器跳过 transition 等），到点强制走 React 卸载。
   * 用 420ms：收起最长一条是 transform/border-radius 各 260ms，留足余量。
   * 注意走的是 setMounted(false)，**不碰 DOM**，React 状态始终一致。
   */
  useEffect(() => {
    if (!mounted || phase !== "out") return;
    const t = window.setTimeout(() => setMounted(false), 420);
    return () => window.clearTimeout(t);
  }, [mounted, phase]);

  /**
   * 收起动画结束 → 卸载。
   *
   * 🔴 用**原生 addEventListener**，不用 React 的 onTransitionEnd。
   *    实测（2026-12-12）：`createPortal` 到 `document.body` 的节点，
   *    React 合成事件的 transitionend 一次都没触发（日志为空），
   *    导致收起后只能靠 420ms 保险丝硬卸 —— 动画被截断、感觉"不顺滑"。
   *    改用原生监听后 transitionend 正常到达。
   *
   * 只认 `transform`：它是所有过渡里最长的一条（收起 260ms），
   * 等它结束，形状和透明度都已经到位，卸下来不会看到突变。
   */
  useEffect(() => {
    if (!mounted || phase !== "out") return;
    const el = panelRef.current;
    if (!el) return;
    const onEnd = (e: TransitionEvent) => {
      if (e.target !== el) return;
      if (e.propertyName === "transform") setMounted(false);
    };
    el.addEventListener("transitionend", onEnd);
    return () => el.removeEventListener("transitionend", onEnd);
  }, [mounted, phase]);

  /**
   * 计算 `transform-origin`：**触发按钮中心**相对面板左上角的位置。
   *
   * 这是"从按钮长出来 / 往按钮缩回去"的核心 —— 与 `AnchorPopover` 同一套做法。
   * origin 允许落在元素外（按钮在弹窗外侧），CSS 完全支持，
   * 视觉上就是"从屏幕那边的按钮处涌出来"。
   *
   * 面板是 flex 居中的，挂载瞬间拿不到精确尺寸，所以用两帧：
   * rAF₁ 量到尺寸 → rAF₂ 带上正式 origin 切到 in。
   * 量不到（按钮已卸载/隐藏）就退化为居中缩放，不会报错。
   */
  const [origin, setOrigin] = useState<{ ox: number; oy: number } | null>(null);
  useLayoutEffect(() => {
    if (!mounted) return;
    const el = panelRef.current;
    const a = anchor?.getBoundingClientRect();
    if (!el || !a) {
      setOrigin(null);
      return;
    }
    /**
     * 🔴 不能用 `el.getBoundingClientRect()` 求面板左上角。
     *    首次挂载时 phase='out'，面板正被 `transform: scale(0.62)` 缩小，
     *    此时 getBoundingClientRect 返回的是**缩放后**的矩形 ——
     *    算出来的 origin 会整体偏向右下（实测偏 117×78px），
     *    视觉上就是"从错的地方长出来"。
     *
     *    改用 offsetLeft/offsetTop：它们是布局坐标，**不受 transform 影响**，
     *    再加上 offsetParent 的偏移，就得到未缩放时的真实左上角。
     */
    const parent = el.offsetParent as HTMLElement | null;
    const pr = parent ? parent.getBoundingClientRect() : { left: 0, top: 0 };
    const left = pr.left + el.offsetLeft;
    const top = pr.top + el.offsetTop;
    setOrigin({
      ox: a.left + a.width / 2 - left,
      oy: a.top + a.height / 2 - top,
    });
  }, [mounted, anchor]);

  if (!mounted) return null;

  return createPortal(
    <div className="fixed inset-0 flex items-center justify-center p-6" style={{ zIndex: 120 + Math.max(0, openDialogStack.indexOf(idRef.current)) * 20 }}>
      <div
        className="dlg-scrim absolute inset-0 bg-[rgba(28,30,54,0.28)] backdrop-blur-[6px]"
        data-phase={phase}
        aria-hidden
        onClick={onClose}
      />
      <div
        role="dialog"
        aria-modal="true"
        ref={panelRef}
        data-phase={phase}
        className={cn(
          // 内容再长也不许顶出窗口：面板本身锁在视口内，正文区滚动
          "dlg-panel relative flex max-h-[calc(100dvh_-_3rem)] w-full flex-col overflow-hidden rounded-panel glass",
          "shadow-[0_50px_100px_-40px_rgba(30,32,80,0.65)]",
          className
        )}
        // 固定高度的弹窗：三态内容切换时外框高度不跳，正文区自己滚
        style={{
          maxWidth: width,
          height,
          ...(origin
            ? {
                ["--ox" as string]: `${origin.ox}px`,
                ["--oy" as string]: `${origin.oy}px`,
              }
            : {}),
        }}
      >
        <div className="flex shrink-0 items-start justify-between gap-6 px-6 pt-5">
          <div className="min-w-0">
            {title && (
              <h2 className="text-[17px] font-semibold tracking-tight text-ink">{title}</h2>
            )}
            {description && (
              <p className="mt-1 text-[12.5px] leading-relaxed text-ink-2">{description}</p>
            )}
          </div>
          <button onClick={onClose} className="icon-btn h-8 w-8 shrink-0" aria-label="关闭">
            <X size={15} strokeWidth={2.2} />
          </button>
        </div>
        <ScrollBody className={cn("px-6 pb-5 pt-4", bodyClassName)}>{children}</ScrollBody>
        {footer && (
          <div className="flex shrink-0 items-center justify-end gap-2 border-t border-[var(--line)] px-6 py-4">
            {footer}
          </div>
        )}
      </div>
    </div>,
    document.body
  );
}
