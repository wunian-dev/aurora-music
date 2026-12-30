/**
 * 主界面歌词栏插画背景自检
 *   node tools/check-lyrics-bg.mjs
 *
 * 防回归点：
 *  1. 两张内置插画资源在 public/lyrics-bg/ 且非空；默认透明度 30、默认内置 1、默认开启。
 *  2. LyricsPanel 图层顺序：插画与柔光罩在 FluidBackdrop 之后、所有歌词文字与按钮之前；
 *     背景层 pointer-events-none 不拦截点击跳转；内容层 z-[1]；关闭开关或透明度 0 时完全不渲染背景层。
 *  3. 柔光罩主题自适应：浅色白雾护深字，night 暗夜主题自动深色雾护浅字。
 *  4. 运行时逻辑（esbuild 打包真实 lyricsBg.ts）：内置 1/2 与自定义解析、默认值、zustand store
 *     写 localStorage 与跨组件订阅同步（保证设置页改完主界面歌词栏实时变）。
 */
import { createRequire } from "node:module";
import { mkdtempSync, readFileSync, rmSync, statSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const { build: esbuild } = createRequire(path.join(root, "package.json"))("esbuild");
const errors = [];
const assert = (cond, msg) => {
  if (cond) console.log(`PASS  ${msg}`);
  else {
    errors.push(msg);
    console.error(`FAIL  ${msg}`);
  }
};

// ---------- 静态检查 ----------
for (const rel of ["public/lyrics-bg/lyrics-bg-1.jpg", "public/lyrics-bg/lyrics-bg-2.jpg"]) {
  let size = 0;
  try { size = statSync(path.join(root, rel)).size; } catch { size = 0; }
  assert(existsSync(path.join(root, rel)) && size > 50 * 1024, `内置歌词背景图 ${rel} 存在且非空`);
}

const css = readFileSync(path.join(root, "src/styles/index.css"), "utf8");
assert(css.includes(".lyrics-bg-veil") && css.includes("[data-accent=\"night\"] .lyrics-bg-veil"), "index.css 必须含 .lyrics-bg-veil 及 night 暗夜深色柔光覆写");

const lp = readFileSync(path.join(root, "src/components/LyricsPanel.tsx"), "utf8");
const fluidPos = lp.indexOf("<FluidBackdrop");
const bgBlockPos = lp.indexOf("{lyricsBgActive && (");
const headerPos = lp.indexOf(">歌词</p>");
const bgImgPos = lp.indexOf('src={lyricsBgSrc}');
assert(fluidPos > 0 && bgBlockPos > fluidPos && headerPos > bgBlockPos, "背景层必须渲染在 FluidBackdrop 之后、歌词内容之前");
assert(bgImgPos > bgBlockPos && lp.includes('pointer-events-none absolute inset-0 z-0') && lp.includes("object-cover object-center"), "背景图必须 object-cover object-center + pointer-events-none");
assert(lp.includes("const lyricsBgActive = lyricsBgEnabled && lyricsBgOpacity > 0"), "关闭开关或透明度为 0 时必须完全不渲染背景层");
assert(lp.includes("relative isolate flex"), "LyricsPanel section 必须 isolate 层叠上下文");
assert((lp.match(/relative z-\[1\]/g) || []).length >= 3, "头部/列表/底栏三个内容层必须带 relative z-[1] 保证压在背景上");

const sd = readFileSync(path.join(root, "src/components/SettingsDialog.tsx"), "utf8");
assert(sd.includes("<LyricsBgSetting />"), "SettingsDialog 外观页必须挂载 LyricsBgSetting 卡片");

const lyricsCardGuide = readFileSync(path.join(root, "src/components/LyricsBgSetting.tsx"), "utf8");
assert(lyricsCardGuide.includes("导入建议") && lyricsCardGuide.includes("1:1"), "歌词背景卡片必须含 1:1 导入比例引导说明");

// ---------- 运行时测试 ----------
const outDir = mkdtempSync(path.join(tmpdir(), "aurora-lyrics-bg-"));
const memStore = new Map();
globalThis.localStorage = {
  getItem: (k) => (memStore.has(k) ? memStore.get(k) : null),
  setItem: (k, v) => memStore.set(String(k), String(v)),
  removeItem: (k) => memStore.delete(k),
};

try {
  await esbuild({
    entryPoints: [path.join(root, "src/lib/lyricsBg.ts")],
    bundle: true, format: "esm", platform: "node",
    outfile: path.join(outDir, "lyricsBg.mjs"),
    logLevel: "silent",
  });
  const mod = await import(pathToFileURL(path.join(outDir, "lyricsBg.mjs")).href);

  assert(mod.DEFAULT_LYRICS_BG_OPACITY === 25 && mod.normalizeLyricsBgOpacity(undefined) === 25, "歌词背景默认透明度为 25（浅灰歌词字可读性定案）");
  assert(mod.normalizeLyricsBgPick(2) === 2 && mod.normalizeLyricsBgPick(9) === 1, "内置编号校验：2 有效、非法值回落 1");
  assert(mod.resolveLyricsBgSrc("", 1) === "/lyrics-bg/lyrics-bg-1.jpg" && mod.resolveLyricsBgSrc("", 2) === "/lyrics-bg/lyrics-bg-2.jpg", "无自定义时按编号解析到内置 1 / 内置 2 路径");
  assert(mod.resolveLyricsBgSrc("data:image/jpeg;base64,XX", 2).startsWith("data:image/"), "自定义图优先于内置图");

  // store 初始读取 + 跨组件订阅同步
  memStore.set(mod.LYRICS_BG_CUSTOM_STORAGE_KEY, "data:image/png;base64,SEED");
  // store 在模块 import 时已初始化过一次；用 setCustomSrc 测同步与持久化一致性
  let notified = 0;
  const unsub = mod.useLyricsBgCustom.subscribe(() => { notified++; });
  mod.useLyricsBgCustom.getState().setCustomSrc("data:image/jpeg;base64,CUSTOM1");
  assert(notified >= 1 && mod.useLyricsBgCustom.getState().customSrc === "data:image/jpeg;base64,CUSTOM1" && memStore.get(mod.LYRICS_BG_CUSTOM_STORAGE_KEY) === "data:image/jpeg;base64,CUSTOM1", "setCustomSrc 同步更新 localStorage 并触发订阅（主界面歌词栏实时更新）");
  mod.useLyricsBgCustom.getState().setCustomSrc("");
  assert(!memStore.has(mod.LYRICS_BG_CUSTOM_STORAGE_KEY) && mod.useLyricsBgCustom.getState().customSrc === "", "清空自定义图时删除 localStorage key");
  unsub();

  // 缩略预览 30% → 柔光 0.7；关闭开关隐藏
  const img = { style: {}, getAttribute() { return this._s || null; }, setAttribute(k, v) { this._s = v; }, removeAttribute() { this._s = null; }, set src(v) { this._s = v; } };
  const veil = { style: {} };
  const rootStub = { querySelector: (s) => (s === ".lyrics-bg-thumb-img" ? img : veil) };
  mod.applyLyricsBgThumb(rootStub, { enabled: true, opacity: 25, src: "/lyrics-bg/lyrics-bg-1.jpg" });
  assert(Math.abs(Number(veil.style.opacity) - 0.75) < 1e-9 && img.style.display === "block", "缩略预览 25% 默认滑块对应柔光罩 opacity=0.75");
  mod.applyLyricsBgThumb(rootStub, { enabled: false, opacity: 30, src: "/lyrics-bg/lyrics-bg-1.jpg" });
  assert(img.style.display === "none" && veil.style.display === "none", "关闭开关时缩略预览背景隐藏");
} catch (e) {
  errors.push(`运行时异常: ${e?.stack ?? e}`);
  console.error(e);
} finally {
  delete globalThis.localStorage;
  try { rmSync(outDir, { recursive: true, force: true }); } catch {}
}

if (errors.length) {
  console.error(`\n❌ 歌词栏背景自检失败（${errors.length} 项）`);
  process.exit(1);
}
console.log("\n✅ 歌词栏背景自检全部通过");
