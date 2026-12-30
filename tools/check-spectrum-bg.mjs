/**
 * 主界面实时频谱卡片插画背景自检
 *   node tools/check-spectrum-bg.mjs
 *
 * 防回归点：
 *  1. 两张内置插画资源在 public/spectrum-bg/ 且非空；默认透明度 20、默认内置 1、默认开启。
 *  2. VisualizerCard 图层顺序：背景图与柔光罩在原有光晕之前（DOM 靠前 z-0），所有内容层 z-[1]
 *     在 canvas 与文字之上；背景层 pointer-events-none；section 带 isolate；
 *     关闭开关或透明度 0 时完全不渲染背景层（原版玻璃与光晕 100% 原样）。
 *  3. 柔光罩复用浅色白雾与 night 暗夜深色雾规则，保护文字与柱脚可读性。
 *  4. 运行时逻辑（esbuild 打包真实 spectrumBg.ts）：内置 1/2 与自定义解析、默认值、zustand store
 *     写 localStorage 与跨组件订阅同步（保证设置页改完主界面频谱卡片实时变）。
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
for (const rel of ["public/spectrum-bg/spectrum-bg-1.jpg", "public/spectrum-bg/spectrum-bg-2.jpg"]) {
  let size = 0;
  try { size = statSync(path.join(root, rel)).size; } catch { size = 0; }
  assert(existsSync(path.join(root, rel)) && size > 30 * 1024, `内置频谱背景图 ${rel} 存在且非空`);
}

const css = readFileSync(path.join(root, "src/styles/index.css"), "utf8");
assert(css.includes(".spectrum-bg-veil") && css.includes('[data-accent="night"] .spectrum-bg-veil'), "index.css 必须含 .spectrum-bg-veil 及 night 暗夜深色柔光覆写");

const vz = readFileSync(path.join(root, "src/components/Visualizer.tsx"), "utf8");
const bgBlockPos = vz.indexOf("{showBg && (");
const glowPos = vz.indexOf("A3 · 淡光晕背景");
const headerPos = vz.indexOf("实时频谱</p>");
assert(bgBlockPos > 0 && glowPos > bgBlockPos && headerPos > glowPos, "频谱背景层必须在原有两层淡光晕与频谱内容之前");
assert(vz.includes('data-spectrum-bg="1"') && vz.includes("pointer-events-none absolute inset-0 z-0") && vz.includes("object-cover object-center"), "背景图必须带 data-spectrum-bg 标记、object-cover object-center 与 pointer-events-none");
assert(vz.includes("const showBg = bgEnabled && bgOpacity > 0"), "关闭开关或透明度为 0 时必须完全不渲染频谱背景层");
assert(vz.includes("relative isolate flex"), "VisualizerCard section 必须 isolate 层叠上下文");
assert((vz.match(/relative z-\[1\]/g) || []).length >= 3, "头部/画布/底栏三个内容层必须带 relative z-[1] 保证压在背景上");
assert(!vz.includes("blur("), "频谱背景按定案不加额外 blur 模糊（保留水粉纸纹质感）");

const card = readFileSync(path.join(root, "src/components/SpectrumBgSetting.tsx"), "utf8");
assert(card.includes('type="range"') && card.includes('aria-label="频谱背景透明度"'), "设置卡片必须保留「频谱背景透明度」滑块");

const sd = readFileSync(path.join(root, "src/components/SettingsDialog.tsx"), "utf8");
assert(sd.includes("<SpectrumBgSetting />"), "SettingsDialog 外观页必须挂载 SpectrumBgSetting 卡片");

const specCardGuide = readFileSync(path.join(root, "src/components/SpectrumBgSetting.tsx"), "utf8");
assert(specCardGuide.includes("导入建议") && specCardGuide.includes("3:4"), "频谱背景卡片必须含 3:4 导入比例引导说明");

// ---------- 运行时测试 ----------
const outDir = mkdtempSync(path.join(tmpdir(), "aurora-spectrum-bg-"));
const memStore = new Map();
globalThis.localStorage = {
  getItem: (k) => (memStore.has(k) ? memStore.get(k) : null),
  setItem: (k, v) => memStore.set(String(k), String(v)),
  removeItem: (k) => memStore.delete(k),
};

try {
  await esbuild({
    entryPoints: [path.join(root, "src/lib/spectrumBg.ts")],
    bundle: true, format: "esm", platform: "node",
    outfile: path.join(outDir, "spectrumBg.mjs"),
    logLevel: "silent",
  });
  const mod = await import(pathToFileURL(path.join(outDir, "spectrumBg.mjs")).href);

  assert(mod.DEFAULT_SPECTRUM_BG_OPACITY === 20 && mod.normalizeSpectrumBgOpacity(undefined) === 20, "频谱背景默认透明度为 20（半透明柱脚可读性定案）");
  assert(mod.normalizeSpectrumBgOpacity(250) === 100 && mod.normalizeSpectrumBgOpacity(-5) === 0, "频谱透明度越界收敛到 0~100");
  assert(mod.DEFAULT_SPECTRUM_BG_PICK === 2 && mod.normalizeSpectrumBgPick(undefined) === 2 && mod.normalizeSpectrumBgPick(1) === 1 && mod.normalizeSpectrumBgPick(2) === 2 && mod.normalizeSpectrumBgPick(9) === 2, "内置编号校验：默认内置 2、显式 1 有效、非法值回落 2");
  assert(card.includes('settings.get("spectrumBuiltinBgPick", DEFAULT_SPECTRUM_BG_PICK)') && card.includes('settings.set("spectrumBuiltinBgPick", DEFAULT_SPECTRUM_BG_PICK)'), "卡片初始读取与「恢复默认」必须统一使用 DEFAULT_SPECTRUM_BG_PICK（默认内置 2）");
  assert(mod.resolveSpectrumBgSrc("", 1) === "/spectrum-bg/spectrum-bg-1.jpg" && mod.resolveSpectrumBgSrc("", 2) === "/spectrum-bg/spectrum-bg-2.jpg", "无自定义时按编号解析到内置 1（云海晨光）/ 内置 2（月亮纸飞机）路径");
  assert(mod.resolveSpectrumBgSrc("data:image/jpeg;base64,XX", 2).startsWith("data:image/"), "自定义图优先于内置图");

  let notified = 0;
  const unsub = mod.useSpectrumBgCustom.subscribe(() => { notified++; });
  mod.useSpectrumBgCustom.getState().setCustomSrc("data:image/jpeg;base64,CUSTOM1");
  assert(notified >= 1 && mod.useSpectrumBgCustom.getState().customSrc === "data:image/jpeg;base64,CUSTOM1" && memStore.get(mod.SPECTRUM_BG_CUSTOM_STORAGE_KEY) === "data:image/jpeg;base64,CUSTOM1", "setCustomSrc 同步更新 localStorage 并触发订阅（主界面频谱实时更新）");
  mod.useSpectrumBgCustom.getState().setCustomSrc("");
  assert(!memStore.has(mod.SPECTRUM_BG_CUSTOM_STORAGE_KEY) && mod.useSpectrumBgCustom.getState().customSrc === "", "清空自定义图时删除 localStorage key");
  unsub();

  const img = { style: {}, getAttribute() { return this._s || null; }, removeAttribute() { this._s = null; }, set src(v) { this._s = v; } };
  const veil = { style: {} };
  const rootStub = { querySelector: (s) => (s === ".spectrum-bg-thumb-img" ? img : veil) };
  mod.applySpectrumBgThumb(rootStub, { enabled: true, opacity: 20, src: "/spectrum-bg/spectrum-bg-1.jpg" });
  assert(Math.abs(Number(veil.style.opacity) - 0.8) < 1e-9 && img.style.display === "block", "缩略预览 20% 默认滑块对应柔光罩 opacity=0.8");
  mod.applySpectrumBgThumb(rootStub, { enabled: false, opacity: 20, src: "/spectrum-bg/spectrum-bg-1.jpg" });
  assert(img.style.display === "none" && veil.style.display === "none", "关闭开关时缩略预览背景隐藏");
} catch (e) {
  errors.push(`运行时异常: ${e?.stack ?? e}`);
  console.error(e);
} finally {
  delete globalThis.localStorage;
  try { rmSync(outDir, { recursive: true, force: true }); } catch {}
}

if (errors.length) {
  console.error(`\n❌ 频谱背景自检失败（${errors.length} 项）`);
  process.exit(1);
}
console.log("\n✅ 频谱背景自检全部通过");
