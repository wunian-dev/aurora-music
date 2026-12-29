// 看门狗与重建状态守护：
// 1) 700ms nativeDiag 必须有在途去重（diagPolling），杜绝请求积压后毫秒级集中回包；
// 2) 共享模式卡死判定必须基于真实墙钟时间（stuckSince >= 2100ms），不能只用响应次数
//    （音频回调 ~60ms 才递增 frames_served，集中回包时按次数会在几毫秒内误触发重建）；
// 3) rebuild() 结束时必须读取实时 this.lastKnownPlaying，不能固化 wasPlaying 覆盖用户中途暂停。
import fs from "node:fs";
import path from "node:path";

const root = path.resolve(import.meta.dirname, "..");
const src = fs.readFileSync(path.join(root, "src/lib/native.ts"), "utf8");

function fail(msg) {
  console.error("[check-watchdog] FAIL:", msg);
  process.exit(1);
}

const wdStart = src.indexOf("window.clearInterval(this.watchdogTimer);");
const wdEnd = src.indexOf("}, 700);", wdStart);
if (wdStart < 0 || wdEnd < 0) fail("找不到 700ms 看门狗定时器");
const wdBody = src.slice(wdStart, wdEnd);

if (!wdBody.includes("if (diagPolling) return;") || !wdBody.includes("diagPolling = false;")) {
  fail("看门狗缺少 diagPolling 在途去重");
}
if (!wdBody.includes("stuckSince") || !wdBody.includes("nowPerf - stuckSince >= 2100")) {
  fail("看门狗缺少基于墙钟时间 (stuckSince >= 2100ms) 的停滞判定");
}
if (wdBody.includes("stuckTicks++")) {
  fail("看门狗仍在使用按次数累加的 stuckTicks（易受集中回包误触发）");
}

const rbStart = src.indexOf("async rebuild() {");
const rbEnd = src.indexOf("private async subscribeSpectrum", rbStart);
if (rbStart < 0 || rbEnd < 0) fail("找不到 rebuild()");
const rbBody = src.slice(rbStart, rbEnd).replace(/\/\/[^\n]*/g, "");
if (/\bwasPlaying\b/.test(rbBody)) {
  fail("rebuild() 仍使用固化的 wasPlaying，可能覆盖重建期间用户点击的暂停");
}
if (!rbBody.includes("if (this.lastKnownPlaying) await api.nativePlay()")) {
  fail("rebuild() 结束时未按实时 this.lastKnownPlaying 恢复播放/暂停");
}

console.log("[check-watchdog] OK");
