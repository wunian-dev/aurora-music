/**
 * 听歌成就系统：统计 + 段位 + 隐藏成就（纯娱乐，不影响播放功能）。
 *
 * 口径（用户 2026-12-16 拍板）：
 * - 用 A 方案：只累计「真实播放」的秒数（由 player.ts 的 native tick 喂入），
 *   不按 pos 差值累加（seek 不会重复计入）；
 * - 时长 10 段位：音乐界称谓，最高 10000 小时（几个月到几年才可能到顶）；
 * - 不同歌曲数、连续天数也统计，各成独立段位；
 * - 隐藏成就：19 个（游戏化探索），未解锁显示灰色「???」占位；
 * - 数据独立落盘 achievements.json（Rust 命令读写），不写 settings.json；
 * - 越难达成的成就提示越隆重（toast / 突出 toast / 隆重提示）。
 */

export const HOUR = 3600_000;
export const MINUTE = 60_000;

// ---------------------------------------------------------------- 数据模型

export interface AchievementCounters {
  /** 单日累计播放时长（key = 本地日期 YYYY-MM-DD） */
  dayMs: Record<string, number>;
  /** 单日听过的不同歌曲（同上） */
  daySongs: Record<string, string[]>;
  /** 单曲累计播放次数 */
  songPlays: Record<string, number>;
  /** 单曲累计播放时长（ms） */
  songMs: Record<string, number>;
}

export interface SongMetaSnap {
  title: string;
  artist: string;
}

export interface AchievementData {
  /** 累计真实播放时长（ms） */
  listeningMs: number;
  /** 清晨（05:00–08:00）累计播放时长（ms），用于晨光彩蛋成就 */
  earlyMorningMs: number;
  /** 历史最高单日播放时长（ms）与日期（独立于 400 天 dayMs 窗口，永久保留不被裁剪） */
  bestDayMs: number;
  bestDayKey: string;
  /** 听过的不同歌曲 id（需满足有效播放门槛或自然播完才计入） */
  uniqueSongs: string[];
  /** 当前连续天数（推进时的记录值；展示当前有效连续请用 effectiveStreakDays） */
  streakDays: number;
  /** 历史最长连续天数（旧数据缺省时以当前 streakDays 为下限补齐） */
  longestStreakDays: number;
  /** 连续最后一天（YYYY-MM-DD） */
  lastDay: string;
  /** 22:00–04:00 累计时长（ms） */
  nightMs: number;
  /** 已解锁的普通段位 / 指标 */
  unlocked: Record<string, number>;
  /** 已解锁的隐藏成就 id → 解锁时间戳 */
  hidden: Record<string, number>;
  /**
   * 已读成就 id 集合（打勾成就 = 用户点开过详情卡）：
   * 红点口径 —— 已解锁（unlocked/hidden 里有）且 seen 里没有 = 未读（亮红点）。
   * 持久化在 achievements.json 里，重启保留；不占 settings。
   */
  seen: Record<string, boolean>;
  /** 曲目最后播放时的歌名/歌手快照：移出曲库后统计页仍能显示当时曲目与归属歌手 */
  songMeta: Record<string, SongMetaSnap>;
  counters: AchievementCounters;
}

export const EMPTY_DATA: AchievementData = {
  listeningMs: 0,
  earlyMorningMs: 0,
  bestDayMs: 0,
  bestDayKey: "",
  uniqueSongs: [],
  streakDays: 0,
  longestStreakDays: 0,
  lastDay: "",
  nightMs: 0,
  unlocked: {},
  hidden: {},
  seen: {},
  songMeta: {},
  counters: { dayMs: {}, daySongs: {}, songPlays: {}, songMs: {} },
};

/** h6~h12 在 2.7.0 前是公开段位的同名镜像，2.7.0 起替换为独立彩蛋。
 *  迁移只对「2.7.0 之前落盘的文件」执行一次：旧格式没有 earlyMorningMs 字段，
 *  而 2.7.0+ 每次写盘必带 earlyMorningMs。绝不可每次 normalize 都删（否则重启后首播重复弹窗）。 */
const LEGACY_MIRROR_HIDDEN_IDS = ["h6", "h7", "h8", "h9", "h10", "h11", "h12"];

/** 容错归一化：磁盘上的脏数据（缺字段 / 类型不对）一律补齐，绝不抛错 */
export function normalizeData(raw: unknown): AchievementData {
  const o = (raw && typeof raw === "object" ? raw : {}) as Record<string, unknown>;
  const num = (v: unknown) => (typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : 0);
  const str = (v: unknown) => (typeof v === "string" ? v : "");
  const strArr = (v: unknown) =>
    Array.isArray(v) ? [...new Set(v.filter((x): x is string => typeof x === "string"))] : [];
  const rec = (v: unknown) => (v && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : {});
  const numRec = (v: unknown) => {
    const out: Record<string, number> = {};
    for (const [k, x] of Object.entries(rec(v))) out[k] = num(x);
    return out;
  };
  const arrRec = (v: unknown) => {
    const out: Record<string, string[]> = {};
    for (const [k, x] of Object.entries(rec(v))) out[k] = strArr(x);
    return out;
  };
  const c = rec(o.counters);
  const dayMs = numRec(c.dayMs);
  const daySongs = arrRec(c.daySongs);
  // 历史最高单日：优先持久化值；旧数据没有该字段时从现有 dayMs 求最大值兜底
  let initBestMs = 0;
  let initBestKey = "";
  for (const [k, v] of Object.entries(dayMs)) {
    if (v > initBestMs) {
      initBestMs = v;
      initBestKey = k;
    }
  }
  const songMeta: Record<string, SongMetaSnap> = {};
  for (const [k, v] of Object.entries(rec(o.songMeta))) {
    const item = rec(v);
    songMeta[k] = { title: str(item.title), artist: str(item.artist) };
  }
  const hidden = numRec(o.hidden);
  const seen: Record<string, boolean> = {};
  for (const [k, x] of Object.entries(rec(o.seen))) if (x) seen[k] = true;
  if (!("earlyMorningMs" in o)) {
    for (const id of LEGACY_MIRROR_HIDDEN_IDS) {
      delete hidden[id];
      delete seen[id];
    }
  }
  let bestMs = num(o.bestDayMs);
  let bestKey = str(o.bestDayKey);
  if (initBestMs > bestMs) {
    bestMs = initBestMs;
    bestKey = initBestKey;
  }
  return {
    listeningMs: num(o.listeningMs),
    earlyMorningMs: num(o.earlyMorningMs),
    bestDayMs: bestMs,
    bestDayKey: bestKey,
    uniqueSongs: strArr(o.uniqueSongs),
    streakDays: num(o.streakDays),
    longestStreakDays: Math.max(num(o.longestStreakDays), num(o.streakDays)),
    lastDay: str(o.lastDay),
    nightMs: num(o.nightMs),
    unlocked: numRec(o.unlocked),
    hidden,
    seen,
    songMeta,
    counters: { dayMs, daySongs, songPlays: numRec(c.songPlays), songMs: numRec(c.songMs) },
  };
}

// ---------------------------------------------------------------- 段位定义

export interface Tier {
  id: string;
  /** 段位序号（1 起） */
  level: number;
  name: string;
  /** 门槛值（时长用 ms；其余按 count / 天） */
  threshold: number;
}

/** 时长段位（用户采纳的称谓） */
export const TIME_TIERS: Tier[] = [
  { id: "t1", level: 1, name: "初听者", threshold: 10 * MINUTE },
  { id: "t2", level: 2, name: "听众", threshold: 1 * HOUR },
  { id: "t3", level: 3, name: "乐迷", threshold: 10 * HOUR },
  { id: "t4", level: 4, name: "发烧友", threshold: 50 * HOUR },
  { id: "t5", level: 5, name: "乐评人", threshold: 200 * HOUR },
  { id: "t6", level: 6, name: "唱片收藏家", threshold: 500 * HOUR },
  { id: "t7", level: 7, name: "音乐鉴赏家", threshold: 1000 * HOUR },
  { id: "t8", level: 8, name: "音乐大师", threshold: 2000 * HOUR },
  { id: "t9", level: 9, name: "音乐巨匠", threshold: 5000 * HOUR },
  { id: "t10", level: 10, name: "音乐传奇", threshold: 10000 * HOUR },
];

/** 不同歌曲数段位 */
export const SONG_TIERS: Tier[] = [
  { id: "s1", level: 1, name: "初探曲库", threshold: 10 },
  { id: "s2", level: 2, name: "百歌行者", threshold: 100 },
  { id: "s3", level: 3, name: "五百唱片", threshold: 500 },
  { id: "s4", level: 4, name: "千曲藏馆", threshold: 1000 },
];

/** 连续天数段位 */
export const STREAK_TIERS: Tier[] = [
  { id: "d1", level: 1, name: "三日之约", threshold: 3 },
  { id: "d2", level: 2, name: "一周不辍", threshold: 7 },
  { id: "d3", level: 3, name: "月度常客", threshold: 30 },
  { id: "d4", level: 4, name: "一年四季", threshold: 365 },
];

/** 当前达到的最高段位下标（-1 = 未达成任何段位） */
export function currentTierIndex(tiers: Tier[], value: number): number {
  let idx = -1;
  for (let i = 0; i < tiers.length; i++) {
    if (value >= tiers[i].threshold) idx = i;
  }
  return idx;
}

// ---------------------------------------------------------------- 隐藏成就

/**
 * 奖杯材质：银（容易达成）/ 金（中等）/ 铂金（高难）。
 * 与星标 1~5 一起构成荣誉等级：越难 → 材质越高、星标越多、撒花面积越大。
 */
export type TrophyTier = "silver" | "gold" | "platinum";

/** 星标数 1~5（越难越多） */
export type StarCount = 1 | 2 | 3 | 4 | 5;

export interface Honor {
  tier: TrophyTier;
  stars: StarCount;
}

/** 由「档位 1~5」映射到（材质 + 星标）：
 *  1 银 2★　2 银 3★　3 金 3★　4 金 4★　5 铂金 5★ */
/** 旧数据（unlocked/hidden 只存了时间戳）仍可显示「？？？」：不影响文件格式，无需迁移 */
export interface HiddenAchievement {
  id: string;
  name: string;
  honor: Honor;
  /** 达成条件（仅在已解锁时展示，未解锁时用户只看到 ???） */
  condition: string;
}

/**
 * 隐藏成就：19 个，与公开段位（时长/歌曲/连续）名称零重叠、条件互不镜像。
 * 荣誉梯度按达成难度递增，避免同名奖杯一次弹两杯或低级普通杯高于同名隐藏杯。
 * （h6~h12 已替换为独立彩蛋，老数据在 normalizeData 中自动清理旧镜像记录）
 */
export const HIDDEN_ACHIEVEMENTS: HiddenAchievement[] = [
  { id: "h1", name: "音乐考古学家", honor: { tier: "gold", stars: 3 }, condition: "累计播放 200 小时，且听过 300 首不同歌曲" },
  { id: "h2", name: "七日乐评", honor: { tier: "gold", stars: 3 }, condition: "累计播放 200 小时，且连续 7 天有播放" },
  { id: "h3", name: "万卷乐评", honor: { tier: "gold", stars: 3 }, condition: "累计播放 200 小时，且听过 500 首不同歌曲" },
  { id: "h4", name: "深夜档案馆", honor: { tier: "platinum", stars: 4 }, condition: "夜间（22:00–04:00）累计播放 100 小时" },
  { id: "h5", name: "五万分钟", honor: { tier: "platinum", stars: 5 }, condition: "累计播放 50,000 分钟" },
  { id: "h6", name: "晨光序曲", honor: { tier: "silver", stars: 2 }, condition: "清晨（05:00–08:00）累计播放 1 小时" },
  { id: "h7", name: "周末留声机", honor: { tier: "gold", stars: 3 }, condition: "在周六或周日，单日累计播放达到 3 小时" },
  { id: "h8", name: "单曲封神", honor: { tier: "platinum", stars: 4 }, condition: "同一首歌累计播放时长达到 24 小时" },
  { id: "h9", name: "四季留声", honor: { tier: "gold", stars: 3 }, condition: "在 4 个不同的月份都有过播放记录（无需连续）" },
  { id: "h10", name: "月度探索家", honor: { tier: "gold", stars: 3 }, condition: "在任意一个自然月内听过 150 首不同的歌曲" },
  { id: "h11", name: "年度听歌志", honor: { tier: "platinum", stars: 4 }, condition: "在任意一个自然年内累计听过 500 首不同的歌曲" },
  { id: "h12", name: "沉浸十二时", honor: { tier: "platinum", stars: 5 }, condition: "单日累计播放达到 12 小时" },
  { id: "h13", name: "一日沉迷", honor: { tier: "silver", stars: 2 }, condition: "单日累计播放 4 小时" },
  { id: "h14", name: "一日五十曲", honor: { tier: "gold", stars: 3 }, condition: "单日有效听过 50 首不同歌曲" },
  { id: "h15", name: "夜猫听众", honor: { tier: "gold", stars: 3 }, condition: "22:00–04:00 时段累计播放 10 小时" },
  { id: "h16", name: "单曲循环", honor: { tier: "gold", stars: 3 }, condition: "同一首歌累计有效播放 20 次（或累计播放 5 小时）" },
  { id: "h17", name: "深夜乐评", honor: { tier: "platinum", stars: 5 }, condition: "累计播放 300 小时、听过 300 首不同歌曲，且连续 14 天有播放" },
  { id: "h18", name: "百歌七日", honor: { tier: "gold", stars: 4 }, condition: "听过 100 首不同歌曲，且连续 7 天有播放" },
  { id: "h19", name: "千曲百日", honor: { tier: "platinum", stars: 5 }, condition: "听过 1000 首不同歌曲，且连续 30 天有播放" },
];

/** 段位（时长 / 歌曲 / 连续）的荣誉映射 */
export function tierHonor(kind: "time" | "songs" | "streak", level: number): Honor {
  if (kind === "time") {
    if (level >= 10) return { tier: "platinum", stars: 5 };
    if (level >= 8) return { tier: "platinum", stars: 4 };
    if (level >= 6) return { tier: "gold", stars: 4 };
    if (level >= 4) return { tier: "gold", stars: 3 };
    if (level >= 2) return { tier: "silver", stars: 3 };
    return { tier: "silver", stars: 2 };
  }
  if (kind === "songs") {
    if (level >= 4) return { tier: "platinum", stars: 4 };
    if (level >= 2) return { tier: "gold", stars: 3 };
    return { tier: "silver", stars: 2 };
  }
  // streak
  if (level >= 4) return { tier: "platinum", stars: 5 };
  if (level >= 3) return { tier: "gold", stars: 3 };
  return { tier: "silver", stars: 2 };
}

/** 任意单日累计时长的最大值 */
function maxDayMs(d: AchievementData): number {
  let m = 0;
  for (const v of Object.values(d.counters.dayMs)) if (v > m) m = v;
  return m;
}
/** 任意单日听过不同歌曲数的最大值 */
function maxDaySongs(d: AchievementData): number {
  let m = 0;
  for (const v of Object.values(d.counters.daySongs)) if (v.length > m) m = v.length;
  return m;
}
/** 周末（周六 day=6 / 周日 day=0）是否存在单日播放时长 ≥ minMs 的日期 */
function hasWeekendDayAtLeast(d: AchievementData, minMs: number): boolean {
  for (const [k, v] of Object.entries(d.counters.dayMs)) {
    if (v < minMs) continue;
    const dt = new Date(`${k}T00:00:00`);
    if (Number.isNaN(dt.getTime())) continue;
    const w = dt.getDay();
    if (w === 0 || w === 6) return true;
  }
  return false;
}

/** 在指定粒度（月 "YYYY-MM" 或年 "YYYY"）内去重后的最大不同歌曲数（基于 daySongs 集合求并集） */
function maxPeriodUniqueSongs(d: AchievementData, keyLen: 7 | 4): number {
  const groups = new Map<string, Set<string>>();
  for (const [k, ids] of Object.entries(d.counters.daySongs)) {
    const g = keyLen === 7 ? k.slice(0, 7) : k.slice(0, 4);
    let set = groups.get(g);
    if (!set) {
      set = new Set();
      groups.set(g, set);
    }
    for (const id of ids) set.add(id);
  }
  let m = 0;
  for (const set of groups.values()) if (set.size > m) m = set.size;
  return m;
}

/** 有过播放记录（dayMs > 0）的不同月份（YYYY-MM）个数 */
function activeMonthCount(d: AchievementData): number {
  const months = new Set<string>();
  for (const [k, v] of Object.entries(d.counters.dayMs)) {
    if (v > 0 && k.length >= 7) months.add(k.slice(0, 7));
  }
  return months.size;
}

/** 单曲累计播放次数最大值 */
function maxSongPlays(d: AchievementData): number {
  let m = 0;
  for (const v of Object.values(d.counters.songPlays)) if (v > m) m = v;
  return m;
}

/** 隐藏成就条件判定（是否达成） */
export function checkHidden(id: string, d: AchievementData, now = Date.now()): boolean {
  const hours = d.listeningMs / HOUR;
  const uniq = d.uniqueSongs.length;
  const streak = effectiveStreakDays(d, now);
  switch (id) {
    case "h1": return hours >= 200 && uniq >= 300;
    case "h2": return hours >= 200 && streak >= 7;
    case "h3": return hours >= 200 && uniq >= 500;
    case "h4": return d.nightMs >= 100 * HOUR;
    case "h5": return d.listeningMs >= 50_000 * MINUTE;
    case "h6": return d.earlyMorningMs >= 1 * HOUR;
    case "h7": return hasWeekendDayAtLeast(d, 3 * HOUR);
    case "h8": return Object.values(d.counters.songMs).reduce((m, v) => (v > m ? v : m), 0) >= 24 * HOUR;
    case "h9": return activeMonthCount(d) >= 4;
    case "h10": return maxPeriodUniqueSongs(d, 7) >= 150;
    case "h11": return maxPeriodUniqueSongs(d, 4) >= 500;
    case "h12": return maxDayMs(d) >= 12 * HOUR;
    case "h13": return maxDayMs(d) >= 4 * HOUR;
    case "h14": return maxDaySongs(d) >= 50;
    case "h15": return d.nightMs >= 10 * HOUR;
    case "h16": {
      const maxMs = Object.values(d.counters.songMs).reduce((m, v) => (v > m ? v : m), 0);
      return maxSongPlays(d) >= 20 || maxMs >= 5 * HOUR;
    }
    case "h17": return hours >= 300 && uniq >= 300 && streak >= 14;
    case "h18": return uniq >= 100 && streak >= 7;
    case "h19": return uniq >= 1000 && streak >= 30;
    default: return false;
  }
}

/**
 * 隐藏成就是否已解锁：优先看 hidden 记录；
 * 旧数据 / 记录丢失时回退到「条件达成」判定，避免 UI 显示「???」而实际已满足。
 * 解锁写入由 evaluateUnlocks 负责（只增不减）。
 */
export function isHiddenUnlocked(d: AchievementData, id: string): boolean {
  return Boolean(d.hidden[id]) || checkHidden(id, d);
}

/** 当前有效连续天数：lastDay 为今天或昨天才有效（今天尚未播放时保留昨日连续），断签超过一天归 0 */
export function effectiveStreakDays(d: AchievementData, now = Date.now()): number {
  if (!d.lastDay || d.streakDays <= 0) return 0;
  const today = localDayKey(now);
  const yd = new Date(now);
  yd.setDate(yd.getDate() - 1);
  const yesterday = localDayKey(yd.getTime());
  return d.lastDay === today || d.lastDay === yesterday ? d.streakDays : 0;
}

// ---------------------------------------------------------------- 统计采集

export interface PlaySample {
  /** 本次 tick 与上次 tick 的真实间隔（ms，已由调用方过滤异常值） */
  deltaMs: number;
  /** 当前歌曲 id（未知 = ""，此时不算「不同歌曲数」和「单曲次数」） */
  songId: string;
  /** 是否正在真实播放（引擎 playing 且非拖拽/切歌屏蔽窗口） */
  playing: boolean;
  /** 本地时间戳（ms） */
  now: number;
}

/** 本地日期 YYYY-MM-DD */
export function localDayKey(now: number): string {
  const d = new Date(now);
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, "0");
  const dd = String(d.getDate()).padStart(2, "0");
  return `${y}-${m}-${dd}`;
}

/** 是否夜间时段（本地 22:00–04:00） */
function isNight(now: number): boolean {
  const h = new Date(now).getHours();
  return h >= 22 || h < 4;
}

/** 是否清晨时段（本地 05:00–08:00） */
function isEarlyMorning(now: number): boolean {
  const h = new Date(now).getHours();
  return h >= 5 && h < 8;
}

// ---------------------------------------------------------------- 有效播放门槛（防秒切/连点刷首数与次数）

/** 「不同歌曲数」有效播放门槛：满 1 分钟的曲目听满 15 秒；短曲按 1/4 时长（最少 2 秒）；未知时长 15 秒 */
export function uniqueThresholdMs(durationMs: number): number {
  if (durationMs >= 60_000) return 15_000;
  if (durationMs > 0) return Math.min(15_000, Math.max(2_000, durationMs * 0.25));
  return 15_000;
}

/** 「单曲播放次数」门槛：满 2 分钟的曲目听满 30 秒；短曲按 1/2 时长（最少 3 秒）；未知时长 30 秒 */
export function playThresholdMs(durationMs: number): number {
  if (durationMs >= 120_000) return 30_000;
  if (durationMs > 0) return Math.min(30_000, Math.max(3_000, durationMs * 0.5));
  return 30_000;
}

export interface SessionProgress {
  songId: string;
  ms: number;
  countedUnique: boolean;
  countedPlay: boolean;
}

/**
 * 结算一轮播放会话的「次数 / 不同歌曲」门槛（纯函数，原地修改 d，返回是否产生新计入）。
 * `forceFinish=true`（自然播完当前曲目）时：不论时长多短都计一次播放并计入不同歌曲（每轮最多一次）。
 */
export function settleSession(
  d: AchievementData,
  sess: SessionProgress,
  now: number,
  durationMs: number,
  forceFinish = false
): boolean {
  if (!sess.songId) return false;
  const day = localDayKey(now);
  let changed = false;
  const wantUnique = forceFinish || sess.ms >= uniqueThresholdMs(durationMs);
  const wantPlay = forceFinish || sess.ms >= playThresholdMs(durationMs);
  if (wantUnique && !sess.countedUnique) {
    if (!d.uniqueSongs.includes(sess.songId)) d.uniqueSongs.push(sess.songId);
    const ds = d.counters.daySongs[day] ?? (d.counters.daySongs[day] = []);
    if (!ds.includes(sess.songId)) ds.push(sess.songId);
    sess.countedUnique = true;
    changed = true;
  }
  if (wantPlay && !sess.countedPlay) {
    d.counters.songPlays[sess.songId] = (d.counters.songPlays[sess.songId] ?? 0) + 1;
    sess.countedPlay = true;
    changed = true;
  }
  return changed;
}

/** 记录一次起播时的歌名/歌手快照（供历史榜单在曲目移出曲库后仍能显示名字） */
export function recordSongMeta(d: AchievementData, songId: string, title?: string, artist?: string): void {
  if (!songId || (title === undefined && artist === undefined)) return;
  const prev = d.songMeta[songId];
  const nextTitle = (title ?? prev?.title ?? "").trim();
  const nextArtist = (artist ?? prev?.artist ?? "").trim();
  if (!prev || prev.title !== nextTitle || prev.artist !== nextArtist) {
    d.songMeta[songId] = { title: nextTitle, artist: nextArtist };
  }
}

/** 跨天时的连续天数推进：昨天播过 → +1；断了 → 重置为 1 */
function advanceStreak(d: AchievementData, day: string): void {
  if (!d.lastDay) {
    d.streakDays = 1;
    d.longestStreakDays = Math.max(d.longestStreakDays || 0, d.streakDays);
    d.lastDay = day;
    return;
  }
  if (day === d.lastDay) return;
  // 计算 lastDay 与 day 的日期差
  const prev = new Date(`${d.lastDay}T00:00:00`);
  const cur = new Date(`${day}T00:00:00`);
  const diff = Math.round((cur.getTime() - prev.getTime()) / 86_400_000);
  if (diff === 1) d.streakDays += 1;
  else d.streakDays = 1;
  d.longestStreakDays = Math.max(d.longestStreakDays || 0, d.streakDays);
  d.lastDay = day;
}

/** 单次 tick 采样：只有 playing 才累计真实时长与连续天数（「不同歌曲数/次数」由 settleSession 按有效门槛计入） */
export function applyPlaySample(d: AchievementData, s: PlaySample): void {
  if (!s.playing || s.deltaMs <= 0) return;
  // 异常间隔保护（休眠/切后台恢复后一次性大跳）→ 不计
  const delta = Math.min(s.deltaMs, 5000);
  const day = localDayKey(s.now);

  d.listeningMs += delta;
  d.counters.dayMs[day] = (d.counters.dayMs[day] ?? 0) + delta;
  if (d.counters.dayMs[day] > d.bestDayMs) {
    d.bestDayMs = d.counters.dayMs[day];
    d.bestDayKey = day;
  }
  if (isNight(s.now)) d.nightMs += delta;
  if (isEarlyMorning(s.now)) d.earlyMorningMs += delta;

  advanceStreak(d, day);

  if (s.songId) {
    d.counters.songMs[s.songId] = (d.counters.songMs[s.songId] ?? 0) + delta;
  }
}

/** 清理过大的日级统计（只保留最近 400 天，防文件无限膨胀） */
export function pruneCounters(d: AchievementData, keepDays = 400): void {
  const keys = Object.keys(d.counters.dayMs);
  if (keys.length <= keepDays) return;
  keys.sort();
  const drop = keys.slice(0, keys.length - keepDays);
  for (const k of drop) {
    delete d.counters.dayMs[k];
    delete d.counters.daySongs[k];
  }
}

// ---------------------------------------------------------------- 解锁判定

export interface UnlockEvent {
  /** 普通段位/指标 id 或隐藏成就 id */
  id: string;
  kind: "time" | "songs" | "streak" | "hidden";
  name: string;
  honor: Honor;
}

/**
 * 尝试解锁：把当前满足而尚未记录的成就写入 data，返回本次新解锁列表。
 * （只增不减；解锁记录永久保留）
 */
export function evaluateUnlocks(d: AchievementData, now: number): UnlockEvent[] {
  const out: UnlockEvent[] = [];

  for (const t of TIME_TIERS) {
    if (d.listeningMs >= t.threshold && !d.unlocked[t.id]) {
      d.unlocked[t.id] = now;
      out.push({ id: t.id, kind: "time", name: t.name, honor: tierHonor("time", t.level) });
    }
  }
  for (const t of SONG_TIERS) {
    if (d.uniqueSongs.length >= t.threshold && !d.unlocked[t.id]) {
      d.unlocked[t.id] = now;
      out.push({ id: t.id, kind: "songs", name: t.name, honor: tierHonor("songs", t.level) });
    }
  }
  for (const t of STREAK_TIERS) {
    if (effectiveStreakDays(d, now) >= t.threshold && !d.unlocked[t.id]) {
      d.unlocked[t.id] = now;
      out.push({ id: t.id, kind: "streak", name: t.name, honor: tierHonor("streak", t.level) });
    }
  }
  for (const h of HIDDEN_ACHIEVEMENTS) {
    if (!d.hidden[h.id] && checkHidden(h.id, d, now)) {
      d.hidden[h.id] = now;
      out.push({ id: h.id, kind: "hidden", name: h.name, honor: h.honor });
    }
  }
  return out;
}

/** 普通成就（段位）是否已达成：以 unlocked 记录为准（写入后只增不减） */
export function isTierUnlocked(d: AchievementData, id: string): boolean {
  return Boolean(d.unlocked[id]);
}

/**
 * 某成就是否「未读红点」：已达成（解锁记录）且从未点开过详情卡。
 * 解锁但未读 → 面板上该卡片/行亮红点；侧栏按钮也据此亮 dot。
 */
export function isAchievementUnread(d: AchievementData, id: string): boolean {
  const unlocked = Boolean(d.unlocked[id]) || Boolean(d.hidden[id]);
  return unlocked && !d.seen[id];
}

/** 当前全部未读成就 id（侧栏红点是否亮：长度 > 0；面板上逐个判断用） */
export function unreadAchievementIds(d: AchievementData): string[] {
  const ids: string[] = [];
  for (const id of Object.keys(d.unlocked)) if (!d.seen[id]) ids.push(id);
  for (const id of Object.keys(d.hidden)) if (!d.seen[id]) ids.push(id);
  return ids;
}

/** 标记已读（原地修改）：返回是否有变化 */
export function markSeen(d: AchievementData, id: string | string[]): boolean {
  const list = Array.isArray(id) ? id : [id];
  let changed = false;
  for (const k of list) {
    if (!d.seen[k]) {
      d.seen[k] = true;
      changed = true;
    }
  }
  return changed;
}

// ---------------------------------------------------------------- 展示辅助

export function formatDuration(ms: number): string {
  const s = Math.floor(ms / 1000);
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  if (h > 0) return `${h} 小时 ${m} 分`;
  if (m > 0) return `${m} 分 ${s % 60} 秒`;
  return `${s % 60} 秒`;
}

export function formatThreshold(threshold: number, kind: "time" | "songs" | "streak"): string {
  if (kind === "time") return formatDuration(threshold);
  if (kind === "streak") return `${threshold} 天`;
  return `${threshold} 首`;
}
