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

export interface AchievementData {
  /** 累计真实播放时长（ms） */
  listeningMs: number;
  /** 听过的不同歌曲 id */
  uniqueSongs: string[];
  /** 当前连续天数 */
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
  counters: AchievementCounters;
}

export const EMPTY_DATA: AchievementData = {
  listeningMs: 0,
  uniqueSongs: [],
  streakDays: 0,
  longestStreakDays: 0,
  lastDay: "",
  nightMs: 0,
  unlocked: {},
  hidden: {},
  seen: {},
  counters: { dayMs: {}, daySongs: {}, songPlays: {}, songMs: {} },
};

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
  return {
    listeningMs: num(o.listeningMs),
    uniqueSongs: strArr(o.uniqueSongs),
    streakDays: num(o.streakDays),
    longestStreakDays: Math.max(num(o.longestStreakDays), num(o.streakDays)),
    lastDay: str(o.lastDay),
    nightMs: num(o.nightMs),
    unlocked: numRec(o.unlocked),
    hidden: numRec(o.hidden),
    seen: (() => {
      const out: Record<string, boolean> = {};
      for (const [k, x] of Object.entries(rec(o.seen))) if (x) out[k] = true;
      return out;
    })(),
    counters: {
      dayMs: numRec(c.dayMs),
      daySongs: arrRec(c.daySongs),
      songPlays: numRec(c.songPlays),
      songMs: numRec(c.songMs),
    },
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
 * 19 个隐藏成就（条件不展示，用户只能看到「???」）。
 * 条件判定在 `checkHidden`，与这里的 id 一一对应。
 * 材质/星标（初稿，待用户确认）：
 *   容易（银）: h6 百歌行者 2★ / h9 三日之约 2★ / h10 一周不辍 2★ / h13 一日沉迷 2★
 *   中等（金）: h1 音乐考古学家 3★ / h2 七日乐评 3★ / h3 万卷乐评 3★ / h7 五百唱片 3★ / h11 月度常客 3★ / h14 一日五十曲 3★ / h15 夜猫听众 3★ / h16 单曲循环 3★ / h18 百歌七日 4★
 *   高难（铂金）: h4 深夜档案馆 4★ / h5 五万分钟 5★ / h8 千曲藏馆 4★ / h12 一年四季 5★ / h17 深夜乐评 5★ / h19 千曲百日 5★
 */
export const HIDDEN_ACHIEVEMENTS: HiddenAchievement[] = [
  { id: "h1", name: "音乐考古学家", honor: { tier: "gold", stars: 3 }, condition: "累计播放 200 小时，且听过 300 首不同歌曲" },
  { id: "h2", name: "七日乐评", honor: { tier: "gold", stars: 3 }, condition: "累计播放 200 小时，且连续 7 天有播放" },
  { id: "h3", name: "万卷乐评", honor: { tier: "gold", stars: 3 }, condition: "累计播放 200 小时，且听过 500 首不同歌曲" },
  { id: "h4", name: "深夜档案馆", honor: { tier: "platinum", stars: 4 }, condition: "累计播放 1000 小时" },
  { id: "h5", name: "五万分钟", honor: { tier: "platinum", stars: 5 }, condition: "累计播放 5000 小时" },
  { id: "h6", name: "百歌行者", honor: { tier: "silver", stars: 2 }, condition: "听过 100 首不同歌曲" },
  { id: "h7", name: "五百唱片", honor: { tier: "gold", stars: 3 }, condition: "听过 500 首不同歌曲" },
  { id: "h8", name: "千曲藏馆", honor: { tier: "platinum", stars: 4 }, condition: "听过 1000 首不同歌曲" },
  { id: "h9", name: "三日之约", honor: { tier: "silver", stars: 2 }, condition: "连续 3 天有播放" },
  { id: "h10", name: "一周不辍", honor: { tier: "silver", stars: 2 }, condition: "连续 7 天有播放" },
  { id: "h11", name: "月度常客", honor: { tier: "gold", stars: 3 }, condition: "连续 30 天有播放" },
  { id: "h12", name: "一年四季", honor: { tier: "platinum", stars: 5 }, condition: "连续 365 天有播放" },
  { id: "h13", name: "一日沉迷", honor: { tier: "silver", stars: 2 }, condition: "单日累计播放 4 小时" },
  { id: "h14", name: "一日五十曲", honor: { tier: "gold", stars: 3 }, condition: "单日听过 50 首不同歌曲" },
  { id: "h15", name: "夜猫听众", honor: { tier: "gold", stars: 3 }, condition: "22:00–04:00 时段累计播放 10 小时" },
  { id: "h16", name: "单曲循环", honor: { tier: "gold", stars: 3 }, condition: "同一首歌累计播放 20 次（或 5 小时）" },
  { id: "h17", name: "深夜乐评", honor: { tier: "platinum", stars: 5 }, condition: "累计播放 200 小时、连续 7 天、听过 300 首" },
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
/** 单曲累计播放次数最大值 */
function maxSongPlays(d: AchievementData): number {
  let m = 0;
  for (const v of Object.values(d.counters.songPlays)) if (v > m) m = v;
  return m;
}

/** 隐藏成就条件判定（是否达成） */
export function checkHidden(id: string, d: AchievementData): boolean {
  const hours = d.listeningMs / HOUR;
  const uniq = d.uniqueSongs.length;
  const streak = d.streakDays;
  switch (id) {
    case "h1": return hours >= 200 && uniq >= 300;
    case "h2": return hours >= 200 && streak >= 7;
    case "h3": return hours >= 200 && uniq >= 500;
    case "h4": return hours >= 1000;
    case "h5": return hours >= 5000;
    case "h6": return uniq >= 100;
    case "h7": return uniq >= 500;
    case "h8": return uniq >= 1000;
    case "h9": return streak >= 3;
    case "h10": return streak >= 7;
    case "h11": return streak >= 30;
    case "h12": return streak >= 365;
    case "h13": return maxDayMs(d) >= 4 * HOUR;
    case "h14": return maxDaySongs(d) >= 50;
    case "h15": return d.nightMs >= 10 * HOUR;
    case "h16": {
      const maxMs = Object.values(d.counters.songMs).reduce((m, v) => (v > m ? v : m), 0);
      return maxSongPlays(d) >= 20 || maxMs >= 5 * HOUR;
    }
    case "h17": return hours >= 200 && streak >= 7 && uniq >= 300;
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

/** 单次 tick 采样：只有 playing 才累计，返回是否有变化 */
export function applyPlaySample(d: AchievementData, s: PlaySample): void {
  if (!s.playing || s.deltaMs <= 0) return;
  // 异常间隔保护（休眠/切后台恢复后一次性大跳）→ 不计
  const delta = Math.min(s.deltaMs, 5000);
  const day = localDayKey(s.now);

  d.listeningMs += delta;
  d.counters.dayMs[day] = (d.counters.dayMs[day] ?? 0) + delta;
  if (isNight(s.now)) d.nightMs += delta;

  advanceStreak(d, day);

  if (s.songId) {
    if (!d.uniqueSongs.includes(s.songId)) d.uniqueSongs.push(s.songId);
    const ds = d.counters.daySongs[day] ?? (d.counters.daySongs[day] = []);
    if (!ds.includes(s.songId)) ds.push(s.songId);
    // 单曲次数：只在「歌换了 / 本次播放轮次开始」时 +1，由 sampling 外的 started 事件处理
    d.counters.songMs[s.songId] = (d.counters.songMs[s.songId] ?? 0) + delta;
  }
}

/** 一首歌开始播放（每次进入 playIndex 或循环重播时调用）→ 单曲次数 +1 */
export function recordPlayStart(d: AchievementData, songId: string): void {
  if (!songId) return;
  d.counters.songPlays[songId] = (d.counters.songPlays[songId] ?? 0) + 1;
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
    if (d.streakDays >= t.threshold && !d.unlocked[t.id]) {
      d.unlocked[t.id] = now;
      out.push({ id: t.id, kind: "streak", name: t.name, honor: tierHonor("streak", t.level) });
    }
  }
  for (const h of HIDDEN_ACHIEVEMENTS) {
    if (!d.hidden[h.id] && checkHidden(h.id, d)) {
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
