/**
 * 睡眠定时器（本地、纯前端、不持久化）。
 *
 * 两种模式：
 *  - 定时：N 分钟后暂停播放（`endAt` 毫秒时间戳）
 *  - 播完当前歌：当前曲目播完那一刻暂停，不自动切下一首
 *
 * 与播放器边界：
 *  - 到点只调用 `usePlayer.getState().toggle()`（仅在播放中时）暂停；
 *  - 播完当前歌：player 的 `handleEnded` 调用 `consumeEndOfTrack()`，返回 true
 *    时直接暂停不切下一首。
 */
import { create } from "zustand";
import { usePlayer } from "./player";
import { toast } from "./toast";

type Mode = "off" | "duration" | "end";

interface SleepState {
  mode: Mode;
  /** 定时模式的目标时间戳（ms）；播完当前歌模式为 0 */
  endAt: number;
  /** 剩余毫秒（仅用于 UI 刷新，由内部秒表更新） */
  remainMs: number;
  /** 开启/取消 */
  setMinutes(minutes: number): void;
  setEndOfTrack(): void;
  cancel(): void;
  /** 每秒由 store 内部 tick 更新；在 App 挂载时启动一次 */
  tick(): void;
  /** player 的 handleEnded 在即将切下一首时调用：返回 true 表示「播完当前歌」模式已触发暂停 */
  consumeEndOfTrack(): boolean;
}

let timer: number | null = null;
/** 「播完当前歌」模式锁定的曲目 id：手动切到别的歌时自动取消旧曲定时 */
let endSongId = "";

function clearTimer() {
  if (timer !== null) {
    window.clearInterval(timer);
    timer = null;
  }
}

function ensureTimer() {
  clearTimer();
  timer = window.setInterval(() => {
    const s = useSleepTimer.getState();
    if (s.mode === "off") {
      clearTimer();
      return;
    }
    s.tick();
  }, 1000);
}

export const useSleepTimer = create<SleepState>((set, get) => ({
  mode: "off",
  endAt: 0,
  remainMs: 0,

  setMinutes(minutes) {
    const ms = Math.max(1, Math.round(minutes)) * 60_000;
    const endAt = Date.now() + ms;
    set({ mode: "duration", endAt, remainMs: ms });
    ensureTimer();
    toast.info(`睡眠定时：${minutes} 分钟后暂停播放`);
  },

  setEndOfTrack() {
    endSongId = usePlayer.getState().current()?.id ?? "";
    set({ mode: "end", endAt: 0, remainMs: 0 });
    ensureTimer();
    toast.info("睡眠定时：当前歌曲播完后暂停");
  },

  cancel() {
    clearTimer();
    set({ mode: "off", endAt: 0, remainMs: 0 });
    toast.info("已取消睡眠定时");
  },

  tick() {
    const { mode, endAt } = get();
    if (mode === "duration") {
      const remain = endAt - Date.now();
      if (remain <= 0) {
        clearTimer();
        set({ mode: "off", endAt: 0, remainMs: 0 });
        const p = usePlayer.getState();
        // 只在播放中时暂停；已暂停则什么都不做
        if (p.playing) p.toggle();
        toast.info("睡眠定时：已暂停播放");
      } else {
        set({ remainMs: remain });
      }
    } else if (mode === "end") {
      // 播完当前歌：由 player 的 handleEnded 调 consumeEndOfTrack() 触发。
      // 手动暂停时保留定时（用户恢复播放后仍希望播完就睡）；
      // 曲目被移除/显式停止或切到别的歌时取消该定时。
      const p = usePlayer.getState();
      const curId = p.current()?.id ?? "";
      const switched = Boolean(endSongId && curId && endSongId !== curId);
      if (switched || (!p.playing && !p.playingId)) {
        clearTimer();
        endSongId = "";
        set({ mode: "off", endAt: 0, remainMs: 0 });
      }
    }
  },

  consumeEndOfTrack() {
    const { mode } = get();
    if (mode !== "end") return false;
    clearTimer();
    endSongId = "";
    set({ mode: "off", endAt: 0, remainMs: 0 });
    return true;
  },
}));
