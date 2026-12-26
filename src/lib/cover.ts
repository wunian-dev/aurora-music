import { create } from "zustand";
import { api } from "@/lib/api";

/**
 * 封面解析：**前端只消费 data: URL**。
 *
 * 三条来源，对外完全一致：
 * - `local`：本地文件内嵌封面（Rust 侧 lofty 读出 base64）
 * - `remote`：远程 URL（后端代取，带 Referer / 认证，避免 img 直连 403）
 * - `none`：确实没有图 → 交给 AvatarFallback 用首字母兜底
 *
 * 为什么集中在这里而不是各组件各自 invoke：
 * 1. 同一个封面在播放栏、队列、下载面板同时出现，必须共用一次请求
 * 2. Tauri IPC 是异步的，组件卸载后 setState 会炸 —— 缓存 + 订阅更安全
 */

export type CoverSource = "local" | "remote" | "none";

export interface CoverEntry {
  /** data: URL；`none` 时为 undefined */
  url?: string;
  source: CoverSource;
  /** 正在请求 */
  loading: boolean;
}

interface CoverState {
  entries: Record<string, CoverEntry>;
  /** 本地文件封面（按文件路径） */
  loadLocal(path: string, meta?: { name?: string; artist?: string; album?: string }): void;
  /** 远程封面（按 URL + Referer） */
  loadRemote(url: string, referer?: string): void;
}

/** 确认没有封面 / 请求失败过的 key：不再重复请求（否则每次渲染都打一次 IPC） */
const negative = new Map<string, true>();
/** 已经在飞的请求 */
const inflight = new Set<string>();
/** 有 URL 的封面 key 按最近写入排序，用于容量上限淘汰 */
const lruOrder = new Map<string, number>();
let lruSeq = 0;
const MAX_CACHED_COVERS = 400;
const MAX_NEGATIVE = 1000;

function negHas(key: string): boolean {
  return negative.has(key);
}
function negAdd(key: string) {
  if (negative.has(key)) negative.delete(key);
  negative.set(key, true);
  while (negative.size > MAX_NEGATIVE) {
    const first = negative.keys().next().value as string | undefined;
    if (first === undefined) break;
    negative.delete(first);
  }
}
function writeEntry(set: (partial: Partial<CoverState>) => void, key: string, entry: CoverEntry) {
  // 原地写 entries 表 + 浅替换根状态：其他 key 的对象引用不变，未受影响的订阅组件不重渲染，
  // 也不再做每次 set 全量拷贝整个 map 的 O(N²)
  useCovers.getState().entries[key] = entry;
  if (entry.url) {
    lruOrder.delete(key);
    lruOrder.set(key, ++lruSeq);
    while (lruOrder.size > MAX_CACHED_COVERS) {
      const oldest = lruOrder.keys().next().value as string | undefined;
      if (oldest === undefined) break;
      lruOrder.delete(oldest);
      delete useCovers.getState().entries[oldest];
    }
  }
  set({});
}

const EMPTY: CoverEntry = { source: "none", loading: false };

export const useCovers = create<CoverState>((set, get) => ({
  entries: {},

  loadLocal(path, meta) {
    const key = `local:${path}`;
    if (!path) return;
    const cur = get().entries[key];
    if (cur && (cur.loading || cur.url)) return;
    if (inflight.has(key) || negHas(key)) return;
    inflight.add(key);
    writeEntry(set, key, { source: "local", loading: true });
    // 内嵌封面优先：先并行发起两路请求，但只要内嵌有图就立刻展示，绝不被慢的自定义音源 pic 拖住
    const fromEmbed = api.trackCover(path).catch((e) => {
      console.warn(`[cover] 读取本地封面失败 ${path}:`, e);
      return null;
    });
    const fromSrc = meta
      ? api
          .sourcesLocalPic(meta.name || "", meta.artist || "", meta.album || "", path)
          .catch(() => null)
      : Promise.resolve(null);
    fromEmbed
      .then(async (cover) => {
        const pick = cover?.dataBase64 ? cover : await fromSrc;
        writeEntry(set, key, pick?.dataBase64
          ? { url: `data:${pick.mime || "image/jpeg"};base64,${pick.dataBase64}`, source: "local", loading: false }
          : { source: "none", loading: false });
        if (!pick?.dataBase64) negAdd(key);
      })
      .catch(() => {
        negAdd(key);
        writeEntry(set, key, { source: "none", loading: false });
      })
      .finally(() => inflight.delete(key));
  },

  loadRemote(url, referer = "") {
    if (!url) return;
    const key = `remote:${url}`;
    const cur = get().entries[key];
    if (cur && (cur.loading || cur.url)) return;
    if (inflight.has(key) || negHas(key)) return;
    inflight.add(key);
    writeEntry(set, key, { source: "remote", loading: true });
    api
      .remoteCover(url, referer)
      .then((cover) => {
        writeEntry(set, key, cover?.dataBase64
          ? { url: `data:${cover.mime || "image/jpeg"};base64,${cover.dataBase64}`, source: "remote", loading: false }
          : { source: "none", loading: false });
        if (!cover?.dataBase64) negAdd(key);
      })
      .catch((e) => {
        console.warn(`[cover] 远程封面失败 ${url}:`, e);
        negAdd(key);
        writeEntry(set, key, { source: "none", loading: false });
      })
      .finally(() => inflight.delete(key));
  },
}));

/** 组件里用：订阅一条封面记录，并在首次渲染时触发加载 */
/** 在线歌补全封面后：清掉该路径的负缓存/旧条目，让组件重新拉一次封面 */
export function invalidateLocalCover(path: string) {
  if (!path) return;
  const key = `local:${path}`;
  negative.delete(key);
  lruOrder.delete(key);
  useCovers.getState().entries[key] = { source: "none", loading: false };
  useCovers.setState({});
}

/**
 * 预取本地封面：不等组件渲染、不等 IPC 往返排在切歌之后。
 * 供切歌路径在 `playIndex` 的 set() 之前调用 —— 封面请求与切歌重建并行发出，
 * 往往在首帧渲染时已经就绪，避免"先无图（渐变兜底）再出图"两次闪现。
 * 幂等：已有缓存/inflight 直接返回。
 */
export function prefetchLocalCover(
  path: string | undefined,
  meta?: { name?: string; artist?: string; album?: string }
): void {
  if (!path) return;
  useCovers.getState().loadLocal(path, meta);
}

export function useLocalCover(
  path: string | undefined,
  meta?: { name?: string; artist?: string; album?: string }
): CoverEntry {
  const entry = useCovers((s) => (path ? s.entries[`local:${path}`] ?? EMPTY : EMPTY));
  const load = useCovers((s) => s.loadLocal);
  if (path && !entry.url && !entry.loading && !negHas(`local:${path}`)) {
    // 在渲染中触发是安全的：loadLocal 里做了 inflight 去重
    queueMicrotask(() => load(path, meta));
  }
  return entry;
}

export function useRemoteCover(url: string | undefined, referer?: string): CoverEntry {
  const entry = useCovers((s) => (url ? s.entries[`remote:${url}`] ?? EMPTY : EMPTY));
  const load = useCovers((s) => s.loadRemote);
  if (url && !entry.url && !entry.loading && !negHas(`remote:${url}`)) {
    queueMicrotask(() => load(url, referer));
  }
  return entry;
}
