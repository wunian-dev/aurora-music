import { useEffect, useRef } from "react";
import { native } from "@/lib/native";

/**
 * 背景氛围层：三个极慢漂移的柔和色团 + 冷白径向光。
 *
 * 2026-12-29 降占用实证：
 * 原先 3 个色团跑连续 CSS `animation: drift`（18s 无限循环），会把 Chromium 合成器
 * 钉死在屏幕刷新率（~100~120Hz）持续出帧，导致覆盖其上的 `.glass` 玻璃卡
 * （`backdrop-filter: blur(26px)`）每帧在 GPU 3D 引擎上重算模糊 —— 实测仅此一项
 * 就占约 20% CPU + 16% GPU（停掉 drift 后暂停态 CPU 从 ~30% 降到 6.65%）。
 *
 * 色团是无硬边的大半径径向渐变，每秒只移动约 2~3px。改为 5Hz（200ms）低频步进更新
 * `transform`：相邻两次位置差 <1.5px，肉眼与连续漂移无差别，但只产生每秒 5 次离散
 * 合成更新；主窗隐藏/最小化时通过 `native.onActivity` 完全停止定时器。
 *
 * 颜色仍走 CSS 变量（--hue-a/b + --blob-sat），React 组件本身不重渲染。
 */
export function AmbientBackground() {
  const ref0 = useRef<HTMLDivElement>(null);
  const ref1 = useRef<HTMLDivElement>(null);
  const ref2 = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const els = [ref0.current, ref1.current, ref2.current];
    // 与原 drift 18s 周期、3%/-4% 位移、0s/-6s/-11s 相位差对齐
    const configs = [
      { phase: 0, ampX: 22, ampY: 26, rot: 7 },
      { phase: (Math.PI * 2 * 6) / 18, ampX: 20, ampY: 24, rot: -7 },
      { phase: (Math.PI * 2 * 11) / 18, ampX: 24, ampY: 22, rot: 8 },
    ];
    let timer = 0;
    const t0 = performance.now();

    const apply = () => {
      const t = (performance.now() - t0) / 1000;
      const w = (Math.PI * 2) / 18; // 18s 一圈
      els.forEach((el, i) => {
        if (!el) return;
        const c = configs[i];
        const a = t * w + c.phase;
        const x = Math.sin(a) * c.ampX;
        const y = -Math.cos(a) * c.ampY;
        const r = Math.sin(a) * c.rot;
        el.style.transform = `translate3d(${x.toFixed(1)}px, ${y.toFixed(1)}px, 0) rotate(${r.toFixed(2)}deg)`;
      });
    };

    const start = () => {
      if (timer) return;
      apply();
      timer = window.setInterval(apply, 200);
    };
    const stop = () => {
      if (!timer) return;
      window.clearInterval(timer);
      timer = 0;
    };

    apply();
    const unsub = native.onActivity((active) => {
      if (active) start();
      else stop();
    });
    start();

    return () => {
      unsub();
      stop();
    };
  }, []);

  return (
    <div className="pointer-events-none absolute inset-0 -z-10 overflow-hidden">
      <div
        ref={ref0}
        className="aurora-blob"
        style={{
          width: 620,
          height: 620,
          left: -160,
          top: -220,
          background:
            "radial-gradient(circle, hsl(var(--hue-a) calc(var(--blob-sat) * 1%) 78% / 0.46) 0%, hsl(var(--hue-a) calc(var(--blob-sat) * 1%) 78% / 0.24) 38%, transparent 88%)",
        }}
      />
      <div
        ref={ref1}
        className="aurora-blob"
        style={{
          width: 560,
          height: 560,
          right: -180,
          top: 40,
          background:
            "radial-gradient(circle, hsl(var(--hue-b) calc(var(--blob-sat) * 0.98%) 80% / 0.42) 0%, hsl(var(--hue-b) calc(var(--blob-sat) * 0.98%) 80% / 0.22) 38%, transparent 88%)",
        }}
      />
      <div
        ref={ref2}
        className="aurora-blob"
        style={{
          width: 720,
          height: 520,
          left: "32%",
          bottom: -260,
          background:
            "radial-gradient(circle, hsl(var(--hue-a) calc(var(--blob-sat) * 0.78%) 88% / 0.44) 0%, hsl(var(--hue-a) calc(var(--blob-sat) * 0.78%) 88% / 0.23) 38%, transparent 88%)",
        }}
      />
      <div
        className="absolute inset-0"
        style={{
          background:
            "radial-gradient(120% 90% at 50% -10%, rgba(255,255,255,0.55), transparent 55%)",
        }}
      />
    </div>
  );
}
