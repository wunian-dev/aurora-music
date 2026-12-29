import { emitTo, listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Music2, Pause, Play, SkipBack, SkipForward } from "lucide-react";
import { useEffect, useState } from "react";
import { api } from "@/lib/api";
import type { LyricLine } from "@/lib/types";

interface LinesPayload {
  lines: LyricLine[];
  title: string;
  artist: string;
  songId: string;
  coverDataUrl: string;
}

interface TickPayload {
  position: number;
  index: number;
  playing: boolean;
  /** 主窗直接算好的当前歌词行（暂停/刚切歌时 lyricIndex 为 -1） */
  line?: string;
}

/**
 * 任务栏迷你歌词条（独立 mini 窗）。
 * 默认吸附在任务栏；拖出任务栏后可自由悬停（位置不持久化，重启回到任务栏）。
 *
 * 单向广播：主窗 → mini-lines（切歌发一次，含封面）/ mini-tick（80ms 轻量 tick，含当前歌词行）。
 * 反向控制：mini-control → 主窗 usePlayer 的 prev / toggle / next。
 */
export function MiniBar() {
  const [info, setInfo] = useState<LinesPayload>({
    lines: [],
    title: "",
    artist: "",
    songId: "",
    coverDataUrl: "",
  });
  const [tick, setTick] = useState<TickPayload>({ position: 0, index: 0, playing: false });

  useEffect(() => {
    // 🔴 Tauri 2 按窗口 label 校验 capability：mini 必须列在 capabilities/default.json
    //    的 windows 里，否则 listen/emitTo 会被静默拒绝（迷你条永远停在默认文案）。
    let disposed = false;
    const unsubs: Array<() => void> = [];
    const sub = <T,>(event: string, handler: (payload: T) => void) => {
      void listen<T>(event, (e) => {
        if (!disposed) handler(e.payload);
      })
        .then((fn) => {
          if (disposed) fn();
          else unsubs.push(fn);
        })
        .catch((e) => console.warn(`[mini] 监听 ${event} 失败`, e));
    };
    sub<LinesPayload>("mini-lines", setInfo);
    sub<TickPayload>("mini-tick", (next) => {
      // MiniBar 只渲染歌词行文本 / 行号 / 播放态，position 不参与渲染。
      // 值未变时返回原 state 引用，React 直接跳过本次重渲染（暂停时尤其明显）。
      setTick((prev) =>
        prev.index === next.index &&
        prev.playing === next.playing &&
        prev.line === next.line
          ? prev
          : next
      );
    });
    // 首次挂载 / 主窗重载：向主窗报到，触发一次完整快照补发
    void emitTo("main", "mini-ready").catch((e) => console.warn("[mini] 发送 mini-ready 失败", e));
    return () => {
      disposed = true;
      unsubs.forEach((fn) => fn());
    };
  }, []);

  const control = (action: "prev" | "toggle" | "next") => {
    void emitTo("main", "mini-control", { action }).catch(() => {});
  };

  /** 双击歌词条空白/封面/歌词区打开主界面；播放控制按钮与左侧拖动手柄不触发 */
  const openMain = (e: React.MouseEvent<HTMLDivElement>) => {
    const target = e.target as HTMLElement | null;
    if (target?.closest("button") || target?.closest("[data-mini-drag-handle]")) return;
    void api.openMainWindow().catch((err) => console.warn("[mini] 打开主界面失败", err));
  };

  /**
   * 左侧竖杠 = 唯一拖拽手柄。用 Tauri 原生 startDragging()（Windows 下走系统
   * WM_NCLBUTTONDOWN），窗口与鼠标 1:1 同步，不受 WebView DPI / IPC 延迟影响。
   * 拖动结束由 Rust watcher 检测位置静止后判定回弹吸附 / 自由悬停。
   */
  const onDragDown = (e: React.PointerEvent<HTMLSpanElement>) => {
    if (e.button !== 0) return;
    // 先让后端暂停 watcher 重定位，再进入系统原生拖动，避免竞态把窗口拉回
    void api
      .miniBeginDrag()
      .then(() => getCurrentWindow().startDragging())
      .catch((err) => console.warn("[mini] 原生拖动失败", err));
  };

  // mini-tick 直接带 line，避免 lyricIndex=-1 时取不到歌词行
  const line = tick.line?.trim() ? tick.line : info.lines[Math.max(0, tick.index)]?.text ?? "";
  const label = [info.title, info.artist].filter(Boolean).join(" · ");

  return (
    <div className="flex h-full w-full items-center p-[4px]">
      <div
        className="flex h-full w-full items-center gap-2 rounded-[11px] px-2"
        onDoubleClick={openMain}
        style={{
          background: "rgba(26,28,36,0.86)",
          border: "1px solid rgba(255,255,255,0.10)",
        }}
      >
        {/* 左侧细竖线 = 唯一拖拽手柄（命中区加宽到 12px 便于抓取） */}
        <span
          data-mini-drag-handle
          className="flex h-8 w-3 shrink-0 cursor-grab items-center justify-center active:cursor-grabbing"
          title="拖动调整位置"
          onPointerDown={onDragDown}
        >
          <span className="h-5 w-[2px] rounded-full bg-white/30" />
        </span>

        <div
          className="flex h-8 w-8 shrink-0 items-center justify-center overflow-hidden rounded-[8px] text-white/80"
          style={{
            background: info.coverDataUrl
              ? undefined
              : "linear-gradient(145deg, rgba(120,124,180,0.55), rgba(52,56,90,0.75))",
          }}
        >
          {info.coverDataUrl ? (
            <img
              src={info.coverDataUrl}
              alt=""
              draggable={false}
              className="h-full w-full object-cover"
            />
          ) : (
            <Music2 size={15} strokeWidth={1.8} />
          )}
        </div>

        <div className="min-w-0 flex-1 leading-[1.35]">
          <p className="truncate text-[11px] font-semibold text-white/90" title={label ? `${label}（双击打开主界面）` : "双击打开主界面"}>
            {label || "Aurora Music"}
          </p>
          <p className="mt-[1px] truncate text-[11.5px] font-medium text-white" title={line ? `${line}（双击打开主界面）` : "双击打开主界面"}>
            {line}
          </p>
        </div>

        <div className="flex shrink-0 items-center gap-1">
          <button
            type="button"
            className="flex h-8 w-8 items-center justify-center rounded-full text-white/80 transition-colors hover:bg-white/10 hover:text-white"
            title="上一首"
            onPointerDown={(e) => e.stopPropagation()}
            onClick={() => control("prev")}
          >
            <SkipBack size={14} fill="currentColor" strokeWidth={1.8} />
          </button>
          <button
            type="button"
            className="flex h-8 w-8 items-center justify-center rounded-full bg-white/10 text-white transition-colors hover:bg-white/20"
            title={tick.playing ? "暂停" : "播放"}
            onPointerDown={(e) => e.stopPropagation()}
            onClick={() => control("toggle")}
          >
            {tick.playing ? (
              <Pause size={14} fill="currentColor" strokeWidth={1.8} />
            ) : (
              <Play size={14} fill="currentColor" strokeWidth={1.8} />
            )}
          </button>
          <button
            type="button"
            className="flex h-8 w-8 items-center justify-center rounded-full text-white/80 transition-colors hover:bg-white/10 hover:text-white"
            title="下一首"
            onPointerDown={(e) => e.stopPropagation()}
            onClick={() => control("next")}
          >
            <SkipForward size={14} fill="currentColor" strokeWidth={1.8} />
          </button>
        </div>
      </div>
    </div>
  );
}
