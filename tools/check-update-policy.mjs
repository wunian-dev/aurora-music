// 更新检查策略防回归自检（2026-12-26 方案 B；提醒仅亮左上角胶囊、不自动弹卡）
import fs from "node:fs";

const read = (p) => fs.readFileSync(p, "utf8");
const cacheRs = read("src-tauri/src/download/updatecache.rs");
const checkRs = read("src-tauri/src/download/updatecheck.rs");
const titleTsx = read("src/components/TitleBar.tsx");

let failed = 0;
function assert(cond, msg) {
  if (cond) console.log("PASS ", msg);
  else { console.error("FAIL ", msg); failed++; }
}

// 1. 冷启动 Startup 不被 24h 节流：24h 常量只出现在 Background 分支
const m = cacheRs.match(/if\s+mode\s*==\s*CheckMode::Background\s*&&\s*elapsed\s*<\s*BACKGROUND_RECHECK_MS/);
assert(!!m, "24h 周期仅约束常驻后台复查（CheckMode::Background），冷启动必查");
assert(!cacheRs.includes("SkipBackgroundThrottled"), "旧的 24h 启动节流分支已移除");

// 2. 冷启动/后台带 ETag，手动强制不带 If-None-Match
assert(/let\s+inm\s*=\s*if\s+mode\s*==\s*CheckMode::Manual\s*{\s*None/.test(cacheRs), "手动检查强制不带 If-None-Match（取最新 200 完整响应）");
assert(checkRs.includes("reqwest::header::IF_NONE_MATCH"), "条件请求实际设置 If-None-Match 请求头");
assert(checkRs.includes("reqwest::StatusCode::NOT_MODIFIED"), "正确处理 304 Not Modified 空响应体");

// 3. 限流退避与每版自动弹一次
assert(cacheRs.includes("SkipRateLimited") && cacheRs.includes("rate_remaining"), "具备匿名限流（remaining=0）退避机制");
assert(!titleTsx.includes("updateAutoPopped") && !titleTsx.includes("setNoticeOpen(true)"), "不自动弹更新卡（2026-12-26 用户拍板只亮左上角胶囊）");
assert(titleTsx.includes("useUpdateCache((s) => s.pendingUpdate)"), "订阅本地缓存/广播 pendingUpdate，保证左上角胶囊可靠亮灯");

if (failed > 0) {
  console.error(`更新策略自检失败 ${failed} 项`);
  process.exit(1);
}
console.log("更新策略自检全部通过");
