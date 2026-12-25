/**
 * 启动页主题音（boot theme）
 * ---------------------------------------------------------------------------
 * 播放启动页的品牌音乐。音频来源有两层，**对用户完全无感**：
 *
 *   ① 自定义：用户在设置里导入的，存在 `%APPDATA%\...\boot-theme.<ext>`
 *   ② 内置：打包的三段，见 `BUILTIN_BOOT_SRCS`（public/boot/boot-theme-1~3.mp3）
 *
 * 🔴 用户拍板（2026-12-12）：**两条路径没有区别**，都从头播。
 *
 * ## 行为约定（用户拍板，别改）
 *
 *   ① **不循环**。播完就停，之后静默。
 *   ② **自动模式切页时淡出**（0.7s，与 `.leaving` 同步）。
 *   ③ **手动模式播完就停**，不主动淡出。
 *   ④ **音量 0 起播**，设置读到后再抬起 —— 见 App.tsx 的调用注释。
 *   ⑤ 🔴 2026-12-25 用户拍板：**不要淡入淡出效果**（曾加过起播淡入 + 结尾淡出，
 *      引发自动播放/同步问题，整体回退）。只有切页那一下的 0.7s 淡出保留（原来就有）。
 *
 * ## 为什么用 <audio> 而不是 AudioBufferSource
 * 启动页要尽早出声。`<audio>` 解析到文件头就开始播。
 *
 * 🔴 与主播放引擎（`lib/audio.ts` 的 `engine`）**完全独立**：
 *    不共用 AudioContext，避免被用户的 EQ / 混响 / 限幅预设染色。
 */

import { api, mediaUrl } from "./api";

/**
 * 内置主题音三段（放 public/boot/，Vite 原样拷进 dist/）。
 * 1 = 质感女·中文（默认）；2 = 质感女·英文；3 = 中国奥罗拉（原版）。
 */
export const BUILTIN_COUNT = 3;
export const BUILTIN_BOOT_SRCS = [
  "/boot/boot-theme-1.mp3",
  "/boot/boot-theme-2.mp3",
  "/boot/boot-theme-3.mp3",
] as const;
/** 默认内置段（质感女·中文） */
export const BUILTIN_BOOT_SRC = BUILTIN_BOOT_SRCS[0];

/**
 * 选中的内置段（1~3）。
 * 🔴 用 localStorage 而不是 settings：启动页起播早于 settings hydrate，
 *    必须同步读出才能一次装对源（见 App.tsx 的「只装一次源」注释）。
 */
const BUILTIN_PICK_KEY = "bootBuiltinPick";

export function normalizeBuiltinPick(v: unknown): number {
  const n = Number(v);
  return n === 1 || n === 2 || n === 3 ? n : 1;
}

export function getBuiltinPick(): number {
  // 旧的 1/2/3 编号含义已变（1、3 对调），按文件内容重新映射，避免老用户选错段。
  try {
    const raw = localStorage.getItem(BUILTIN_PICK_KEY);
    const n = Number(raw);
    if (raw !== null && n >= 1 && n <= 3) {
      const mapped = n === 1 ? 3 : n === 3 ? 1 : 2;
      if (!localStorage.getItem(BUILTIN_PICK_KEY + ":v2")) {
        localStorage.setItem(BUILTIN_PICK_KEY, String(mapped));
        localStorage.setItem(BUILTIN_PICK_KEY + ":v2", "1");
      }
      return normalizeBuiltinPick(localStorage.getItem(BUILTIN_PICK_KEY));
    }
    localStorage.setItem(BUILTIN_PICK_KEY + ":v2", "1");
    return 1;
  } catch {
    return 1;
  }
}

export function setBuiltinPick(n: number) {
  const v = normalizeBuiltinPick(n);
  try {
    localStorage.setItem(BUILTIN_PICK_KEY, String(v));
    localStorage.setItem(BUILTIN_PICK_KEY + ":v2", "1");
  } catch {
    /* 忽略 */
  }
}

export function builtinBootSrc(n: number): string {
  return BUILTIN_BOOT_SRCS[normalizeBuiltinPick(n) - 1];
}

/**
 * 解析该播哪个音频。
 *
 * 有自定义就转成 `media://` 协议地址（后端 `media_url`，支持 Range + CORS，
 * 和播放器主链路同一套，`<audio>` 能直接播任意本地路径）。
 * 没有就返回内置路径。
 *
 * 🔴 这里**必须容错**：查询失败（IPC 异常、后端未就绪）要回落到内置，
 *    而不是让整段开场音消失。开场音是锦上添花，不能因为一个查询失败就彻底静音。
 */
export async function resolveBootSoundSrc(): Promise<string> {
  // 一次 IPC 直接拿到最终地址（自定义 → media://，没有 → null）。
  // 失败时回退到两步查询；仍然失败才回落内置。
  try {
    const url = await api.bootSoundSrc();
    if (url) return url;
  } catch (e) {
    console.warn("[bootSound] 查询自定义音频地址失败，尝试分步查询", e);
    try {
      const path = await api.bootSoundPath();
      if (path) {
        const url = await mediaUrl(path);
        if (url) return url;
      }
    } catch (e2) {
      console.warn("[bootSound] 查询自定义音频失败，回落内置", e2);
    }
  }
  return builtinBootSrc(getBuiltinPick());
}

export interface BootSoundHandle {
  /** 平滑淡出并停止。duration 单位秒，默认 0.7（与幕布 leaving 的 0.7s 对齐） */
  stop: (duration?: number) => void;
  /** 立刻硬停（兜底/出错时用，正常路径不要用） */
  kill: () => void;
  /** 设置音量 0~1（用于"读到设置后再抬起来"） */
  setVolume: (v: number) => void;
  /**
   * 自然播完时回调（不含手动 stop / kill）。
   *
   * 用途：设置页的「试听」按钮要在音频**真的播完**时变回「试听」。
   * 可多次注册；音频已结束才注册的话**不会**被调用（那时该看自己的状态）。
   */
  onEnded: (cb: () => void) => void;
  /**
   * 首次装载音源（空 src 起播时用）。已经设置过 src 或已停止则忽略。
   * 若 `play()` 曾被自动播放策略拦截（未真正播过），这里再试一次。
   */
  setSrc: (src: string) => void;
}

/**
 * 播放主题音。
 *
 * @param src     已经解析好的音频地址（`/boot/boot-theme-N.mp3` 或 `media://` 地址），可为空串占位
 * @param volume  初始音量 0~1，默认 1
 */
export function playBootSound(src: string, volume = 1): BootSoundHandle {
  const el = document.createElement("audio");
  // 🔴 src 允许为空：启动时先建元素，查到最终地址后只装一次源（绝不出两次声）。
  let hasSrc = !!src;
  if (hasSrc) el.src = src;
  el.preload = "auto";
  el.loop = false; // 🔴 用户明确要求不循环
  // 🔴 初始音量必须在 play() 之前设好。设成 0 时元素是"开播但无声"，
  //    拿到设置后再抬起来 —— 即使设置读盘要 300ms 也不会先漏一串声音。
  el.volume = Math.max(0, Math.min(1, volume));
  el.style.display = "none";
  (document.getElementById("boot") ?? document.body).appendChild(el);

  // ---- Web Audio 淡出链（仅 stop 时按需创建） ----
  let ctx: AudioContext | null = null;
  let gain: GainNode | null = null;
  let source: MediaElementAudioSourceNode | null = null;
  let stopped = false;

  const cleanup = () => {
    try {
      el.pause();
      el.removeAttribute("src");
      el.load(); // 断掉解码器，释放内存
    } catch {
      /* 忽略 */
    }
    el.remove();
    try {
      source?.disconnect();
      gain?.disconnect();
    } catch {
      /* 忽略 */
    }
    void ctx?.close().catch(() => {});
    ctx = null;
    gain = null;
    source = null;
  };

  const setVolume = (v: number) => {
    const target = Math.max(0, Math.min(1, v));
    try {
      el.volume = target;
    } catch {
      /* 忽略 */
    }
  };

  /**
   * 平滑淡出。
   *
   * 🔴 为什么临时搭 Web Audio 图：`el.volume` 在 WebView2 上分档，
   *    直接降会"咔咔"跳档；GainNode + linearRamp 才是真平滑。
   *
   * 🔴 为什么失败必须回落到 el.volume：调用 `createMediaElementSource` 之后，
   *    元素的声音**只**走 Web Audio 图。若 AudioContext 被策略拦，
   *    声音会彻底消失 —— 比"淡出有台阶"糟糕得多。
   */
  const stop = (duration = 0.7) => {
    if (stopped) return;
    stopped = true;

    const fallbackFade = () => {
      const steps = 16;
      const stepMs = Math.max(16, (duration * 1000) / steps);
      const startVol = el.volume;
      let i = 0;
      const timer = window.setInterval(() => {
        i++;
        try {
          el.volume = Math.max(0, startVol * (1 - i / steps));
        } catch {
          /* 忽略 */
        }
        if (i >= steps) {
          window.clearInterval(timer);
          cleanup();
        }
      }, stepMs);
    };

    try {
      const Ctor: typeof AudioContext | undefined =
        window.AudioContext ??
        (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
      if (!Ctor) {
        fallbackFade();
        return;
      }
      ctx = new Ctor();
      const c = ctx;
      void (async () => {
        try {
          if (c.state === "suspended") await c.resume();
        } catch {
          // resume 被拦截则按当前时钟排淡出（cleanup 定时兜底）
        }
        if (ctx !== c || c.state === "closed") return;
        gain = c.createGain();
        gain.gain.setValueAtTime(el.volume, c.currentTime);
        gain.gain.linearRampToValueAtTime(0.0001, c.currentTime + duration);
        source = c.createMediaElementSource(el);
        source.connect(gain);
        gain.connect(c.destination);
        window.setTimeout(cleanup, duration * 1000 + 80);
      })();
    } catch (e) {
      console.warn("[bootSound] Web Audio 淡出不可用，回落原生音量", e);
      fallbackFade();
    }
  };

  const kill = () => {
    if (stopped) return;
    stopped = true;
    cleanup();
  };

  /** 自然播完的订阅者。手动 stop/kill **不**触发（那是用户主动行为）。 */
  const endedCallbacks = new Set<() => void>();
  const onEnded = (cb: () => void) => {
    endedCallbacks.add(cb);
  };

  let played = false;
  const startPlay = () => {
    // 🔴 不设 currentTime —— 内置和自定义都从头播（用户拍板）。
    void el.play().then(
      () => {
        played = true;
      },
      (e) => {
        // 最常见原因：WebView2 的自动播放策略。启动页不是用户手势触发，
        // 被拦是正常的 —— 只记日志，不弹提示（用户没做错什么）。
        console.warn("[bootSound] 自动播放被拦或解码失败，静默跳过", e);
      },
    );
  };

  const setSrc = (next: string) => {
    if (stopped || !next) return;
    if (hasSrc) {
      // 已装源：仅当上次播放被自动播放策略拦截（未真正播过）时才重试
      if (el.paused && el.currentTime === 0 && !el.ended && !played) startPlay();
      return;
    }
    hasSrc = true;
    try {
      el.src = next;
      el.load();
      startPlay();
    } catch (e) {
      console.warn("[bootSound] 设置音源失败", e);
    }
  };

  // ---- 起播 ----
  try {
    if (hasSrc) startPlay();

    el.addEventListener(
      "ended",
      () => {
        if (!stopped) {
          stopped = true;
          cleanup();
          // 通知订阅者（设置页的试听按钮据此复位）。
          // 先 cleanup 再回调：回调里可能会立刻再点一次播放，
          // 此时旧句柄必须已经释放干净，否则两路音频叠着响。
          endedCallbacks.forEach((cb) => {
            try {
              cb();
            } catch {
              /* 单个订阅者出错不影响其它 */
            }
          });
          endedCallbacks.clear();
        }
      },
      { once: true },
    );
  } catch (e) {
    console.warn("[bootSound] 播放失败", e);
  }

  return { stop, kill, setVolume, onEnded, setSrc };
}
