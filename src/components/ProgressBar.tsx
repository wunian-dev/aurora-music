import { useEffect, useRef, useState } from "react";
import { native } from "@/lib/native";
import { formatTime } from "@/lib/format";
import { isInSwitchWindow, usePlayer } from "@/store/player";
import { cn } from "@/lib/utils";

/**
 * 进度条：位置**不经过 React 状态**，由引擎 rAF 直接写 DOM，
 * 所以 60fps 拖动/播放都只改两个 style，不会引发组件树重渲染。
 */
export function ProgressBar({ className }: { className?: string }) {
  const duration = usePlayer((s) => s.duration);
  const position = usePlayer((s) => s.position);
  const seek = usePlayer((s) => s.seek);

  const trackRef = useRef<HTMLDivElement>(null);
  const fillRef = useRef<HTMLDivElement>(null);
  const thumbRef = useRef<HTMLDivElement>(null);
  const [dragging, setDragging] = useState(false);
  // 关键：onTick 的闭包只在挂载时建立一次，读 useState 会永远是初始的 false，
  // 于是拖动过程中每次轮询回来都把滑块冲回原位 —— 看起来就是"拖不动"。
  // 用 ref 镜像，拖动一开始就封锁轮询覆盖。
  const draggingRef = useRef(false);
  /**
   * 松手后短暂锁定，等引擎回报新位置。
   *
   * 后端现在的 seek 是同步排空 + 重锚基准，
   * 完成后位置立刻就是对的，所以只需要一个很短的遮罩，
   * 不需要"等位置接近目标"那套复杂状态机。
   */
  const lockUntil = useRef(0);
  const [hoverRatio, setHoverRatio] = useState<number | null>(null);
  const dragRatio = useRef(0);
  const durationRef = useRef(duration);
  durationRef.current = duration;
  // 引擎上报的真实时长：库里的 duration 可能是 0（导入时没探测到），
  // 那时分母为 0，拖动会被 `dur <= 0` 拦下 —— 表现为"拖了没反应"。
  const engineDuration = useRef(0);

  const paint = (ratio: number) => {
    const pct = `${Math.max(0, Math.min(1, ratio)) * 100}%`;
    if (fillRef.current) fillRef.current.style.width = pct;
    if (thumbRef.current) thumbRef.current.style.left = pct;
  };

  // 轮询订阅**只建立一次**。之前依赖 [dragging, position, duration]，
  // 每次拖动开始/结束、每次位置变化都会卸载重建 —— 重建的瞬间 paint()
  // 会拿旧的 position 把滑块画回去，这就是松手又弹回原位的直接原因。
  useEffect(() => {
    const off = native.onTick((pos, dur) => {
      if (draggingRef.current) return;
      if (performance.now() < lockUntil.current) return;
      // 切歌过渡窗口内不画：此时后端上报的 pos/dur 是旧曲残留或中间态
      // （旧曲末尾 + 新曲或旧曲的时长），直接画会把进度条甩到结尾。
      // 窗口结束（playFile 成功）后恢复正常绘制。
      if (isInSwitchWindow()) return;
      if (dur > 0) {
        engineDuration.current = dur;
        paint(pos / dur);
      }
    });
    return off;
  }, []);

  // 位置来自 store（seek 会同步写回来），拖动期间不覆盖
  useEffect(() => {
    if (draggingRef.current) return;
    if (performance.now() < lockUntil.current) return;
    if (duration > 0) paint(position / duration);
  }, [position, duration]);

  const ratioFromEvent = (clientX: number) => {
    const el = trackRef.current;
    if (!el) return 0;
    const rect = el.getBoundingClientRect();
    return Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
  };

  const commit = (clientX: number) => {
    const ratio = ratioFromEvent(clientX);
    const dur = durationRef.current || engineDuration.current;
    if (dur <= 0) return;
    const target = ratio * dur;
    // 遮罩 250ms：够后端同步排空 + 重锚，又不会让用户觉得卡
    lockUntil.current = performance.now() + 250;
    // 记下来：拖动是不是真的发出去了。devtools 里不看日志就该看到这行。
    void native.log(`progressBar seek → ${Math.round(target)}ms (dur=${Math.round(dur)})`);
    void seek(target).catch((e) => {
      lockUntil.current = 0;
      void native.log(`progressBar seek 失败: ${e}`);
    });
  };

  return (
    <div className={cn("group/progress select-none", className)}>
      <div
        ref={trackRef}
        className="relative h-6 cursor-pointer"
        onPointerDown={(e) => {
          e.currentTarget.setPointerCapture(e.pointerId);
          dragRatio.current = ratioFromEvent(e.clientX);
          draggingRef.current = true;
          setDragging(true);
          if (fillRef.current) fillRef.current.style.width = `${dragRatio.current * 100}%`;
          if (thumbRef.current) thumbRef.current.style.left = `${dragRatio.current * 100}%`;
        }}
        onPointerMove={(e) => {
          const r = ratioFromEvent(e.clientX);
          setHoverRatio(r);
          if (dragging) {
            dragRatio.current = r;
            if (fillRef.current) fillRef.current.style.width = `${r * 100}%`;
            if (thumbRef.current) thumbRef.current.style.left = `${r * 100}%`;
          }
        }}
        onPointerUp={(e) => {
          if (dragging) {
            const r = ratioFromEvent(e.clientX);
            dragRatio.current = r;
            if (fillRef.current) fillRef.current.style.width = `${r * 100}%`;
            if (thumbRef.current) thumbRef.current.style.left = `${r * 100}%`;
            setDragging(false);
            draggingRef.current = false;
            commit(e.clientX);
          }
        }}
        onPointerCancel={() => {
          draggingRef.current = false;
          setDragging(false);
        }}
        onPointerLeave={() => setHoverRatio(null)}
      >
        <div className="absolute top-1/2 h-[6px] w-full -translate-y-1/2 overflow-hidden rounded-full bg-[rgba(120,126,180,0.22)]">
          {hoverRatio !== null && (
            <div
              className="absolute inset-y-0 left-0 bg-white/45"
              style={{ width: `${hoverRatio * 100}%` }}
            />
          )}
          <div
            ref={fillRef}
            className="absolute inset-y-0 left-0 rounded-full"
            style={{
              width: "0%",
              background: "linear-gradient(90deg, var(--accent) 0%, var(--accent-2, #9b8cff) 100%)",
              boxShadow: "0 0 14px -2px var(--accent-glow)",
            }}
          />
        </div>
        <div
          ref={thumbRef}
          className={cn(
            "pointer-events-none absolute top-1/2 h-3.5 w-3.5 -translate-x-1/2 -translate-y-1/2 rounded-full bg-white",
            "shadow-[0_3px_10px_-2px_rgba(30,32,80,0.5)] ring-1 ring-white/80",
            "transition-[transform,opacity] duration-200 ease-soft",
            dragging
              ? "scale-110 opacity-100"
              : "scale-90 opacity-0 group-hover/progress:opacity-100"
          )}
          style={{ left: "0%" }}
        />
      </div>
      <div className="mt-0.5 flex items-center justify-between text-[11px] font-medium tabular-nums text-ink-3">
        <span>{formatTime(dragging ? dragRatio.current * (durationRef.current || engineDuration.current) : position)}</span>
        <span>{formatTime(duration)}</span>
      </div>
    </div>
  );
}
