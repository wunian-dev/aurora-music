/**
 * 队列栏「本地 + 网络」混合搜索的纯函数规则（无 React / DOM 依赖，供 node 自检）。
 */
import type { SearchResult } from "@/lib/types";

export type OnlineScope = "all" | "local" | "online";

export const ONLINE_TOP_LIMIT = 8;
export const ONLINE_DEBOUNCE_MS = 350;

export const SCOPE_OPTIONS: { key: OnlineScope; label: string }[] = [
  { key: "all", label: "全部" },
  { key: "local", label: "仅本地" },
  { key: "online", label: "仅网络" },
];

/**
 * 决定当前是否发起网络搜索，返回用于搜索的清洗后关键词（不搜返回 ""）。
 * 规则：搜索栏打开 + 非「仅本地」范围 + 非空关键词，三者缺一不可。
 */
export function onlineSearchTarget(open: boolean, scope: OnlineScope, query: string): string {
  if (!open || scope === "local") return "";
  return query.trim();
}

function norm(s: string): string {
  return s.trim().toLowerCase().replace(/\s+/g, "");
}

export interface LibraryKeys {
  /** 规范化后的 `歌名||歌手` 精确键 */
  exact: Set<string>;
  /** 仅规范化歌名（用于歌手字段一侧为空时的兜底） */
  titles: Set<string>;
}

export function buildLibraryKeys(songs: ReadonlyArray<{ title: string; artist: string }>): LibraryKeys {
  const exact = new Set<string>();
  const titles = new Set<string>();
  for (const s of songs) {
    const t = norm(s.title);
    if (!t) continue;
    titles.add(t);
    exact.add(`${t}||${norm(s.artist)}`);
  }
  return { exact, titles };
}

/**
 * 「库中已有」判定：歌名规范化相等且歌手一致（或一侧歌手为空时按歌名匹配）。
 * 结果不隐藏网络条目，只用于显示「库中已有」徽标。
 */
export function isAlreadyInLibrary(keys: LibraryKeys, title: string, artist: string): boolean {
  const t = norm(title);
  if (!t) return false;
  const a = norm(artist);
  if (exactHas(keys, t, a)) return true;
  if (!a || keys.exact.has(`${t}||`)) return keys.titles.has(t);
  return false;
}

function exactHas(keys: LibraryKeys, t: string, a: string): boolean {
  return keys.exact.has(`${t}||${a}`);
}

/** 网络段默认展示前 limit 条（保留原顺序，不过滤无音频行 —— 与完整搜索页一致压暗展示） */
export function topOnlineResults(results: SearchResult[], limit = ONLINE_TOP_LIMIT): SearchResult[] {
  return results.slice(0, Math.max(0, limit));
}

/** 回车兜底播放：取第一条能拿到音频（effectiveQuality 非 null）的网络结果 */
export function firstPlayableOnline(results: SearchResult[]): SearchResult | null {
  return results.find((r) => r.effectiveQuality !== null) ?? null;
}

// ---------------------------------------------------------------- 最近搜索历史与自动收起

/** settings 中的键名：存最近 5 次搜索词字符串数组 */
export const SEARCH_HISTORY_SETTING_KEY = "queueRecentSearches";
export const SEARCH_HISTORY_LIMIT = 5;
/** 光标离开搜索输入栏连续多少毫秒后自动收起搜索框 */
export const SEARCH_BLUR_CLOSE_MS = 10_000;

/** 从 settings 原始值解析历史：只收非空字符串、去首尾空白、大小写不敏感去重、最多 5 条 */
export function parseSearchHistory(raw: unknown): string[] {
  if (!Array.isArray(raw)) return [];
  const out: string[] = [];
  const seen = new Set<string>();
  for (const item of raw) {
    if (typeof item !== "string") continue;
    const t = item.trim();
    if (!t) continue;
    const k = norm(t);
    if (seen.has(k)) continue;
    seen.add(k);
    out.push(t);
    if (out.length >= SEARCH_HISTORY_LIMIT) break;
  }
  return out;
}

/** 新词入历史头部：去重（已有则移到最前）、截断到 5 条。无变化时返回原数组引用（避免触发多余写盘） */
export function pushSearchHistory(list: readonly string[], term: string): string[] {
  const t = term.trim();
  if (!t) return list as string[];
  const k = norm(t);
  const rest = list.filter((x) => norm(x) !== k);
  const next = [t, ...rest].slice(0, SEARCH_HISTORY_LIMIT);
  if (next.length === list.length && next.every((x, i) => x === list[i])) return list as string[];
  return next;
}

/** 删除指定历史词 */
export function removeSearchHistory(list: readonly string[], term: string): string[] {
  const k = norm(term.trim());
  const next = list.filter((x) => norm(x) !== k);
  return next.length === list.length ? (list as string[]) : next;
}

