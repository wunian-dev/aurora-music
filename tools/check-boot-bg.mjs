/**
 * 开场自定义背景自检（无需测试框架）
 *   node tools/check-boot-bg.mjs
 *
 * 防回归点：
 *  1. #boot 内 .boot-bg / .boot-bg-veil 位于 DOM 最前（所有原元素之前），且用负 z-index
 *     压在 #boot 浅紫底之上、static flex 文字项之下，绝不遮挡 AURORA 文字。
 *  2. 首屏内联脚本在 module 脚本前同步读 localStorage 两个 key（避免 IPC 晚到导致中途跳图）；
 *     localStorage 键名与 src/lib/bootBg.ts 完全一致。
 *  3. CSP 允许 img-src data: 与 script-src 'unsafe-inline'。
 *  4. 「预览开场」模块绝不碰主题音、nativeStop 或播放器 store（只静音跑画面）。
 *  5. 运行时行为：默认透明度 30；滑块 30% 对应柔光罩 opacity=0.7（图片恰好占 30%，不被二次稀释）；
 *     关闭开关 / 无图 / 透明度 0 时两层彻底 display:none，原版浅紫底 100% 露出。
 */
import { build as esbuild } from "esbuild";
import { readFileSync, mkdtempSync, rmSync, statSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const read = (rel) => readFileSync(path.join(root, rel), "utf8");

const errors = [];
const assert = (cond, msg) => {
  if (!cond) errors.push(msg);
};

// ---------- 1. index.html 结构与首屏同步脚本 ----------
const html = read("index.html");
const bootStart = html.indexOf('<div id="boot">');
assert(bootStart >= 0, "index.html 缺少 #boot");
const bgImgPos = html.indexOf('class="boot-bg"', bootStart);
const bgVeilPos = html.indexOf('class="boot-bg-veil"', bootStart);
const dustPos = html.indexOf('class="boot-dust"', bootStart);
assert(bgImgPos > bootStart && bgImgPos < dustPos, ".boot-bg 必须是 #boot 内的第一个元素（在 .boot-dust 之前）");
assert(bgVeilPos > bgImgPos && bgVeilPos < dustPos, ".boot-bg-veil 必须紧跟 .boot-bg、在所有原动画元素之前");
const bgHaloPos = html.indexOf('class="boot-bg-halo"', bootStart);
assert(bgHaloPos > bgVeilPos && bgHaloPos < dustPos, ".boot-bg-halo（底部提示柔光托底）必须排在 veil 之后、所有原动画元素之前");
assert(/\.boot-bg\s*\{[^}]*object-fit:\s*cover[^}]*object-position:\s*center center[^}]*z-index:\s*-2/s.test(html), ".boot-bg 必须 object-fit:cover + object-position:center center + z-index:-2（居中裁边不拉伸）");
assert(/\.boot-bg-veil\s*\{[^}]*z-index:\s*-1/s.test(html), ".boot-bg-veil 必须 z-index:-1（在图片之上、所有文字元素之下）");

const metaKeyPos = html.indexOf('localStorage.getItem("auroraBootBgMeta")');
const srcKeyPos = html.indexOf('localStorage.getItem("auroraBootBgSrc")');
const moduleScriptPos = html.indexOf('src="/src/main.tsx"');
assert(metaKeyPos > 0 && srcKeyPos > 0 && moduleScriptPos > 0 && metaKeyPos < moduleScriptPos, "首屏内联脚本必须在 /src/main.tsx 之前同步读取 auroraBootBgMeta 与 auroraBootBgSrc");
assert(html.includes('"/boot/boot-bg-2.jpg"') && html.includes('"/boot/boot-bg-1.jpg"'), "首屏内联脚本必须包含内置 1（boot-bg-1.jpg）与内置 2（boot-bg-2.jpg）并按 bootBuiltinBgPick 选择");
assert(html.includes('localStorage.getItem("bootBuiltinBgPick")'), "首屏内联脚本必须同步读取内置背景编号 bootBuiltinBgPick");
assert(html.includes("bgVeil.style.opacity = String(1 - bgOp)"), "首屏内联脚本的柔光罩 opacity 必须设为 1 - 图片透明度");

// 两张内置图资源必须存在且非空，旧日期版单张图不得残留（防误打包）
for (const rel of ["public/boot/boot-bg-1.jpg", "public/boot/boot-bg-2.jpg"]) {
  let size = 0;
  try { size = statSync(path.join(root, rel)).size; } catch { size = 0; }
  assert(size > 50 * 1024, `内置背景图 ${rel} 必须存在且非空`);
}
assert(!existsSync(path.join(root, "public/boot/boot-bg-default.jpg")), "旧的日期不符 boot-bg-default.jpg 必须已从 public 移除");

// ---------- 2. CSP 允许 data: 图片与内联同步脚本 ----------
const tauriConf = JSON.parse(read("src-tauri/tauri.conf.json"));
const csp = tauriConf.app?.security?.csp ?? "";
const imgSrc = csp.split(";").map((s) => s.trim()).find((s) => s.startsWith("img-src ")) ?? "";
const scriptSrc = csp.split(";").map((s) => s.trim()).find((s) => s.startsWith("script-src ")) ?? "";
assert(imgSrc.includes("data:"), "CSP img-src 必须允许 data: 才能加载背景图 data URL");
assert(scriptSrc.includes("'unsafe-inline'"), "CSP script-src 必须允许 'unsafe-inline' 才能跑首屏同步背景脚本");

// ---------- 3. 预览模块纯净性（不得碰音频与播放器状态；先剥注释防说明文字误伤） ----------
const previewTsRaw = read("src/lib/bootPreview.ts");
const previewCode = previewTsRaw.replace(/\/\*[\s\S]*?\*\//g, "").replace(/\/\/.*$/gm, "");
for (const forbidden of ["playBootSound", "nativeStop", "usePlayer", "@/lib/native", "@/lib/audio", "bootSound"]) {
  assert(!previewCode.includes(forbidden), `bootPreview.ts 代码不得引用 ${forbidden}（预览必须静音且不干扰正在播放的歌曲）`);
}
assert(previewCode.includes("pushEscLayer"), "bootPreview.ts 必须接入 escStack 栈顶（Esc 只关预览不关设置页）");
assert(previewCode.includes('el.style.pointerEvents = "auto"'), "预览克隆节点必须拦截点击，防穿透误触背后设置页");

// ---------- 4. 设置卡片双写同步 ----------
const cardTs = read("src/components/BootBgSetting.tsx");
assert(cardTs.includes('settings.set("bootBgEnabled"'), "设置页开关必须写 settings.set(bootBgEnabled)");
assert(cardTs.includes('settings.set("bootBgOpacity"'), "设置页滑块必须写 settings.set(bootBgOpacity)");
assert(cardTs.includes('type="range"') && cardTs.includes('aria-label="背景图片透明度"'), "背景图片透明度滑块为用户拍板正式保留项（默认 30%），不得删除");
assert(cardTs.includes("writeBootBgMeta("), "设置页开关与滑块必须同步 writeBootBgMeta 供首屏脚本读取");
assert(cardTs.includes("stopBootPreview()"), "设置卡片卸载时必须 stopBootPreview 清理预览幕布");

const bootCardGuide = read("src/components/BootBgSetting.tsx");
assert(bootCardGuide.includes("导入建议") && bootCardGuide.includes("16:9"), "开场背景卡片必须含 16:9 导入比例引导说明");

// ---------- 5. 运行时行为测试（esbuild 打包真实 bootBg.ts） ----------
const outDir = mkdtempSync(path.join(tmpdir(), "aurora-boot-bg-"));
try {
  await esbuild({
    entryPoints: [path.join(root, "src/lib/bootBg.ts")],
    bundle: true,
    format: "esm",
    platform: "node",
    outfile: path.join(outDir, "bootBg.mjs"),
    logLevel: "silent",
  });

  const store = new Map();
  globalThis.localStorage = {
    getItem: (k) => (store.has(k) ? store.get(k) : null),
    setItem: (k, v) => store.set(String(k), String(v)),
    removeItem: (k) => store.delete(k),
  };

  const mod = await import(pathToFileURL(path.join(outDir, "bootBg.mjs")).href);

  assert(mod.DEFAULT_BOOT_BG_OPACITY === 30, "默认透明度应为 30");
  assert(mod.normalizeBootBgOpacity(-5) === 0 && mod.normalizeBootBgOpacity(120) === 100, "透明度必须夹在 0~100");
  assert(mod.normalizeBootBgOpacity(undefined) === 30, "非法透明度应回落默认 30");

  const dMeta = mod.readBootBgMeta();
  assert(dMeta.enabled === true && dMeta.opacity === 30, "内置默认图策略下默认 meta 应为 enabled=true, opacity=30");
  assert(mod.getBuiltinBgPick() === 1 && mod.resolveBootBgSrc("") === "/boot/boot-bg-1.jpg", "默认内置编号应为 1，空 src 解析到内置 1 /boot/boot-bg-1.jpg");
  mod.setBuiltinBgPick(2);
  assert(mod.getBuiltinBgPick() === 2 && mod.resolveBootBgSrc("") === "/boot/boot-bg-2.jpg", "选内置 2 后空 src 解析到 /boot/boot-bg-2.jpg");
  assert(mod.resolveBootBgSrc("/boot/boot-bg-2.jpg") === "/boot/boot-bg-2.jpg", "显式传内置 2 路径时直接返回内置 2");
  assert(mod.resolveBootBgSrc("data:image/jpeg;base64,BBBB").startsWith("data:image/"), "自定义 src 必须优先于内置默认图");
  mod.setBuiltinBgPick(1);
  mod.writeBootBgMeta({ enabled: false, opacity: 42 });
  const meta2 = mod.readBootBgMeta();
  assert(meta2.enabled === false && meta2.opacity === 42, "writeBootBgMeta 写入后读取不一致");
  // 校验内联脚本实际读取的 key 名与模块常量一致
  assert(store.has("auroraBootBgMeta"), "BOOT_BG_META_KEY 必须与 index.html 内联脚本一致（auroraBootBgMeta）");

  const makeEl = () => {
    const attrs = new Map();
    return {
      style: { display: "", opacity: "" },
      setAttribute(k, v) { attrs.set(k, String(v)); },
      getAttribute(k) { return attrs.has(k) ? attrs.get(k) : null; },
      removeAttribute(k) { attrs.delete(k); },
      set src(v) { this.setAttribute("src", v); },
      get src() { return this.getAttribute("src") || ""; },
    };
  };
  const rootStub = (() => {
    const img = makeEl();
    const veil = makeEl();
    return {
      img,
      veil,
      querySelector(sel) {
        if (sel === ".boot-bg") return img;
        if (sel === ".boot-bg-veil") return veil;
        return null;
      },
    };
  })();

  const fakeSrc = "data:image/jpeg;base64,AAAA";
  mod.writeBootBgSrc(fakeSrc);
  assert(mod.readBootBgSrc() === fakeSrc, "writeBootBgSrc / readBootBgSrc 往返不一致");
  assert(mod.readBootBgSrc().startsWith("data:image/"), "合法图片 data URL 必须可读回");

  mod.applyBootBgToElement(rootStub, { enabled: true, opacity: 30, src: fakeSrc });
  assert(rootStub.img.style.display === "block" && rootStub.veil.style.display === "block", "开启且有图时背景与柔光罩应显示");
  assert(Math.abs(Number(rootStub.veil.style.opacity) - 0.7) < 1e-9, "滑块 30% 时柔光罩 opacity 必须恰为 0.7（图片占 30%）");
  assert(rootStub.img.getAttribute("src") === fakeSrc, "显示时 img.src 必须设置为图片 data URL");

  mod.applyBootBgToElement(rootStub, { enabled: false, opacity: 30, src: fakeSrc });
  assert(rootStub.img.style.display === "none" && rootStub.veil.style.display === "none", "关闭显示开关时两层必须隐藏");

  mod.applyBootBgToElement(rootStub, { enabled: true, opacity: 0, src: fakeSrc });
  assert(rootStub.img.style.display === "none" && rootStub.veil.style.display === "none", "透明度 0% 时两层必须隐藏（露出纯原版底色）");

  mod.applyBootBgToElement(rootStub, { enabled: true, opacity: 50, src: "" });
  assert(rootStub.img.style.display === "block" && rootStub.img.getAttribute("src") === "/boot/boot-bg-1.jpg", "src 为空且开关开启时应显示内置 1 默认图");
} finally {
  delete globalThis.localStorage;
  rmSync(outDir, { recursive: true, force: true });
}

if (errors.length) {
  console.error("❌ 开场背景检查失败：");
  for (const e of errors) console.error("   - " + e);
  process.exit(1);
}
console.log("✅ 开场背景自检通过（层级/首屏同步/CSP/预览静音/柔光配比运行时断言全部通过）");
