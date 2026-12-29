import { emitTo, listen } from "@tauri-apps/api/event";
import { useCallback, useEffect, useRef } from "react";
import { api } from "@/lib/api";
import { usePlayer } from "@/store/player";
import { useSettings } from "@/store/settings";

/**
 * 主窗口 → 桌面歌词窗 / 任务栏迷你歌词条的单向广播。
 * 歌词内容只在切歌时发一次；位置/高亮用 80ms 轻量 tick。
 * 两个窗口每次「醒来」（首次显示 / 从隐藏恢复 / 重新加载）都会发 *-ready，
 * 这里立刻补发一份完整快照，避免它们停在空白或旧内容。
 *
 * 反向通道只有迷你窗的播放控制（`mini-control`）。
 */
export function LyricBridge() {
  const lyrics = usePlayer((s) => s.lyrics);
  const song = usePlayer((s) => s.current());
  const songId = song?.id ?? "";
  const coverCache = useRef<Map<string, string>>(new Map());
  const miniVisibleRef = useRef(false);
  useEffect(() => {
    let alive = true;
    const sync = () => {
      void api.miniWindowVisible().then((v) => { if (alive) miniVisibleRef.current = v; }).catch(() => {});
    };
    sync();
    const t = window.setInterval(sync, 1500);
    return () => { alive = false; window.clearInterval(t); };
  }, []);

  const pushAll = () => {
    const p = usePlayer.getState();
    const cur = p.current();
    void emitTo("lyrics", "lyric-lines", {
      lines: p.lyrics,
      title: cur?.title ?? "",
      artist: cur?.artist ?? "",
      songId: cur?.id ?? "",
    }).catch(() => {});
    const st = useSettings.getState();
    void emitTo("lyrics", "lyric-style", {
      accent: st.values.accent ?? "aurora",
      scheme: st.values.lyricScheme ?? "lime",
      fontSize: st.values.lyricFontSize ?? 50,
      opacity: st.values.lyricOpacity ?? 70,
    }).catch(() => {});
  };

  const pushMini = useCallback(async () => {
    const p = usePlayer.getState();
    const cur = p.current();
    const id = cur?.id ?? "";
    let coverDataUrl = id ? (coverCache.current.get(id) ?? "") : "";
    if (!coverDataUrl && cur?.filepath) {
      try {
        const art = await api.trackCover(cur.filepath);
        if (art?.dataBase64) {
          coverDataUrl = `data:${art.mime};base64,${art.dataBase64}`;
        }
      } catch {
        // 封面读取失败不阻塞歌词显示
      }
      // 只有读到非空封面才缓存（负缓存会永久挡住后来补全的封面）
      if (coverDataUrl) {
        if (coverCache.current.size > 120) {
          const oldest = coverCache.current.keys().next().value;
          if (oldest !== undefined) coverCache.current.delete(oldest);
        }
        coverCache.current.set(id, coverDataUrl);
      }
      // await 期间已切歌：不能把旧封面和当前歌混着推给迷你条
      if ((usePlayer.getState().current()?.id ?? "") !== id) return;
    }
    void emitTo("mini", "mini-lines", {
      lines: p.lyrics,
      title: cur?.title ?? "",
      artist: cur?.artist ?? "",
      songId: id,
      coverDataUrl,
    }).catch((e) => console.warn("[mini] 发送 mini-lines 失败", e));
  }, []);

  useEffect(() => {
    let disposed = false;
    const unsubs: Array<() => void> = [];
    const keep = (fn: () => void) => {
      if (disposed) fn();
      else unsubs.push(fn);
    };
    void listen("lyrics-ready", () => {
      if (!disposed) pushAll();
    }).then(keep);
    void listen("mini-ready", () => {
      if (!disposed) void pushMini();
    }).then(keep);
    // 悬浮窗里改设置（A+/A- / 透明度 ±）→ 更新主窗口设置 store。
    // `set()` 会更新 values（本组件的响应式 effect 随之把新值推回悬浮窗）
    // 并走 320ms 防抖写盘；退出前 flush 会带上。这样悬浮窗改动才真正持久化，
    // 不会被下一次 lyrics-ready → pushAll 的旧值顶回去。
    void listen<{ key?: string; value?: unknown }>("lyric-setting", (e) => {
      if (disposed) return;
      const { key, value } = e.payload ?? {};
      if (key === "lyricFontSize" || key === "lyricOpacity") {
        useSettings.getState().set(key, value);
      }
    }).then(keep);
    // 任务栏迷你窗的三个播放键 → 主窗播放器
    void listen<{ action?: string }>("mini-control", (e) => {
      if (disposed) return;
      const p = usePlayer.getState();
      const action = e.payload?.action;
      // 迷你条上一首始终直接跳歌，不受主界面「>3s 先重播」阈值影响
      if (action === "prev") p.prev();
      else if (action === "toggle") p.toggle();
      else if (action === "next") p.next();
    }).then(keep);
    return () => {
      disposed = true;
      unsubs.forEach((fn) => fn());
    };
  }, [pushMini]);

  useEffect(() => {
    void emitTo("lyrics", "lyric-lines", {
      lines: lyrics,
      title: song?.title ?? "",
      artist: song?.artist ?? "",
      songId,
    }).catch(() => {});
    void pushMini();
  }, [lyrics, song?.title, song?.artist, songId, pushMini]);

  useEffect(() => {
    let lastMiniSig = "";
    const timer = window.setInterval(() => {
      const p = usePlayer.getState();
      // 窗口隐藏时主进程会直接丢弃事件，但仍然逐帧序列化 —— 这里提前拦掉
      if (p.lyricsWindowOpen) {
        void emitTo("lyrics", "lyric-tick", {
          position: p.position,
          index: p.lyricIndex,
          playing: p.playing,
        }).catch(() => {});
      }
      // 迷你条只渲染歌词行文本 / 播放态：暂停时只在行或播放状态变化时推，
      // 隐藏窗口重新可见后第一轮必定补推一次。播放中保持 80ms 原节奏。
      const idx = p.lyricIndex >= 0 ? p.lyricIndex : 0;
      const lineText = p.lyrics[idx]?.text;
      const miniSig = `${p.lyricIndex}|${p.playing}|${lineText ?? ""}`;
      if (!miniVisibleRef.current) {
        lastMiniSig = "";
      } else if (p.playing || miniSig !== lastMiniSig) {
        lastMiniSig = miniSig;
        void emitTo("mini", "mini-tick", {
          position: p.position,
          index: p.lyricIndex,
          playing: p.playing,
          line: lineText,
        }).catch(() => {});
      }
    }, 80);
    return () => window.clearInterval(timer);
  }, []);

  const accent = useSettings((s) => s.values.accent);
  const scheme = useSettings((s) => s.values.lyricScheme);
  const font = useSettings((s) => s.values.lyricFontSize);
  const opacity = useSettings((s) => s.values.lyricOpacity);

  useEffect(() => {
    void emitTo("lyrics", "lyric-style", {
      accent: accent ?? "aurora",
      scheme: scheme ?? "lime",
      fontSize: font ?? 50,
      opacity: opacity ?? 70,
    }).catch(() => {});
  }, [accent, scheme, font, opacity]);

  return null;
}
