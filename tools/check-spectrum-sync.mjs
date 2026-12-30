/**
 * 频谱开关（spectrum_on）前后端同步自检
 *   node tools/check-spectrum-sync.mjs
 *
 * 防回归根因（2026-12-30 实证）：「点击播放有声音但频谱不动（偶发）」。
 * 旧实现 native_set_spectrum 用 async + spawn_blocking 抢 engine Mutex，并发 IPC 无顺序保证；
 * 前端用乐观缓存 spectrumEnabledBackend，背靠背 true→false→true 一旦 false 在后端最后落锁，
 * 后端永久停在 false 不发 FFT 而前端以为 true，暂停/播放与 2s 轮询均不重发。
 *
 * 本脚本检查两层修复：
 *  ① Rust：native_set_spectrum 为同步 pub fn、函数体内无 spawn_blocking 与 engine().lock()，
 *     直接原子写全局 spectrum_on_nowait()；Engine::new 与全局共享同一 Arc。
 *  ② 前端真实 src/lib/native.ts（esbuild 打包）：
 *     - 单在途：同一时刻最多 1 条 nativeSetSpectrum 在途，StrictMode 连翻最终收敛正确；
 *     - 确认值缓存：IPC 成功前不把 confirmed 当已生效；
 *     - 失败自动重试：连续 2 次 reject 后无需外部状态翻转，800ms 重试自动恢复；
 *     - 5s 兜底校对：后端值被外部改动而前端缓存未变时，定时校对自动拉回一致。
 */
import { createRequire } from "node:module";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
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

// ---------- ① Rust 静态检查 ----------
const npRs = readFileSync(path.join(root, "src-tauri/src/native_playback.rs"), "utf8");
const modRs = readFileSync(path.join(root, "src-tauri/src/audio/mod.rs"), "utf8");

const fnMatch = npRs.match(/pub\s+async\s+fn\s+native_set_spectrum|pub\s+fn\s+native_set_spectrum\s*\(([^)]*)\)\s*->\s*Result<\(\),\s*String>\s*\{([\s\S]*?)\n\}/);
assert(!!fnMatch && !fnMatch[0].startsWith("pub async fn"), "native_set_spectrum 必须为同步 pub fn（非 async）");
if (fnMatch && fnMatch[2]) {
  assert(!fnMatch[2].includes("spawn_blocking") && !fnMatch[2].includes("engine().lock()"), "native_set_spectrum 不得使用 spawn_blocking 或抢 engine() 锁");
  assert(fnMatch[2].includes("spectrum_on_nowait()"), "native_set_spectrum 必须直接写全局无锁 spectrum_on_nowait()");
}
assert(modRs.includes("pub fn spectrum_on_nowait()") && modRs.includes("spectrum_on: spectrum_on_global()"), "Engine::new 必须与全局 spectrum_on_nowait 共享同一 Arc");

// ---------- ② 前端真实 native.ts 运行时测试 ----------
const outDir = mkdtempSync(path.join(tmpdir(), "aurora-spec-guard-"));

globalThis.__specTest = {
  backendOn: true,
  failNext: 0,
  delayMs: 8,
  inFlightCount: 0,
  maxConcurrent: 0,
  sentValues: [],
  reset() {
    this.failNext = 0;
    this.delayMs = 8;
    this.inFlightCount = 0;
    this.maxConcurrent = 0;
    this.sentValues = [];
  },
};

writeFileSync(path.join(outDir, "api-mock.mjs"), `
export const api = {
  nativeSetSpectrum: (enabled) => {
    const s = globalThis.__specTest;
    s.sentValues.push(enabled);
    s.inFlightCount++;
    s.maxConcurrent = Math.max(s.maxConcurrent, s.inFlightCount);
    return new Promise((resolve, reject) => {
      setTimeout(() => {
        s.inFlightCount--;
        if (s.failNext > 0) {
          s.failNext--;
          reject(new Error("mock IPC failure"));
          return;
        }
        s.backendOn = enabled;
        resolve(undefined);
      }, s.delayMs);
    });
  },
  nativePosition: async () => null,
  nativeEnded: async () => false,
  nativeDiag: async () => ({ playing: false, frames_served: 1, errors: 0, alive: true, position_ms: 0 }),
  nativeLog: async () => {},
  nativeLoad: async () => {}, nativePlay: async () => {}, nativePause: async () => {},
  nativeStop: async () => {}, nativeSeek: async () => {},
  nativeStart: async () => ({ running: true, exclusive_engaged: false }),
  nativeStatus: async () => ({}),
};
`);
writeFileSync(path.join(outDir, "audio-mock.mjs"), `export const foldGains10 = (g) => g;`);
writeFileSync(path.join(outDir, "event-mock.mjs"), `export const listen = async () => () => {};`);
writeFileSync(path.join(outDir, "window-mock.mjs"), `export const getCurrentWindow = () => ({ isMinimized: async () => false, onResized: async () => () => {} });`);

const intervals = new Set();
const timeouts = new Set();
globalThis.window = {
  addEventListener() {}, removeEventListener() {},
  setInterval(fn, ms) { const id = setInterval(fn, ms); intervals.add(id); return id; },
  clearInterval(id) { clearInterval(id); intervals.delete(id); },
  setTimeout(fn, ms) { const id = setTimeout(fn, ms); timeouts.add(id); return id; },
  clearTimeout(id) { clearTimeout(id); timeouts.delete(id); },
};
globalThis.document = {
  visibilityState: "visible", addEventListener() {}, removeEventListener() {},
  documentElement: { classList: { toggle() {} } },
};

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let native = null;

try {
  await esbuild({
    entryPoints: [path.join(root, "src/lib/native.ts")],
    bundle: true, format: "esm", platform: "node",
    plugins: [{
      name: "mocks",
      setup(b) {
        b.onResolve({ filter: /^@\/lib\/api$/ }, () => ({ path: path.join(outDir, "api-mock.mjs") }));
        b.onResolve({ filter: /^@\/lib\/audio$/ }, () => ({ path: path.join(outDir, "audio-mock.mjs") }));
        b.onResolve({ filter: /^@tauri-apps\/api\/event$/ }, () => ({ path: path.join(outDir, "event-mock.mjs") }));
        b.onResolve({ filter: /^@tauri-apps\/api\/window$/ }, () => ({ path: path.join(outDir, "window-mock.mjs") }));
      },
    }],
    outfile: path.join(outDir, "native.mjs"),
    logLevel: "silent",
  });

  ({ native } = await import(pathToFileURL(path.join(outDir, "native.mjs")).href));
  const s = globalThis.__specTest;

  // 场景 1：StrictMode 背靠背订阅-退订-订阅（期望最终开启），且全程单在途不并发
  s.reset();
  s.backendOn = false;
  native.spectrumConfirmedBackend = null; // 模拟冷启动未知
  const cb = () => {};
  const u1 = native.onSpectrum(cb);
  u1();
  let u2 = native.onSpectrum(cb);
  await sleep(120);
  assert(s.maxConcurrent === 1, `nativeSetSpectrum 全程单在途（实测最大并发=${s.maxConcurrent}）`);
  assert(s.backendOn === true && native.spectrumConfirmedBackend === true, "StrictMode true→false→true 后最终后端与前端确认值均为 true");

  // 场景 2：连续 2 次 IPC 失败 → 800ms 自动重试，无需外部状态翻转即可恢复
  s.reset();
  s.failNext = 2;
  u2(); // 退订 → 期望变为 false（当前后端是 true，需要同步一次 false）
  await sleep(150);
  assert(s.backendOn === true, "前两次失败期间后端尚未被改（确认失败已发生且未误标成功）");
  await sleep(1900); // 等 2 次 800ms 重试完成（约 1.62s）
  assert(s.backendOn === false && native.spectrumConfirmedBackend === false, "连续 2 次失败后 800ms 自动重试，无需切窗口已自动收敛到 false");
  u2 = native.onSpectrum(cb); // 重新订阅 → 期望变回 true
  await sleep(80);
  assert(s.backendOn === true, "重新订阅后恢复为 true");

  // 场景 3：外部因素把后端 spectrum_on 改为 false（前端缓存仍 true）→ 5s 兜底校对自愈
  s.reset();
  s.backendOn = false; // 模拟外部篡改后端状态
  const realDateNow = Date.now;
  Date.now = () => realDateNow() + 6000; // 模拟已过 6 秒
  try {
    await native.refreshWindowActive();
  } finally {
    Date.now = realDateNow;
  }
  await sleep(60);
  assert(s.backendOn === true, "外部失同步在 5s 兜底校对后自动拉回 true（无需窗口可见性翻转）");
  u2();
} catch (e) {
  const msg = `运行时测试异常：${e?.stack ?? e}`;
  errors.push(msg);
  console.error("FAIL  " + msg);
} finally {
  try { native?.dispose(); } catch {}
  for (const id of intervals) clearInterval(id);
  for (const id of timeouts) clearTimeout(id);
  try { rmSync(outDir, { recursive: true, force: true }); } catch {}
}

if (errors.length) {
  console.error(`\n❌ 频谱开关同步自检失败（${errors.length} 项）`);
  process.exit(1);
}
console.log("\n✅ 频谱开关同步自检全部通过（无锁同步后端 + 单在途确认值缓存 + 失败重试 + 兜底校对）");
