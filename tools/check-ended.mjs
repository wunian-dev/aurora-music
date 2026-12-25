/**
 * 自然播完（EOF）事件投递自检（无需测试框架）
 *   node tools/check-ended.mjs
 *
 * 用 esbuild 把真实的 src/lib/native.ts 打包出来，注入可控的 api 桩：
 * 模拟后端自然播完时的真实状态组合 —— playing=false 且 ended 标志待消费，
 * 验证前端 100ms 轮询一定会把 ended=true 投递给 onTick（自动切歌入口），
 * 且消费后不会重复投递、手动暂停（ended=false）不会误触发切歌。
 */
import { build as esbuild } from "esbuild";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const out = mkdtempSync(path.join(tmpdir(), "aurora-ended-"));

// 允许用环境变量指定 native.ts 源码覆盖（用于自测「旧 bug 写法一定会被本脚本抓出来」）
const overrideFile = process.env.AURORA_NATIVE_TS_OVERRIDE;
const nativePath = overrideFile || path.join(root, "src/lib/native.ts");

let endedFlag = true; // 后端待消费的 ended 原子标志
let endedCalls = 0;
let positionPlaying = false; // 自然 EOF 时后端 playing 已经是 false
const positionValue = 264168;

const mockApi = `
export const api = {
  nativePosition: async () => [${positionValue}, 264168, globalThis.__endedMock.playing],
  nativeEnded: async () => {
    globalThis.__endedMock.calls += 1;
    const v = globalThis.__endedMock.flag;
    globalThis.__endedMock.flag = false;
    return v;
  },
  nativeDiag: async () => ({ playing: false, frames_served: 1, errors: 0, alive: true, device: "mock", position_ms: ${positionValue} }),
  nativeLog: async () => {},
};
export type NativeStatus = Record<string, unknown>;
`;

const mockEvent = `export const listen = async () => () => {};`;

globalThis.window = {
  setInterval: globalThis.setInterval.bind(globalThis),
  clearInterval: globalThis.clearInterval.bind(globalThis),
  setTimeout: globalThis.setTimeout.bind(globalThis),
  clearTimeout: globalThis.clearTimeout.bind(globalThis),
};
globalThis.__endedMock = { flag: endedFlag, calls: 0, playing: positionPlaying };

const nativeAbs = nativePath.replace(/\\/g, "/");
const entryContents = `
import { native } from ${JSON.stringify(nativeAbs)};
export const ticks = [];
export const stop = () => native.dispose();
native.onTick((pos, dur, playing, ended) => ticks.push({ pos, dur, playing, ended }));
native.ensurePolling();
`;

await esbuild({
  stdin: { contents: entryContents, resolveDir: root, loader: "ts" },
  bundle: true,
  format: "esm",
  platform: "node",
  outfile: path.join(out, "test.mjs"),
  logLevel: "silent",
  plugins: [
    {
      name: "mock-tauri-api",
      setup(b) {
        b.onResolve({ filter: /^@tauri-apps\/api\/event$/ }, () => ({
          path: "event",
          namespace: "mock",
        }));
        b.onLoad({ filter: /^event$/, namespace: "mock" }, () => ({
          contents: mockEvent,
          loader: "ts",
        }));
        b.onResolve({ filter: /^@\/lib\/api$/ }, () => ({
          path: "api",
          namespace: "mock",
        }));
        b.onLoad({ filter: /^api$/, namespace: "mock" }, () => ({
          contents: mockApi,
          loader: "ts",
        }));
        // 隔离 @/lib/audio（其模块顶层会 new Audio()，Node 下无 DOM）
        b.onResolve({ filter: /^@\/lib\/audio$/ }, () => ({
          path: "audio",
          namespace: "mock",
        }));
        b.onLoad({ filter: /^audio$/, namespace: "mock" }, () => ({
          contents: "export const foldGains10 = (g) => g.slice(0, 6);",
          loader: "ts",
        }));
        b.onResolve({ filter: /^@\// }, (args) => ({
          path: path.join(root, "src", args.path.slice(2)) + (args.path.endsWith(".ts") ? "" : ".ts"),
        }));
      },
    },
  ],
});

try {
  const mod = await import(pathToFileURL(path.join(out, "test.mjs")).href);
  await new Promise((r) => setTimeout(r, 350));
  const ticks = mod.ticks;
  const endedTicks = ticks.filter((t) => t.ended === true);
  const checks = [
    {
      name: "后端 playing=false + ended 待消费时，onTick 必须收到 ended=true",
      ok: endedTicks.length === 1,
      detail: `ended 回调次数=${endedTicks.length}，nativeEnded 调用=${globalThis.__endedMock.calls}，总 tick=${ticks.length}`,
    },
    {
      name: "消费式语义：同一播完标志不会被重复投递触发二次切歌",
      ok: endedTicks.length <= 1,
      detail: `ended=true 次数=${endedTicks.length}`,
    },
  ];
  // 第二轮：手动暂停（playing=false 且无 ended 标志）不得误报播完
  globalThis.__endedMock.flag = false;
  globalThis.__endedMock.calls = 0;
  mod.ticks.length = 0;
  await new Promise((r) => setTimeout(r, 250));
  checks.push({
    name: "手动暂停（playing=false、ended=false）不误报播完",
    ok: mod.ticks.every((t) => !t.ended) && mod.ticks.length > 0,
    detail: `暂停窗口收到 tick=${mod.ticks.length}，其中 ended=true 的=${mod.ticks.filter((t) => t.ended).length}`,
  });

  let failed = 0;
  for (const c of checks) {
    console.log(`${c.ok ? "PASS" : "FAIL"}  ${c.name}  —  ${c.detail}`);
    if (!c.ok) failed++;
  }
  console.log(`${checks.length - failed}/${checks.length} passed`);
  if (failed > 0) process.exitCode = 1;
  mod.stop?.();
} finally {
  rmSync(out, { recursive: true, force: true });
}
process.exit(process.exitCode ?? 0);
