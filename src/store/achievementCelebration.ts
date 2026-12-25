/**
 * 成就达成庆祝动画的触发队列：
 * - 解锁时（新达成）或成就页点击「播放达成动画」时，都往这里 push；
 * - 同一时刻只展示一个，播放完成后播下一个（队列上限 4，防刷屏）；
 * - 点击频次限制：同一成就 3 秒内只能触发一次，否则忽略（避免连点拖垮播放器）。
 */
import { create } from "zustand";

/** 奖杯材质：银（容易）/ 金（中等）/ 铂金（高难） */
export type TrophyTierKey = "silver" | "gold" | "platinum";

export interface CelebrationItem {
  id: string;
  name: string;
  /** 奖杯材质（决定奖杯颜色 + 彩带颜色） */
  tier: TrophyTierKey;
  /** 星标数 1~5（越难越多，决定星标个数与撒花面积） */
  stars: 1 | 2 | 3 | 4 | 5;
  kind: "time" | "songs" | "streak" | "hidden";
  /** 本次是否为"回放"（用户手动点击播放，不是刚解锁） */
  replay?: boolean;
  /** 每次触发递增的序号：同 id 连播也能触发 AnimatePresence 重播 */
  token?: number;
}

interface CelebrationState {
  queue: CelebrationItem[];
  /** 入队（去重：队列里已有同一个则不重复加） */
  enqueue(item: CelebrationItem): void;
  /** 队首播完后出队 */
  dequeue(): void;
  clear(): void;
}

let seq = 0;

export const useCelebration = create<CelebrationState>((set) => ({
  queue: [],
  enqueue(item) {
    set((s) => {
      if (s.queue.some((q) => q.id === item.id)) return s;
      // 队列满 4 条时丢弃新进来的项，保留队首和更早排队的项（原来 slice(-4) 会把最旧待播挤掉）
      if (s.queue.length >= 4) return s;
      return { queue: [...s.queue, { ...item, token: ++seq }] };
    });
  },
  dequeue() {
    set((s) => ({ queue: s.queue.slice(1) }));
  },
  clear() {
    set({ queue: [] });
  },
}));

// 同一成就点击频次限制：3 秒内只给播一次
const lastPlayed = new Map<string, number>();
const RATE_LIMIT_MS = 3000;

/** 尝试触发一次庆祝；被限流或合并返回 false */
export function triggerCelebration(item: CelebrationItem): boolean {
  const now = Date.now();
  const last = lastPlayed.get(item.id) ?? 0;
  if (now - last < RATE_LIMIT_MS) return false;
  lastPlayed.set(item.id, now);
  useCelebration.getState().enqueue(item);
  return true;
}

/** 新解锁（非回放）的庆祝入口 */
export function celebrateUnlock(item: Omit<CelebrationItem, "replay" | "token">): boolean {
  return triggerCelebration({ ...item, replay: false });
}
