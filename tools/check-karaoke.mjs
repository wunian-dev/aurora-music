/**
 * 卡拉OK扫色时间逻辑自检
 *   node tools/check-karaoke.mjs
 *
 * 验证：
 *  1. 字数均分：10 个字 / 5 秒 → 每个字 500ms
 *  2. 标点不占时间：一句里有逗号，扫色节奏不被拖慢
 *  3. spanRatio 在字内线性、两端夹紧
 *  4. 锚点外推：暂停时不漂移
 *  5. 只有收到新位置才重锚（暂停/变速不倒退）
 *  6. 长音判定与涟漪时序
 */
import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";
import path from "node:path";

const root = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const out = mkdtempSync(path.join(tmpdir(), "aurora-kw-"));
execFileSync(
  "npx",
  ["tsc", "src/lib/karaoke.ts", "--outDir", out, "--module", "esnext", "--target", "es2020", "--moduleResolution", "bundler"],
  { cwd: root, stdio: "inherit", shell: true }
);
const file = path.join(out, "karaoke.js");
if (!existsSync(file)) throw new Error("karaoke.js not produced");
const {
  splitChars, splitCharSpans, spanRatio, makeAnchor, estimatePosition, advanceAnchor,
  isHeldNote, heldStrength, heldLetterTiming,
} = await import("file://" + file.replace(/\\/g, "/"));

const results = [];
const check = (name, ok, detail) => results.push({ name, ok, detail });

// 1. 均分
const spans = splitCharSpans("一二三四五六七八九十", 5000);
check("10 字 / 5s → 每字 500ms",
  spans.length === 10 && Math.abs(spans[0].endMs - 500) < 0.01 && Math.abs(spans[9].endMs - 5000) < 0.01,
  `last end ${spans[9].endMs.toFixed(0)}`);

// 2. 标点
const punct = splitCharSpans("你好，世界", 4000);   // 5 个字符，4 个会唱
const sung = punct.filter((s) => s.endMs > s.startMs);
check("标点不占时间（4 个会唱的字各 1000ms）",
  sung.length === 4 && Math.abs(sung[0].endMs - 1000) < 0.01,
  `sung=${sung.length}, first end ${sung[0]?.endMs.toFixed(0)}`);

// 3. spanRatio
check("字内线性 + 两端夹紧",
  spanRatio({ startMs: 0, endMs: 1000 }, -50) === 0 &&
  spanRatio({ startMs: 0, endMs: 1000 }, 500) === 0.5 &&
  spanRatio({ startMs: 0, endMs: 1000 }, 9999) === 1,
  "ok");

// 4. 暂停不漂移
const a = makeAnchor(10_000, 0, 1, false);
check("暂停时外推不前进", estimatePosition(a, 5000) === 10_000, `${estimatePosition(a, 5000)}`);

// 5. 只有新位置才重锚
const playing = makeAnchor(10_000, 0, 1, true);
// 1 秒后：真实位置仍是 10_000（没收到事件），但已外推到 11_000
const paused = advanceAnchor(playing, 10_000, 1000, 1, false, false);
check("暂停时不退回旧位置（沿用外推值）",
  Math.abs(paused.positionMs - 11_000) < 1,
  `${paused.positionMs.toFixed(0)}（应为 11000，若为 10000 则扫色会倒退）`);
const fresh = advanceAnchor(playing, 10_400, 1000, 1, true, true);
check("收到新位置时以它为准", fresh.positionMs === 10_400, `${fresh.positionMs}`);

// 6. 长音（当前规则：≥1000ms、平均 ≥700ms/字、无字数上限、跳过元信息行）
check("1.4 秒两个字 = 长音（≥700ms/字）", isHeldNote("啊啊", 1400) === true, "true");
check("1 秒两个字 = 不够 700ms/字，不算长音", isHeldNote("啊啊", 1000) === false, "false");
check("1 秒七个字 = 正常速度，不算长音", isHeldNote("一二三四五六七", 1000) === false, "false");
check(
  "9 个字无字数上限：6.3s 算长音，5s 不算",
  isHeldNote("一二三四五六七八九", 6300) === true && isHeldNote("一二三四五六七八九", 5000) === false,
  "ok"
);
check("元信息行（作词：xxx）不算长音", isHeldNote("作词：某某", 8000) === false, "false");
check("长音强度 0.8s→0, 3.5s→1",
  heldStrength(800) === 0 && heldStrength(3500) === 1,
  `${heldStrength(800)} / ${heldStrength(3500)}`);

const t0 = heldLetterTiming(0, 4, 2000, 0, 1);
const t3 = heldLetterTiming(3, 4, 2000, 0, 1);
check("涟漪：后面的字延迟更大、时长更短",
  t3.delayMs > t0.delayMs && t3.durationMs < t0.durationMs,
  `delay ${t0.delayMs.toFixed(0)}→${t3.delayMs.toFixed(0)}, dur ${t0.durationMs.toFixed(0)}→${t3.durationMs.toFixed(0)}`);
check("长音涟漪所有字同时结束",
  Math.abs(t0.delayMs + t0.durationMs - (t3.delayMs + t3.durationMs)) < 1,
  `end ${(t0.delayMs + t0.durationMs).toFixed(0)} vs ${(t3.delayMs + t3.durationMs).toFixed(0)}`);

rmSync(out, { recursive: true, force: true });

let failed = 0;
for (const r of results) {
  if (!r.ok) failed++;
  console.log(`${r.ok ? "PASS" : "FAIL"}  ${r.name}  —  ${r.detail}`);
}
console.log(`\n${results.length - failed}/${results.length} passed`);
process.exit(failed ? 1 : 0);
