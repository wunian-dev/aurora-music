import { FileMusic, Music2, Subtitles, Type, Info } from "lucide-react";
import { useEffect, useRef } from "react";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { api } from "@/lib/api";
import type { EnergyEnvelope } from "@/lib/types";
import { useLocalCover } from "@/lib/cover";
import { native } from "@/lib/native";
import { FluidBackdrop } from "./FluidBackdrop";
import { usePlayer } from "@/store/player";
import { useSettings } from "@/store/settings";
import { useApp } from "@/store/app";
import { toast } from "@/store/toast";
import {
  DEFAULT_LYRICS_BG_OPACITY,
  normalizeLyricsBgOpacity,
  normalizeLyricsBgPick,
  resolveLyricsBgSrc,
  useLyricsBgCustom,
} from "@/lib/lyricsBg";
import {
  blendAnchor,
  estimatePosition,
  makeAnchor,
  spanRatio,
  splitChars,
  splitCharSpans,
  splitCharSpansFromTimes,
  allocateCharSpansByEnergy,
  computeLiftRipplePlan,
  fillLiftRippleIntensities,
  type LiftRipplePlan,
  uniformSweepRatio,
  HELD_THRESHOLD_DEFAULT,
  HELD_THRESHOLD_MAX,
  HELD_THRESHOLD_MIN,
} from "@/lib/karaoke";
import { cn } from "@/lib/utils";

/**
 * 歌词字号三档。
 *
 * 只缩放「字号」，行距用 em 跟着比例走，所以视觉节奏不变。
 * 当前行（正在唱的那句）按同一比例放大，保持和两侧行的对比关系。
 */
const FONT_STEPS = [
  { name: "小", active: 16.5, normal: 12.5 },
  { name: "中", active: 19.5, normal: 14.5 },
  { name: "大", active: 23, normal: 17 },
] as const;

/**
 * 歌词特效读取：全部从设置读，默认开、可单独关。
 *   glow · 逐字提亮（扫到的字颜色轻微提亮）
 *   fade · 唱过淡出（唱完先保持、再渐隐）
 *   base · 当前行精致底座（竖条 + 内阴影 + 内边框）
 *   held · 长音涟漪（与均匀扫色互斥：开启时关闭均匀扫色，改逐字推进 + 长音字抬升波）
 * 逐字入场特效已于 2026-12-30 按用户要求移除（不再有任何入场动画与互斥逻辑）。
 */
function readFx(settings: ReturnType<typeof useSettings.getState>) {
  return {
    glow: Boolean(settings.get("lyricFxGlow", true)),
    fade: Boolean(settings.get("lyricFxFade", true)),
    base: Boolean(settings.get("lyricFxBase", true)),
    held: Boolean(settings.get("lyricFxHeld", true)),
  };
}

/** 唱完一行的「保持满对比度」时长（ms），之后才开始淡出 */
const FADE_HOLD_MS = 1500;

/** 能量包络跨组件缓存（最多 8 首，避免切回上一首重复整曲解码）：仅用于长音涟漪判定，绝不参与扫色 */
const envelopeCache = new Map<string, EnergyEnvelope>();
function cacheEnvelope(path: string, env: EnergyEnvelope): void {
  if (envelopeCache.size >= 8 && !envelopeCache.has(path)) {
    const first = envelopeCache.keys().next().value;
    if (first !== undefined) envelopeCache.delete(first);
  }
  envelopeCache.set(path, env);
}

export function LyricsPanel({ className }: { className?: string }) {
  const song = usePlayer((s) => s.current());
  const lyrics = usePlayer((s) => s.lyrics);
  const lyricIndex = usePlayer((s) => s.lyricIndex);
  const lyricPath = usePlayer((s) => s.lyricPath);
  const lyricStatic = usePlayer((s) => s.lyricStatic);
  const seek = usePlayer((s) => s.seek);
  const playing = usePlayer((s) => s.playing);
  const settings = useSettings();
  /**
   * 流体背景的取色源：当前歌曲封面。
   * 取不到时 FluidBackdrop 内部用主题色兜底，不会空白。
   */
  const cover = useLocalCover(song?.filepath);
  const fluidOn = Boolean(settings.get("lyricFluidBackdrop", true));
  const fluidIntensity = Number(settings.get("lyricFluidIntensity", 60)) || 60;
  // 歌词栏插画背景（设置 → 外观 → 歌词栏背景图；默认开启内置 1、透明度 30%）
  const lyricsBgEnabled = settings.get<boolean>("lyricsBgEnabled", true);
  const lyricsBgOpacity = normalizeLyricsBgOpacity(
    settings.get("lyricsBgOpacity", DEFAULT_LYRICS_BG_OPACITY)
  );
  const lyricsBgPick = normalizeLyricsBgPick(settings.get("lyricsBuiltinBgPick", 1));
  const lyricsBgCustomSrc = useLyricsBgCustom((s) => s.customSrc);
  const lyricsBgSrc = resolveLyricsBgSrc(lyricsBgCustomSrc, lyricsBgPick);
  const lyricsBgActive = lyricsBgEnabled && lyricsBgOpacity > 0;
  // 字号档位：0=小 1=中 2=大，默认最小档（和改动前一致）
  const fontStep = Math.min(
    2,
    Math.max(0, Number(settings.get("lyricFontStep", 0)) || 0)
  );
  const fs = FONT_STEPS[fontStep];
  // 歌词特效（1/2/3/5/7，默认开，可在设置页关）
  const fx = readFx(settings);
  /** 帧循环读它：用 ref 避免设置变化重建整个帧循环 */
  const fxRef = useRef(fx);
  fxRef.current = fx;
  // 长音涟漪阈值：在设置页可调，这里夹紧到安全范围，
  // 防止别人手改配置文件塞进 0 或 99999 导致"每字都抬"或"永不触发"。
  const heldThresholdValue = Math.min(
    HELD_THRESHOLD_MAX,
    Math.max(
      HELD_THRESHOLD_MIN,
      Number(settings.get("lyricHeldThresholdMs", HELD_THRESHOLD_DEFAULT)) ||
        HELD_THRESHOLD_DEFAULT
    )
  );
  const heldThresholdRef = useRef(heldThresholdValue);
  heldThresholdRef.current = heldThresholdValue;

  const listRef = useRef<HTMLDivElement>(null);
  const listInnerRef = useRef<HTMLDivElement>(null);
  const rowRefs = useRef<(HTMLDivElement | null)[]>([]);
  /** 当前行上层高亮文字层（实心 color，靠 clipPath 匀速揭开） */
  const sweepOverlayRef = useRef<HTMLSpanElement | null>(null);
  /** 长音涟漪模式下的逐字容器（与均匀扫色互斥：只在 fx.held=true 时挂载，此时不渲染均匀扫色 overlay） */
  const rippleCharsRef = useRef<HTMLSpanElement | null>(null);
  /** 当前歌曲能量包络：仅供长音涟漪识别「哪个字拖长」，主扫色仍严格匀速 */
  const envelopeRef = useRef<EnergyEnvelope | null>(null);
  /** 当前渲染的 active 行下标：帧循环只画已挂载的 active 行，避免和 store 更新错位 */
  const lyricIndexRef = useRef(lyricIndex);
  lyricIndexRef.current = lyricIndex;
  /** 切行 / 改字号 / 改特效开关时置脏，下一帧一次性重建缓存并重绘 */
  const dirtyRef = useRef(true);
  const wakeLoopRef = useRef<() => void>(() => {});

  // 能量包络后台分析（只在开启长音涟漪时拉取；工作线程解码 0.3~0.8s，前端按曲路径缓存）
  const songPath = song?.filepath ?? "";
  useEffect(() => {
    if (!fx.held || !songPath) {
      envelopeRef.current = null;
      dirtyRef.current = true;
      wakeLoopRef.current();
      return;
    }
    const hit = envelopeCache.get(songPath);
    if (hit) {
      envelopeRef.current = hit;
      dirtyRef.current = true;
      wakeLoopRef.current();
      return;
    }
    envelopeRef.current = null;
    let cancelled = false;
    try {
      void api
        .analyzeEnergy(songPath)
        .then((env) => {
          if (cancelled || !env) return;
          cacheEnvelope(songPath, env);
          envelopeRef.current = env;
          dirtyRef.current = true;
          wakeLoopRef.current();
        })
        .catch((e) => {
          console.warn("[lyrics] 能量包络分析失败，长音涟漪回退到平分估算", e);
        });
    } catch (e) {
      console.warn("[lyrics] analyzeEnergy 调用异常", e);
    }
    return () => {
      cancelled = true;
    };
  }, [songPath, fx.held]);

  // 行切换 → 居中滚动
  useEffect(() => {
    const idx = lyricIndex;
    if (idx < 0) return;
    const el = rowRefs.current[idx];
    if (el) el.scrollIntoView({ block: "center", behavior: "smooth" });
  }, [lyricIndex]);

  /**
   * 卡拉 OK 连续扫色（rAF 驱动，不触发 React 重渲染）：
   * - 主绘制放在 rAF 里按平滑外推时钟每帧推进（而不是在 100ms 一次的 native.onTick 里直接画字，
   *   10Hz 画字必然一顿一顿）；
   * - onTick 只更新锚点（blendAnchor 每次吸收 25% 偏差，只有 seek/恢复等 >220ms 偏差才硬重锚）；
   * - 播放中跑 rAF（120Hz 屏按 ~14ms 节流绘制），暂停画完最后一帧后停表，隐藏窗口彻底停表。
   */
  useEffect(() => {
    let raf = 0;
    let running = false;
    let lastPaintAt = 0;
    let anchor = makeAnchor(0, performance.now(), 1, false);
    let lastClip = "";
    let lastOverlayColor = "";
    const lastFades: Record<number, string> = {};
    const lastCharKeys: string[] = [];
    let liftBuf = new Float32Array(64);

    // 当前行逐字时间 / 长音涟漪计划缓存：只在切行、包络到达或参数变化时重算
    let cachedKey: {
      line: unknown;
      end: number;
      held: boolean;
      th: number;
      env: unknown;
    } | null = null;
    let cachedSpans: ReturnType<typeof splitCharSpans> = [];
    let cachedLiftPlan: LiftRipplePlan | null = null;

    const frame = (now: number) => {
      if (!running) return;
      if (document.hidden) {
        running = false;
        raf = 0;
        return;
      }
      main: {
        // 120Hz 屏按 ~14ms 节流绘制（跳过本次绘制用 break，绝不另排一帧）
        if (anchor.playing && now - lastPaintAt < 14) break main;
        lastPaintAt = now;
        const lineList = usePlayer.getState().lyrics;
        if (!lineList.length) break main;

        // 只画 React 已挂载的当前活动行
        const found = lyricIndexRef.current;
        if (found < 0 || found >= lineList.length) break main;
        const estimated = estimatePosition(anchor, now);

        if (dirtyRef.current) {
          lastClip = "";
          lastOverlayColor = "";
          lastCharKeys.length = 0;
          cachedKey = null;
          dirtyRef.current = false;
        }

        const curLine = lineList[found];
        const lineStart = curLine.timeMs;
        const lineEnd = lineList[found + 1]?.timeMs ?? lineStart + 4500;
        const elapsed = estimated - lineStart;
        const lineText = curLine.text || "";
        const lineDur = Math.max(0, lineEnd - lineStart);
        const heldOn = fxRef.current.held;
        const heldTh = heldThresholdRef.current;
        const env = heldOn ? envelopeRef.current : null;
        if (
          !cachedKey ||
          cachedKey.line !== curLine ||
          cachedKey.end !== lineEnd ||
          cachedKey.held !== heldOn ||
          cachedKey.th !== heldTh ||
          cachedKey.env !== env
        ) {
          cachedKey = { line: curLine, end: lineEnd, held: heldOn, th: heldTh, env };
          cachedSpans = [];
          cachedLiftPlan = null;
          if (heldOn) {
            // 涟漪模式（均匀扫色已关）用旧逐字时间推进上色：
            // 增强 LRC wordTimes → 能量包络切分 → 行内平分兜底
            let spans: ReturnType<typeof splitCharSpans> | null = null;
            if ((curLine.wordTimes?.length ?? 0) > 0) {
              spans = splitCharSpansFromTimes(lineText, curLine.wordTimes!, lineDur);
            }
            if (!spans && env) {
              spans = allocateCharSpansByEnergy(splitChars(lineText).length, lineStart, lineEnd, {
                rms: env.rms,
                stepMs: env.stepMs,
              });
            }
            if (!spans) spans = splitCharSpans(lineText, lineDur);
            cachedSpans = spans;
            cachedLiftPlan = computeLiftRipplePlan(lineText, spans, lineDur, heldTh);
          }
        }

        // 唱完后的「保持 → 淡出」：值没变不写 DOM
        if (fxRef.current.fade) {
          for (let k = Math.max(0, found - 1); k >= Math.max(0, found - 6); k--) {
            const row = rowRefs.current[k];
            if (!row) continue;
            const end = lineList[k + 1]?.timeMs;
            if (end === undefined) continue;
            const passedMs = estimated - end;
            const t = Math.min(1, Math.max(0, (passedMs - FADE_HOLD_MS) / 2200));
            const nextFade = (1 - t * 0.45).toFixed(3);
            if (lastFades[k] !== nextFade) {
              row.style.setProperty("--lyric-fade", nextFade);
              lastFades[k] = nextFade;
            }
          }
        }

        if (!heldOn) {
          // ===== 模式 A：均匀扫色（长音涟漪关闭时启用，与长音涟漪互斥）=====
          // 双层整串文字 + 上层 clipPath 按 uniformSweepRatio 严格匀速横向揭开，不拆字、不做逐字位移。
          const overlay = sweepOverlayRef.current;
          if (overlay) {
            const p = uniformSweepRatio(elapsed, lineDur);
            const nextClip = `inset(0 ${((1 - p) * 100).toFixed(3)}% 0 0)`;
            if (nextClip !== lastClip) {
              overlay.style.clipPath = nextClip;
              lastClip = nextClip;
            }

            let sheen = 0;
            if (fxRef.current.glow && p > 0 && p < 1) sheen = 0.06;
            const nextOverlayColor =
              sheen > 0.005
                ? `color-mix(in srgb, var(--lyric-sung) ${(100 - sheen * 100).toFixed(1)}%, #ffffff)`
                : "var(--lyric-sung)";
            if (nextOverlayColor !== lastOverlayColor) {
              overlay.style.color = nextOverlayColor;
              lastOverlayColor = nextOverlayColor;
            }
          }
        } else {
          // ===== 模式 B：长音涟漪（开启时关闭均匀扫色，不画 clipPath 覆盖层）=====
          // 按以前的方法：逐字 inline-block span，逐字纯色推进上色 + 长音字 translateY/scale/brightness 抬升波纹。
          // 只写普通实心 color（不用 backgroundClip/透明渐变字），避免 2.6.6 离屏合成脏斑。
          const rLayer = rippleCharsRef.current;
          if (rLayer) {
            const count = rLayer.children.length;
            if (count > liftBuf.length) liftBuf = new Float32Array(count * 2);
            const plan = cachedLiftPlan;
            if (plan) fillLiftRippleIntensities(plan, liftBuf, elapsed);
            else liftBuf.fill(0, 0, count);
            for (let ci = 0; ci < count; ci++) {
              const el = rLayer.children.item(ci) as HTMLSpanElement | null;
              if (!el) continue;
              const r = spanRatio(cachedSpans[ci], elapsed);
              const nextColor =
                r <= 0.001
                  ? "var(--lyric-base)"
                  : r >= 0.999
                    ? "var(--lyric-sung)"
                    : `color-mix(in srgb, var(--lyric-sung) ${(r * 100).toFixed(1)}%, var(--lyric-base))`;
              const lift = liftBuf[ci];
              const on = lift > 0.02;
              const tf = on
                ? `translateY(${(-5 * lift).toFixed(2)}px) scale(${(1 + 0.07 * lift).toFixed(3)})`
                : "";
              const op = on ? (1 - 0.18 * lift).toFixed(3) : "";
              const flt = on ? `brightness(${(1 + 0.35 * lift).toFixed(2)})` : "";
              const key = `${nextColor}|${tf}|${op}|${flt}`;
              if (lastCharKeys[ci] !== key) {
                el.style.color = nextColor;
                el.style.transform = tf;
                el.style.opacity = op;
                el.style.filter = flt;
                lastCharKeys[ci] = key;
              }
            }
          }
        }
      }
      if (anchor.playing) {
        raf = requestAnimationFrame(frame);
      } else {
        // 暂停：最后一帧已画完，彻底休眠；恢复播放由 onTick 唤醒
        running = false;
        raf = 0;
      }
    };

    const startLoop = () => {
      if (running || document.hidden) return;
      running = true;
      lastPaintAt = 0;
      raf = requestAnimationFrame(frame);
    };
    wakeLoopRef.current = startLoop;

    const off = native.onTick((pos, _dur, playing) => {
      const now = performance.now();
      // 只更新锚点，不在回调里直接刷字色
      anchor = blendAnchor(anchor, pos, now, playing, 220, 0.25);
      startLoop();
    });

    const onVis = () => {
      if (!document.hidden) startLoop();
    };
    document.addEventListener("visibilitychange", onVis);
    startLoop();

    return () => {
      off();
      document.removeEventListener("visibilitychange", onVis);
      if (raf) cancelAnimationFrame(raf);
      running = false;
      raf = 0;
      wakeLoopRef.current = () => {};
    };
  }, []);

  // 切行 / 字号 / 特效开关变化：标脏并唤醒帧循环（暂停态也会立即重绘一次）
  useEffect(() => {
    lyricIndexRef.current = lyricIndex;
    dirtyRef.current = true;
    wakeLoopRef.current();
  }, [lyricIndex, fontStep, lyrics, fx.glow, fx.fade, fx.base, fx.held, heldThresholdValue]);

  const pickLyric = async () => {
    if (!song) return;
    try {
      const picked = await openDialog({
        multiple: false,
        filters: [{ name: "歌词文件", extensions: ["lrc", "srt", "LRC", "SRT"] }],
      });
      if (typeof picked !== "string") return;
      await useApp.getState().attachLyric(song.id, picked);
    } catch (e) {
      toast.error(`关联歌词失败：${e instanceof Error ? e.message : String(e)}`);
    }
  };

  return (
    <section className={cn("relative isolate flex min-h-0 flex-col overflow-hidden rounded-card glass p-4", className)}>
      {/* 流体背景：垫在内容之下，pointer-events:none 不拦点击 */}
      {fluidOn && (
        <FluidBackdrop
          coverUrl={cover.url}
          playing={playing}
          intensity={fluidIntensity}
        />
      )}
      {/*
        歌词栏插画背景（可选，默认关闭即这两层完全不渲染，原版零变化）：
        放在 FluidBackdrop 之后、所有文字与按钮之前；z-0 + isolate 保证压在玻璃底与流体背景之上、
        内容（relative z-[1]）之下。object-cover + object-center 居中裁边不拉伸，pointer-events-none 不拦点击跳转。
      */}
      {lyricsBgActive && (
        <>
          <img
            src={lyricsBgSrc}
            alt=""
            aria-hidden
            draggable={false}
            className="pointer-events-none absolute inset-0 z-0 h-full w-full select-none object-cover object-center"
          />
          <div
            aria-hidden
            className="lyrics-bg-veil pointer-events-none absolute inset-0 z-0"
            style={{ opacity: Math.max(0, Math.min(1, 1 - lyricsBgOpacity / 100)) }}
          />
        </>
      )}
      <div className="relative z-[1] flex items-center justify-between">
        <div className="flex items-center gap-2">
          <span className="flex h-7 w-7 items-center justify-center rounded-full bg-accent-soft text-accent-deep">
            <Subtitles size={13} strokeWidth={2.4} />
          </span>
          <div>
            <p className="text-[12.5px] font-semibold leading-tight text-ink">歌词</p>
            <p className="max-w-[220px] truncate text-[10.5px] font-medium text-ink-3">
              {lyricPath ? lyricPath.split(/[\\/]/).pop() : "未关联歌词文件"}
            </p>
          </div>
        </div>
        <button
          className="pill press h-7"
          onClick={pickLyric}
          disabled={!song}
          title="选择 .lrc / .srt 文件"
        >
          <FileMusic size={12} strokeWidth={2.2} />
          关联歌词
        </button>
      </div>

      <div
        ref={listRef}
        className="scroll-thin relative z-[1] mt-3 min-h-0 flex-1 overflow-y-auto pr-1"
        style={{ maskImage: "linear-gradient(180deg, transparent 0, #000 26px, #000 calc(100% - 26px), transparent)" }}
      >
        {lyrics.length === 0 ? (
          <div className="flex h-full flex-col items-center justify-center gap-2 text-center">
            {song ? (
              <>
                <Music2 size={22} className="text-ink-3/60" strokeWidth={1.6} />
                <p className="text-[12.5px] font-medium text-ink-2">这首歌还没有歌词</p>
                <p className="max-w-[260px] text-[11px] leading-relaxed text-ink-3">
                  把同名 .lrc 放在音频旁边会自动匹配，也可以手动选择文件
                </p>
              </>
            ) : (
              <p className="text-[12.5px] font-medium text-ink-3">播放一首歌后这里会显示滚动歌词</p>
            )}
          </div>
        ) : lyricStatic ? (
          /* 纯文本歌词（无时间标签）：静态展示，不逐行高亮/不滚动，不可点击跳转 */
          <div className="flex flex-col gap-1.5 pb-6">
            <div className="mb-1 flex items-start gap-1.5 rounded-[10px] bg-white/35 px-2 py-1.5 text-[10px] leading-relaxed text-ink-3">
              <Info size={11} className="mt-[1px] shrink-0" />
              该歌只提供纯文本歌词（没有时间轴），仅作静态展示，无法逐行高亮
            </div>
            {lyrics.map((line, i) => (
              <p
                key={i}
                className="max-w-full whitespace-pre-wrap rounded-[10px] px-2 py-1 text-ink-2"
                style={{ fontSize: `${fs.normal}px`, lineHeight: 1.7 }}
              >
                {line.text || "♪"}
              </p>
            ))}
          </div>
        ) : (
          <div
            ref={listInnerRef}
            className="flex flex-col gap-1"
            style={{
              paddingTop: lyricIndex >= 0 ? "32%" : undefined,
              paddingBottom: lyricIndex >= 0 ? "32%" : undefined,
            }}
          >
            {lyrics.map((line, i) => {
              const active = i === lyricIndex;
              const passed = i < lyricIndex;
              const text = line.text || "♪";
              // 已唱行：唱完后「保持 → 淡出」的透明度由帧循环写入行级变量
              // （默认 1；没变量时用 0.72 兜底，等价于原来的 ink-3/75 观感）
              const fadeStyle = passed && fx.fade ? { ["--lyric-fade" as string]: "0.72" } : undefined;
              return (
                <div
                  key={`${line.timeMs}-${i}`}
                  ref={(el) => (rowRefs.current[i] = el)}
                  onClick={() => seek(line.timeMs)}
                  className={cn(
                    "relative max-w-full cursor-pointer self-start rounded-[10px] px-2 py-1.5 transition-colors duration-300 ease-soft",
                    active ? "" : "hover:bg-white/25"
                  )}
                  style={{
                    ...fadeStyle,
                    ...(active && fx.base
                      ? {
                          // 3 · 当前行精致底座：半透明白 + 1px 内边框 + 内阴影
                          background: "rgba(255,255,255,0.42)",
                          boxShadow:
                            "inset 0 0 0 1px rgba(255,255,255,0.55), inset 0 1px 10px rgba(255,255,255,0.35), 0 2px 10px rgba(30,32,80,0.06)",
                        }
                      : {}),
                  }}
                >
                  {/* 3 · 当前行左侧竖条（与任务栏迷你条同一视觉体系） */}
                  {active && fx.base && (
                    <span
                      className="absolute left-0 top-1/2 h-[62%] w-[2.5px] -translate-y-1/2 rounded-full bg-accent-deep/80"
                      aria-hidden
                    />
                  )}
                  {/* ---------- 双层整串文字 + clip-path 匀速空间扫色 ----------
                      两层都是同一字符串、同一字号/字重/字距/行高的普通实心 color 文字，
                      排版结果逐像素一致；上层只做横向 clip-path 裁切（分界线匀速从左往右推进）。
                      不用 background-clip:text、不用 filter/transform、不拆字。 */}
                  <span
                    className={cn(
                      "block whitespace-nowrap transition-[font-size] duration-300 ease-soft",
                      active
                        ? "relative font-semibold leading-[1.5] tracking-tight"
                        : "leading-[1.7] text-ink-3"
                    )}
                    style={{
                      fontSize: `${active ? fs.active : fs.normal}px`,
                      ...(passed && fx.fade
                        ? { opacity: "var(--lyric-fade, 0.75)" }
                        : passed
                          ? { opacity: 0.75 }
                          : undefined),
                    }}
                  >
                    {active ? (
                      fx.held ? (
                        /* 长音涟漪模式（互斥）：均匀扫色 overlay 不挂载；逐字 inline-block span 由帧循环写纯色与抬升样式 */
                        <span ref={rippleCharsRef} className="block whitespace-nowrap">
                          {splitChars(text).map((ch, ci) => (
                            <span key={ci} className="inline-block whitespace-pre will-change-transform">
                              {ch}
                            </span>
                          ))}
                        </span>
                      ) : (
                        /* 均匀扫色模式（长音涟漪关闭）：双层整串文字 + clip-path 匀速空间扫色 */
                        <>
                          <span className="block whitespace-nowrap" style={{ color: "var(--lyric-base)" }}>
                            {text}
                          </span>
                          <span
                            ref={sweepOverlayRef}
                            aria-hidden
                            className="pointer-events-none absolute inset-0 block whitespace-nowrap"
                            style={{ color: "var(--lyric-sung)", clipPath: "inset(0 100% 0 0)" }}
                          >
                            {text}
                          </span>
                        </>
                      )
                    ) : (
                      text
                    )}
                  </span>
                </div>
              );
            })}
          </div>
        )}
      </div>

      {/* 底栏：左边提示，右边字号切换。
          字号按钮用「A 字形大小」表达档位，不用 +/- 号 ——
          点一下就换下一档，不用选。 */}
      <div className="relative z-[1] mt-1 flex items-center justify-between gap-2">
        {lyrics.length > 0 ? (
          <div className="flex items-center gap-1.5 text-[10.5px] font-medium text-ink-3">
            <span className="h-1 w-1 rounded-full bg-accent" />
            {lyricStatic ? "纯文本歌词（无时间轴）" : "点击任意一行可跳转到该句"}
          </div>
        ) : (
          <span />
        )}
        <button
          onClick={() => settings.set("lyricFontStep", (fontStep + 1) % 3)}
          title={`歌词字号：${FONT_STEPS[fontStep].name}（点击切换）`}
          className="press flex shrink-0 items-center gap-1 rounded-full bg-white/55 px-2 py-1 text-[10px] font-semibold text-ink-2 ring-1 ring-white/70 transition-colors hover:bg-white/80"
        >
          {/* 三个 A 递增大小 + 档位文字（小/中/大），当前档深色高亮 */}
          <span className="flex items-end gap-[1.5px]">
            {FONT_STEPS.map((st, i) => (
              <Type
                key={st.name}
                size={7 + i * 2.5}
                strokeWidth={2.6}
                className={i === fontStep ? "text-accent-deep" : "text-ink-3/45"}
              />
            ))}
          </span>
          <span className="tabular-nums">{FONT_STEPS[fontStep].name}</span>
        </button>
      </div>
    </section>
  );
}
