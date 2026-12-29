#!/usr/bin/env node
/**
 * 桌面歌词悬浮窗拖动自检（2026-12-29 新增）。
 *
 * 背景：tauri 2.13 的 data-tauri-drag-region 裸属性只认「直接点在带属性元素本身」，
 * 且内置脚本忽略 e.detail > 2，导致歌词字上点不动、连按失灵。
 * 现统一改为根节点 mousedown 直接调用 getCurrentWindow().startDragging()。
 */
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const raw = readFileSync(path.join(root, "src/LyricsWindow.tsx"), "utf8");

// 去掉注释再检查 JSX 属性，避免注释里的说明文字干扰正则
const code = raw
  .replace(/\/\*[\s\S]*?\*\//g, "")
  .split(/\r?\n/)
  .filter((l) => !l.trim().startsWith("//"))
  .join("\n");

const checks = [];
const check = (name, ok) => {
  checks.push({ name, ok });
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}`);
};

const attrRe = /data-tauri-drag-region(?:="([^"]*)")?/g;
const attrs = [...code.matchAll(attrRe)].map((m) => m[1] ?? "(bare)");
check(
  "LyricsWindow 不再使用 Tauri 2.13 语义会失灵的裸 data-tauri-drag-region（只允许 =\"false\"）",
  attrs.every((v) => v === "false")
);

const m = code.match(/const onDragMouseDown\s*=\s*\([^)]*\)\s*=>\s*\{([\s\S]*?)\n  \};/);
check("存在根节点 onDragMouseDown 拖拽处理函数", Boolean(m));
const body = m?.[1] ?? "";
check("拖拽使用 Tauri 原生 startDragging()", body.includes(".startDragging()"));
check("只过滤非左键（e.button !== 0），不受连按计数影响（不引用 e.detail）",
  body.includes("e.button !== 0") && !body.includes("e.detail"));
check("排除按钮与禁拖控件且阻止事件冒泡（避免与内置拖拽脚本/双击最大化重复触发）",
  body.includes('closest("button') && body.includes("stopPropagation()"));
check("拖拽不在 setTimeout 延迟后才触发（必须 mousedown 同步手势内发起）", !body.includes("setTimeout"));
check("根节点 onMouseDown 绑定到 onDragMouseDown", /onMouseDown=\{onDragMouseDown\}/.test(code));

const failed = checks.filter((c) => !c.ok).length;
console.log(failed === 0 ? "桌面歌词窗拖动自检全部通过" : `桌面歌词窗拖动自检失败 ${failed} 项`);
process.exit(failed ? 1 : 0);
