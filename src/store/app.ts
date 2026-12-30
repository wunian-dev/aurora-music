import { listen } from "@tauri-apps/api/event";
import { create } from "zustand";
import { api } from "@/lib/api";
import { applyAccent } from "@/lib/theme";
import { LIBRARY_ID, ONLINE_ID, type HealthDimension, type Playlist, type Snapshot, type Song } from "@/lib/types";
import { usePlayer } from "./player";
import { useSettings } from "./settings";
import { toast } from "./toast";

interface AppState {
  songs: Song[];
  playlists: Playlist[];
  currentId: string;
  dataDir: string;
  ready: boolean;
  busy: string | null;

  init(): Promise<void>;
  applySnapshot(s: Snapshot): void;
  songsOf(dirId: string): Song[];
  dirName(dirId?: string): string;
  goTo(dirId: string): Promise<void>;
  importFiles(paths: string[]): Promise<number>;
  importFolder(folder: string): Promise<number>;
  createPlaylist(name: string): Promise<void>;
  renamePlaylist(id: string, name: string): Promise<void>;
  deletePlaylist(id: string): Promise<void>;
  removeSongs(ids: string[]): Promise<void>;
  removeFromPlaylist(playlistId: string, songId: string): Promise<void>;
  addToPlaylist(playlistId: string, songIds: string[]): Promise<void>;
  /**
   * 重排当前列表（拖拽排序）。`songIds` 是可见前 N 首的新顺序。
   * 后端落盘后 applySnapshot 会 `setQueue`（按 playingId 重新定位 index）。
   */
  reorderSongs(dirId: string, songIds: string[]): Promise<void>;
  attachLyric(songId: string, path: string): Promise<void>;
  /** 待处理的体检问题总数。0 = 侧边栏不显示红点。 */
  healthIssues: number;
  /** 下载任务完成后的入库状态（供任务行显示真实去向） */
  ingestStatus: Record<string, "ok" | "failed">;
  noteIngestStatus(taskId: string, status: "ok" | "failed"): void;
  /** 启动后静默扫一次体检（不弹窗、不阻塞、失败静默） */
  refreshHealthPing(): Promise<void>;
  /**
   * 「忽略本次提醒」：把当前问题条目 id 集合记成已读（持久化到 settings.healthDismissedKeys）。
   * 红点消失；之后出现未读条目（哪怕总数不变）会重新亮起。
   */
  dismissHealth(): void;
  /** 把外部确认过的问题维度同步进红点状态（体检弹窗重新检查后调用） */
  syncHealthIssues(dims: HealthDimension[]): void;
}

let initPromise: Promise<void> | null = null;
let snapshotReqSeq = 0;
let lastHealthKeys: string[] = [];
let healthPingTimer: ReturnType<typeof setTimeout> | null = null;
let initialQueueSet = false;

function collectHealthKeys(dims: HealthDimension[]): string[] {
  const keys: string[] = [];
  for (const d of dims) {
    // 「全部歌曲」是信息维度，不是问题维度 —— 不计入红点/已读差集
    if (d.key === "all") continue;
    if (Array.isArray(d.ids)) {
      for (const id of d.ids) keys.push(`${d.key}:${id}`);
    } else {
      for (const it of d.items ?? []) keys.push(`${d.key}:${it.id}`);
    }
  }
  return keys;
}

function runAppInit(
  set: (partial: Partial<AppState>) => void,
  get: () => AppState
): Promise<void> {
  return (async () => {
    try {
      // Win11 上 WebView2 启动更快，get_snapshot 偶尔早于后端 app.manage(st)
      let snap: Snapshot | null = null;
      for (let i = 0; i < 6; i++) {
        try {
          snap = await api.snapshot();
          break;
        } catch (e) {
          if (String(e).includes("state not managed") && i < 5) {
            await new Promise((r) => window.setTimeout(r, 120));
            continue;
          }
          throw e;
        }
      }
      if (!snap) throw new Error("快照读取失败");
      get().applySnapshot(snap);
      useSettings.getState().hydrate(snap.settings);
      usePlayer.getState().hydrate(snap.settings);
      applyAccent(String(snap.settings.accent ?? "aurora"));
      set({ ready: true });

      // 只注册一次（init 本身已被 initPromise 幂等保护）；并发快照用序号防旧覆盖新
      void listen("library-changed", () => {
        const seq = ++snapshotReqSeq;
        void api
          .snapshot()
          .then((snap) => {
            if (seq === snapshotReqSeq) useApp.getState().applySnapshot(snap);
          })
          .catch((e) => console.warn("刷新音乐库失败:", e));
        void get().refreshHealthPing();
      });

      void get().refreshHealthPing();

      const lastId = String(snap.settings.lastSongId ?? "");
      const lastPos = Number(snap.settings.lastPosition ?? 0) || 0;
      if (lastId) await usePlayer.getState().prepare(lastId, lastPos, snap.songs);

      void (async () => {
        set({ busy: "正在同步音乐文件夹…" });
        try {
          const rescan = await api.rescanFolders();
          if (rescan) get().applySnapshot(rescan.snapshot);
          const probed = await api.probeDurations();
          get().applySnapshot(probed);
        } catch {
          /* 静默：扫描失败不影响播放 */
        } finally {
          set({ busy: null });
        }
      })();
    } catch (e) {
      set({ ready: true });
      toast.error(`初始化失败：${e}`);
      initPromise = null;
    }
  })();
}

export const useApp = create<AppState>((set, get) => ({
  songs: [],
  playlists: [],
  currentId: LIBRARY_ID,
  dataDir: "",
  ready: false,
  busy: null,
  healthIssues: 0,
  ingestStatus: {},
  noteIngestStatus(taskId, status) {
    set((s) => ({ ingestStatus: { ...s.ingestStatus, [taskId]: status } }));
  },

  async init() {
    // StrictMode 下 Effect 会执行两次：共享同一个 Promise，避免双重监听/重复扫描
    if (initPromise) return initPromise;
    initPromise = runAppInit(set, get);
    return initPromise;
  },
  applySnapshot(snap) {
    const player = usePlayer.getState();
    const prevSong = player.playingSong;
    const currentSongId = player.current()?.id;
    set({
      songs: snap.songs,
      playlists: snap.playlists,
      currentId: snap.currentId,
      dataDir: snap.dataDir,
    });
    // 浏览歌单与播放队列解耦（2026-12-30）：
    // - 首次快照：建立初始播放队列；
    // - 播放来源正是当前浏览的歌单（queueSourceId === currentId）：歌单内增删/排序同步进播放队列；
    // - 否则（只是切去浏览别的歌单，或播放上下文来自另一个歌单）：绝不动 player.queue！
    const viewList = get().songsOf(snap.currentId);
    if (!initialQueueSet) {
      initialQueueSet = true;
      player.setQueue(viewList, snap.currentId, currentSongId);
    } else if (player.queueSourceId === snap.currentId) {
      player.setQueue(viewList, snap.currentId, currentSongId);
    }
    // 把在播快照与队列内同 id 条目同步为曲库最新对象（改名/改标签/补全后 filepath、title、lrcPath 不滞留旧值），
    // 仅在歌词路径变化时重读歌词；不重新装载引擎、不改变 index 与播放状态。
    const ps = usePlayer.getState();
    const activeId = ps.playingId || prevSong?.id || "";
    if (activeId) {
      const fresh = snap.songs.find((s) => s.id === activeId);
      if (fresh) {
        const patch: Partial<ReturnType<typeof usePlayer.getState>> = {};
        if (ps.playingSong?.id === fresh.id) patch.playingSong = fresh;
        if (ps.queue.some((q) => q.id === fresh.id)) {
          patch.queue = ps.queue.map((q) => (q.id === fresh.id ? fresh : q));
        }
        if (patch.playingSong || patch.queue) usePlayer.setState(patch);
        if (prevSong && prevSong.id === fresh.id && prevSong.lrcPath !== fresh.lrcPath) {
          const p = usePlayer.getState();
          if (fresh.lrcPath) void p.reloadLyricsFor(fresh.id, fresh.lrcPath).catch(() => {});
          else void p.reloadLyrics(fresh).catch(() => {});
        }
      }
    }
  },

  async refreshHealthPing() {
    // 🔴 静默：失败只记控制台，不弹 toast。
    // 防抖合并：library-changed 连续触发时合并为一次全库体检，避免每次入库/写标签都立刻扫盘。
    if (healthPingTimer) clearTimeout(healthPingTimer);
    healthPingTimer = setTimeout(() => {
      healthPingTimer = null;
      void (async () => {
        try {
          const res = await api.healthScan();
          get().syncHealthIssues(res.dims);
          const total = res.dims.reduce((n, d) => n + d.count, 0);
          if (total > 0) {
            console.log(`[health] 后台体检发现 ${total} 个待处理项`);
          }
        } catch (e) {
          console.warn("[health] 后台体检失败（保留当前红点状态）", e);
        }
      })();
    }, 1200);
  },

  /** 红点口径：存在未被「忽略本次提醒」的条目（按条目 id 差集判断，修好+新增同数也会亮） */
  syncHealthIssues(dims: HealthDimension[]) {
    lastHealthKeys = collectHealthKeys(dims);
    const dismissedRaw = useSettings.getState().get<string[]>("healthDismissedKeys", []);
    const dismissed = new Set(Array.isArray(dismissedRaw) ? dismissedRaw : []);
    const unSeen = lastHealthKeys.filter((k) => !dismissed.has(k)).length;
    const visible = lastHealthKeys.length === 0 ? 0 : unSeen;
    if (get().healthIssues !== visible) set({ healthIssues: visible });
  },

  dismissHealth() {
    if (lastHealthKeys.length === 0) {
      set({ healthIssues: 0 });
      return;
    }
    useSettings.getState().set("healthDismissedKeys", lastHealthKeys.slice().sort());
    set({ healthIssues: 0 });
  },

  songsOf(dirId) {
    const { songs, playlists } = get();
    if (!dirId || dirId === LIBRARY_ID) return songs;
    if (dirId === ONLINE_ID) return songs.filter((s) => Boolean(s.online));
    const pl = playlists.find((p) => p.id === dirId);
    if (!pl) return [];
    const map = new Map(songs.map((s) => [s.id, s]));
    return pl.songIds.map((id) => map.get(id)).filter((s): s is Song => Boolean(s));
  },

  dirName(dirId) {
    const id = dirId ?? get().currentId;
    if (!id || id === LIBRARY_ID) return "全部音乐";
    if (id === ONLINE_ID) return "在线音乐";
    return get().playlists.find((p) => p.id === id)?.name ?? "全部音乐";
  },

  async goTo(dirId) {
    const snap = await api.setCurrent(dirId);
    get().applySnapshot(snap);
  },

  async importFiles(paths) {
    if (!paths.length) return 0;
    set({ busy: `正在导入 ${paths.length} 个文件…` });
    try {
      const out = await api.importFiles(paths);
      get().applySnapshot(out.snapshot);
      if (out.added > 0) {
        toast.success(`已导入 ${out.added} 首歌曲`);
      } else if (out.skipped > 0) {
        toast.info("这些文件已在音乐库中，或不是受支持的音频格式");
      }
      return out.added;
    } catch (e) {
      toast.error(`导入失败：${e}`);
      return 0;
    } finally {
      set({ busy: null });
    }
  },

  async importFolder(folder) {
    set({ busy: "正在扫描文件夹…" });
    try {
      const out = await api.importFolder(folder);
      get().applySnapshot(out.snapshot);
      toast[out.added > 0 ? "success" : "info"](
        out.added > 0 ? `从文件夹导入 ${out.added} 首歌曲` : "文件夹里没有新的音频文件"
      );
      // 加密格式单独提示：它们是被**有意跳过**的，不是"文件坏了"。
      // 不提示的话，用户看到 100 个文件只导进来 60 首会以为是 bug。
      if (out.locked > 0) {
        toast.info(
          `另有 ${out.locked} 个文件是平台加密格式（.ncm / .kgm / .qmc 等），` +
            `只有官方客户端能解开，已跳过。想要这些歌可用「网络导入」搜索下载。`
        );
      }
      return out.added;
    } catch (e) {
      toast.error(`导入失败：${e}`);
      return 0;
    } finally {
      set({ busy: null });
    }
  },

  async createPlaylist(name) {
    const snap = await api.createPlaylist(name);
    get().applySnapshot(snap);
    toast.success(`已创建歌单「${name || "新歌单"}」`);
  },

  async renamePlaylist(id, name) {
    const snap = await api.renamePlaylist(id, name);
    get().applySnapshot(snap);
  },

  async deletePlaylist(id) {
    const snap = await api.deletePlaylist(id);
    get().applySnapshot(snap);
    toast.info("歌单已删除");
  },

  async removeSongs(ids) {
    const player = usePlayer.getState();
    const cur = player.current();
    const currentRemoved = Boolean(cur && ids.includes(cur.id));
    // 先停正在播的待删曲目，再快照刷新队列（否则 setQueue 后 stop 会把新队列位置一起清乱）
    if (currentRemoved) player.stop();
    const snap = await api.removeSongs(ids);
    get().applySnapshot(snap);
    toast.info(`已从音乐库移除 ${ids.length} 首`);
  },

  async removeFromPlaylist(playlistId, songId) {
    const snap = await api.removeFromPlaylist(playlistId, songId);
    get().applySnapshot(snap);
  },

  async addToPlaylist(playlistId, songIds) {
    const snap = await api.addToPlaylist(playlistId, songIds);
    get().applySnapshot(snap);
    toast.success(`已添加 ${songIds.length} 首到歌单`);
  },

  async reorderSongs(dirId, songIds) {
    // 后端落盘 → 回快照 → applySnapshot 会 setQueue。
    // setQueue 用 findIndex(playingId) 重新定位 index，所以正在播的那首
    // 不会因为顺序变了而"指错"。
    const snap = await api.reorderSongs(dirId, songIds);
    get().applySnapshot(snap);
  },

  async attachLyric(songId, path) {
    // 🔴 只调**一次**后端。
    //    原来这里先 `api.attachLyric`，接着又调
    //    `player.attachLyrics`（内部**再调一次** api.attachLyric），
    //    后端被写两遍、save_library 两次，白白多一次磁盘同步。
    //
    //    顺序也要注意：先让 player 读新歌词、再 applySnapshot。
    //    反过来的话 `applySnapshot` 里的 `setQueue` 会换掉 queue 里的
    //    歌曲对象，`player.attachLyrics` 里拿到的 `current()` 就是新对象，
    //    虽然 id 相同，但极易在后续维护中被改出「lrcPath 用回旧值」的 bug。
    const snap = await api.attachLyric(songId, path);
    // 先刷新歌词（用我们手上的 path，不依赖 store 里的旧值）
    await usePlayer.getState().reloadLyricsFor(songId, path);
    // 再同步列表快照
    get().applySnapshot(snap);
    toast.success("歌词已关联");
  },
}));
