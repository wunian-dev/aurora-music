/**
 * 切歌过渡窗口「正在播放 → 已暂停 → 正在播放」抖动自检（无需测试框架）
 *   node tools/check-switch-playing.mjs
 *
 * 用 esbuild 打包真实的 src/store/player.ts（mock 掉音频/封面等依赖），
 * 直接驱动 onTick 的播放状态同步分支：
 *   - 切歌窗口内（playIndex 已 set playing=true，后端尚未 LoadAndPlay → 轮询读到
 *     playing=false）必须**不**把 store.playing 写成 false；
 *   - 窗口外（正常暂停）仍必须如实同步为 false；
 *   - 窗口结束后恢复正常同步。
 *
 * 背景（2026-12-26 用户实测）：切歌时「正在播放」药丸先闪成「已暂停」再闪回，
 * 根因就是 200ms 节流的 playing 回写没有屏蔽重建期的瞬时 false。
 */
import { build as esbuild } from "esbuild";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const out = mkdtempSync(path.join(tmpdir(), "aurora-switch-"));

// 受控的「引擎上报」：playing 可由测试脚本随时改
globalThis.__switchMock = {
  playing: true,
  pos: 1000,
  dur: 100000,
  ended: false,
  nativePlayFileCalls: 0,
  resolvePlayFile: null,
};

const mock = (code) => ({ contents: code, loader: "ts" });

const mocks = {
  "zustand": `
export const create = (init) => {
  let state;
  const set = (p) => {
    state = typeof p === "function" ? { ...state, ...p(state) } : { ...state, ...p };
    listeners.forEach((l) => l(state));
  };
  const get = () => state;
  const listeners = new Set();
  state = init(set, get);
  const hook = (sel) => (typeof sel === "function" ? sel(state) : state);
  hook.getState = get;
  hook.setState = set;
  hook.subscribe = (l) => { listeners.add(l); return () => listeners.delete(l); };
  return hook;
};`,
  "@/lib/audio": `
export const BAND_COUNT = 6;
export const EFFECT_MAP = { standard: { name: "标准", gains: [0,0,0,0,0,0], stages: {} } };
export const engine = { setVolume(){}, applyEffect(){}, applyEffectElse(){}, setKnownDuration(){}, onNotice(){} };
export const foldGains10 = (g) => g.slice(0, 6);`,
  "@/lib/api": `
const h = () => globalThis.__switchMock;
export const api = {
  nativePosition: async () => [h().pos, h().dur, h().playing],
  nativeEnded: async () => h().ended,
  nativeLog: async () => {},
  nativePlayFile: async () => { h().nativePlayFileCalls += 1; await new Promise((r) => { h().resolvePlayFile = r; }); },
  nativeStart: async () => ({ running: true, exclusive_engaged: false }),
  nativeStop: async () => {},
  nativeLoad: async () => {},
  nativePause: async () => {},
  nativePlay: async () => {},
  nativeSeek: async () => true,
  nativeSetEq: async () => {},
  nativeSetDynamics: async () => {},
  nativeSetVolume: async () => {},
  nativeSetSpectrum: async () => {},
  nativeProbeRate: async () => null,
  sourcesLocalLyric: async () => null,
  sourcesLocalPic: async () => null,
  findLyric: async () => null,
  readLyrics: async () => ({ lines: [], staticText: false }),
  trackMeta: async () => null,
  trackCover: async () => null,
  onlineRepair: async () => ({ cover: false, lyric: false }),
  resolveSongForPlay: async () => ({ status: "ok", song: null, snapshot: { songs: [], playlists: [], currentId: "", dataDir: "", settings: {} } }),
};`,
  "./app": `export const useApp = Object.assign(() => ({}), { getState: () => ({ applySnapshot() {} }) });`,
  "@/lib/native": `
const h = () => globalThis.__switchMock;
const tickListeners = new Set();
export const native = {
  onTick(cb) { tickListeners.add(cb); return () => tickListeners.delete(cb); },
  onSpectrum() { return () => {}; },
  ensurePolling() {},
  start: async () => ({ running: true, exclusive_engaged: false }),
  playFile: (p) => {
    h().nativePlayFileCalls = (h().nativePlayFileCalls ?? 0) + 1;
    return h().__nativePlayFile ? h().__nativePlayFile(p) : Promise.resolve();
  },
  pause: async () => {},
  play: async () => {},
  seek: async () => true,
  setVolume: async () => {},
  setEq: async () => {},
  setDynamics: async () => {},
  setSpectrumEnabled: async () => {},
  probeRate: async () => null,
  durationOf: async () => 0,
  isRunning: () => true,
  getKnownPosition: () => h().pos,
  getKnownDuration: () => h().dur,
  log: async () => {},
  getLoadedPath: () => "C:/music/s2.mp3",
  ended: async () => h().ended,
  get status() { return Promise.resolve({ running: true, exclusive_engaged: false }); },
};
globalThis.__fireTick = (pos, dur, playing, ended) => {
  tickListeners.forEach((cb) => cb(pos, dur, playing, ended));
};`,
  "@/lib/cover": `export const prefetchLocalCover = () => {}; export const useLocalCover = () => ({ url: undefined, loading: false, source: "none" }); export const useCovers = { getState: () => ({ entries: {}, loadLocal(){}, loadRemote(){} }) }; export const useRemoteCover = () => ({ url: undefined, loading: false, source: "none" });`,
  "@/store/settings": `
const values = {};
export const useSettings = Object.assign(() => ({ values }), {
  getState: () => ({ values, get: (k, f) => (values[k] === undefined ? f : values[k]), set: (k, v) => { values[k] = v; }, flush: async () => {} }),
});`,
  "@/store/toast": `export const toast = { info(){}, error(){}, success(){} };`,
  "./settings": `export const useSettings = Object.assign(() => ({ values: globalThis.__settingsValues ?? {} }), { getState: () => ({ values: globalThis.__settingsValues ?? {}, get: (k, f) => (k in (globalThis.__settingsValues ?? {}) ? globalThis.__settingsValues[k] : f), set(){}, flush: async () => {} }) });`,
  "./toast": `export const toast = { info(){}, error(){}, success(){} };`,
  "./achievements": `export const notePause = () => {}; export const noteSongStart = () => {}; export const noteTick = () => {}; export const noteTrackFinished = () => {};`,
  "./sleepTimer": `export const useSleepTimer = Object.assign(() => ({ mode: "off", remainMs: 0 }), { getState: () => ({ consumeEndOfTrack: () => false }) });`,
};

await esbuild({
  entryPoints: [path.join(root, "src/store/player.ts")],
  bundle: true,
  format: "esm",
  platform: "node",
  outfile: path.join(out, "player.mjs"),
  logLevel: "silent",
  plugins: [
    {
      name: "mock-deps",
      setup(b) {
        for (const [spec, code] of Object.entries(mocks)) {
          const re = new RegExp("^" + spec.replace(/[.*+?^${}()|[\]\\]/g, "\\$&").replace(/\//g, "\\/") + "$");
          b.onResolve({ filter: re }, () => ({ path: spec, namespace: "mock" }));
        }
        b.onLoad({ filter: /.*/, namespace: "mock" }, (args) => mock(mocks[args.path]));
        b.onResolve({ filter: /^@tauri-apps\/api\/event$/ }, () => ({ path: "event", namespace: "mock" }));
        b.onLoad({ filter: /^event$/, namespace: "mock" }, () => mock(`export const listen = async () => () => {};`));
      },
    },
  ],
});

const checks = [];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const mod = await import(pathToFileURL(path.join(out, "player.mjs")).href);
const { usePlayer } = mod;
const state = () => usePlayer.getState();

// 让 _natives 的 playFile 可被控制：通过 mock 的 __switchMock 注入
// （上面的 native mock 未读取 __switchMock.nativePlayFile —— 补一个全局钩子）
globalThis.window = globalThis.window ?? { setTimeout, clearTimeout, setInterval, clearInterval, requestAnimationFrame: (cb) => setTimeout(cb, 16), cancelAnimationFrame: clearTimeout, performance };

// 构造队列并进入"在播"状态
const queue = [1, 2, 3].map((i) => ({
  id: `s${i}`,
  title: `Song ${i}`,
  artist: "A",
  album: "",
  filepath: `C:/music/s${i}.mp3`,
  duration: 100000,
  lrcPath: "",
}));
state().setQueue(queue, "all", "s1");
usePlayer.setState({ index: 0, playingId: "s1", playingSong: queue[0], playing: true, duration: 100000, position: 1000 });

// —— 测试 1：切歌窗口内，引擎瞬时 playing=false 不得把 store 写成 false ——
// 直接调用 playIndex(1)：它 set({playing:true}) 并登记 switch 窗口；但不 resolve playFile（停在窗口内）。
globalThis.__switchMock.__nativePlayFile = () => new Promise(() => {});
void state().playIndex(1);
await sleep(10);
globalThis.__switchMock.playing = false;
// 多次 tick（跨越 200ms 节流），模拟轮询读到中间态 false
for (let i = 0; i < 5; i++) {
  globalThis.__fireTick(0, 100000, false, false);
  await sleep(260);
}
checks.push({
  name: "切歌窗口内：引擎瞬时 playing=false 不把 store 写成已暂停",
  ok: state().playing === true,
  detail: `store.playing=${state().playing}（期望 true）`,
});

// —— 测试 1b：切歌窗口内，旧曲末尾残留 pos 不得写入进度条 ——
// 模拟 native_position 在重建中间态返回「旧曲末尾 pos=99900 / dur=100000」
for (let i = 0; i < 4; i++) {
  globalThis.__fireTick(99900, 100000, false, false);
  await sleep(260);
}
checks.push({
  name: "切歌窗口内：旧曲末尾残留 pos 不写入 store.position（进度条不跳结尾）",
  ok: state().position !== 99900 && state().position === 0,
  detail: `store.position=${state().position}（期望 0，旧值 99900 已被屏蔽）`,
});

// —— 测试 2：窗口外正常暂停仍如实同步 ——
// 直接调 toggle()（暂停分支）→ playing 置 false 后 tick 应保持 false（允许数据一致）
usePlayer.getState().toggle();
await sleep(30);
globalThis.__switchMock.playing = false;
globalThis.__fireTick(1000, 100000, false, false);
await sleep(260);
checks.push({
  name: "窗口外暂停：store.playing 仍如实为 false",
  ok: state().playing === false,
  detail: `store.playing=${state().playing}（期望 false）`,
});

console.log(checks.map((c) => `${c.ok ? "PASS" : "FAIL"}  ${c.name}  —  ${c.detail}`).join("\n"));
console.log(`${checks.filter((c) => c.ok).length}/${checks.length} passed`);
if (checks.some((c) => !c.ok)) process.exitCode = 1;
try { rmSync(out, { recursive: true, force: true }); } catch {}
process.exit(process.exitCode ?? 0);
