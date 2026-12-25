import { create } from "zustand";

export type ToastKind = "info" | "success" | "error";

export interface Toast {
  id: number;
  kind: ToastKind;
  message: string;
  /** 相同消息连续出现时的次数（合并成一条，不刷屏） */
  count: number;
}

interface ToastState {
  items: Toast[];
  /** 屏幕中央提示（用户正在操作时容易漏掉底部 toast） */
  centerItems: Toast[];
  push(message: string, kind?: ToastKind): void;
  pushCenter(message: string, kind?: ToastKind): void;
  dismiss(id: number): void;
  dismissCenter(id: number): void;
}

let seq = 0;
const itemTimers = new Map<number, number>();
const centerTimers = new Map<number, number>();

function scheduleRemoval(
  timers: Map<number, number>,
  id: number,
  delayMs: number,
  remove: (id: number) => void
) {
  const prev = timers.get(id);
  if (prev !== undefined) window.clearTimeout(prev);
  const t = window.setTimeout(() => {
    timers.delete(id);
    remove(id);
  }, delayMs);
  timers.set(id, t);
}

export const useToasts = create<ToastState>((set) => ({
  items: [],
  push(message, kind = "info") {
    // 🔴 相同文案 + 同类型不新增，只把计数 +1 并续期自动消失时间。
    const list = useToasts.getState().items;
    const dup = list.find((t) => t.message === message && t.kind === kind);
    const delayMs = kind === "error" ? 5200 : 3200;
    if (dup) {
      set((s) => ({
        items: s.items.map((t) =>
          t.id === dup.id ? { ...t, count: t.count + 1 } : t
        ),
      }));
      scheduleRemoval(itemTimers, dup.id, delayMs, (id) => {
        set((s) => ({ items: s.items.filter((t) => t.id !== id) }));
      });
      return;
    }
    const id = ++seq;
    const next = [...list, { id, kind, message, count: 1 }].slice(-3);
    // 超出 3 条上限被挤掉的老提示，清掉对应定时器避免无用回调堆积
    for (const dropped of [...list].filter((t) => !next.some((n) => n.id === t.id))) {
      const tm = itemTimers.get(dropped.id);
      if (tm !== undefined) window.clearTimeout(tm);
      itemTimers.delete(dropped.id);
    }
    set({ items: next });
    scheduleRemoval(itemTimers, id, delayMs, (tid) => {
      set((s) => ({ items: s.items.filter((t) => t.id !== tid) }));
    });
  },
  centerItems: [],
  pushCenter(message, kind = "info") {
    const delayMs = kind === "error" ? 4200 : 2600;
    const cur = useToasts.getState().centerItems;
    const dup = cur.find((t) => t.message === message && t.kind === kind);
    if (dup) {
      set((s) => ({
        centerItems: s.centerItems.map((t) =>
          t.id === dup.id ? { ...t, count: t.count + 1 } : t
        ),
      }));
      // 🔴 定时器必须绑定**已存在的 dup.id**（旧代码捕获新 ++seq id → 永远删不到，居中提示永久残留）
      scheduleRemoval(centerTimers, dup.id, delayMs, (tid) => {
        set((s) => ({ centerItems: s.centerItems.filter((t) => t.id !== tid) }));
      });
      return;
    }
    const id = ++seq;
    const next = [...cur, { id, kind, message, count: 1 }].slice(-2);
    for (const dropped of cur.filter((t) => !next.some((n) => n.id === t.id))) {
      const tm = centerTimers.get(dropped.id);
      if (tm !== undefined) window.clearTimeout(tm);
      centerTimers.delete(dropped.id);
    }
    set({ centerItems: next });
    scheduleRemoval(centerTimers, id, delayMs, (tid) => {
      set((s) => ({ centerItems: s.centerItems.filter((t) => t.id !== tid) }));
    });
  },
  dismiss(id) {
    const tm = itemTimers.get(id);
    if (tm !== undefined) window.clearTimeout(tm);
    itemTimers.delete(id);
    set((s) => ({ items: s.items.filter((t) => t.id !== id) }));
  },
  dismissCenter(id) {
    const tm = centerTimers.get(id);
    if (tm !== undefined) window.clearTimeout(tm);
    centerTimers.delete(id);
    set((s) => ({ centerItems: s.centerItems.filter((t) => t.id !== id) }));
  },
}));

export const toast = {
  info: (m: string) => useToasts.getState().push(m, "info"),
  success: (m: string) => useToasts.getState().push(m, "success"),
  error: (m: string) => useToasts.getState().push(m, "error"),
  /** 屏幕中央提示（搜索页「在线收听」等操作结果用，确保用户能看见） */
  center: {
    info: (m: string) => useToasts.getState().pushCenter(m, "info"),
    success: (m: string) => useToasts.getState().pushCenter(m, "success"),
    error: (m: string) => useToasts.getState().pushCenter(m, "error"),
  },
};
