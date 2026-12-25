#!/usr/bin/env node
/**
 * 队列栏「本地 + 网络」混合搜索自检：
 * 1) 纯函数规则：网络搜索触发门禁（关闭/仅本地/空词不搜）、库中已有匹配、前 8 条截断、回车首条可播；
 * 2) 源码契约守护：QueuePanel 必须有递增代次守卫（作废在飞请求）、350ms 防抖、前 8 条展示与「查看更多」回调，
 *    且详情卡仍只在封面触发（防回归）。
 */
import { readFileSync, mkdtempSync, rmSync } from "node:fs";
import path from "node:path";
import os from "node:os";
import { pathToFileURL } from "node:url";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const esbuild = require("esbuild");
const root = process.cwd();

const tmp = mkdtempSync(path.join(os.tmpdir(), "aurora-online-q-"));
let failed = 0;
try {
  const outfile = path.join(tmp, "m.mjs");
  await esbuild.build({
    entryPoints: [path.join(root, "src/lib/localOnlineMatch.ts")],
    bundle: true,
    format: "esm",
    platform: "node",
    outfile,
  });
  const m = await import(pathToFileURL(outfile).href);

  const r = (over) => ({
    sourceId: "s1", sourceName: "源1", trackId: Math.random().toString(),
    title: "歌", artist: "人", album: "", durationSecs: 200, coverUrl: "",
    availableQualities: ["lossless"], qualitiesProbed: true,
    requestedQuality: "lossless", effectiveQuality: "lossless", downgraded: false,
    ...over,
  });

  const keys = m.buildLibraryKeys([
    { title: "借漫天的雪", artist: "瓦特" },
    { title: "七剑战歌", artist: "川井憲次" },
    { title: "无歌手歌", artist: "" },
  ]);

  const checks = [
    ["网络搜索门禁：关闭栏 / 仅本地 / 纯空格都不联网", m.onlineSearchTarget(false, "all", "周杰伦") === "" && m.onlineSearchTarget(true, "local", "周杰伦") === "" && m.onlineSearchTarget(true, "all", "   ") === ""],
    ["网络搜索门禁：全部与仅网络返回去空格关键词", m.onlineSearchTarget(true, "all", "  周杰伦 ") === "周杰伦" && m.onlineSearchTarget(true, "online", "晴天") === "晴天"],
    ["库中已有：大小写/多余空格规范化后命中，同名不同歌手不误标", m.isAlreadyInLibrary(keys, " 借漫天的雪 ", " 瓦特 ") === true && m.isAlreadyInLibrary(keys, "借漫天的雪", "别人") === false && m.isAlreadyInLibrary(keys, "不存在歌", "瓦特") === false],
    ["库中已有：任一侧歌手为空按歌名兜底；双方歌手都在且不同则不命中", m.isAlreadyInLibrary(keys, "七剑战歌", "") === true && m.isAlreadyInLibrary(keys, "无歌手歌", "新人") === true && m.isAlreadyInLibrary(keys, "七剑战歌", "别的歌手") === false],
    ["网络段默认截断为前 8 条", m.ONLINE_TOP_LIMIT === 8 && m.topOnlineResults(Array.from({ length: 20 }, (_, i) => r({ title: `t${i}` }))).length === 8],
    ["回车兜底跳过无音频结果取第一条可播；全不可播返回 null", m.firstPlayableOnline([r({ effectiveQuality: null }), r({ title: "第二首" })]).title === "第二首" && m.firstPlayableOnline([r({ effectiveQuality: null })]) === null],
    ["历史记录：脏值过滤、trim、去重、最多 5 条", m.parseSearchHistory([" 周杰伦 ", "", 123, null, "周杰伦", "林俊杰", "A", "a", "B", "C", "D"]).join("|") === "周杰伦|林俊杰|A|B|C"],
    ["历史记录：新词置顶去重且超 5 条淘汰最旧", m.pushSearchHistory(["a", "b", "c", "d", "e"], "b").join("|") === "b|a|c|d|e" && m.pushSearchHistory(["a", "b", "c", "d", "e"], "新").join("|") === "新|a|b|c|d"],
    ["历史记录：无变化返回原引用；删除指定项生效", (() => { const arr = ["a", "b"]; return m.pushSearchHistory(arr, " a ") === arr && m.removeSearchHistory(arr, "a").join("|") === "b"; })()],
    ["自动收起时长常量 = 10 秒、历史上限 = 5", m.SEARCH_BLUR_CLOSE_MS === 10000 && m.SEARCH_HISTORY_LIMIT === 5],
  ];
  for (const [name, ok] of checks) {
    console.log(`${ok ? "PASS" : "FAIL"}  ${name}`);
    if (!ok) failed++;
  }

  const qSrc = readFileSync(path.join(root, "src/components/QueuePanel.tsx"), "utf8");
  const srcChecks = [
    ["QueuePanel 使用递增代次 onlineSeqRef 作废过期响应", qSrc.includes("onlineSeqRef") && qSrc.includes("onlineSeqRef.current !== seq")],
    ["QueuePanel 网络段使用 topOnlineResults 展示前 8 条", qSrc.includes("topOnlineResults(")],
    ["QueuePanel 保留「库中已有」徽标与「查看更多网络结果」入口", qSrc.includes("库中已有") && qSrc.includes("查看更多网络结果")],
    ["QueuePanel 本地列表行未把搜索触发加回整行（封面悬停不被破坏）", qSrc.includes("onMouseEnter={showDetail}") && !qSrc.includes("onMouseMove={showDetail}")],
    ["QueuePanel 实现失焦 10s 自动收起与焦点恢复取消", qSrc.includes("SEARCH_BLUR_CLOSE_MS") && qSrc.includes("inputFocused") && qSrc.includes("onBlur={() => setInputFocused(false)}")],
    ["QueuePanel 实现最近搜索历史下拉（最多 5 条）", qSrc.includes('data-testid="recent-searches"') && qSrc.includes("parseSearchHistory")],
    ["QueuePanel 切换歌单时自动收起搜索框", qSrc.includes("if (searchOpen) closeSearch();") && (qSrc.match(/if \(searchOpen\) closeSearch\(\);/g) || []).length >= 3],
  ];
  for (const [name, ok] of srcChecks) {
    console.log(`${ok ? "PASS" : "FAIL"}  ${name}`);
    if (!ok) failed++;
  }
} finally {
  rmSync(tmp, { recursive: true, force: true });
}
console.log(failed === 0 ? "队列混合搜索自检全部通过" : `队列混合搜索自检失败 ${failed} 项`);
process.exit(failed ? 1 : 0);
