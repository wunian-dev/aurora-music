#!/usr/bin/env node
/**
 * 歌词面板特效与扫色契约自检（2026-12-30 更新）：
 * 1) 逐字入场特效已按用户要求彻底移除（组件、设置开关、CSS、互斥模块均不得残留）；
 * 2) 主面板扫色走 rAF + blendAnchor 平滑锚点 + smoothSweepSpans，不在 100ms onTick 里直接画字、
 *    也不再用能量包络 onset 切悬殊字时长（防「一顿一顿」回归）；
 * 3) 字色保持普通实心 color 插值，不回退 background-clip:text 透明字或 drop-shadow 滤镜；
 * 4) 长音涟漪为独立开关并受 fxRef.current.held 约束。
 */
import { readFileSync, existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const stripComments = (s) => s.replace(/\/\*[\s\S]*?\*\//g, "").replace(/^\s*\/\/.*$/gm, "");
const panelCode = stripComments(readFileSync(path.join(root, "src/components/LyricsPanel.tsx"), "utf8"));
const dialogCode = stripComments(readFileSync(path.join(root, "src/components/SettingsDialog.tsx"), "utf8"));
const cssSrc = readFileSync(path.join(root, "src/styles/index.css"), "utf8");

const checks = [
  ["互斥模块 lyricFx.ts 已删除", !existsSync(path.join(root, "src/lib/lyricFx.ts"))],
  ["LyricsPanel 不再引用逐字入场 / 互斥逻辑",
    !panelCode.includes("lyricFxEntrance") && !panelCode.includes("lyric-char-in") && !panelCode.includes("resolveMotionFx")],
  ["SettingsDialog 不再提供逐字入场开关",
    !dialogCode.includes("lyricFxEntrance") && !dialogCode.includes("逐字入场") && !dialogCode.includes("toggleMotionFx") && !dialogCode.includes("motionFx")],
  ["index.css 不再残留 lyric-char-in 动画", !cssSrc.includes("lyric-char-in")],
  ["SettingsDialog 长音涟漪为直接读写的独立开关",
    dialogCode.includes('settings.get<boolean>("lyricFxHeld", true)') && dialogCode.includes('settings.set("lyricFxHeld", v)') && dialogCode.includes('label="长音涟漪"')],
  ["LyricsPanel 长音涟漪开启时切换逐字渲染分支（rippleCharsRef，受 fx.held 控制）",
    /fx\.held\s*\?\s*\([\s\S]{0,320}<span ref=\{rippleCharsRef\}/.test(panelCode) && panelCode.includes("sweepOverlayRef")],
  ["LyricsPanel 使用 rAF 帧循环推进扫色（非 100ms onTick 直刷）",
    /const\s+frame\s*=\s*\(now:\s*number\)\s*=>/.test(panelCode) && panelCode.includes("raf = requestAnimationFrame(frame)")],
  ["onTick 只通过 blendAnchor 更新平滑锚点，不用 advanceAnchor 每 100ms 硬重置",
    panelCode.includes("blendAnchor(") && !panelCode.includes("advanceAnchor(")],
  ["均匀扫色保留且只在长音涟漪关闭时驱动（if (!heldOn) 分支内 uniformSweepRatio + clipPath）",
    /if\s*\(!heldOn\)\s*\{[\s\S]*?uniformSweepRatio\(elapsed,\s*lineDur\)/.test(panelCode)],
  ["长音涟漪与均匀扫色互斥：开启时走旧逐字抬升机制（spanRatio 上色 + translateY/scale/brightness），不画均匀扫色层",
    panelCode.includes("spanRatio(") && panelCode.includes("computeLiftRipplePlan(") &&
      panelCode.includes("fillLiftRippleIntensities(") && panelCode.includes("translateY(") &&
      panelCode.includes("scale(") && panelCode.includes("brightness(") &&
      !panelCode.includes("heldLetterTiming(")],
  ["暂停态画完最后一帧后 rAF 休眠（非永久空转）",
    panelCode.includes("if (anchor.playing) {\n        raf = requestAnimationFrame(frame)")],
  ["当前行用双层实心 color 文字 + 上层 clipPath 匀速裁切，不回退 background-clip 渐变字",
    panelCode.includes("sweepOverlayRef") && panelCode.includes("overlay.style.clipPath") && !panelCode.includes("WebkitBackgroundClip") && !panelCode.includes("backgroundClip") && !panelCode.includes("drop-shadow(")],
];

let failed = 0;
for (const [name, ok] of checks) {
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}`);
  if (!ok) failed++;
}
console.log(failed === 0 ? "歌词扫色与特效契约自检全部通过" : `歌词自检失败 ${failed} 项`);
process.exit(failed ? 1 : 0);
