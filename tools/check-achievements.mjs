// 成就系统平衡与口径自检（2026-12-30）：
// 使用 esbuild 打包真实的 src/lib/achievements.ts 运行纯函数断言，守护：
// 1. 公开段位与隐藏成就名称零重叠、隐藏成就内部无重名（不再一次弹两杯同名奖杯）；
// 2. 有效播放门槛：秒切/未达门槛不计「不同歌曲/次数」，满门槛各计一次且不重复，自然播完兜底；
// 3. 当前连续天数按日期折算（断签归零，昨日连续保留），段位进度不回退；
// 4. 新隐藏彩蛋与修正条件判定（五万分钟=50000min、深夜档案馆=夜间100h、h6~h12 新彩蛋）；
// 5. 旧镜像 h6~h12 数据迁移不残留幽灵红点；历史最高单日不受 400 天裁剪丢失；歌名快照保留。
import { build as esbuild } from "esbuild";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const out = mkdtempSync(path.join(tmpdir(), "aurora-ach-test-"));
let failed = 0;

try {
  const outfile = path.join(out, "ach.mjs");
  await esbuild({
    entryPoints: [path.join(root, "src/lib/achievements.ts")],
    bundle: true,
    format: "esm",
    platform: "node",
    outfile,
    logLevel: "silent",
  });
  const m = await import(pathToFileURL(outfile).href);
  const { HOUR, MINUTE } = m;

  const check = (name, ok) => {
    console.log(`${ok ? "PASS" : "FAIL"}  ${name}`);
    if (!ok) failed++;
  };

  // 1. 名称去重
  const pubNames = new Set([...m.TIME_TIERS, ...m.SONG_TIERS, ...m.STREAK_TIERS].map((t) => t.name));
  const hidNames = m.HIDDEN_ACHIEVEMENTS.map((h) => h.name);
  check("隐藏成就共 19 个且内部名称无重复", hidNames.length === 19 && new Set(hidNames).size === 19);
  check("隐藏成就名称与公开段位名称零重叠（无同名重复发奖）", hidNames.every((n) => !pubNames.has(n)));

  // 2. 门槛纯函数
  check("不同歌曲门槛：常规曲 15 秒、20s 曲按 1/4=5s、极短曲保底 2s",
    m.uniqueThresholdMs(180_000) === 15_000 && m.uniqueThresholdMs(20_000) === 5_000 && m.uniqueThresholdMs(4_000) === 2_000);
  check("播放次数门槛：常规曲 30 秒、40s 曲按 1/2=20s",
    m.playThresholdMs(180_000) === 30_000 && m.playThresholdMs(40_000) === 20_000);

  const now = new Date("2026-12-30T15:00:00").getTime();
  const dayKey = m.localDayKey(now);

  // applyPlaySample 只记时长不直接塞 uniqueSongs
  const d = m.normalizeData({});
  m.applyPlaySample(d, { deltaMs: 5000, songId: "s1", playing: true, now });
  check("真实播放时长即时累计，但未达门槛不提前算「听过」", d.listeningMs === 5000 && d.uniqueSongs.length === 0);

  const sess = { songId: "s1", ms: 0, countedUnique: false, countedPlay: false };
  sess.ms = 5000;
  check("会话 5 秒：不计入不同歌曲与次数", m.settleSession(d, sess, now, 180_000, false) === false && d.uniqueSongs.length === 0);
  sess.ms = 15_000;
  m.settleSession(d, sess, now, 180_000, false);
  check("会话满 15 秒：计入不同歌曲，未到 30 秒不计次数",
    d.uniqueSongs.includes("s1") && d.counters.daySongs[dayKey].includes("s1") && !d.counters.songPlays.s1);
  sess.ms = 30_000;
  m.settleSession(d, sess, now, 180_000, false);
  check("会话满 30 秒：播放次数 +1", d.counters.songPlays.s1 === 1);
  sess.ms = 90_000;
  m.settleSession(d, sess, now, 180_000, false);
  check("同一轮继续听到 90 秒：次数不重复累加（仍为 1）", d.counters.songPlays.s1 === 1);

  const sessShort = { songId: "s1", ms: 4000, countedUnique: false, countedPlay: false };
  m.settleSession(d, sessShort, now, 8000, true);
  check("4 秒短曲自然播完（forceFinish）：计次数但 uniqueSongs 不重复", d.counters.songPlays.s1 === 2 && d.uniqueSongs.length === 1);

  const sessSec = { songId: "s2", ms: 800, countedUnique: false, countedPlay: false };
  m.settleSession(d, sessSec, now, 180_000, false);
  check("另一首歌只播 0.8 秒秒切：不计入不同歌曲", !d.uniqueSongs.includes("s2"));

  // 3. 连续天数折算
  const todayD = new Date(now);
  const yKey = m.localDayKey(new Date(todayD.getFullYear(), todayD.getMonth(), todayD.getDate() - 1).getTime());
  const dbyKey = m.localDayKey(new Date(todayD.getFullYear(), todayD.getMonth(), todayD.getDate() - 2).getTime());
  check("连续天数折算：今天播过有效、昨天播过保留、前天播过归零",
    m.effectiveStreakDays({ ...d, lastDay: dayKey, streakDays: 5 }, now) === 5 &&
      m.effectiveStreakDays({ ...d, lastDay: yKey, streakDays: 5 }, now) === 5 &&
      m.effectiveStreakDays({ ...d, lastDay: dbyKey, streakDays: 5 }, now) === 0);

  // 4. 新彩蛋与修正条件
  check("h4 深夜档案馆 = 夜间 100 小时（不再与 1000h 总时长撞车）",
    m.checkHidden("h4", { ...m.normalizeData({}), nightMs: 100 * HOUR }) === true &&
      m.checkHidden("h4", { ...m.normalizeData({}), nightMs: 99 * HOUR }) === false);
  check("h5 五万分钟 = 50,000 分钟（修正原误写 5000 小时）",
    m.checkHidden("h5", { ...m.normalizeData({}), listeningMs: 50_000 * MINUTE }) === true &&
      m.checkHidden("h5", { ...m.normalizeData({}), listeningMs: 49_999 * MINUTE }) === false);
  check("h6 晨光序曲 = 清晨时段 1 小时", m.checkHidden("h6", { ...m.normalizeData({}), earlyMorningMs: HOUR }) === true);

  // 动态找一个周六日期（避免硬编码星期错位）
  const sat = new Date("2026-12-20T12:00:00");
  while (sat.getDay() !== 6) sat.setDate(sat.getDate() + 1);
  const satKey = m.localDayKey(sat.getTime());
  const tueKey = m.localDayKey(new Date(sat.getFullYear(), sat.getMonth(), sat.getDate() + 3).getTime());
  check("h7 周末留声机：周六 3h 达成、周二 3h 不达成",
    m.checkHidden("h7", m.normalizeData({ counters: { dayMs: { [satKey]: 3 * HOUR } } })) === true &&
      m.checkHidden("h7", m.normalizeData({ counters: { dayMs: { [tueKey]: 3 * HOUR } } })) === false);

  const mkIds = (prefix, n, offset = 0) => Array.from({ length: n }, (_, i) => `${prefix}_${i + offset}`);
  const arrEq = (arr, n) => new Set(arr).size === n;
  void arrEq;

  const overlapA = mkIds("m", 100, 0);
  const overlapB = mkIds("m", 80, 30); // 重叠 70 首 → 并集 100+80-70=110
  const sameMonthGroups = m.normalizeData({ counters: { daySongs: { "2026-03-01": overlapA, "2026-03-15": overlapB } } });
  check("h10 月度探索家按「单月并集去重」而非简单相加（重叠月并集 110 < 150）", m.checkHidden("h10", sameMonthGroups) === false);
  const month150 = m.normalizeData({
    counters: {
      daySongs: {
        "2026-03-01": mkIds("a", 100, 0),
        "2026-03-20": mkIds("a", 50, 100), // 另 50 首全新 → 同月并集 150
        "2026-04-05": mkIds("b", 300, 0), // 下月再多也不混入 3 月
      },
    },
  });
  check("h10 同月并集满 150 首达成（不跨月混算）", m.checkHidden("h10", month150) === true);

  const year500 = m.normalizeData({
    counters: {
      daySongs: {
        "2026-01-10": mkIds("y", 250, 0),
        "2026-06-10": mkIds("y", 250, 250),
        "2025-12-10": mkIds("z", 600, 0), // 别的年份不计入 2026 年
      },
    },
  });
  check("h11 年度听歌志：同一自然年并集满 500 首达成", m.checkHidden("h11", year500) === true);

  const months4 = m.normalizeData({
    counters: { dayMs: { "2026-01-02": 60_000, "2026-03-02": 60_000, "2026-06-02": 60_000, "2026-09-02": 60_000 } },
  });
  check("h9 四季留声：4 个不同月份有播放即达成（无需连续）", m.checkHidden("h9", months4) === true);

  // 5. 旧镜像迁移与历史最高单日
  const legacyRaw = {
    unlocked: { s2: 12345 },
    hidden: { h6: 12345, h7: 12345, h15: 888 },
    seen: { h6: true, h7: true },
    counters: { dayMs: { "2026-05-01": 50_000 } },
  };
  const legacy = m.normalizeData(legacyRaw);
  check("旧版（无 earlyMorningMs 字段）h6/h7 镜像记录只清理一次，普通段位 s2 与新彩蛋 h15 保留",
    !legacy.hidden.h6 && !legacy.seen.h6 && !legacy.hidden.h7 && !legacy.seen.h7 &&
      legacy.unlocked.s2 === 12345 && legacy.hidden.h15 === 888);

  // 5b. 回归守护（2026-12-31）：2.7.0+ 已落盘的 h6~h12 新彩蛋解锁/已读记录，重启再次 normalize 绝不能被删
  const restartTs = 1798600000000;
  const newFileRaw = JSON.parse(JSON.stringify({
    ...legacy,
    hidden: { ...legacy.hidden, h7: restartTs, h9: restartTs },
    seen: { ...legacy.seen, h7: true, h9: true },
    counters: {
      ...legacy.counters,
      dayMs: { ...legacy.counters.dayMs, [satKey]: 3 * HOUR, "2026-02-10": 60_000, "2026-03-10": 60_000, "2026-04-10": 60_000 },
    },
  }));
  const afterRestart1 = m.normalizeData(newFileRaw);
  const afterRestart2 = m.normalizeData(JSON.parse(JSON.stringify(afterRestart1)));
  check("2.7.0+ 落盘的 h7/h9 解锁与已读记录重启后保留（不被当作旧镜像删除）",
    afterRestart1.hidden.h7 === restartTs && afterRestart1.hidden.h9 === restartTs &&
      afterRestart1.seen.h7 === true && afterRestart1.seen.h9 === true &&
      afterRestart2.hidden.h7 === restartTs && afterRestart2.hidden.h9 === restartTs);
  check("已解锁的 h7/h9 条件仍满足时，重启后首播 evaluateUnlocks 不再重复弹窗",
    m.evaluateUnlocks(afterRestart2, now).filter((e) => e.id === "h7" || e.id === "h9").length === 0);
  check("旧数据 bestDay 由 dayMs 初始化，且 400 天裁剪后不丢失历史最高单日",
    legacy.bestDayMs === 50_000 && legacy.bestDayKey === "2026-05-01" && (() => {
      for (let i = 1; i <= 410; i++) legacy.counters.dayMs[`2025-01-${String((i % 28) + 1).padStart(2, "0")}_${i}`] = 1000;
      m.pruneCounters(legacy, 400);
      return legacy.bestDayMs === 50_000;
    })());

  m.recordSongMeta(legacy, "gone_song", "曾经的歌", "曾经的歌手");
  check("歌名/歌手快照记录后即使曲库无此歌也保留在 songMeta",
    legacy.songMeta.gone_song?.title === "曾经的歌" && legacy.songMeta.gone_song?.artist === "曾经的歌手");
} finally {
  try { rmSync(out, { recursive: true, force: true }); } catch {}
}

if (failed > 0) {
  console.error(`\n成就系统平衡自检失败：${failed} 项未通过`);
  process.exit(1);
}
console.log("成就系统平衡自检全部通过");
