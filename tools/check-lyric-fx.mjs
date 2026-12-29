#!/usr/bin/env node
/**
 * 「逐字入场 ↔ 长音涟漪」互斥开关自检：
 * 1) 跑纯函数状态迁移（开 A 关 B、关一个不强开另一个、脏配置解析唯一生效）；
 * 2) 源码契约守护：LyricsPanel 与 SettingsDialog 都必须经过 resolveMotionFx / toggleMotionFx，
 *    且涟漪写入 transform 的内联分支受 held 开关约束，防止以后改代码把互斥绕开。
 */
import { readFileSync, mkdtempSync, rmSync } from "node:fs";
import path from "node:path";
import os from "node:os";
import { pathToFileURL } from "node:url";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const esbuild = require("esbuild");
const root = process.cwd();

const tmp = mkdtempSync(path.join(os.tmpdir(), "aurora-lyric-fx-"));
let failed = 0;
try {
  const outfile = path.join(tmp, "lyricFx.mjs");
  await esbuild.build({
    entryPoints: [path.join(root, "src/lib/lyricFx.ts")],
    bundle: true,
    format: "esm",
    platform: "node",
    outfile,
  });
  const { resolveMotionFx, toggleMotionFx } = await import(pathToFileURL(outfile).href);

  const checks = [
    [
      "打开逐字入场 → 长音涟漪自动关闭",
      JSON.stringify(toggleMotionFx("entrance", true, { entrance: false, held: true })) ===
        JSON.stringify({ lyricFxEntrance: true, lyricFxHeld: false }),
    ],
    [
      "打开长音涟漪 → 逐字入场自动关闭",
      JSON.stringify(toggleMotionFx("held", true, { entrance: true, held: false })) ===
        JSON.stringify({ lyricFxEntrance: false, lyricFxHeld: true }),
    ],
    [
      "关闭一个不会强行打开另一个（允许两个都关）",
      JSON.stringify(toggleMotionFx("held", false, { entrance: false, held: true })) ===
        JSON.stringify({ lyricFxEntrance: false, lyricFxHeld: false }) &&
        JSON.stringify(toggleMotionFx("entrance", false, { entrance: true, held: false })) ===
          JSON.stringify({ lyricFxEntrance: false, lyricFxHeld: false }),
    ],
    [
      "旧配置两者皆缺省 true → 解析后只开涟漪，开关显示与播放一致",
      resolveMotionFx(undefined, undefined).entrance === false &&
        resolveMotionFx(undefined, undefined).held === true,
    ],
    [
      "脏配置两者均 true → 确定性收敛到单一开启（涟漪优先），绝不双开",
      (() => {
        const r = resolveMotionFx(true, true);
        return r.entrance !== r.held && r.held === true;
      })(),
    ],
  ];

  for (const [name, ok] of checks) {
    console.log(`${ok ? "PASS" : "FAIL"}  ${name}`);
    if (!ok) failed++;
  }

  const panelSrc = readFileSync(path.join(root, "src/components/LyricsPanel.tsx"), "utf8");
  const dialogSrc = readFileSync(path.join(root, "src/components/SettingsDialog.tsx"), "utf8");
  const srcChecks = [
    ["LyricsPanel 通过 resolveMotionFx 读取互斥状态", panelSrc.includes("resolveMotionFx(")],
    ["LyricsPanel 计算涟漪 heldMap 受 fxRef.current.held 约束", /heldMap\s*=\s*fxRef\.current\.held\s*\n?\s*\?/.test(panelSrc)],
    ["SettingsDialog 通过 toggleMotionFx 写入互斥开关", dialogSrc.includes("toggleMotionFx(")],
    ["SettingsDialog 开关展示使用解析后的互斥状态而非裸存储值", !dialogSrc.includes('value: fxEntrance')],
    ["LyricsPanel 逐字扫色使用实心 color 插值，不回退到 background-clip:text 透明字（防边界色丝/滤镜脏斑）",
      !panelSrc.includes("WebkitBackgroundClip") && !panelSrc.includes("drop-shadow(")],
  ];
  for (const [name, ok] of srcChecks) {
    console.log(`${ok ? "PASS" : "FAIL"}  ${name}`);
    if (!ok) failed++;
  }
} finally {
  rmSync(tmp, { recursive: true, force: true });
}
console.log(failed === 0 ? "歌词动效互斥自检全部通过" : `歌词动效互斥自检失败 ${failed} 项`);
process.exit(failed ? 1 : 0);
