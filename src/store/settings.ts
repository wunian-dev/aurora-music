import { create } from "zustand";
import { api } from "@/lib/api";

type Values = Record<string, unknown>;

const pending = new Map<string, number>();
let writeChain: Promise<void> = Promise.resolve();

/** 所有 settings 写盘串成一条队列：同 key 的旧值绝不后落盘覆盖新值 */
function enqueueWrite(key: string, value: unknown): Promise<void> {
  writeChain = writeChain
    .catch(() => undefined)
    .then(() => api.setSetting(key, value))
    .catch((e) => {
      console.warn(`[settings] 落盘失败 key=${key}`, e);
    });
  return writeChain;
}

interface SettingsState {
  values: Values;
  hydrate(values: Values): void;
  get<T>(key: string, fallback: T): T;
  set(key: string, value: unknown): void;
  /**
   * 立刻把还在防抖队列里的设置写盘，并等在飞的写盘队列排空。
   */
  flush(): Promise<void>;
}

export const useSettings = create<SettingsState>((set, get) => ({
  values: {},
  hydrate(values) {
    set({ values });
  },
  get<T>(key: string, fallback: T): T {
    const v = get().values[key];
    return (v === undefined || v === null ? fallback : v) as T;
  },
  set(key, value) {
    set((s) => ({ values: { ...s.values, [key]: value } }));
    const timer = pending.get(key);
    if (timer) window.clearTimeout(timer);
    pending.set(
      key,
      window.setTimeout(() => {
        pending.delete(key);
        // 以触发时的最新值为准（防抖期间若又被 set 已重新挂起定时器）
        void enqueueWrite(key, get().values[key]);
      }, 320)
    );
  },
  async flush() {
    const jobs: Promise<void>[] = [];
    pending.forEach((timer, key) => {
      window.clearTimeout(timer);
      jobs.push(enqueueWrite(key, get().values[key]));
    });
    pending.clear();
    await writeChain;
    await Promise.all(jobs);
  },
}));
