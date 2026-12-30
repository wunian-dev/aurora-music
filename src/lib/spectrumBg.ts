/**
 * 主界面实时频谱卡片（VisualizerCard）自定义背景
 * ---------------------------------------------------------------------------
 * 逻辑与开场背景、歌词栏背景一致（2026-12-30）：
 *   ① 两张内置插画（内置 1「云海晨光」默认款、内置 2「月亮纸飞机」），显示时 object-fit:cover
 *      居中按窗口/卡片比例裁边、绝不拉伸；导入自定义图时不裁切（仅等比压缩到最长边 1200）。
 *   ② 图片垫在 canvas 频谱柱之下、玻璃底之上；原有极淡主题色光晕（opacity 0.07/0.05）保留在
 *      背景图之上，给图片带一点当前主题色调统一感。所有文字与按钮均在 z-[1] 不受影响。
 *   ③ 柔光罩与歌词栏共用 `.lyrics-bg-veil` 规则（浅色白雾、night 暗夜深色雾），滑块百分比 =
 *      图片视觉占比：图片 opacity 恒 1，柔光罩 opacity = 1 - p/100。
 *
 * 默认透明度定为 20%（歌词栏 25%、开场 30%）：频谱柱底部自身只有 40% 不透明度，背景占比
 * 低一点能让柱脚轮廓最干净、三种形态（柱状/波形/镜像）下画面都不杂乱；滑块 0~100% 用户随意调。
 *
 * 存储（主界面运行期渲染，settings 已 hydrate，无需首屏内联脚本）：
 *   - 开关 `spectrumBgEnabled`（默认 true）、透明度 `spectrumBgOpacity`（默认 20）、
 *     内置编号 `spectrumBuiltinBgPick`（默认 2）→ 存 settings.json（useSettings 实时响应）。
 *   - 自定义图 data URL → 存 localStorage（不进 settings.json 防膨胀），经 zustand store
 *     同步给主界面频谱卡片与设置页卡片，改动立即生效、无需刷新。
 */

import { create } from "zustand";

/** 内置 1（云海晨光）与内置 2（月亮纸飞机，默认款） */
export const BUILTIN_SPECTRUM_BG_SRCS = [
  "/spectrum-bg/spectrum-bg-1.jpg",
  "/spectrum-bg/spectrum-bg-2.jpg",
] as const;
export const BUILTIN_SPECTRUM_BG_COUNT = 2;
export const DEFAULT_SPECTRUM_BG_OPACITY = 20;
/** 默认内置编号：2（月亮纸飞机）—— 2026-12-30 用户拍板默认显示内置 2 */
export const DEFAULT_SPECTRUM_BG_PICK = 2;
export const SPECTRUM_BG_CUSTOM_STORAGE_KEY = "auroraSpectrumBgCustomSrc";

/** 频谱卡片最长边压缩上限（卡片宽 300~560px，1200px 足够 2x DPI 且水彩图仅 ~100KB） */
export const SPECTRUM_BG_MAX_EDGE = 1200;

export function normalizeSpectrumBgPick(v: unknown): number {
  return Number(v) === 1 ? 1 : DEFAULT_SPECTRUM_BG_PICK;
}

export function normalizeSpectrumBgOpacity(v: unknown): number {
  const n = Number(v);
  if (!Number.isFinite(n)) return DEFAULT_SPECTRUM_BG_OPACITY;
  return Math.min(100, Math.max(0, n));
}

export function builtinSpectrumBgSrc(n: number): string {
  return BUILTIN_SPECTRUM_BG_SRCS[normalizeSpectrumBgPick(n) - 1];
}

/** 当前实际图片地址：有自定义图优先用自定义，否则用当前选中的内置插画 */
export function resolveSpectrumBgSrc(customSrc: string, builtinPick: number): string {
  if (typeof customSrc === "string" && customSrc.startsWith("data:image/")) return customSrc;
  return builtinSpectrumBgSrc(builtinPick);
}

function readInitialCustomSrc(): string {
  try {
    const s = localStorage.getItem(SPECTRUM_BG_CUSTOM_STORAGE_KEY) ?? "";
    return s.startsWith("data:image/") ? s : "";
  } catch (e) {
    console.warn("[spectrumBg] 读取自定义背景缓存失败", e);
    return "";
  }
}

interface SpectrumBgCustomState {
  customSrc: string;
  /** 设置/清空自定义图（src 传 "" 清除）。localStorage 写入失败时抛错给调用方提示。 */
  setCustomSrc: (src: string) => void;
}

export const useSpectrumBgCustom = create<SpectrumBgCustomState>((set) => ({
  customSrc: readInitialCustomSrc(),
  setCustomSrc(src: string) {
    if (src) {
      localStorage.setItem(SPECTRUM_BG_CUSTOM_STORAGE_KEY, src);
    } else {
      localStorage.removeItem(SPECTRUM_BG_CUSTOM_STORAGE_KEY);
    }
    set({ customSrc: src });
  },
}));

/**
 * 应用背景到设置页缩略预览容器（`.spectrum-bg-thumb-img` + `.lyrics-bg-veil`）。
 * 主界面 VisualizerCard 直接声明式条件渲染，不走此函数。
 */
export function applySpectrumBgThumb(
  root: ParentNode,
  state: { enabled: boolean; opacity: number; src: string }
): void {
  const img = root.querySelector<HTMLImageElement>(".spectrum-bg-thumb-img");
  const veil = root.querySelector<HTMLElement>(".spectrum-bg-veil");
  if (!img || !veil) return;
  const pct = normalizeSpectrumBgOpacity(state.opacity);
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
