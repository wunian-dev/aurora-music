/**
 * rAF 单链守护（2026-12-29 教训入库）
 *
 * 背景：FluidBackdrop 的 draw 曾在顶部和节流分支各写一次 requestAnimationFrame(draw)。
 * 在 120Hz 屏上播放时（阈值 30ms），绝大多数帧走节流分支 → 每个回调派生 2 个新回调，
 * 按 2^n 指数翻倍，几秒内数百万 rAF 回调积压，渲染进程内存暴涨至 3.7GB+ 并彻底卡死主线程，
 * 连最小化都停不掉（句柄变量只存了最后一次 id，cancelAnimationFrame 无效）。
 *
 * 本脚本用花括号配对提取 Visualizer / FluidBackdrop 的 draw 函数体，强制要求：
 * 每个 draw 函数体内有且仅有 1 处 requestAnimationFrame( 调用点（结构上保证线性单链）。
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

function extractDrawBody(src, fileLabel, fnName) {
  // 兼容 "const draw = (now: number) => {" 等写法
  const m = src.match(new RegExp(`const\\s+${fnName}\\s*=\\s*\\([^)]*\\)\\s*=>\\s*\\{`));
  if (!m || m.index === undefined) {
    throw new Error(`${fileLabel}: 未找到 const ${fnName} = (...) => { ... } 定义`);
  }
  const openIdx = m.index + m[0].length - 1;
  let depth = 0;
  let inLineComment = false;
  let inBlockComment = false;
  let inStr = null;
  for (let i = openIdx; i < src.length; i++) {
    const ch = src[i];
    const next = src[i + 1];
    if (inLineComment) {
      if (ch === "\n") inLineComment = false;
      continue;
    }
    if (inBlockComment) {
      if (ch === "*" && next === "/") { inBlockComment = false; i++; }
      continue;
    }
    if (inStr) {
      if (ch === "\\") { i++; continue; }
      if (ch === inStr) inStr = null;
      continue;
    }
    if (ch === "/" && next === "/") { inLineComment = true; i++; continue; }
    if (ch === "/" && next === "*") { inBlockComment = true; i++; continue; }
    if (ch === "'" || ch === '"' || ch === "`") { inStr = ch; continue; }
    if (ch === "{") depth++;
    else if (ch === "}") {
      depth--;
      if (depth === 0) {
        return src
          .slice(openIdx + 1, i)
          .replace(/\/\*[\s\S]*?\*\//g, "")
          .replace(/\/\/.*$/gm, "");
      }
    }
  }
  throw new Error(`${fileLabel}: ${fnName} 函数体花括号未闭合`);
}

let failed = false;
const targets = [
  { rel: "src/components/Visualizer.tsx", fn: "draw" },
  { rel: "src/components/FluidBackdrop.tsx", fn: "draw" },
  { rel: "src/LyricsWindow.tsx", fn: "frame" },
  { rel: "src/components/LyricsPanel.tsx", fn: "frame" },
];
for (const { rel, fn } of targets) {
  const src = fs.readFileSync(path.join(root, rel), "utf8");
  const body = extractDrawBody(src, rel, fn);
  const calls = body.match(/requestAnimationFrame\s*\(/g) || [];
  if (calls.length !== 1) {
    failed = true;
    console.error(`FAIL ${rel}: ${fn} 内出现 ${calls.length} 处 requestAnimationFrame（必须为且仅为 1 处，防 rAF 指数翻倍）`);
  } else {
    console.log(`PASS ${rel}: ${fn} 内唯一 1 处 requestAnimationFrame 调度点`);
  }
}

if (failed) {
  process.exit(1);
}
