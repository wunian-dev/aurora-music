/**
 * 「预览开场」重播幕布（纯视觉预览，与首次启动逻辑隔离）
 * ---------------------------------------------------------------------------
 * 首次启动的 #boot 由 index.html 静态提供、App.tsx 绑定离场/主题音/自动跳转，
 * 生命周期结束后 #boot.remove() 即销毁，原先没有重播能力。
 *
 * 本模块用于设置页「预览开场」按钮：
 *   ① 复用 #boot 原始 DOM 快照 + 它的内联 <style> 文本（模块加载时缓存；若入口页
 *      本身没有 #boot，如纯浏览器预览入口 preview.html，则从 /index.html 解析提取）。
 *      重新创建全新 DOM 节点与 <style> 插入文档 —— 所有 CSS animation 自动从 0s
 *      完整重播，不复制维护第二份 HTML/CSS。预览移除时连同本次注入的 <style> 一起清理。
 *   ② 绝不播放开场主题音、绝不调用 nativeStop、绝不动播放器 store ——
 *      用户在放歌时预览，音乐照常播放，只静音看画面。
 *   ③ 与首开不同，预览层自身 pointer-events:auto（仅预览克隆节点内联设置，
 *      index.html 里 #boot 的 pointer-events:none 保持不变）：挡住点击穿透，
 *      防止用户在预览时误点到背后的设置按钮/遮罩把设置关掉。
 *      点击预览任意处或「推门而入」只关掉预览并 stopPropagation，回到设置页。
 *   ④ Esc 走全局 escStack 栈顶：只关预览，不会把背后的设置弹窗一起关掉。
 *   ⑤ SettingsDialog 卸载时必须调用 stopBootPreview()，保证预览绝不残留。
 */

import { pushEscLayer } from "@/lib/escStack";
import { applyBootBgToElement, type BootBgVisualState } from "@/lib/bootBg";

interface BootTemplate {
  html: string;
  /** #boot 的动画/定位 CSS（在 index.html 的内联 <style> 里，不在 index.css 里） */
  css: string;
}

function extractFromDocument(doc: Document): BootTemplate | null {
  const boot = doc.getElementById("boot");
  if (!boot) return null;
  const styleEl = Array.from(doc.querySelectorAll("style")).find((s) => {
    const t = s.textContent ?? "";
    return t.includes("#boot") && t.includes("wordIn");
  });
  return { html: boot.outerHTML, css: styleEl?.textContent ?? "" };
}

/**
 * 首次启动的原始 #boot 快照。
 * 在模块求值阶段读取（模块脚本延迟到文档解析完毕后执行，早于 React 首次 render 与任何 effect），
 * 因此 DOM 里既没有运行时 is-waiting / leaving / 内联样式，内联 <style> 也已经被解析。
 */
let cachedTemplate: BootTemplate | null =
  typeof document !== "undefined" ? extractFromDocument(document) : null;

let activeCleanup: (() => void) | null = null;
/** 递增序号：防止 fetch 模板期间用户已关闭设置/再次点击，旧异步回来后误挂载 */
let openSeq = 0;

async function resolveBootTemplate(): Promise<BootTemplate> {
  if (cachedTemplate && cachedTemplate.css) return cachedTemplate;
  // 纯浏览器预览入口 preview.html 不带 #boot 及其内联 <style>（避免遮挡主界面截图），
  // 从 /index.html 解析补齐。正式桌面版 index.html 模块加载时已缓存，走不到这里。
  const res = await fetch("/index.html", { cache: "no-store" });
  if (!res.ok) throw new Error(`读取开场模板失败（HTTP ${res.status}）`);
  const doc = new DOMParser().parseFromString(await res.text(), "text/html");
  const tpl = extractFromDocument(doc);
  if (!tpl) throw new Error("未找到开场模板（#boot）");
  if (!cachedTemplate) cachedTemplate = tpl;
  else if (!cachedTemplate.css) cachedTemplate = { ...cachedTemplate, css: tpl.css };
  if (!cachedTemplate.css) throw new Error("未找到开场动画样式（<style>）");
  return cachedTemplate;
}

/**
 * 打开开场预览（若已有预览在播，先立即关掉旧的再开新的，绝不叠两层）。
 */
export async function startBootPreview(state: BootBgVisualState): Promise<void> {
  stopBootPreview();
  const seq = openSeq;
  const tpl = await resolveBootTemplate();
  if (seq !== openSeq) return; // 等待期间已被取消

  const tag = document.createElement("template");
  tag.innerHTML = tpl.html.trim();
  const el = tag.content.firstElementChild as HTMLElement | null;
  if (!el || el.id !== "boot") throw new Error("开场模板结构无效");

  // 清理快照上的运行时状态，确保纯初始态
  el.classList.remove("leaving");
  el.style.opacity = "";
  el.style.transform = "";
  el.style.pointerEvents = "auto"; // 仅预览层拦截点击，防误触背后设置页
  el.style.cursor = "pointer";

  const btn = el.querySelector<HTMLButtonElement>("#boot-enter");
  if (btn) {
    btn.disabled = false;
    btn.classList.remove("is-waiting");
  }

  applyBootBgToElement(el, state);

  // 本次预览专属的样式标签（规则与 index.html 内联 <style> 完全一致）。
  // 若文档原本已有同名规则，重复注入同样内容不会改变任何计算样式；移除时只删本标签。
  const styleTag = document.createElement("style");
  styleTag.setAttribute("data-boot-preview", "1");
  styleTag.textContent = tpl.css;

  let closed = false;
  let removeTimer = 0;
  let releaseEsc: () => void = () => {};

  function onClick(e: MouseEvent) {
    e.stopPropagation();
    cleanup(false);
  }

  const detachInteractive = () => {
    el.removeEventListener("click", onClick);
    releaseEsc();
  };

  /** immediate=true 立即移除（组件卸载/重开前清理）；false 走 0.7s 原样淡出后再清理样式 */
  const cleanup = (immediate: boolean) => {
    if (closed) return;
    closed = true;
    detachInteractive();
    if (activeCleanup === externalStop) activeCleanup = null;
    if (removeTimer) {
      window.clearTimeout(removeTimer);
      removeTimer = 0;
    }
    if (immediate) {
      el.remove();
      styleTag.remove();
      return;
    }
    el.classList.add("leaving");
    el.style.pointerEvents = "none";
    removeTimer = window.setTimeout(() => {
      removeTimer = 0;
      el.remove();
      styleTag.remove();
    }, 720);
  };

  const externalStop = () => cleanup(true);

  // 先注入样式再挂节点，确保挂载首帧所有 CSS 动画从 0s 起跑（不会闪一帧无样式 DOM）
  document.head.appendChild(styleTag);
  document.body.appendChild(el);
  el.addEventListener("click", onClick);
  releaseEsc = pushEscLayer(() => cleanup(false));
  activeCleanup = externalStop;
}

/** 立即关闭当前预览（无残留、幂等）。设置弹窗卸载时必须调用。 */
export function stopBootPreview(): void {
  openSeq++;
  if (activeCleanup) {
    const fn = activeCleanup;
    activeCleanup = null;
    fn();
  }
}
