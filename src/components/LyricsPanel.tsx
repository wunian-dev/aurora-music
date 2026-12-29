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
  advanceAnchor,
  estimatePosition,
  makeAnchor,
  heldAnimation,
  heldAnimationFromSpans,
  heldLetterTiming,
  spanRatio,
  splitChars,
  allocateCharSpansByEnergy,
  HELD_THRESHOLD_DEFAULT,
  HELD_THRESHOLD_MAX,
  HELD_THRESHOLD_MIN,
  splitCharSpans,
  splitCharSpansFromTimes,
} from "@/lib/karaoke";
import { cn } from "@/lib/utils";
import { resolveMotionFx } from "@/lib/lyricFx";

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
 * 歌词特效读取：全部从设置读，缺省值按 2026-12-24 拍板（默认开，可关）。
 *   glow      1 · 逐字弹性发光（扫到的字外发光 + 亮度）
 *   fade      2 · 唱过累加淡出（唱完先保持、再渐隐）
 *   base      3 · 当前行精致底座（竖条 + 内阴影 + 内边框）
 *   entrance  7 · 逐字入场（新行每个字错峰淡入上浮）
 *   held        · 长音涟漪（与逐字入场互斥：CSS 入场动画保持态会盖掉涟漪的 transform）
 */
function readFx(settings: ReturnType<typeof useSettings.getState>) {
  const motion = resolveMotionFx(
    settings.get("lyricFxEntrance", true),
    settings.get("lyricFxHeld", true)
  );
  return {
    glow: Boolean(settings.get("lyricFxGlow", true)),
    fade: Boolean(settings.get("lyricFxFade", true)),
    base: Boolean(settings.get("lyricFxBase", true)),
    entrance: motion.entrance,
    held: motion.held,
  };
}

/** 唱完一行的「保持满对比度」时长（ms），之后才开始淡出 */
const FADE_HOLD_MS = 1500;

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
  /** 当前行的逐字元素：键是 `${行索引}:${字索引}` */
  const charRefs = useRef<Record<string, HTMLSpanElement | null>>({});
  /**
   * 当前歌曲的能量包络（用于普通 LRC 的逐字分配）。
   *
   * 用 ref 不用 state：它只被每帧的绘制循环读取，更新它不该触发重渲染。
   * 分析是异步的，晚到不影响 —— 下一帧自然就用上了。
   */
  const envelopeRef = useRef<EnergyEnvelope | null>(null);

  // 换歌 → 后台分析能量包络（离线，和播放状态无关）
  const songPath = song?.filepath ?? "";
  useEffect(() => {
    envelopeRef.current = null;
    if (!songPath) return;
    let cancelled = false;
    // 🔴 用 try/catch 包住同步部分：如果 api 上根本没这个函数
    // （老版本后端、或预览 mock 漏了），调用会**同步抛错**，
    // 而 .catch() 接不住同步异常 —— 整个歌词面板会崩掉。
    // 2026-12-11 预览环境就踩了这一下。
    try {
      void api
        .analyzeEnergy(songPath)
        .then((env) => {
          if (!cancelled) envelopeRef.current = env;
        })
        .catch(() => {
          // 分析失败不致命：逐字分配退回平分估算
        });
    } catch {
      // 没有这个能力就静默跳过
    }
    return () => {
      cancelled = true;
    };
  }, [songPath]);

  // 行切换 → 居中滚动
  useEffect(() => {
    const idx = lyricIndex;
    if (idx < 0) return;
    const el = rowRefs.current[idx];
    if (el) el.scrollIntoView({ block: "center", behavior: "smooth" });
  }, [lyricIndex]);

  // 卡拉 OK 填充：每帧直写 DOM，不触发 React 重渲染
  useEffect(() => {
    let last = -1;
    let anchor = makeAnchor(0, performance.now(), 1, false);
    let lastPos = -1;
    let lastPlaying = false;
    /** 当前行各字上次写入的 color 字符串：值没变就不碰 DOM */
    const lastColors: string[] = [];

    // 当前行字级切分 / span / 长音 Map 缓存：只在切行、行时间轴或能量包络变化时重算，
    // 不再每 100ms 重复分配数组和 Map。恢复可见后的第一轮 tick 会立即重绘。
    let cachedKey: {
      line: unknown;
      end: number;
      env: unknown;
      held: unknown;
      th: number;
    } | null = null;
    let cachedChars: string[] = [];
    let cachedSpans: ReturnType<typeof splitCharSpans> = [];
    let cachedHeldMap: Map<number, NonNullable<ReturnType<typeof heldAnimation>>[number]> | null = null;

    const off = native.onTick((pos, _dur, playing) => {
      if (document.hidden) return;
      const lineList = usePlayer.getState().lyrics;
      if (!lineList.length) return;

      // 位置或播放状态变了 → 更新锚点（只有真的来新位置才重锚）
      if (pos !== lastPos || playing !== lastPlaying) {
        const now = performance.now();
        anchor = advanceAnchor(anchor, pos, now, 1, playing, pos !== lastPos);
        lastPos = pos;
        lastPlaying = playing;
      }

      // 用外推出来的位置找当前行，行内再按字数插值算字级进度
      const estimated = estimatePosition(anchor, performance.now());
      let lo = 0;
      let hi = lineList.length - 1;
      let found = -1;
      while (lo <= hi) {
        const mid = (lo + hi) >> 1;
        if (lineList[mid].timeMs <= estimated + 30) {
          found = mid;
          lo = mid + 1;
        } else {
          hi = mid - 1;
        }
      }
        if (found !== last) {
          // 行切换：把上一行的字色、位移和光晕全部复位。
          for (const key of Object.keys(charRefs.current)) {
            const el = charRefs.current[key];
            if (el) {
              el.style.color = "";
              el.style.transform = "";
              el.style.textShadow = "";
              el.style.filter = "";
              el.style.opacity = "";
            }
          }
          lastColors.length = 0;
          last = found;
        }
      if (found >= 0) {
        const curLine = lineList[found];
        const lineStart = curLine.timeMs;
        const lineEnd = lineList[found + 1]?.timeMs ?? lineStart + 4500;
        const elapsed = estimated - lineStart;
        const lineText = curLine.text || "";
        const lineDur = Math.max(0, lineEnd - lineStart);
        const env = envelopeRef.current;
        const heldOn = fxRef.current.held;
        const heldTh = heldThresholdRef.current;
        if (
          !cachedKey ||
          cachedKey.line !== curLine ||
          cachedKey.end !== lineEnd ||
          cachedKey.env !== env ||
          cachedKey.held !== heldOn ||
          cachedKey.th !== heldTh
        ) {
          cachedKey = { line: curLine, end: lineEnd, env, held: heldOn, th: heldTh };
          cachedChars = splitChars(lineText);
          const hasWordTimes = (curLine.wordTimes?.length ?? 0) > 0;
          const spans =
            (hasWordTimes
              ? splitCharSpansFromTimes(lineText, curLine.wordTimes ?? [], lineDur)
              : null) ??
            allocateCharSpansByEnergy(
              cachedChars.length,
              lineStart,
              lineEnd,
              env ? { rms: env.rms, stepMs: env.stepMs } : null
            ) ??
            splitCharSpans(lineText, lineDur);
          cachedSpans = spans;
          const heldList = !heldOn
            ? null
            : hasWordTimes || env
              ? heldAnimationFromSpans(lineText, spans, lineDur, heldTh)
              : heldAnimation(lineText, lineDur, heldTh);
          cachedHeldMap = heldList
            ? new Map(heldList.map((a) => [a.charIndex, a]))
            : null;
        }
        const chars = cachedChars;
        const spans = cachedSpans;
        const heldMap = fxRef.current.held
          ? cachedHeldMap
          : null;

        // ---- 唱完后的「保持 → 淡出」：用行级 CSS 变量驱动已唱行的透明度。
        //      每帧只写 1 个变量（当前行所在行的下一行开始算），不遍历全表。
        //      时间基准用真实 position（elapsed 是估计值，够用）。
        if (fxRef.current.fade) {
          // 只从「刚唱完的那一行」往回找 6 行：更早的行早已淡到下限，不用每帧碰。
          // 每帧至多写 6 个 CSS 变量，行数再多也不影响开销。
          for (let k = Math.max(0, found - 1); k >= Math.max(0, found - 6); k--) {
            const row = rowRefs.current[k];
            if (!row) continue;
            const end = lineList[k + 1]?.timeMs;
            if (end === undefined) continue;
            const passedMs = estimated - end;
            // 保持期：1；之后 2.2s 内线性淡到 0.55
            const t = Math.min(1, Math.max(0, (passedMs - FADE_HOLD_MS) / 2200));
            row.style.setProperty("--lyric-fade", String(1 - t * 0.45));
          }
        }

        // 逐字扫色：直接写普通实心 color，不用 background-clip:text。
        // 原因（2026-12-29 截图实证）：color:transparent + 渐变裁切在字盒边界留红丝，
        // 再叠加 filter/drop-shadow/scale 后 Chromium 走离屏位图合成，未唱灰字出现团块脏斑。
        // 直接插值 color 让字形始终走原生文本光栅化，边缘干净；渐变分界只体现在字色深浅变化。
        for (let ci = 0; ci < chars.length; ci++) {
          const el = charRefs.current[`${found}:${ci}`];
          if (!el) continue;
          const r = spanRatio(spans[ci], elapsed);
          const nextColor =
            r <= 0.001
              ? "var(--lyric-base)"
              : r >= 0.999
                ? "var(--lyric-sung)"
                : `color-mix(in srgb, var(--lyric-sung) ${(r * 100).toFixed(1)}%, var(--lyric-base))`;

          // 发光与长音涟漪都做成「颜色提亮波」，不对字形做 transform / text-shadow / filter。
          // 非整数 DPI（125%/150%）下任何亚像素 translateY 或光晕滤镜都会让中文字笔画发虚。
          let sheen = 0;
          if (fxRef.current.glow && r > 0 && r < 1) {
            sheen = Math.sin(Math.PI * r) * 0.16; // 当前扫色字轻微提亮
          }
          const anim = heldMap?.get(ci);
          if (anim && r >= 0.999) {
            const { durationMs, delayMs } = heldLetterTiming(
              anim.index,
              anim.total,
              Math.max(0, lineEnd - lineStart),
              elapsed,
              1
            );
            const t = Math.min(
              1,
              Math.max(0, (elapsed - delayMs) / Math.max(1, durationMs))
            );
            // 长音波峰：已唱字在涟漪经过时短暂提亮，视觉上仍是一道从左到右的波浪
            const wave = Math.sin(Math.PI * t) * anim.strength;
            sheen = Math.max(sheen, wave * 0.24);
          }
          const finalColor =
            sheen > 0.01
              ? `color-mix(in srgb, var(--lyric-sung) ${(100 - sheen * 100).toFixed(1)}%, #ffffff)`
              : nextColor;
          const finalColorKey = `${nextColor}|${finalColor}`;
          if (lastColors[ci] !== finalColorKey) {
            el.style.color = finalColor;
            lastColors[ci] = finalColorKey;
          }
          if (el.style.transform) el.style.transform = "";
          if (el.style.textShadow) el.style.textShadow = "";
          // 逐字入场 CSS 动画控制 opacity；非入场态保持 1，绝不写半透明压灰字色
          if (!fxRef.current.entrance && el.style.opacity) el.style.opacity = "";
          if (el.style.filter) el.style.filter = "";
        }
      }
    });
    return off;
  }, []);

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
    <section className={cn("relative flex min-h-0 flex-col overflow-hidden rounded-card glass p-4", className)}>
      {/* 流体背景：垫在内容之下，pointer-events:none 不拦点击 */}
      {fluidOn && (
        <FluidBackdrop
          coverUrl={cover.url}
          playing={playing}
          intensity={fluidIntensity}
        />
      )}
      <div className="relative flex items-center justify-between">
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
        className="scroll-thin relative mt-3 min-h-0 flex-1 overflow-y-auto pr-1"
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
              const chars = splitChars(text);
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
                  {/* ---------- 单层实心文字 + color 插值扫色 ----------
                      每个字就是一个普通 color 文字节点：未唱纯底色、唱到按进度与已唱色插值。
                      不使用 background-clip:text / color:transparent / filter 光晕，
                      从根上避免字盒边界色丝与离屏位图合成造成的灰字脏斑。 */}
                  <span
                    className={cn(
                      "block whitespace-nowrap transition-[font-size] duration-300 ease-soft",
                      active
                        ? "font-semibold leading-[1.5] tracking-tight"
                        : passed
                          ? "leading-[1.7] text-ink-3"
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
                    {active
                      ? chars.map((ch, ci) => (
                          <span
                            key={ci}
                            ref={(el) => {
                              if (el) charRefs.current[`${i}:${ci}`] = el;
                              else delete charRefs.current[`${i}:${ci}`];
                            }}
                            className={cn(
                              "inline-block whitespace-pre",
                              // 7 · 逐字入场：新行每个字错峰淡入上浮（120ms 内错峰，30ms/字）
                              //    仅在「这一行刚变成当前行」时生效；靠 key 变化触发一次性动画。
                              fx.entrance && "lyric-char-in"
                            )}
                            style={{
                              lineHeight: 1.5,
                              color: "var(--lyric-base)",
                              // 逐字入场的错峰延迟（第 5 个之后不再加，防止行太长等太久）
                              animationDelay: fx.entrance ? `${Math.min(ci, 6) * 22}ms` : undefined,
                            }}
                          >
                            {ch}
                          </span>
                        ))
                      : text}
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
      <div className="mt-1 flex items-center justify-between gap-2">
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
