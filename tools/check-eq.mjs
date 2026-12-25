/**
 * 6 段 EQ 响度平衡增益与级联系数自检（无需测试框架）
 *   node tools/check-eq.mjs
 *
 * 先用 tsc 把 src/lib/eq.ts 编译到临时目录，再跑断言 —— 避免在脚本里
 * 手写正则剥 TypeScript 语法（那样既脆弱又容易骗自己）。
 */
import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";
import path from "node:path";

const root = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const out = mkdtempSync(path.join(tmpdir(), "aurora-eq-"));

execFileSync(
  "npx",
  [
    "tsc",
    "src/lib/eq.ts",
    "--outDir",
    out,
    "--module",
    "esnext",
    "--target",
    "es2020",
    "--moduleResolution",
    "bundler",
  ],
  { cwd: root, stdio: "inherit", shell: true }
);

const file = path.join(out, "eq.js");
if (!existsSync(file)) throw new Error("eq.js not produced");
const { preampForGains, cascadePeak, eqCoefficients, preampDbForGains } = await import(
  "file://" + file.replace(/\\/g, "/")
);

const RATE = 48000;
const results = [];
const check = (name, ok, detail) => results.push({ name, ok, detail });

const flat = [0, 0, 0, 0, 0, 0];
const flatPre = preampForGains(flat, RATE);
check("全平预衰减 = 1.0（信号不动）", flatPre === 1, `got ${flatPre}`);

const one = [0, 12, 0, 0, 0, 0];
const onePeak = cascadePeak(eqCoefficients(one, RATE), RATE);
const onePre = preampForGains(one, RATE);
check("单段 +12dB 级联峰值 ≈ 3.98", Math.abs(onePeak - 3.98) < 0.2, `peak ${onePeak.toFixed(3)}`);
check(
  "单段 +12dB 响度补偿温和（不再按峰值 -13dB 重预衰减）",
  onePre > 0.35 && onePre < 0.85 && Math.abs(preampDbForGains(one, RATE) - 20 * Math.log10(onePre)) < 1e-6,
  `${preampDbForGains(one, RATE).toFixed(2)} dB`
);

const bass6 = [9, 6, 1, 0, 0, 3]; // bass_boost 折叠后的 6 段增益
const bassPre = preampForGains(bass6, RATE);
check(
  "低音增强 6 段 EQ 缩放温和（>0.45，旧版仅 0.247）",
  bassPre > 0.45 && bassPre < 0.80,
  `${(20 * Math.log10(bassPre)).toFixed(2)} dB (scale ${bassPre.toFixed(3)})`
);

const all = [12, 12, 12, 12, 12, 12];
const allPre = preampForGains(all, RATE);
check(
  "全段 +12dB 缩放系数被钳制在 [0.35, 1.0] 下限内",
  allPre >= 0.35 && allPre < 1.0,
  `scale ${allPre.toFixed(4)}`
);

const cut = [-12, -12, 0, 0, 0, 0];
const cutPre = preampForGains(cut, RATE);
check("削减低频曲线获得有界响度补偿（1 < scale ≤ 2.0）", cutPre > 1 && cutPre <= 2.0, `scale ${cutPre.toFixed(3)}`);

rmSync(out, { recursive: true, force: true });

let failed = 0;
for (const r of results) {
  if (!r.ok) failed++;
  console.log(`${r.ok ? "PASS" : "FAIL"}  ${r.name}  —  ${r.detail}`);
}
console.log(`\n${results.length - failed}/${results.length} passed`);
process.exit(failed ? 1 : 0);
