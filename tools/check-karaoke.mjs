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
  computeHeldRipplePlan, fillHeldRippleIntensities, heldRippleColor,
  uniformSweepRatio, blendAnchor,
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

// 7. uniformSweepRatio：整行严格匀速（像素位移与时间成严格正比）
const uVals = [0, 1000, 2000, 3000, 4000, 5000].map((t) => uniformSweepRatio(t, 4000));
check("uniformSweepRatio 严格线性匀速 + 两端夹紧",
  Math.abs(uVals[0] - 0) < 1e-9 && Math.abs(uVals[1] - 0.25) < 1e-9 &&
  Math.abs(uVals[2] - 0.5) < 1e-9 && Math.abs(uVals[3] - 0.75) < 1e-9 &&
  uVals[4] === 1 && uVals[5] === 1,
  JSON.stringify(uVals));

let uniformStep = true;
const step0 = uniformSweepRatio(16, 4000) - uniformSweepRatio(0, 4000);
for (let t = 16; t < 4000; t += 16) {
  if (Math.abs((uniformSweepRatio(t + 16, 4000) - uniformSweepRatio(t, 4000)) - step0) > 1e-9) uniformStep = false;
}
check("任意相邻 16ms 帧的扫色位移增量完全相等（恒定像素速度）", uniformStep, `step0=${step0}`);

// 8. blendAnchor：平滑吸收 ±35ms 轮询抖动，单帧步长比原始硬重置更平稳；暂停冻结、seek 硬重锚
const jitter = [0, 35, -28, 30, -32, 25, -30, 18, -22, 31, -26, 20, -18, 24, -29, 15, -12, 20, -15, 10];
let anchorS = makeAnchor(10000, 0, 1, true);
let prevEst = 10000;
let rawMaxStep = 0, blendMaxStep = 0, neverBack = true;
let prevRaw = 10000;
for (let i = 1; i <= 20; i++) {
  const nowMs = i * 100;
  const rawPos = 10000 + nowMs + jitter[i % jitter.length]; // 模拟 100ms 轮询 ±30ms 抖动
  anchorS = blendAnchor(anchorS, rawPos, nowMs, true, 220, 0.25);
  const est = estimatePosition(anchorS, nowMs);
  if (est < prevEst - 1e-6) neverBack = false;
  rawMaxStep = Math.max(rawMaxStep, Math.abs(rawPos - prevRaw));
  blendMaxStep = Math.max(blendMaxStep, Math.abs(est - prevEst));
  prevRaw = rawPos;
  prevEst = est;
}
check("blendAnchor 吸收轮询抖动：位置从不倒退且最大步长远小于硬重置",
  neverBack && blendMaxStep < rawMaxStep * 0.7,
  `rawMaxStep=${rawMaxStep.toFixed(1)}ms, blendMaxStep=${blendMaxStep.toFixed(1)}ms, neverBack=${neverBack}`);

const pz = blendAnchor(makeAnchor(12345, 0, 1, true), 12400, 100, false);
check("blendAnchor 暂停冻结不外推", estimatePosition(pz, 5000) === 12400);
const sk = blendAnchor(makeAnchor(10000, 0, 1, true), 20000, 100, true, 220, 0.25);
check("blendAnchor 偏差 >220ms（seek/切歌）立即硬对齐", estimatePosition(sk, 100) === 20000);

// 9. 逐字长音涟漪（2026-12-31 修复回归：不再整行平均过滤、不再 2*elapsed 前半段提前归零、不再是整行混白）
{
  // 9a. 「前 10 字正常唱 3s + 最后 1 字拖 2.5s」：整行平均 500ms/字 < 700 阈值，但末字是真实长音
  const text = "一二三四五六七八九十啊";
  const lineDur = 5500;
  const oneCharSpans = splitChars(text).map((_, i) => (i < 10 ? { startMs: i * 300, endMs: (i + 1) * 300 } : { startMs: 3000, endMs: 5500 }));
  const plan = computeHeldRipplePlan(text, oneCharSpans, lineDur, 700);
  check("逐字判定：整行平均被拉低时仍能识别出最后一个拖长字（旧整行平均判定漏检）",
    isHeldNote(text, lineDur, 700) === false && plan !== null && plan.items.length === 1 && plan.items[0].charIndex === 10,
    `isHeldNote=${isHeldNote(text, lineDur, 700)} items=${plan ? plan.items.map((x) => x.charIndex).join(",") : "null"}`);

  if (plan) {
    const out = new Float32Array(32);
    fillHeldRippleIntensities(plan, out, plan.items[0].centerMs);
    check("空间波纹：波峰落在长音字本身，强度向邻近字柔和衰减，远处字不受影响",
      out[10] > 0.8 && out[10] > out[9] && out[9] > out[8] && out[8] > 0 && out[0] === 0,
      `out[10]=${out[10].toFixed(2)} out[9]=${out[9].toFixed(2)} out[8]=${out[8].toFixed(2)} out[0]=${out[0]}`);
    const peakColor = heldRippleColor(out[10]);
    check("涟漪亮度肉眼可见（峰值混白 >50%，无波处 transparent 露出下层扫色）",
      peakColor.startsWith("color-mix(") && parseFloat(peakColor.match(/#ffffff ([\d.]+)%/)?.[1] ?? "0") > 50 && heldRippleColor(0) === "transparent",
      peakColor);

    // 时间包络：峰值中心归 1 峰，远离窗口归 0，波形不在后半段提前死寂
    fillHeldRippleIntensities(plan, out, 0);
    const before = out[10];
    fillHeldRippleIntensities(plan, out, lineDur + 5000);
    const after = out[10];
    check("时间包络：波前与波后归零（t 按 elapsed-startMs 正确计算，无双倍速提前归零）",
      before === 0 && after === 0,
      `before=${before} after=${after}`);
  }

  // 9b. 多字慢唱行：波峰沿左→右顺序推进，行中点（elapsed=lineDur/2）仍有活跃波纹
  const slowText = "风穿过山谷";
  const slowDur = 8000;
  const slowSpans = splitCharSpans(slowText, slowDur);
  const slowPlan = computeHeldRipplePlan(slowText, slowSpans, slowDur, 700);
  const buf = new Float32Array(16);
  const peakIdxAt = (t) => {
    fillHeldRippleIntensities(slowPlan, buf, t);
    let bi = -1, bv = 0.02;
    for (let i = 0; i < slowText.length; i++) if (buf[i] > bv) { bv = buf[i]; bi = i; }
    return bi;
  };
  const idx1 = peakIdxAt(1000), idxMid = peakIdxAt(4000), idxLate = peakIdxAt(7000);
  fillHeldRippleIntensities(slowPlan, buf, 4000);
  check("行进波纹：波峰从左向右依次推进，且行后半段（elapsed≥lineDur/2）依然可见（无 2*elapsed 压缩 bug）",
    slowPlan !== null && idx1 >= 0 && idxMid >= idx1 && idxLate >= idxMid && idxLate > idx1 && buf[2] > 0.4,
    `peak idx @1s/4s/7s = ${idx1}/${idxMid}/${idxLate}, mid out[2]=${buf[2].toFixed(2)}`);

  // 9c. 标点/元信息/未达阈值保护
  const pText = "啊，想你";
  const pSpans = splitCharSpans(pText, 6000);
  const pPlan = computeHeldRipplePlan(pText, pSpans, 6000, 700);
  const pOut = new Float32Array(8);
  fillHeldRippleIntensities(pPlan, pOut, 2000);
  check("标点不参与涟漪（charSungIndex=-1 且强度恒 0），元信息行与未达阈值行不生成计划",
    pPlan !== null && pPlan.charSungIndex[1] === -1 && pOut[1] === 0 &&
      computeHeldRipplePlan("作词：某某", splitCharSpans("作词：某某", 8000), 8000, 700) === null &&
      computeHeldRipplePlan("你好世界", splitCharSpans("你好世界", 3000), 3000, 1400) === null,
    `comma idx=${pPlan?.charSungIndex[1]} w=${pOut[1]}`);
}

rmSync(out, { recursive: true, force: true });

let failed = 0;
for (const r of results) {
  if (!r.ok) failed++;
  console.log(`${r.ok ? "PASS" : "FAIL"}  ${r.name}  —  ${r.detail}`);
}
console.log(`\n${results.length - failed}/${results.length} passed`);
process.exit(failed ? 1 : 0);
