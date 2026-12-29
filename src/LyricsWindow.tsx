import { emitTo, listen } from "@tauri-apps/api/event";
import { getCurrentWindow, LogicalPosition, LogicalSize } from "@tauri-apps/api/window";
import { AnimatePresence, motion } from "framer-motion";
import { Minus, Plus, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { LyricLine } from "@/lib/types";
import { applyAccent } from "@/lib/theme";
import { api } from "@/lib/api";

interface StyleState {
  accent: string;
  scheme: "aurora" | "mist" | "clay" | "gold" | "ocean" | "lime" | "rose" | "moss";
  fontSize: number;
  opacity: number;
}

/**
 * 桌面歌词配色方案。
 *
 * 每一套都给了「字色 / 未唱色 / 玻璃底 / 投影 / 高光」四项，
 * 底色不是简单调透明度，而是带色相的渐变 —— 这样在真实壁纸上才有质感，
 * 不是一块灰烟。
 *
 * `pct` 是用户设置的"背景透明度"（0..1，越大底越实）。
 *
 * 🔴 `baseColor` = **未唱歌词**的颜色。它的 alpha 已整体提亮一档
 *    （原 0.46~0.52 → 现 0.66~0.70）：原来的值在彩色玻璃底上偏灰，
 *    没唱的整句容易糊成一片。提亮后仍明显弱于已唱的高亮色，
 *    层次还在，但读得清了。改这个值前想清楚：再高就分不出唱没唱了。
 */
function lyricPalette(scheme: string, pct: number) {
  switch (scheme) {
    case "mist":
      // 雾霭：冷灰蓝玻璃，白字偏冷，安静不抢戏
      return {
        textColor: "#F4F7FF",
        baseColor: "rgba(226,234,250,0.70)",
        mutedColor: "rgba(214,224,244,0.6)",
        shadowText: "rgba(24,32,58,0.55)",
        glow: "rgba(196,214,255,0.55)",
        divider: "rgba(226,234,250,0.28)",
        border: `rgba(226,234,250,${pct * 0.3})`,
        shadow: `0 20px 50px -24px rgba(12,20,44,${pct * 0.5})`,
        blur: `blur(${(pct * 18).toFixed(1)}px) saturate(${(100 + pct * 40).toFixed(0)}%)`,
        bg: `linear-gradient(158deg, rgba(104,124,168,${pct * 0.58}), rgba(40,52,88,${pct * 0.66}))`,
      };
    case "clay":
    case "cocoa":
      // 雾陶（2026-12-15 新增，替换下线的「可可」）：莫兰迪**双色**方案 ——
      //   未唱 = 雾蓝灰（低饱和冷色）  ·  已唱扫色 = 陶杏（低饱和暖色）
      // 两种不同色相（不是同色透明度差），冷暖对照、带灰调，在深色玻璃上不刺眼。
      // 旧存档里还留着 `lyricScheme: "cocoa"` 的，直接按雾陶渲染，避免配色回退错乱。
      return {
        textColor: "#E4B998", // 已唱扫色：陶杏 Morandi apricot
        baseColor: "rgba(186,202,212,0.84)", // 未唱：雾蓝灰 Morandi dusty blue（比原稿提亮，保证浅玻璃上也读得清）
        mutedColor: "rgba(186,202,212,0.66)",
        shadowText: "rgba(16,22,28,0.62)",
        glow: "rgba(228,185,152,0.5)",
        divider: "rgba(186,202,212,0.3)",
        border: `rgba(204,214,220,${pct * 0.3})`,
        shadow: `0 20px 50px -24px rgba(10,16,24,${pct * 0.6})`,
        blur: `blur(${(pct * 18).toFixed(1)}px) saturate(${(100 + pct * 40).toFixed(0)}%)`,
        bg: `linear-gradient(158deg, rgba(72,86,100,${pct * 0.62}), rgba(30,37,46,${pct * 0.68}))`,
      };
    case "moss":
    case "gold":
      // 苔沙（2026-12-15 替换「香槟金」）：莫兰迪双色 —— 未唱灰豆绿 / 扫色麦沙
      // 旧存档 `lyricScheme: "gold"` 直接按苔沙渲染。
      return {
        textColor: "#E3CEA0", // 扫色：麦沙
        baseColor: "rgba(175,195,178,0.84)", // 未唱：灰豆绿
        mutedColor: "rgba(175,195,178,0.66)",
        shadowText: "rgba(10,16,12,0.62)",
        glow: "rgba(227,206,160,0.5)",
        divider: "rgba(175,195,178,0.3)",
        border: `rgba(190,206,196,${pct * 0.3})`,
        shadow: `0 20px 50px -24px rgba(8,12,10,${pct * 0.6})`,
        blur: `blur(${(pct * 18).toFixed(1)}px) saturate(${(100 + pct * 40).toFixed(0)}%)`,
        bg: `linear-gradient(158deg, rgba(55,70,61,${pct * 0.62}), rgba(27,36,32,${pct * 0.68}))`,
      };
    case "ocean":
      // 深海：深靛蓝玻璃 + 冰蓝字，低饱和不刺眼
      return {
        textColor: "#DCEEFF",
        baseColor: "rgba(170,206,240,0.66)",
        mutedColor: "rgba(176,206,234,0.58)",
        shadowText: "rgba(6,18,38,0.65)",
        glow: "rgba(130,196,255,0.55)",
        divider: "rgba(170,206,240,0.24)",
        border: `rgba(176,210,244,${pct * 0.3})`,
        shadow: `0 20px 50px -24px rgba(4,12,26,${pct * 0.62})`,
        blur: `blur(${(pct * 18).toFixed(1)}px) saturate(${(100 + pct * 40).toFixed(0)}%)`,
        bg: `linear-gradient(158deg, rgba(30,58,96,${pct * 0.66}), rgba(8,20,40,${pct * 0.7}))`,
      };
    case "lime":
      // 青柠黄：深炭绿玻璃 + 青柠黄字，扫色时像荧光笔划过
      return {
        textColor: "#E9FF7A",
        baseColor: "rgba(186,214,120,0.66)",
        mutedColor: "rgba(196,220,140,0.58)",
        shadowText: "rgba(14,20,10,0.65)",
        glow: "rgba(196,240,110,0.55)",
        divider: "rgba(210,240,150,0.26)",
        border: `rgba(214,242,150,${pct * 0.3})`,
        shadow: `0 20px 50px -24px rgba(8,14,6,${pct * 0.6})`,
        blur: `blur(${(pct * 18).toFixed(1)}px) saturate(${(100 + pct * 40).toFixed(0)}%)`,
        bg: `linear-gradient(158deg, rgba(38,48,30,${pct * 0.66}), rgba(14,20,12,${pct * 0.72}))`,
      };
    case "rose":
    case "aurora":
    default:
      // 烟玫（2026-12-15 替换「极光白」）：莫兰迪双色 —— 未唱藕灰紫 / 扫色干玫瑰
      // 旧存档 `lyricScheme: "aurora"` 直接按烟玫渲染；未知 key 也归到此处。
      return {
        textColor: "#DDA8A5", // 扫色：干玫瑰
        baseColor: "rgba(190,178,201,0.84)", // 未唱：藕灰紫
        mutedColor: "rgba(190,178,201,0.66)",
        shadowText: "rgba(14,12,18,0.62)",
        glow: "rgba(221,168,165,0.5)",
        divider: "rgba(190,178,201,0.3)",
        border: `rgba(208,200,214,${pct * 0.3})`,
        shadow: `0 20px 50px -24px rgba(10,8,14,${pct * 0.6})`,
        blur: `blur(${(pct * 18).toFixed(1)}px) saturate(${(100 + pct * 40).toFixed(0)}%)`,
        bg: `linear-gradient(158deg, rgba(67,58,74,${pct * 0.62}), rgba(31,26,36,${pct * 0.68}))`,
      };
  }
}

const IDLE_MS = 4000;
/** 状态圆点呼吸灯：固定红色，不随主题变色（用户 2026-12-15 指定）。
 *  播放中与「待播放」都呼吸（用户 2026-12-15 追加：待播放也要跟播放一样）。
 *  光晕用同色系半透明，走行内 `color` → keyframes 里的 `currentColor`。 */
const DOT_RED = "#f0435c";
const DOT_RED_GLOW = "rgba(240,67,92,0.6)";
/** 歌词行高：父级与逐字 span 必须同一个值，否则字盒高矮不一 → 扫色出现色斑 */
const LINE_HEIGHT = 1.26;
/** 扫色分界的软边宽度（占整行的百分比），太小会像硬切，太大发糊 */
const SOFT = 4;

/**
 * 桌面歌词窗口（独立 WebviewWindow，透明 + 置顶 + 无边框）。
 * 窗口在 tauri.conf.json 里预创建并隐藏，这里只负责渲染与自报状态。
 *
 * 配色只有一个来源：当前主题强调色。不引入额外彩虹预设，
 * 保证和主窗口的浅紫玻璃是同一套视觉语言。
 */
export function LyricsWindow() {
  const [lines, setLines] = useState<LyricLine[]>([]);
  const [title, setTitle] = useState("");
  const [artist, setArtist] = useState("");
  const [index, setIndex] = useState(-1);
  const [playing, setPlaying] = useState(false);
  const [, setHover] = useState(false);
  /**
   * 控制按钮 + 边界轮廓是否显示。
   *
   * 🔴 两者共用同一个判断（用户明确要求）：鼠标进入 → 立刻显示；
   *    移开 → 4 秒渐隐。不再区分"鼠标在不在里面"和"是否 4 秒无操作"——
   *    那样会出现"鼠标不动 4 秒后边界自己消失"的怪异行为。
   */
  const [pointerInside, setPointerInside] = useState(false);
  const leaveTimer = useRef(0);
  useEffect(() => () => window.clearTimeout(leaveTimer.current), []);
  /** 每「醒来」一次 +1，用来重新量一次宽度（字号/歌词没变时也要量） */
  const [measureTick, setMeasureTick] = useState(0);
  const [style, setStyle] = useState<StyleState>({
    accent: "aurora",
    scheme: "lime",
    fontSize: 50,
    opacity: 70,
  });

  /** 当前行每个字的 span（单层渐变扫色，逐字平移分界点） */
  const charRefs = useRef<Record<string, HTMLSpanElement | null>>({});
  /**
   * 播放位置锚点：主窗口推来的 (位置, 时刻)。
   *
   * 推送间隔 80ms，但主窗口的位置本身又是 100ms 才更新一次，
   * 直接用它画扫色会一顿一顿。这里只存锚点，rAF 里按
   * `position + (now - at)` 外推，得到逐帧平滑的位置。
   */
  const anchorRef = useRef<{ position: number; at: number; playing: boolean }>({
    position: 0,
    at: 0,
    playing: false,
  });
  /** 唤醒逐字扫色 rAF 循环（窗口重新展示收到主窗 tick 时立即恢复） */
  const wakeLoopRef = useRef<() => void>(() => {});
  const linesRef = useRef<LyricLine[]>([]);
  /** 当前行号的最新值（rAF 循环里读，避免闭包捕获旧值） */
  const indexRef = useRef(-1);
  const idleTimer = useRef(0);

  linesRef.current = lines;
  indexRef.current = index;

  useEffect(() => {
    applyAccent(style.accent);
  }, [style.accent]);

  // 鼠标 4 秒不动 → 收起控制按钮（只留歌词），一动就回来
  const wake = () => {
    window.clearTimeout(idleTimer.current);
    setHover(true);
    idleTimer.current = window.setTimeout(() => setHover(false), IDLE_MS);
  };
  useEffect(() => {
    wake();
    return () => window.clearTimeout(idleTimer.current);
  }, []);

  // 先建立订阅，再广播 ready —— 反过来的话主窗回包时本窗还没开始听，会白丢一轮
  useEffect(() => {
    const unsubs: Array<() => void> = [];
    let alive = true;
    const keep = (fn: () => void) => (alive ? unsubs.push(fn) : fn());

    void listen<{ lines: LyricLine[]; title: string; artist: string }>("lyric-lines", (e) => {
      setLines(e.payload.lines ?? []);
      setTitle(e.payload.title ?? "");
      setArtist(e.payload.artist ?? "");
      setIndex(-1);
    }).then(keep);

    // 主窗口每 80ms 才推一次位置，而主窗口自己的轮询又是 100ms 一次 ——
    // 两重节流叠加后，直接拿 position 去刷分界点，必然一顿一顿（比 12fps 还粗）。
    // 这里只把 tick 当作**锚点**（位置 + 到达时刻），真正的推进交给下面的
    // rAF 循环：每帧用 `锚点位置 + 经过的时间` 外推出当前位置。
    // 主界面 LyricsPanel 也是同一套思路（estimate(now)），所以那边一直很顺。
    void listen<{ position: number; index: number; playing: boolean }>("lyric-tick", (e) => {
      const { position, playing: p } = e.payload;
      // 行号**不在这里更新**：tick 的 index 受 100ms 节流、比真实位置滞后，
      // 若在这里 setIndex，会把 rAF 已经推进到的新行改回旧行，造成来回跳。
      // 行号统一由 rAF 按外推位置反查（见下面的逐帧推进 effect）。
      setPlaying(p);
      // 主窗只在 lyricsWindowOpen=true 时每 80ms 推一次 tick；
      // 收到 tick 说明窗口正在展示，立即唤醒 rAF（隐藏休眠后首次打开也能在 <80ms 内恢复）
      wakeLoopRef.current();

      // **不要直接把 position 当作新锚点。**
      //
      // position 是主窗口每 100ms 轮询来的离散值，本身就在 0/100/200…
      // 之间跳。每次 tick 硬重置锚点，rAF 的平滑外推就会被跳变值打断，
      // 表现为"一边平滑移动一边抖"。
      //
      // 正确做法：保留原来的外推基准，只把**偏差**按比例慢慢吸收。
      // 这样时间轴连续，播放器真实位置又不会长期跑偏（漂到 200ms 以上才硬拉）。
      const a = anchorRef.current;
      const now = performance.now();
      const predicted = a.playing ? a.position + (now - a.at) : a.position;
      const drift = position - predicted;

      if (!p) {
        // 暂停：直接对齐，位置不该再外推
        anchorRef.current = { position, at: now, playing: false };
        return;
      }
      if (!a.playing || Math.abs(drift) > 220) {
        // 刚开始播 / 刚 seek 完 / 偏得离谱 → 重新锚定
        anchorRef.current = { position, at: now, playing: true };
        return;
      }
      // 平滑收拢：等效于把基准点往真实值挪 25%，时间轴保持连续
      anchorRef.current = {
        position: predicted + drift * 0.25,
        at: now,
        playing: true,
      };
    }).then(keep);

    void listen<StyleState>("lyric-style", (e) => {
      setStyle((s) => ({ ...s, ...e.payload }));
    }).then(keep);

    const win = getCurrentWindow();
    void win
      .onCloseRequested(async (event) => {
        event.preventDefault();
        await win.hide().catch(() => {});
        void emitTo("main", "lyrics-closed", {}).catch(() => {});
      })
      .then(keep);

    const ready = window.setTimeout(() => {
      void emitTo("main", "lyrics-ready", {}).catch(() => {});
    }, 80);

    return () => {
      alive = false;
      window.clearTimeout(ready);
      unsubs.forEach((fn) => fn());
    };
  }, []);

  useEffect(() => {
    const onVisible = () => {
      if (document.visibilityState === "visible") {
        wake();
        wakeLoopRef.current();
        // 重新量一次宽度：窗口可能是被主窗口按钮唤起的，
        // 此时字号/歌词都没变，靠这个 tick 让尺寸 effect 再跑一次。
        setMeasureTick((t) => t + 1);
        void emitTo("main", "lyrics-ready", {}).catch(() => {});
      }
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => document.removeEventListener("visibilitychange", onVisible);
  }, []);

  // 逐帧推进扫色：rAF 循环里按锚点外推位置。
  //
  // 为什么必须放在 rAF 里而不是 tick 回调里：
  // 主窗口 80ms 推一次、它自己的位置又 100ms 才更新一次，
  // 在回调里直接改样式 = 每 80~100ms 跳一格，肉眼就是"一顿一顿"。
  // rAF 每帧算一次（约 16.7ms），位置是连续变化的，扫色就顺了。
  useEffect(() => {
    let raf = 0;
    let running = false;
    let lastPaintKey = "";
    const frame = () => {
      if (!running) return;
      const now = performance.now();
      // 🔴 隐藏/未展示时彻底停 rAF：Tauri 隐藏歌词窗只隐藏原生 HWND，WebView2 内
      //    document.visibilityState 有时仍为 visible，导致旧版 120fps rAF 与 CSS 动画一直空转。
      //    主窗只在 lyricsWindowOpen 时推 lyric-tick（80ms 一次）；超过 1.2s 无 tick 即判定未展示。
      if (document.hidden || now - anchorRef.current.at > 1200) {
        running = false;
        raf = 0;
        document.documentElement.classList.add("lyrics-hidden");
        return;
      }
      raf = requestAnimationFrame(frame);
      const a = anchorRef.current;
      const all = linesRef.current;
      if (!all.length) return;

      // 播放中才外推；暂停时位置冻结在锚点值
      const pos = a.playing ? a.position + (performance.now() - a.at) : a.position;

      let i = -1;
      for (let k = 0; k < all.length; k++) {
        if (all[k].timeMs <= pos) i = k;
        else break;
      }
      if (i < 0) return;
      if (i !== indexRef.current) {
        indexRef.current = i;
        lastPaintKey = "";
        setIndex(i);
        return; // 这一帧 DOM 还没换好，下一帧再画
      }

      const start = all[i].timeMs;
      const end = all[i + 1]?.timeMs ?? start + 4500;
      const lineRatio = end > start ? Math.min(1, Math.max(0, (pos - start) / (end - start))) : 0;

      const chars = [...(all[i].text ?? "")];
      const wt = all[i].wordTimes;
      let ratio = lineRatio;
      // 增强 LRC：优先按逐字时间计算整行扫色比例（下标与 chars 的码点下标一致）
      if (Array.isArray(wt) && wt.length >= chars.length && chars.length > 0) {
        const rel = Math.max(0, pos - start);
        let ci = 0;
        for (let k = 0; k < chars.length; k++) {
          if (Number(wt[k]) <= rel) ci = k;
          else break;
        }
        const cStart = Number(wt[ci] ?? 0);
        const nextT = ci + 1 < wt.length ? Number(wt[ci + 1]) : NaN;
        const cEnd = Number.isFinite(nextT) && nextT > cStart ? nextT : Math.max(cStart + 200, end - start);
        const t = cEnd > cStart ? Math.min(1, Math.max(0, (rel - cStart) / (cEnd - cStart))) : 1;
        ratio = Math.min(1, Math.max(0, (ci + t) / chars.length));
      }

      // 暂停时位置不变且宽度未重排：跳过 DOM 扫描与 offsetWidth 强制布局
      const paintKey = `${i}|${ratio.toFixed(4)}|${chars.length}`;
      if (!a.playing && paintKey === lastPaintKey) return;
      lastPaintKey = paintKey;

      for (const key of Object.keys(charRefs.current)) {
        if (Number(key) >= chars.length) delete charRefs.current[key];
      }

      const els: (HTMLSpanElement | null)[] = [];
      const widths: number[] = [];
      let total = 0;
      for (let ci = 0; ci < chars.length; ci++) {
        const el = charRefs.current[String(ci)];
        els.push(el ?? null);
        const w = el?.offsetWidth ?? 0;
        widths.push(w);
        total += w;
      }
      if (!(total > 0)) return;
      const pct = `${(ratio * 100).toFixed(2)}%`;
      let acc = 0;
      for (let ci = 0; ci < chars.length; ci++) {
        const el = els[ci];
        const w = widths[ci];
        if (!el || w <= 0) {
          acc += w;
          continue;
        }
        el.style.setProperty("--w", `${total}px`);
        el.style.setProperty("--bx", `${-acc}px`);
        el.style.setProperty("--p", pct);
        acc += w;
      }
    };
    const startLoop = () => {
      if (running) return;
      running = true;
      document.documentElement.classList.remove("lyrics-hidden");
      lastPaintKey = "";
      cancelAnimationFrame(raf);
      raf = requestAnimationFrame(frame);
    };
    wakeLoopRef.current = startLoop;
    startLoop();
    return () => {
      running = false;
      wakeLoopRef.current = () => {};
      cancelAnimationFrame(raf);
    };
  }, []);

  // ---------- 窗口尺寸：按**这首歌最长的那句**自适应 ----------
  //
  // 矛盾在哪：窗口太宽，短歌词时两边空一大片；窗口太窄，长歌词被截断。
  // 固定宽度解决不了，因为"一句多长"本来就不固定。
  //
  // 做法：拿一个隐藏的测量元素，用**和正文字完全相同的字体/字号/字重**
  // 量出这首歌所有歌词里最宽的那句，加上两侧内边距就是窗口宽度。
  // 再夹在 [MIN_W, MAX_W] 之间 —— 超过上限的极长句子仍然 truncate，
  // 但不能让窗口撑满整个屏幕。
  const sizeSeqRef = useRef(0);
  const lastGeoSaveKey = useRef("");
  useEffect(() => {
    const seq = ++sizeSeqRef.current;
    const win = getCurrentWindow();
    const PAD_X = 56;        // 左右各 28px（px-7）
    // 下限跟着字号走：短句（"马练啊马练"）如果窗口跟着缩成一条，
    // 会像个歪方块。按"至少放得下约 10 个中文字"给下限，
    // 这样调大字号时窗口也跟着变大，而不是写死一个 720 让大字挤成一团。
    const MIN_W = Math.max(680, style.fontSize * 22);
    const MAX_W = 1280;

    // 行高 1.26、行间距 8、上下内边距 56（和渲染里保持一致）
    const h = Math.round(style.fontSize * 1.26 * 2 + 8 + PAD_X);

    let w = style.fontSize * 25; // 没有歌词时的默认宽度（保持原来的观感）

    if (lines.length) {
      const probe = document.createElement("span");
      // 用和正文一致的字形度量；不可见但参与布局测量
      probe.style.cssText = [
        "position:absolute",
        "left:-99999px",
        "top:0",
        "white-space:pre",
        "visibility:hidden",
        "pointer-events:none",
        "font-weight:700",
        "letter-spacing:-0.025em", // tracking-tight
        `font-size:${style.fontSize}px`,
        "font-family:inherit",
      ].join(";");
      document.body.appendChild(probe);

      let widest = 0;
      for (const line of lines) {
        const text = (line.text ?? "").trim();
        if (!text) continue;
        probe.textContent = text;
        widest = Math.max(widest, probe.getBoundingClientRect().width);
      }
      probe.remove();

      if (widest > 0) {
        // 加一点余量：字形测量不含抗锯齿溢出，留 2% 更稳
        w = widest * 1.02 + PAD_X;
      }
    }

    w = Math.round(Math.min(MAX_W, Math.max(MIN_W, w)));

    // **这里只调尺寸，不负责 show/hide** —— 显示权在 Rust 侧
    // （open_lyrics_window）。之前在这里做 show，靠 `shownRef` 一次性开关
    // 和 `[fontSize, lines]` 依赖触发：窗口显示过一次后就再也不 show，
    // 于是"点了没唤起"。
    //
    // 🔴 缩放锚点 = **右上角**（用户要求）。
    //
    //    字号按钮在右上角。如果按默认的"左上角固定"缩放，窗口变宽时
    //    按钮会跟着往右跑，用户连点两下就得重新找按钮 —— 体验直接崩掉。
    //    固定右上角后，按钮纹丝不动，可以连点 A+ 直到满意。
    //
    //    做法：先读当前 outerPosition（左上角）与 outerSize，
    //    算出 right = x + oldW，然后新 x = right - newW。
    const geoKey = `${style.fontSize}:${measureTick}`;
    const shouldSaveGeo = lastGeoSaveKey.current !== geoKey;
    void (async () => {
      try {
        const visible = await win.isVisible().catch(() => false);
        if (seq !== sizeSeqRef.current) return;
        const scale = await win.scaleFactor().catch(() => 1);
        const s = scale || 1;

        if (visible) {
          const pos = await win.outerPosition().catch(() => null);
          const old = await win.outerSize().catch(() => null);
          if (seq !== sizeSeqRef.current) return;
          if (pos && old) {
            const rightLogical = pos.x / s + old.width / s;
            const newX = Math.round(rightLogical - w);
            const newY = Math.round(pos.y / s);
            await win.setPosition(new LogicalPosition(newX, newY));
            if (seq !== sizeSeqRef.current) return;
          }
        }

        await win.setSize(new LogicalSize(w, h));
        if (seq !== sizeSeqRef.current) return;

        if (!visible || !shouldSaveGeo) return;
        lastGeoSaveKey.current = geoKey;
        const pos2 = await win.outerPosition().catch(() => null);
        const lx = pos2 ? Math.round(pos2.x / s) : 0;
        const ly = pos2 ? Math.round(pos2.y / s) : 0;
        await api.saveLyricsGeometry(w, h, lx, ly);
      } catch (e) {
        console.error("[lyrics] 尺寸同步失败", e);
      }
    })();
  }, [style.fontSize, lines, measureTick]);

  /**
   * 改字号并持久化。
   *
   * 🔴 悬浮窗是独立 WebviewWindow，自己**没有**设置存储 ——
   *    `style` 全靠主窗口的 `LyricBridge` 通过 `lyric-style` 事件推送。
   *    所以这里改完必须把值写回主窗口的设置项 `lyricFontSize`，
   *    LyricBridge 监听到设置变化后会再推回本窗口，形成闭环。
   *    只 setStyle 不写设置 = 重启后回到默认值。
   */
  const changeFontSize = (delta: number) => {
    const next = Math.round(Math.min(64, Math.max(16, style.fontSize + delta)));
    if (next === style.fontSize) return;
    setStyle((s) => ({ ...s, fontSize: next }));
    persistSetting("lyricFontSize", next);
  };

  /**
   * 悬浮窗改设置 → 落盘 + 同步主窗口。
   *
   * 🔴 只 `api.setSetting` 是不够的：主窗口 zustand 的 `values` 还是旧值，
   *    下次 `lyrics-ready` → `pushAll` 会把旧值推回来（改了又弹回去）；
   *    设置页滑块也看不到新值。所以同时 emit `lyric-setting`，
   *    主窗口 LyricBridge 收到后调 `useSettings.getState().set()` —— 更新 values
   *    （LyricBridge 的响应式 effect 随之把新值推回本窗口，形成闭环）+ 防抖写盘，
   *    退出前 flush 也会带上它。
   */
  const persistSetting = (key: string, value: unknown) => {
    // 单一路径：交给主窗 settings store（更新内存 values + 防抖落盘），
    // 不再这里直接 api.setSetting 一次 + 主窗 settings.set 再写一次（两次 fsync）
    void emitTo("main", "lyric-setting", { key, value }).catch(() => {});
  };

  /** 背景透明度（0..100）加减，和字体一样持久化（2026-12-15 修：
   *  以前只 setStyle 不写设置 → 隐藏后再显示/重启就回到旧值）。 */
  const changeOpacity = (delta: number) => {
    const next = Math.round(Math.min(100, Math.max(0, style.opacity + delta)));
    if (next === style.opacity) return;
    setStyle((s) => ({ ...s, opacity: next }));
    persistSetting("lyricOpacity", next);
  };


  const hasLines = lines.length > 0;

  // ---------- 两行交替 ----------
  //
  // 只有两个"槽位"：左槽和右槽，字号完全相同。
  // 偶数句进左槽、奇数句进右槽 —— 于是唱的时候视线在屏幕上来回扫，
  // 而不是所有句子堆在同一侧往下滚。
  //
  // 当前正在唱的那一行做扫色；另一个槽位显示**下一句**（已铺好、等它开始）。
  // 唱完换行时两个槽位的内容各自顺势更新，看起来就是"上一句变下一句"。
  const curIdx = Math.max(0, index);
  const curText = (hasLines ? lines[curIdx]?.text : "")?.trim() || [title, artist].filter(Boolean).join(" · ") || "♪";
  const nextIdx = curIdx + 1;
  const nextRaw = hasLines ? (lines[nextIdx]?.text ?? "").trim() : "";

  // 当前行在左槽还是右槽：由行号奇偶决定
  const curOnLeft = curIdx % 2 === 0;
  // 未在唱的那个槽位显示什么：下一句；没有下一句时留空（不显示元信息）
  const idleText = nextRaw;

  const leftText = curOnLeft ? curText : idleText;
  const rightText = curOnLeft ? idleText : curText;
  // 哪个槽位在扫色
  const activeSlot: "left" | "right" = curOnLeft ? "left" : "right";

  const pct = Math.max(0, Math.min(100, style.opacity)) / 100;
  const pal = lyricPalette(style.scheme, pct);
  // shadowText 仍留在配色表里（旧数据兼容），但界面不再使用它
  const { textColor, baseColor, mutedColor, bg, glow, divider, border, shadow, blur } = pal;

  /**
   * hover 时的"可见轮廓"。
   *
   * 用途：透明度调到很低 / 0 时，玻璃几乎不可见，用户找不到窗口边界，
   * 也就不知道该往哪里按下去拖动。鼠标移进来时给一圈明确轮廓即可。
   *
   * 颜色不跟随配色方案 —— 那会让低透明度方案（比如极光白的 0.22）几乎无效。
   * 统一用一层中性亮白 + 一层暗影，任何壁纸上都能看见。
   */
  const hoverOutline = "rgba(255,255,255,0.85)";
  const hoverHalo = "rgba(0,0,0,0.22)";
  const hoverDash = "rgba(255,255,255,0.55)";

  /**
   * 按住窗口任意非按钮位置 → 立即调用系统原生拖动 startDragging()（WM_NCLBUTTONDOWN，1:1 跟手）。
   *
   * 为什么不用 `data-tauri-drag-region`（2026-12-29 按 tauri-2.13.0/src/window/scripts/drag.js 源码定位）：
   *   1. 2.13 起裸属性只代表「仅点击该元素本身可拖」（attr='' 时要求 el === composedPath[0]），
   *      歌词字 span 上没标属性，点在字上直接返回 false —— 只有点到字缝/空白才能拖；
   *   2. 内置脚本要求 `e.detail === 1 || e.detail === 2`，同一位置快速连按第 3 次起直接被忽略。
   * 两者叠加正是「经常按住拖不动，要多次长按换位置才有几率可拖」的根因。
   *
   * 这里直接在根节点 onMouseDown 处理：不判 e.detail（连按第 N 次照拖）、只看左键、
   * 排除 button/[data-lyric-no-drag]；stopPropagation 阻止 document 上的内置脚本重复触发，
   * 同时避免桌面歌词窗被双击触发 internal_toggle_maximize 最大化。
   */
  const onDragMouseDown = (e: React.MouseEvent<HTMLDivElement>) => {
    wake();
    if (e.button !== 0) return;
    const target = e.target as HTMLElement | null;
    if (target?.closest("button, [data-lyric-no-drag]")) return;
    e.preventDefault();
    e.stopPropagation();
    void getCurrentWindow()
      .startDragging()
      .catch((err) => console.error("[lyrics] 原生拖动失败", err));
  };

  return (
    <div
      className="relative h-full w-full cursor-grab p-1.5"
      onMouseMove={wake}
      onMouseEnter={() => {
        window.clearTimeout(leaveTimer.current);
        setPointerInside(true);
        wake();
      }}
      onMouseLeave={() => {
        // 移开 4 秒后渐隐（与原来的控制按钮一致）。
        // 保存 timer 手柄，重新进入时要清掉，否则刚移回来又被旧定时器关掉。
        window.clearTimeout(leaveTimer.current);
        leaveTimer.current = window.setTimeout(() => setPointerInside(false), IDLE_MS);
      }}
      onMouseDown={onDragMouseDown}
    >
      <div
        className="lyric-glass relative flex h-full w-full flex-col items-center justify-center overflow-hidden rounded-[20px]"
        style={{
          background: bg,
          // 🔴 边框跟透明度走会有一个致命副作用：透明度调到 0 时整块玻璃消失，
          //    悬浮窗变成"完全看不见"——用户根本找不到窗口在哪，也没法拖。
          //    所以 hover 时强制给一圈可见轮廓，与 pct 无关。
          border: `1px solid ${pointerInside ? hoverOutline : border}`,
          boxShadow: pointerInside ? `${shadow}, 0 0 0 1px ${hoverHalo}` : shadow,
          backdropFilter: blur,
          WebkitBackdropFilter: blur,
          transition: "border-color 160ms ease, box-shadow 160ms ease",
          ["--lyric-divider" as string]: divider,
        }}
      >
        {/* hover 提示描边：贴在容器内侧的一圈虚线，明确指示可拖拽区域。
            虚线比实线更像"选中框"，不会被误认为玻璃本身的边。 */}
        {pointerInside && (
          <div
            className="pointer-events-none absolute inset-[3px] rounded-[16px]"
            style={{
              border: `1px dashed ${hoverDash}`,
              opacity: 0.9,
            }}
          />
        )}
        {/* 顶部高光条也跟透明度走：透明度 0 时整条消失，否则会留一条"没散干净的边" */}
        <div
          className="pointer-events-none absolute inset-x-0 top-0 h-[2px]"
          style={{
            background: `linear-gradient(90deg, transparent, ${glow}, transparent)`,
            opacity: pct * 0.75,
          }}
        />

        {/* 原顶部 28px 拖拽条已移除：现在整窗可拖，这条反而会盖住
            右上角按钮的点击区域。 */}

        <AnimatePresence>
          {pointerInside && (
            <motion.div
              initial={{ opacity: 0, y: -4 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: -4 }}
              transition={{ duration: 0.18 }}
              // 按钮区：阻止冒泡，确保点击停在按钮组内部
              className="absolute right-2 top-2 z-20 flex cursor-default items-center gap-1"
              data-lyric-no-drag
              data-tauri-drag-region="false"
              onPointerDown={(e) => e.stopPropagation()}
              onMouseDown={(e) => e.stopPropagation()}
            >
              {/* 字号调节（A- / A+）。
                  放在最左边、和透明度按钮同一组，避免每次都要跑去设置页。
                  缩放锚点见下方 windowSize 计算 —— 窗口以**右上角**为原点
                  缩放，所以按钮位置不会跟着跑，可以连点。 */}
              <GlyphBtn
                title="缩小字号"
                onClick={() => changeFontSize(-2)}
              >
                <span className="text-[9px] font-bold leading-none">A-</span>
              </GlyphBtn>
              <GlyphBtn
                title="放大字号"
                onClick={() => changeFontSize(2)}
              >
                <span className="text-[11px] font-bold leading-none">A+</span>
              </GlyphBtn>
              <GlyphBtn title="更透明" onClick={() => changeOpacity(-12)}>
                <Minus size={11} />
              </GlyphBtn>
              <GlyphBtn title="更不透明" onClick={() => changeOpacity(12)}>
                <Plus size={11} />
              </GlyphBtn>
              <GlyphBtn
                title="关闭"
                danger
                onClick={() => {
                  void getCurrentWindow().hide();
                  void emitTo("main", "lyrics-closed", {}).catch(() => {});
                }}
              >
                <X size={11} />
              </GlyphBtn>
            </motion.div>
          )}
        </AnimatePresence>

        {/* ---------- 两行交替 ----------
            左槽 / 右槽各一行，字号完全相同、上下排列，
            靠 alignment 区分：左槽靠左、右槽靠右。
            正在唱的那一行扫色，另一个槽位提前显示下一句。 */}
        <div className="flex w-full flex-col gap-2 px-7">
          {(["left", "right"] as const).map((slot) => {
            const text = slot === "left" ? leftText : rightText;
            const active = slot === activeSlot;
            const slotChars = [...text];
            return (
              <div
                key={slot}
                className="w-full"
                style={{ textAlign: slot === "left" ? "left" : "right" }}
              >
                <span
                  className="inline-block max-w-full truncate align-bottom tracking-tight"
                  style={{
                    fontSize: style.fontSize,
                    lineHeight: LINE_HEIGHT,
                    // 未在唱的那行更细更淡，但**字号不变**（要求字号一样）
                    fontWeight: active ? 700 : 600,
                    opacity: active ? 1 : 0.55,
                    // 🔴 这里**不加任何投影/发光**（用户明确要求去掉）。
                    //    原来有 `filter: drop-shadow(0 1px 2px ...)`，
                    //    在深色壁纸上像一圈灰雾，白底上更是把字边缘糊成一团。
                    //    彩色玻璃底本身已经提供了足够的衬托，去掉更干净。
                    //    ⚠️ 也不要在这里加 text-shadow / filter：
                    //    子元素是 background-clip:text 的渐变字，任何滤镜都会
                    //    破坏它的 var() 解析 → 整行扫色消失（踩过一次）。
                  }}
                >
                  {slotChars.length === 0 ? (
                    "\u00A0"
                  ) : active ? (
                    // 扫色只在正在唱的那一行生效。
                    //
                    // ⚠️ 每个字必须**固定行高 + 同一个渐变尺寸**：
                    // 之前只有 inline-block，字盒高度由各自字形墨迹决定（"年/也/国/脚"
                    // 比"是/中"高），而 background-clip:text 取的是**字盒背景**，
                    // 于是高矮不一的盒子露出一块块深浅色斑（截图里满屏"花色"）。
                    // 锁 lineHeight 让所有字盒等高、backgroundSize 一致，渐变就连续了。
                    slotChars.map((ch, ci) => (
                      <span
                        key={ci}
                        ref={(el) => {
                          if (el) charRefs.current[String(ci)] = el;
                          else delete charRefs.current[String(ci)];
                        }}
                        className="inline-block whitespace-pre"
                        style={{
                          // 与父级 lineHeight 一致 → 字盒等高，不会因字形高低错位
                          lineHeight: LINE_HEIGHT,
                          // **整行一个坐标系**：--p 是整行扫色进度（0~100%），
                          // --cs/--ce 是这个字在整行中的起止百分比。
                          // 背景按整行宽度铺（--w = 行宽 px），再用 backgroundPosition
                          // 把这个字对应的那一段挪进来 —— 于是字与字之间渐变连续，
                          // 不会出现"每个字都从 0% 重新扫一遍"的方块斑。
                          backgroundImage: `linear-gradient(90deg, ${textColor} 0%, ${textColor} var(--p,0%), ${baseColor} calc(var(--p,0%) + ${SOFT}%), ${baseColor} 100%)`,
                          backgroundSize: "var(--w, 100%) 100%",
                          // 位移量由 JS 直接算成像素（CSS 里"百分比 × 长度"是非法值，会被整条丢弃）
                          backgroundPositionX: "var(--bx, 0px)",
                          backgroundRepeat: "no-repeat",
                          WebkitBackgroundClip: "text",
                          backgroundClip: "text",
                          color: "transparent",
                        }}
                      >
                        {ch}
                      </span>
                    ))
                  ) : (
                    // 非活动行是纯文字，不拆字（省 DOM，也不会误吃 --p）
                    <span style={{ color: baseColor }}>{text}</span>
                  )}
                </span>
              </div>
            );
          })}
        </div>

        <div className="absolute bottom-2 right-3 flex items-center gap-1.5">
          {/* 拖拽标识：六个小圆点（3×2 的点阵，桌面软件里通用的 "grip" 符号）。
              只在 hover 时出现，和边界轮廓、控制按钮同一时机 ——
              平时不占视觉，鼠标一进来就告诉用户"这里可以拖"。
              pointer-events-none：它只是装饰，不能挡住下面的拖拽手势。 */}
          <div
            className="pointer-events-none flex items-center transition-opacity duration-200"
            style={{ opacity: pointerInside ? 0.75 : 0 }}
            title="按住任意位置可拖动"
          >
            <svg
              width="14"
              height="10"
              viewBox="0 0 14 10"
              fill="none"
              aria-hidden
              style={{ filter: pointerInside ? `drop-shadow(0 0 1px ${hoverHalo})` : undefined }}
            >
              {[0, 4, 8].map((cx) =>
                [0, 4].map((cy) => (
                  <circle
                    key={`${cx}-${cy}`}
                    cx={cx * 1.1 + 2.6}
                    cy={cy * 1.9 + 2.2}
                    r="1.15"
                    fill={mutedColor}
                  />
                ))
              )}
            </svg>
          </div>

          {/* 状态圆点：无论播放中还是「待播放」都固定红色 + 呼吸灯（透明度 + 缩放 +
              光晕，光晕走 `color` → keyframes 的 `currentColor`）。文字仍按状态显示
              DESKTOP LYRIC / 待播放。 */}
          <span
            className="h-1.5 w-1.5 rounded-full lyric-dot-breathe"
            style={{
              background: DOT_RED,
              color: DOT_RED_GLOW,
            }}
          />
          <span className="text-[9px] font-semibold tracking-[0.08em]" style={{ color: mutedColor }}>
            {playing ? "DESKTOP LYRIC" : "待播放"}
          </span>
        </div>
      </div>
    </div>
  );
}

function GlyphBtn({
  children,
  onClick,
  title,
  danger,
}: {
  children: React.ReactNode;
  onClick(): void;
  title: string;
  danger?: boolean;
}) {
  return (
    <button
      title={title}
      onClick={onClick}
      // 根节点在 mousedown 统一处理原生拖动并排除 button；这里双重保险同时阻止冒泡，
      // 确保按按钮（含快速连按）绝不触发窗口拖动。
      data-lyric-no-drag
      data-tauri-drag-region="false"
      onPointerDown={(e) => e.stopPropagation()}
      onMouseDown={(e) => e.stopPropagation()}
      className="flex h-6 w-6 items-center justify-center rounded-full transition-[background-color,box-shadow] duration-150"
      style={{
        // 🔴 必须是「黑底 + 白字 + 白圈」：
        //    原来的 `bg-white/25` 半透明白底 + 白字，
        //    在纯白壁纸上白底白字 → 完全看不见；
        //    在纯黑壁纸上又只是几个灰点，也不好找。
        //
        //    黑色实底不透明的 0.82：无论背后是白壁纸还是黑壁纸，
        //    按钮本身都是同一块深色，白字对比度恒定。
        //    外圈 1px 白色描边 + 1px 外扩阴影，负责"从背景里剥离出来"。
        background: danger ? "rgba(220,38,68,0.92)" : "rgba(18,20,34,0.82)",
        color: "#FFFFFF",
        border: "1px solid rgba(255,255,255,0.9)",
        boxShadow: "0 0 0 1px rgba(0,0,0,0.35), 0 2px 6px -2px rgba(0,0,0,0.5)",
        // 不用 backdrop-blur：独立窗口里它同样会创建合成层，
        // 而这里根本不需要背景模糊（底已经是实色了）。
      }}
      onMouseEnter={(e) => {
        e.currentTarget.style.background = danger
          ? "rgba(240,67,92,1)"
          : "rgba(40,44,68,0.95)";
      }}
      onMouseLeave={(e) => {
        e.currentTarget.style.background = danger
          ? "rgba(220,38,68,0.92)"
          : "rgba(18,20,34,0.82)";
      }}
    >
      {children}
    </button>
  );
}
