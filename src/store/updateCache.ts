/**
 * 更新说明本地缓存的前端唯一状态源。
 *
 * 打开应用 / 打开 AU「关于」弹窗只调 `refreshLocal()`（后端纯内存/本地快照，**0 网络请求**），
 * 并订阅后端 `update-cache-changed` 事件实时同步。
 *
 * 只有用户显式点击「检查更新」按钮时才调 `runManualCheck()`（走后端统一检测：20s 防连点 +
 * 在飞去重，检测到新版本时直接复用检测结果正文落盘，0 额外说明拉取请求）。
 */
import { create } from "zustand";
import { api } from "@/lib/api";
import type { UpdateCacheSnapshot, UpdateCheck } from "@/lib/types";

interface UpdateCacheState extends UpdateCacheSnapshot {
  /** 前端手动检查在飞标志（连点守卫） */
  checking: boolean;
  applySnapshot(snap: UpdateCacheSnapshot): void;
  /** 纯本地读取缓存（零网络） */
  refreshLocal(): Promise<void>;
  /** 手动联网检查新版本（强制取最新，带前端在飞守卫 + 后端 20s 防连点/限流退避） */
  runManualCheck(): Promise<UpdateCheck | null>;
}

let localSeq = 0;

export const useUpdateCache = create<UpdateCacheState>((set, get) => ({
  currentVersion: "",
  currentNotes: "",
  currentPublished: "",
  currentUrl: "",
  pendingUpdate: null,
  lastCheckAt: 0,
  isChecking: false,
  checking: false,

  applySnapshot(snap) {
    if (!snap || typeof snap !== "object") return;
    set({
      currentVersion: typeof snap.currentVersion === "string" ? snap.currentVersion : "",
      currentNotes: typeof snap.currentNotes === "string" ? snap.currentNotes : "",
      currentPublished: typeof snap.currentPublished === "string" ? snap.currentPublished : "",
      currentUrl: typeof snap.currentUrl === "string" ? snap.currentUrl : "",
      pendingUpdate:
        snap.pendingUpdate && snap.pendingUpdate.check === "update" ? snap.pendingUpdate : null,
      lastCheckAt: Number(snap.lastCheckAt) || 0,
      isChecking: Boolean(snap.isChecking),
    });
  },

  async refreshLocal() {
    const seq = ++localSeq;
    try {
      const snap = await api.getUpdateNotesCache();
      if (seq === localSeq) get().applySnapshot(snap);
    } catch (e) {
      void api.nativeLog(`[更新说明] 读取本地更新缓存失败: ${e}`).catch(() => {});
    }
  },

  async runManualCheck() {
    if (get().checking) return null;
    set({ checking: true });
    try {
      const r = await api.updateCheck();
      await get().refreshLocal();
      return r;
    } catch (e) {
      void api.nativeLog(`[更新说明] 手动检查更新失败: ${e}`).catch(() => {});
      return null;
    } finally {
      set({ checking: false });
    }
  },
}));
