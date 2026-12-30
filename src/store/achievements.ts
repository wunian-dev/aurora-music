/**
 * 成就状态 store（zustand）：加载 / 实时累计 / 解锁 / 落盘 / 重置。
 *
 * 与播放功能的边界：
 * - player.ts 的 tick 只调用 `noteTick(...)` / `noteSongStart(...)` / `notePause()` 三个入口；
 * - 本模块不改播放/队列/歌词任何状态；
 * - 全部逻辑 try/catch 兜底，异常只写 console，绝不影响播放；
 * - 数据独立落盘 achievements.json（Rust 命令），不碰 settings.json；
 * - 为了不在每个 tick 触发整棵 UI 重渲染：累计对象原地修改，每 2 秒才发一次
 *   shallow 通知 `setTick`，面板按需读取快照。
 */
import { create } from "zustand";
import { api } from "@/lib/api";
import { toast } from "@/store/toast";
import { celebrateUnlock } from "@/store/achievementCelebration";
import {
  applyPlaySample,
  evaluateUnlocks,
  markSeen as markSeenInPlace,
  normalizeData,
  pruneCounters,
  recordSongMeta,
  settleSession,
  type AchievementData,
  type SessionProgress,
  type UnlockEvent,
} from "@/lib/achievements";

function freshData(): AchievementData {
  // 不能 {...EMPTY_DATA} 浅拷贝：会把 EMPTY_DATA 的 unlocked/hidden/seen 引用共享出去并原地污染
  return {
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
}

interface AchievementsState {
  loaded: boolean;
  /** 数据对象（原地更新；不要直接依赖它做渲染，订阅 tick 代替） */
  data: AchievementData;
  /** 节流通知计数：每 2 秒 / 每次解锁 +1，面板按它刷新 */
  tick: number;
  /** 最近一次解锁事件 */
  lastUnlock: { event: UnlockEvent; at: number } | null;
  hydrate(): Promise<void>;
  reset(): Promise<void>;
  /** 点开详情卡 → 标记该成就已读（红点消失），并立即落盘 */
  markSeen(id: string): void;
}

export const useAchievements = create<AchievementsState>((set, get) => ({
  loaded: false,
  data: freshData(),
  tick: 0,
  lastUnlock: null,

  async hydrate() {
    // 🔴 加载失败绝不能把 loaded 设为 true：否则之后 noteSongStart/noteTick 会
    //    往空数据里累计，20 秒后 flush 把空数据写回 achievements.json ——
    //    旧成就被永久覆盖（用户实测：更新版本后成就被清零）。
    //    失败时重试几次；仍失败就保持 loaded=false（不统计、不写盘，等下次启动）。
    for (let attempt = 0; attempt < 4; attempt++) {
      try {
        const raw = await api.achievementsGet();
        const data = normalizeData(raw);
        pruneCounters(data);
        set({ data, loaded: true, tick: get().tick + 1 });
        return;
      } catch (e) {
        console.warn(`[achievements] 加载失败（第 ${attempt + 1} 次）`, e);
        await new Promise((r) => window.setTimeout(r, 250 * (attempt + 1)));
      }
    }
    console.warn("[achievements] 加载始终失败：本次会话不统计、不写盘（保护已有成就数据）");
  },

  async reset() {
    try {
      await api.achievementsReset();
    } catch (e) {
      // 后端失败时绝不清内存（否则随后的自动落盘会把空数据写回磁盘）
      logErr("[achievements] 重置失败，保留原成就数据", e);
      toast.error(`重置成就失败：${e instanceof Error ? e.message : String(e)}`);
      return;
    }
    notePause();
    resetSession();
    set({ data: freshData(), lastUnlock: null, tick: get().tick + 1 });
    // 立即把干净的空数据写盘（覆盖后端写入的空对象），杜绝旧 .bak 或旧快照复活
    await flush();
  },

  markSeen(id: string) {
    try {
      const st = get();
      const changed = markSeenInPlace(st.data, id);
      if (!changed) return;
      set({ tick: st.tick + 1 });
      scheduleSave(true); // 立即写盘：重启后红点状态要保持
    } catch (e) {
      console.warn("[achievements] markSeen 异常", e);
    }
  },
}));

// ---------------------------------------------------------------- 实时采集（外部入口）

let lastTickAt = 0;
let lastPos: number | null = null;
let lastTickSongId = "";
let saveTimer = 0;
let uiTimer = 0;
/** 当前播放轮次会话：用于「次数 / 不同歌曲」有效播放门槛（暂停不清零，切歌开启新一轮） */
let sess: SessionProgress = { songId: "", ms: 0, countedUnique: false, countedPlay: false };
let lastDurationMs = 0;

function resetSession(): void {
  sess = { songId: "", ms: 0, countedUnique: false, countedPlay: false };
}

function logErr(msg: string, e: unknown) {
  console.warn(msg, e);
  void api.nativeLog(`${msg}: ${String((e as Error)?.message || e)}`).catch(() => {});
}

function getData(): AchievementData {
  return useAchievements.getState().data;
}

/** 写盘节流：最多每 20 秒落一次盘（解锁时立即写） */
function scheduleSave(immediate = false) {
  if (immediate) {
    window.clearTimeout(saveTimer);
    saveTimer = 0;
    flush();
    return;
  }
  if (saveTimer) return;
  saveTimer = window.setTimeout(() => {
    saveTimer = 0;
    flush();
  }, 20_000);
}

let flushChain: Promise<unknown> = Promise.resolve();

function flush(): Promise<void> {
  try {
    // 🔴 没成功加载过就绝不写盘：空数据写回去会把历史成就覆盖掉
    if (!useAchievements.getState().loaded) return Promise.resolve();
    // 传**深拷贝快照**并串成 Promise 链：避免并发两次写盘中旧快照后落盘覆盖新快照
    const snap = JSON.parse(JSON.stringify(getData())) as Record<string, unknown>;
    flushChain = flushChain
      .catch(() => undefined)
      .then(() => api.achievementsSet(snap))
      .catch((e) => {
        console.warn("[achievements] 保存失败", e);
      });
    return flushChain as Promise<void>;
  } catch (e) {
    console.warn("[achievements] 保存异常", e);
    return Promise.resolve();
  }
}

/** 延迟 2 秒通知 UI 刷新一次（合并高频 tick 更新） */
function scheduleUiNotify() {
  if (uiTimer) return;
  uiTimer = window.setTimeout(() => {
    uiTimer = 0;
    const st = useAchievements.getState();
    useAchievements.setState({ tick: st.tick + 1 });
  }, 2000);
}

/**
 * 解锁提示：统一用自绘奖杯庆祝动画（屏幕中央），
 * 材质（银/金/铂金）与星标 1~5 颗由 honor 决定，撒花面积按星标数分级；队列串行播放。
 */
function announce(events: UnlockEvent[]) {
  for (const ev of events) {
    celebrateUnlock({
      id: ev.id,
      name: ev.name,
      tier: ev.honor.tier,
      stars: ev.honor.stars,
      kind: ev.kind,
    });
  }
}

/** 一首歌起播成功（playIndex 的 playFile 成功后 / 单曲循环重播时由 player.ts 调用）：
 *  开启新一轮会话并记录歌名/歌手快照；单曲次数在达到有效播放门槛或自然播完时才 +1，防秒切刷次数。 */
export function noteSongStart(songId: string, title?: string, artist?: string) {
  try {
    if (!songId) return;
    const st = useAchievements.getState();
    if (!st.loaded) return;
    sess = { songId, ms: 0, countedUnique: false, countedPlay: false };
    lastDurationMs = 0;
    recordSongMeta(st.data, songId, title, artist);
    const events = evaluateUnlocks(st.data, Date.now());
    if (events.length) {
      announce(events);
      useAchievements.setState({
        tick: st.tick + 1,
        lastUnlock: { event: events[events.length - 1], at: Date.now() },
      });
      scheduleSave(true);
    } else {
      scheduleUiNotify();
      scheduleSave();
    }
  } catch (e) {
    console.warn("[achievements] noteSongStart 异常", e);
  }
}

/** 自然播完当前曲目（player.ts 的 EOF 分支调用）：结算本轮会话，短曲自然听完也算一次有效播放 */
export function noteTrackFinished(songId?: string) {
  try {
    const st = useAchievements.getState();
    if (!st.loaded) return;
    const id = songId || sess.songId;
    if (!id || sess.songId !== id) return;
    const changed = settleSession(st.data, sess, Date.now(), lastDurationMs, true);
    if (!changed) return;
    const events = evaluateUnlocks(st.data, Date.now());
    if (events.length) {
      announce(events);
      useAchievements.setState({
        tick: st.tick + 1,
        lastUnlock: { event: events[events.length - 1], at: Date.now() },
      });
    }
    useAchievements.setState({ tick: useAchievements.getState().tick + 1 });
    scheduleSave(true);
  } catch (e) {
    console.warn("[achievements] noteTrackFinished 异常", e);
  }
}

/**
 * 引擎 tick：每 100ms 一次。只在真实播放时累计（A 方案）。
 * 注意：`playing` 由调用方传入（已考虑切歌/拖动屏蔽窗口）。
 */
export function noteTick(playing: boolean, songId: string, positionMs?: number, durationMs?: number) {
  try {
    const now = performance.now();
    const pos = typeof positionMs === "number" && Number.isFinite(positionMs) ? positionMs : null;
    const rawDelta = lastTickAt ? now - lastTickAt : 0;
    if (typeof durationMs === "number" && durationMs > 0) lastDurationMs = durationMs;
    // 严格校验位置连续性：切歌/seek 跳变时不把跨度计入播放时长，只重锚采样基准
    if (pos !== null && lastPos !== null && lastTickSongId === songId && lastTickSongId !== "") {
      const adv = pos - lastPos;
      if (adv < -500 || adv > Math.max(2000, rawDelta * 4)) {
        lastTickAt = now;
        lastPos = pos;
        return;
      }
    }
    lastTickAt = now;
    lastPos = pos;
    lastTickSongId = songId;
    if (songId && sess.songId !== songId) {
      sess = { songId, ms: 0, countedUnique: false, countedPlay: false };
    }
    if (!playing || rawDelta <= 0) return;
    const deltaMs = Math.min(rawDelta, 5000);

    const st = useAchievements.getState();
    if (!st.loaded) return;
    applyPlaySample(st.data, { deltaMs, songId, playing: true, now: Date.now() });
    if (songId) {
      sess.ms += deltaMs;
      settleSession(st.data, sess, Date.now(), durationMs && durationMs > 0 ? durationMs : lastDurationMs, false);
    }
    const events = evaluateUnlocks(st.data, Date.now());
    if (events.length) {
      announce(events);
      useAchievements.setState({
        tick: st.tick + 1,
        lastUnlock: { event: events[events.length - 1], at: Date.now() },
      });
      scheduleSave(true);
    } else {
      scheduleUiNotify();
      scheduleSave();
    }
  } catch (e) {
    logErr("[achievements] noteTick 异常", e);
  }
}

/** 切歌/暂停/停止时调用：重置采样时钟，避免把停顿间隔算成播放时长 */
export function notePause() {
  lastTickAt = 0;
  lastPos = null;
  lastTickSongId = "";
}

/** 退出前尽力落盘（player.ts 的 exit flush 可调用；失败也只记日志） */
export function flushAchievementsNow(): Promise<void> {
  window.clearTimeout(saveTimer);
  saveTimer = 0;
  return flush();
}

/** 面板读快照（供 UI 使用；返回浅拷贝，避免直接改到内部对象） */
export function snapshotData(): AchievementData {
  return JSON.parse(JSON.stringify(getData())) as AchievementData;
}
