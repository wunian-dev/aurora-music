/**
 * 主界面歌词栏（LyricsPanel）自定义背景
 * ---------------------------------------------------------------------------
 * 逻辑与开场背景一致（2026-12-30）：
 *   ① 两张内置方形特写插画（内置 1 默认款、内置 2 迷失夏日），显示时 object-fit:cover
 *      居中按容器比例裁边、绝不拉伸；导入自定义图时不裁切（仅等比压缩到最长边 1280）。
 *   ② 图片在最底层（FluidBackdrop 之上、所有歌词文字与按钮之下），上盖柔光罩保护文字：
 *      浅色主题为白雾、night 暗夜主题为深色雾（CSS `.lyrics-bg-veil` 按主题自动切换）。
 *   ③ 滑块百分比 = 图片视觉占比：图片 opacity 恒 1，柔光罩 opacity = 1 - p/100。
 *
 * 存储（歌词栏在主界面运行期渲染，settings 早已 hydrate，无需像 #boot 那样首屏同步读脚本）：
 *   - 开关 `lyricsBgEnabled`（默认 true）、透明度 `lyricsBgOpacity`（默认 30）、
 *     内置编号 `lyricsBuiltinBgPick`（默认 1）→ 存 settings.json（useSettings 响应式实时生效）。
 *   - 自定义图 data URL → 存 localStorage（不进 settings.json 防止配置文件膨胀），
 *     通过下面的 zustand store 同步给主界面歌词栏与设置页卡片，改动立即生效、无需刷新。
 */

import { create } from "zustand";

/** 内置 1（默认款）与内置 2（迷失夏日） */
export const BUILTIN_LYRICS_BG_SRCS = [
  "/lyrics-bg/lyrics-bg-1.jpg",
  "/lyrics-bg/lyrics-bg-2.jpg",
] as const;
export const BUILTIN_LYRICS_BG_COUNT = 2;
/**
 * 歌词背景默认透明度：25%（滑块逻辑与开场一致，但歌词未唱行是浅灰 ink-3，
 * 默认 25% 让柔光占 75%、底色亮度贴近原玻璃白底，保证未唱歌词也清爽可读；用户可自行往上调）。
 */
export const DEFAULT_LYRICS_BG_OPACITY = 25;
export const LYRICS_BG_CUSTOM_STORAGE_KEY = "auroraLyricsBgCustomSrc";

/** 歌词栏最长边压缩上限（歌词栏宽度通常 <600px，1280 已足够 2x DPI 清晰且体积更小） */
export const LYRICS_BG_MAX_EDGE = 1280;

export function normalizeLyricsBgPick(v: unknown): number {
  return Number(v) === 2 ? 2 : 1;
}

export function normalizeLyricsBgOpacity(v: unknown): number {
  const n = Number(v);
  if (!Number.isFinite(n)) return DEFAULT_LYRICS_BG_OPACITY;
  return Math.min(100, Math.max(0, n));
}

export function builtinLyricsBgSrc(n: number): string {
  return BUILTIN_LYRICS_BG_SRCS[normalizeLyricsBgPick(n) - 1];
}

/** 当前实际图片地址：有自定义图优先用自定义，否则用当前选中的内置插画 */
export function resolveLyricsBgSrc(customSrc: string, builtinPick: number): string {
  if (typeof customSrc === "string" && customSrc.startsWith("data:image/")) return customSrc;
  return builtinLyricsBgSrc(builtinPick);
}

function readInitialCustomSrc(): string {
  try {
    const s = localStorage.getItem(LYRICS_BG_CUSTOM_STORAGE_KEY) ?? "";
    return s.startsWith("data:image/") ? s : "";
  } catch (e) {
    console.warn("[lyricsBg] 读取自定义背景缓存失败", e);
    return "";
  }
}

interface LyricsBgCustomState {
  customSrc: string;
  /** 设置/清空自定义图（src 传 "" 清除）。localStorage 写入失败时抛错给调用方提示。 */
  setCustomSrc: (src: string) => void;
}

export const useLyricsBgCustom = create<LyricsBgCustomState>((set) => ({
  customSrc: readInitialCustomSrc(),
  setCustomSrc(src: string) {
    if (src) {
      localStorage.setItem(LYRICS_BG_CUSTOM_STORAGE_KEY, src);
    } else {
      localStorage.removeItem(LYRICS_BG_CUSTOM_STORAGE_KEY);
    }
    set({ customSrc: src });
  },
}));

/**
 * 应用背景到任意带 `.lyrics-bg-thumb-img` 与 `.lyrics-bg-veil` 的预览容器（设置页缩略预览用）。
 * 主界面 LyricsPanel 直接声明式条件渲染，不走此函数。
 */
export function applyLyricsBgThumb(
  root: ParentNode,
  state: { enabled: boolean; opacity: number; src: string }
): void {
  const img = root.querySelector<HTMLImageElement>(".lyrics-bg-thumb-img");
  const veil = root.querySelector<HTMLElement>(".lyrics-bg-veil");
  if (!img || !veil) return;
  const pct = normalizeLyricsBgOpacity(state.opacity);
  const active = state.enabled && pct > 0 && !!state.src;
  img.style.display = active ? "block" : "none";
  veil.style.display = active ? "block" : "none";
  if (!active) {
    if (img.getAttribute("src")) img.removeAttribute("src");
    return;
  }
  if (img.getAttribute("src") !== state.src) img.src = state.src;
  veil.style.opacity = String(Math.max(0, Math.min(1, 1 - pct / 100)));
}
