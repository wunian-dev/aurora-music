import { useEffect, useRef } from "react";
import { Activity, SlidersHorizontal } from "lucide-react";
import { EFFECT_MAP } from "@/lib/audio";
import { native } from "@/lib/native";
import { isEqEnabledFor, usePlayer } from "@/store/player";
import { useSettings } from "@/store/settings";
import {
  normalizeSpectrumBgOpacity,
  normalizeSpectrumBgPick,
  resolveSpectrumBgSrc,
  useSpectrumBgCustom,
} from "@/lib/spectrumBg";
import { cn } from "@/lib/utils";

const BARS = 48;

/**
 * 频谱展示形态（B1，2026-12-24）：
 *   bars   柱状图（默认）
 *   wave   波形 / 折线（把 48 段值连成曲线，平滑走线 + 填充）
 *   mirror 镜像瀑布（柱子从中线上下对称生长）
 */
type SpectrumMode = "bars" | "wave" | "mirror";

const MODES: { key: SpectrumMode; label: string }[] = [
  { key: "bars", label: "柱状" },
  { key: "wave", label: "波形" },
  { key: "mirror", label: "镜像" },
];

/**
 * 频谱特效参数（2026-12-24 用户拍板：不再提供设置开关，直接默认生效）：
 *   breath  低频呼吸（整张频谱轻微缩放）
 * 注：柱底倒影已随「频谱底部紧贴分割线」一并移除（2026-12-25）。
 */
const FX_DEFAULT = { breath: true };

/**
 * 实时频谱：数据来自原生 Rust 引擎推送的 `player:spectrum`（真实 PCM 计算），
 * 用 canvas 手绘 —— 每帧只画一次，不受 React 渲染节奏影响。
 *
 * 卡片底部的「切换」是音效面板的**唯一图形入口**（顶部那颗音效药丸只做展示）。
 */
export function VisualizerCard({
  className,
  onOpenEffects,
}: {
  className?: string;
  /** 把触发按钮自己传出去，音效浮层以它为锚点「长出来」 */
  onOpenEffects(anchor?: HTMLElement): void;
}) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const playing = usePlayer((s) => s.playing);
  const effect = usePlayer((s) => s.effect);
  const activeCustomPreset = usePlayer((s) => s.activeCustomPreset);
  const gains = usePlayer((s) => s.gains);
  const effectName = activeCustomPreset ?? (EFFECT_MAP[effect]?.name ?? "标准");
  const playingRef = useRef(playing);
  playingRef.current = playing;
  // 频谱特效（2026-12-24 起不再提供设置开关，恒为默认开启）
  const fxRef = useRef(FX_DEFAULT);

  // 展示形态（持久化在 settings.spectrumMode，缺省 bars）：
  // 用 settings 做源 → 320ms 尾随防抖写盘 + 关窗前 flush，重启/重开都记住上次形态。
  const savedModeVal = useSettings((s) => s.values.spectrumMode);
  const savedMode = typeof savedModeVal === "string" ? savedModeVal : "bars";
  const mode: SpectrumMode = MODES.some((m) => m.key === savedMode)
    ? (savedMode as SpectrumMode)
    : "bars";
  const modeRef = useRef<SpectrumMode>(mode);
  modeRef.current = mode;

  // 频谱背景（默认开启内置 2「月亮纸飞机」，透明度默认 20%，与歌词栏/开场同套开关与滑块模型）
  const bgEnabledVal = useSettings((s) => s.values.spectrumBgEnabled);
  const bgOpacityVal = useSettings((s) => s.values.spectrumBgOpacity);
  const bgPickVal = useSettings((s) => s.values.spectrumBuiltinBgPick);
  const customBgSrc = useSpectrumBgCustom((s) => s.customSrc);
  const bgEnabled = typeof bgEnabledVal === "boolean" ? bgEnabledVal : true;
  const bgOpacity = normalizeSpectrumBgOpacity(bgOpacityVal);
  const bgSrc = resolveSpectrumBgSrc(customBgSrc, normalizeSpectrumBgPick(bgPickVal));
  const showBg = bgEnabled && bgOpacity > 0;
  const bgVeilOpacity = Math.max(0, Math.min(1, 1 - bgOpacity / 100));

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx2d = canvas.getContext("2d");
    if (!ctx2d) return;

    const values = new Float32Array(BARS);
    /** 暂停冻结记忆：暂停瞬间锁存最后一帧，供慢衰减过渡 */
    let frozen: Float32Array | null = null;
    let lastPlaying = playingRef.current;
    /** 冻结后的衰减进度 0..1（1 = 已衰减完，进入空闲呼吸） */
    let decay = 0;

    const scaled = new Float32Array(BARS);
    const disp = new Float32Array(BARS);
    const frozenBuf = new Float32Array(BARS);
    let prevNow = 0;
    let lastDraw = 0;
    // 原生引擎每 ~33ms 推一帧，复用预分配数组缓存（不再每帧 new Float32Array）
    const latestBuf = new Float32Array(BARS);
    let latestBands: Float32Array | null = null;
    const unsubSpectrum = native.onSpectrum((frame) => {
      latestBuf.set(frame.bands.slice(0, BARS));
      latestBands = latestBuf;
    });
    let raf = 0;
    let running = false;
    let disposed = false;
    let width = 0;
    let height = 0;

    const resize = () => {
      const dpr = window.devicePixelRatio || 1;
      const rect = canvas.getBoundingClientRect();
      width = rect.width;
      height = rect.height;
      canvas.width = Math.max(1, Math.floor(width * dpr));
      canvas.height = Math.max(1, Math.floor(height * dpr));
      ctx2d.setTransform(dpr, 0, 0, dpr, 0, 0);
    };
    resize();
    const ro = new ResizeObserver(resize);
    ro.observe(canvas);

    const readColors = () => {
      const style = getComputedStyle(document.documentElement);
      return {
        accent: style.getPropertyValue("--accent").trim() || "#6E5BF0",
        deep: style.getPropertyValue("--accent-deep").trim() || "#4B3BC4",
      };
    };
    let colors = readColors();
    /** 渐变缓存：只在尺寸 / 颜色档位变化时重建（1px 档位对渐变无肉眼差异） */
    const gradCache = new Map<string, CanvasGradient>();
    const cachedGrad = (key: string, make: () => CanvasGradient): CanvasGradient => {
      const hit = gradCache.get(key);
      if (hit) return hit;
      if (gradCache.size > 24) gradCache.clear();
      const g = make();
      gradCache.set(key, g);
      return g;
    };
    const themeMo = new MutationObserver(() => {
      colors = readColors();
      gradCache.clear();
    });
    themeMo.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-accent", "class", "style"],
    });
    /** 波形采样点坐标预分配，避免每帧分配 48 个 {x,y} 对象 */
    const wx = new Float32Array(BARS);
    const wy = new Float32Array(BARS);

    /** 冻结衰减进度（每帧在 draw 里更新，displayValues 读取） */
    let decayK = 0;

    /** 把 48 段值算成 0..1 的展示值（含空闲呼吸 / 冻结衰减），写入 out 数组 */
    const displayValues = (
      playing: boolean,
      t: number,
      out: Float32Array
    ) => {
      for (let i = 0; i < BARS; i++) {
        // 空闲态：柔和呼吸（幅度压到 0.08、周期更慢），既不死板也不喧闹
        const breathe =
          0.3 + 0.08 * Math.sin(t * 0.7 + i * 0.42) * Math.sin(t * 0.36 - i * 0.18) + 0.05 * Math.sin(i * 0.7);
        if (playing) {
          out[i] = values[i];
        } else if (frozen && decay < 1) {
          const frozenV = frozen[i];
          const idleV = Math.max(0.14, breathe);
          out[i] = frozenV + (idleV - frozenV) * decayK;
        } else {
          out[i] = Math.max(0.14, breathe);
        }
      }
    };

    const draw = (nowMs: number) => {
      if (!running || disposed) return;
      raf = requestAnimationFrame(draw);
      // 播放与暂停衰减期 30fps（原生频谱本身 ~30fps，30ms 阈值在 119/120Hz 下稳定每 4 帧一画）；
      // 冻结衰减完成进入纯空闲呼吸后降到 12fps，肉眼仍柔和但绘制量再省一半以上。
      const minGap = playingRef.current || decay < 1 ? 30 : 80;
      if (nowMs - lastDraw < minGap) return;
      lastDraw = nowMs;
      const w = width;
      const h = height;
      if (w <= 0 || h <= 0) return;

      const now = performance.now();
      const dt = prevNow ? Math.min(100, Math.max(1, now - prevNow)) : 16.7;
      prevNow = now;

      ctx2d.clearRect(0, 0, w, h);

      // 原生引擎推来的已经是 0..1 归一化后的频段（Rust 侧做过
      // 对数取峰值 / 电平跟随 / 软拐点），这里直接拿来用
      if (latestBands) {
        for (let i = 0; i < BARS; i++) scaled[i] = latestBands[i];
      } else {
        scaled.fill(0);
      }

      const playing = playingRef.current;

      // ---- 暂停瞬间：锁存最后一帧频段（freeze 开时用），开始慢衰减 ----
      if (lastPlaying && !playing) {
        frozenBuf.set(values);
        frozen = frozenBuf;
        decay = 0;
      }
      if (playing) {
        frozen = null;
        decay = 0;
      }
      lastPlaying = playing;

      let energy = 0;
      const t = now / 1000;

      // 4 · 帧率无关平滑：以 60fps 的 0.4/0.14 为基准按实际 dt 折算（120/144Hz 不快进）
      const rising = 1 - Math.pow(1 - 0.4, dt / 16.7);
      const falling = 1 - Math.pow(1 - 0.14, dt / 16.7);
      for (let i = 0; i < BARS; i++) {
        const target = playing ? scaled[i] : 0;
        const k = target > values[i] ? rising : falling;
        values[i] += (target - values[i]) * k;
        energy += values[i];
      }

      // ---- 冻结慢衰减：暂停后从冻结值过渡到空闲呼吸 ----
      if (frozen && !playing) {
        decay = Math.min(1, decay + dt / 2500);
      }
      decayK = 1 - (1 - decay) ** 3;

      // 5 · 低频呼吸：整张频谱轻微缩放（±3% 封顶）
      const breathScale = fxRef.current.breath
        ? 1 + Math.min(0.03, energy * 0.012)
        : 1;


      // 统一算出这一帧的展示值（0..1，复用预分配数组）
      displayValues(playing, t, disp);

      const m = modeRef.current;

      if (m === "mirror") {
        drawMirror(ctx2d, w, h, disp, colors, breathScale);
      } else if (m === "wave") {
        drawWave(ctx2d, w, h, disp, colors, breathScale);
      } else {
        drawBars(ctx2d, w, h, disp, colors, breathScale);
      }
    };

    /** 柱状：默认形态（原实现） */
    const drawBars = (
      ctx: CanvasRenderingContext2D,
      w: number,
      h: number,
      disp: Float32Array,
      c: { accent: string; deep: string },
      breathScale: number
    ) => {
      const gap = Math.max(2, w / BARS / 3.2);
      const barW = Math.max(2, (w - gap * (BARS - 1)) / BARS);
      // 基线落在画布底边，紧贴卡片底部分割线（border-t），不留空档
      const baseline = h;

      const grad = cachedGrad(`bars|${baseline}|${c.accent}|${c.deep}`, () => {
        const g = ctx.createLinearGradient(0, baseline, 0, 8);
        g.addColorStop(0, c.deep + "66");
        g.addColorStop(0.45, c.deep + "99");
        g.addColorStop(0.82, c.accent + "ee");
        g.addColorStop(1, c.accent + "ff");
        return g;
      });

      const heightGain = (h > 380 ? Math.min(1.28, 1 + (h - 380) / 1400) : 1) * breathScale;

      for (let i = 0; i < BARS; i++) {
        const v = disp[i];
        const barH = Math.min(
          h - 24,
          Math.max(3, Math.pow(v, 0.78) * (h - 24) * heightGain)
        );
        const x = i * (barW + gap);
        const y = baseline - barH;

        // 主体：底部两角做直角，保证柱脚平齐贴在分割线上
        ctx.fillStyle = grad;
        ctx.beginPath();
        const r = Math.min(barW / 2, 4);
        ctx.roundRect(x, y, barW, barH, [r, r, 0, 0]);
        ctx.fill();
      }
    };

    /** 波形：把 48 段值连成平滑曲线，下面填充渐变（示波器感） */
    const drawWave = (
      ctx: CanvasRenderingContext2D,
      w: number,
      h: number,
      disp: Float32Array,
      c: { accent: string; deep: string },
      breathScale: number
    ) => {
      const padX = 0;
      // 波形填充底部紧贴卡片分割线，不留空档
      const baseline = h;
      const usable = (h - 28) * breathScale;
      const stepX = (w - padX * 2) / (BARS - 1);

      // 采样点（写入预分配数组）
      for (let i = 0; i < BARS; i++) {
        const amp = Math.min(1, Math.pow(disp[i], 0.78));
        wx[i] = padX + i * stepX;
        wy[i] = baseline - amp * usable;
      }

      // 平滑曲线（中点二次贝塞尔）
      const tracePath = () => {
        ctx.beginPath();
        ctx.moveTo(wx[0], baseline);
        ctx.lineTo(wx[0], wy[0]);
        for (let i = 1; i < BARS; i++) {
          const px = wx[i - 1], py = wy[i - 1];
          const cx = wx[i], cy = wy[i];
          const mx = (px + cx) / 2;
          const my = (py + cy) / 2;
          ctx.quadraticCurveTo(px, py, mx, my);
          if (i === BARS - 1) ctx.lineTo(cx, cy);
        }
        ctx.lineTo(wx[BARS - 1], baseline);
        ctx.closePath();
      };

      // 填充区
      const fillGrad = cachedGrad(
        `wf|${Math.round(baseline - usable)}|${baseline}|${c.accent}|${c.deep}`,
        () => {
          const g = ctx.createLinearGradient(0, baseline - usable, 0, baseline);
          g.addColorStop(0, c.accent + "55");
          g.addColorStop(1, c.deep + "08");
          return g;
        }
      );
      tracePath();
      ctx.fillStyle = fillGrad;
      ctx.fill();

      // 主线
      const lineGrad = cachedGrad(`wl|${w}|${c.accent}`, () => {
        const g = ctx.createLinearGradient(0, 0, w, 0);
        g.addColorStop(0, c.accent);
        g.addColorStop(1, c.accent + "cc");
        return g;
      });
      ctx.beginPath();
      ctx.moveTo(wx[0], wy[0]);
      for (let i = 1; i < BARS; i++) {
        const px = wx[i - 1], py = wy[i - 1];
        const cx = wx[i], cy = wy[i];
        const mx = (px + cx) / 2;
        const my = (py + cy) / 2;
        ctx.quadraticCurveTo(px, py, mx, my);
        if (i === BARS - 1) ctx.lineTo(cx, cy);
      }
      ctx.strokeStyle = lineGrad;
      ctx.lineWidth = 2;
      ctx.lineJoin = "round";
      ctx.lineCap = "round";
      ctx.stroke();

      // 曲线上的小圆点：pts[i] 只是采样点，主线是平滑贝塞尔曲线，
      // 采样点并不落在曲线上 —— 画圆点会脱离曲线变成「脏点」（用户截图）。
      // 波形靠线条本身已经足够清晰，这里不再画点。
      // 内部不再另画基线，底部由卡片分割线的 border-t 收边。
    };

    /**
     * 镜像瀑布：柱子从**中线**向上下对称生长，下半是上半的淡镜像，
     * 像心跳 / 声浪一样从中间向两边撑开，整块画面饱满对称。
     */
    const drawMirror = (
      ctx: CanvasRenderingContext2D,
      w: number,
      h: number,
      disp: Float32Array,
      c: { accent: string; deep: string },
      breathScale: number
    ) => {
      const gap = Math.max(2, w / BARS / 3.2);
      const barW = Math.max(2, (w - gap * (BARS - 1)) / BARS);
      // 中线略微下移（57% 处，原 50%）：上半柱是主体，下半镜像只有 0.6 倍高且向下渐隐，
      // 中线居中会让下半大片空白、头重脚轻（用户实测反馈 2026-12-25）。
      const midY = h * 0.57;
      // 单侧最大高度：同时受顶部剩余空间和「下半 0.6 倍镜像不超出底边」约束，留出呼吸余量
      const maxHalfByTop = midY - 12;
      const maxHalfByBottom = (h - midY - 14) / 0.6;
      const halfH = Math.max(8, Math.min(maxHalfByTop, maxHalfByBottom)) * breathScale;

      // 中线（细亮线）
      ctx.fillStyle = "rgba(120,126,180,0.18)";
      ctx.beginPath();
      ctx.roundRect(0, midY - 0.75, w, 1.5, 1);
      ctx.fill();

      // 上半：从基线向上生长（主色）
      const upGrad = cachedGrad(`mu|${Math.round(halfH)}|${Math.round(midY)}|${c.accent}|${c.deep}`, () => {
        const g = ctx.createLinearGradient(0, midY, 0, midY - halfH);
        g.addColorStop(0, c.deep + "cc");
        g.addColorStop(0.55, c.accent + "ee");
        g.addColorStop(1, c.accent + "ff");
        return g;
      });

      // 下半：镜像（淡一些、向下渐隐）
      const downGrad = cachedGrad(`md|${Math.round(halfH)}|${Math.round(midY)}|${c.accent}|${c.deep}`, () => {
        const g = ctx.createLinearGradient(0, midY, 0, midY + halfH);
        g.addColorStop(0, c.accent + "aa");
        g.addColorStop(0.45, c.deep + "55");
        g.addColorStop(1, c.deep + "00");
        return g;
      });

      for (let i = 0; i < BARS; i++) {
        const amp = Math.min(1, Math.pow(disp[i], 0.78));
        const barH = Math.max(2, amp * halfH);
        const x = i * (barW + gap);
        const r = Math.min(barW / 2, 4);

        // 上半
        ctx.fillStyle = upGrad;
        ctx.beginPath();
        ctx.roundRect(x, midY - barH, barW, barH, r);
        ctx.fill();

        // 下半镜像（高度 = 上半的 ~0.6，镜像形态本身的构成部分）
        const mirH = barH * 0.6;
        ctx.fillStyle = downGrad;
        ctx.beginPath();
        ctx.roundRect(x, midY, barW, mirH, r);
        ctx.fill();
      }
    };

    const startLoop = () => {
      if (running || disposed) return;
      running = true;
      prevNow = 0;
      lastDraw = 0;
      raf = requestAnimationFrame(draw);
    };
    const stopLoop = () => {
      running = false;
      cancelAnimationFrame(raf);
    };
    const unsubActivity = native.onActivity((active) => {
      if (active) startLoop();
      else stopLoop();
    });
    startLoop();

    return () => {
      disposed = true;
      stopLoop();
      unsubActivity();
      ro.disconnect();
      themeMo.disconnect();
      unsubSpectrum();
    };
  }, []);

  return (
    <section
      className={cn("relative isolate flex flex-col overflow-hidden rounded-card glass p-4", className)}
      style={{
        // 宽度跟随窗口：小窗口 300px（与改动前一致），
        // 大窗口 / 全屏按 26vw 增长，上限 560px 且不超过父容器 46%。
        // 这样频谱始终保持「横向柱状图」的宽高比，不会变成细长一条。
        width: "clamp(300px, 26vw, min(560px, 46%))",
        flexShrink: 0,
      }}
    >
      {/* 自定义/内置插画背景：最底层（z-0），canvas 自身 clearRect 透明绘制，
          柱子与文字均在 z-[1] 之上；关闭开关或透明度 0 时完全不渲染，原版玻璃与光晕原样 */}
      {showBg && (
        <>
          <img
            data-spectrum-bg="1"
            src={bgSrc}
            alt=""
            draggable={false}
            aria-hidden
            className="pointer-events-none absolute inset-0 z-0 h-full w-full object-cover object-center"
          />
          <div
            aria-hidden
            className="spectrum-bg-veil pointer-events-none absolute inset-0 z-0"
            style={{ opacity: bgVeilOpacity }}
          />
        </>
      )}
      {/* A3 · 淡光晕背景：用 accent 两色径向渐变铺一层极淡的光，
          让本来「空」的卡片底色有层次（不抢柱子）。 */}
      <div
        aria-hidden
        className="pointer-events-none absolute inset-0"
        style={{
          background:
            "radial-gradient(120% 90% at 15% 0%, var(--accent) 0%, transparent 62%), radial-gradient(90% 82% at 92% 100%, var(--accent-deep) 0%, transparent 60%)",
          opacity: 0.07,
        }}
      />
      {/* 第二层：中心偏下的一团暖光，和上面形成对角，避免单侧发空 */}
      <div
        aria-hidden
        className="pointer-events-none absolute inset-0"
        style={{
          background:
            "radial-gradient(70% 60% at 55% 78%, var(--accent) 0%, transparent 70%)",
          opacity: 0.05,
        }}
      />

      <div className="relative z-[1] flex items-center justify-between">
        <div className="flex items-center gap-2">
          <span className="flex h-7 w-7 items-center justify-center rounded-full bg-accent-soft text-accent-deep">
            <Activity size={13} strokeWidth={2.4} />
          </span>
          <div>
            <p className="text-[12.5px] font-semibold leading-tight text-ink">实时频谱</p>
            <p className="text-[10.5px] font-medium text-ink-3">48 段 · 真实 PCM</p>
          </div>
        </div>
        <div className="flex items-center gap-2">
          {/* B1 · 形态切换：柱状 / 波形 / 环形 */}
          <div className="flex items-center gap-1 rounded-full bg-white/45 p-0.5">
            {MODES.map((mo) => (
              <button
                key={mo.key}
                type="button"
                onClick={() => useSettings.getState().set("spectrumMode", mo.key)}
                className={cn(
                  "rounded-full px-2 py-0.5 text-[10px] font-semibold transition-colors",
                  mode === mo.key
                    ? "bg-white text-ink shadow-[0_2px_6px_-2px_rgba(30,32,80,0.25)]"
                    : "text-ink-3 hover:text-ink-2"
                )}
                title={`切换到${mo.label}显示`}
              >
                {mo.label}
              </button>
            ))}
          </div>
          <span className="pill h-6 px-2 text-[10.5px]">{playing ? "LIVE" : "IDLE"}</span>
        </div>
      </div>

      <div className="relative z-[1] mt-2 min-h-0 flex-1">
        <canvas ref={canvasRef} className="block h-full w-full" />
      </div>

      <div className="relative z-[1] flex items-center justify-between gap-2 border-t border-[var(--line)] pt-2">
        <div className="min-w-0">
          <p className="truncate text-[12.5px] font-semibold text-ink-2">
            音效 · {effectName}
          </p>
        </div>
        <div className="flex shrink-0 items-center gap-2">
          <div className="flex items-end gap-[2px]" aria-hidden>
            {gains.map((g, i) => (
              <span
                key={i}
                className="w-[3px] rounded-full bg-accent/45"
                style={{
                  height: isEqEnabledFor(effect, gains) ? Math.max(3, 3 + Math.abs(g) * 1.5) : 3,
                  opacity: isEqEnabledFor(effect, gains) ? 1 : 0.3,
                }}
              />
            ))}
          </div>
          <button
            className="pill press"
            data-effects-anchor
            data-popover-anchor=""
            onClick={(e) => onOpenEffects(e.currentTarget)}
            title="打开音效面板：切换音效、调节均衡器和动态处理链"
          >
            <SlidersHorizontal size={12} strokeWidth={2.2} />
            切换
          </button>
        </div>
      </div>
    </section>
  );
}
