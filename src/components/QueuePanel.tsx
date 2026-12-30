import { ArrowDown, ArrowDownUp, ArrowUp, ChevronLeft, ChevronRight, ChevronsUpDown, Clock, Disc3, Download, GripVertical, Headphones, History, ListMusic, Loader2, MoreHorizontal, Music4, PenLine, Play, Plus, RefreshCw, Search, Trash2, FolderSearch, FileMusic, Sparkles, X, FileX2, Cloud } from "lucide-react";
import { AnimatePresence, motion } from "framer-motion";
import { createPortal } from "react-dom";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { useCallback, useMemo, useState, useEffect, useRef } from "react";
import { api } from "@/lib/api";
import { formatTime } from "@/lib/format";
import { LIBRARY_ID, ONLINE_ID, type SearchResult, type SearchResponse, type Song } from "@/lib/types";
import { useApp } from "@/store/app";
import { usePlayer } from "@/store/player";
import { useSettings } from "@/store/settings";
import { toast } from "@/store/toast";
import { cn } from "@/lib/utils";
import { Button } from "./ui/Button";
import { Dialog } from "./ui/Dialog";
import { useContextMenu } from "./ui/ContextMenu";
import { SongAvatar, useHasCover } from "./AlbumArt";
import type { DownloadTab } from "./DownloadDialog";
import { DeleteLocalDialog } from "./DeleteLocalDialog";
import { useRemoteCover } from "@/lib/cover";
import { enqueueOnlineResult, findInFlightDownload, inFlightLabel, listenToOnlineResult } from "@/lib/onlineActions";
import {
  ONLINE_DEBOUNCE_MS,
  SCOPE_OPTIONS,
  SEARCH_BLUR_CLOSE_MS,
  SEARCH_HISTORY_LIMIT,
  SEARCH_HISTORY_SETTING_KEY,
  parseSearchHistory,
  pushSearchHistory,
  removeSearchHistory,
  buildLibraryKeys,
  firstPlayableOnline,
  isAlreadyInLibrary,
  onlineSearchTarget,
  topOnlineResults,
  type OnlineScope,
} from "@/lib/localOnlineMatch";

const MAX_ROWS = 400;

/** 表头可点排序的列。`null` = 保持导入顺序（默认，不排序）。 */
type SortKey = "title" | "artist" | "duration";
interface SortState {
  key: SortKey | null;
  /** true = 升序（A→Z / 短→长），false = 降序 */
  asc: boolean;
}
const DEFAULT_SORT: SortState = { key: null, asc: true };

export function QueuePanel({
  onOpenDownload,
  onSearchOnlineMore,
  onOpenEnrich,
  onEditSongInfo,
}: {
  /** 传回触发按钮本身，弹窗以它为锚点「长出来 / 缩回去」 */
  onOpenDownload(anchor?: HTMLElement, tab?: DownloadTab): void;
  /** 混合搜索底部「查看更多网络结果」：带当前关键词打开完整搜索弹窗 */
  onSearchOnlineMore?(anchor?: HTMLElement, query?: string): void;
  /** 补全歌词与封面；传空数组 = 整库 */
  onOpenEnrich(ids: string[]): void;
  /** 编辑歌曲信息（右键菜单入口） */
  onEditSongInfo(songs: Song[]): void;
}) {
  // 浏览列表来自当前选中的歌单（与 player.queue 播放队列解耦：切歌单浏览不影响正在播放的队列）。
  // 🔴 禁止写成 useApp((s) => s.songsOf(s.currentId))：songsOf 内部 filter/map 每次返回新数组引用，
  //    Zustand 默认 Object.is 比较会判定每次都变化 → 无限重渲染 Maximum update depth exceeded。
  const librarySongs = useApp((s) => s.songs);
  const playlists = useApp((s) => s.playlists);
  const currentId = useApp((s) => s.currentId);
  const songs = useMemo(() => {
    if (!currentId || currentId === LIBRARY_ID) return librarySongs;
    if (currentId === ONLINE_ID) return librarySongs.filter((s) => Boolean(s.online));
    const pl = playlists.find((p) => p.id === currentId);
    if (!pl) return [];
    const map = new Map(librarySongs.map((s) => [s.id, s]));
    return pl.songIds.map((id) => map.get(id)).filter((s): s is Song => Boolean(s));
  }, [librarySongs, playlists, currentId]);
  const currentSong = usePlayer((s) => s.current());
  const onlineCount = useMemo(() => librarySongs.filter((s) => Boolean(s.online)).length, [librarySongs]);
  const playing = usePlayer((s) => s.playing);
  const playFromList = usePlayer((s) => s.playFromList);
  const toggle = usePlayer((s) => s.toggle);
  const dirName = useApp((s) => s.dirName);
  const goTo = useApp((s) => s.goTo);
  const createPlaylist = useApp((s) => s.createPlaylist);
  const deletePlaylist = useApp((s) => s.deletePlaylist);
  const renamePlaylist = useApp((s) => s.renamePlaylist);
  const removeSongs = useApp((s) => s.removeSongs);
  const removeFromPlaylist = useApp((s) => s.removeFromPlaylist);
  const importFiles = useApp((s) => s.importFiles);
  const importFolder = useApp((s) => s.importFolder);
  const attachLyric = useApp((s) => s.attachLyric);
  const addToPlaylist = useApp((s) => s.addToPlaylist);
  const busy = useApp((s) => s.busy);

  const [query, setQuery] = useState("");
  const [searchOpen, setSearchOpen] = useState(false);
  // 混合搜索范围：全部（本地+网络）/ 仅本地 / 仅网络，默认「全部」
  const [searchScope, setSearchScope] = useState<OnlineScope>("all");
  const [onlineState, setOnlineState] = useState<"idle" | "loading" | "done" | "error">("idle");
  const [onlineResp, setOnlineResp] = useState<SearchResponse | null>(null);
  /** onlineResp 对应的关键词（防旧词结果闪现在新词下） */
  const [onlineQuery, setOnlineQuery] = useState("");
  /** 递增代次：query/scope 每次变化立即 +1，作废所有在飞的旧请求 */
  const onlineSeqRef = useRef(0);
  const [onlineBusyKey, setOnlineBusyKey] = useState<string | null>(null);
  const libraryKeySet = useMemo(() => buildLibraryKeys(librarySongs), [librarySongs]);

  // ---- 最近 5 次搜索记录 + 光标不在输入栏 10s 自动收起 ----
  const searchInputRef = useRef<HTMLInputElement>(null);
  const composingRef = useRef(false);
  const [inputFocused, setInputFocused] = useState(false);
  const rawHistory = useSettings((st) => st.values[SEARCH_HISTORY_SETTING_KEY]);
  const recentSearches = useMemo(() => parseSearchHistory(rawHistory), [rawHistory]);

  const recordSearch = useCallback((term: string) => {
    const st = useSettings.getState();
    const cur = parseSearchHistory(st.get(SEARCH_HISTORY_SETTING_KEY, []));
    const next = pushSearchHistory(cur, term);
    if (next !== cur) st.set(SEARCH_HISTORY_SETTING_KEY, next);
  }, []);

  const closeSearch = useCallback(() => {
    setSearchOpen(false);
    setQuery("");
    setSearchScope("all");
    setInputFocused(false);
  }, []);

  // 光标不在输入栏连续 10s → 自动收起搜索框；重新聚焦输入框立即取消倒计时
  useEffect(() => {
    if (!searchOpen || inputFocused) return;
    const timer = window.setTimeout(() => {
      closeSearch();
    }, SEARCH_BLUR_CLOSE_MS);
    return () => window.clearTimeout(timer);
  }, [searchOpen, inputFocused, closeSearch]);

  // 仅输入浏览不点击时：停止输入 1.5s 且不在输入法拼写中，也把最终关键词记入历史（去重置顶）
  useEffect(() => {
    const q = query.trim();
    if (!searchOpen || !q) return;
    const timer = window.setTimeout(() => {
      if (!composingRef.current) recordSearch(q);
    }, 1500);
    return () => window.clearTimeout(timer);
  }, [query, searchOpen, recordSearch]);

  // 网络搜索：350ms 防抖 + 代次守卫。本地段不受影响；失败只落网络段一行提示，不弹 toast。
  useEffect(() => {
    const target = onlineSearchTarget(searchOpen, searchScope, query);
    const seq = ++onlineSeqRef.current;
    if (!target) {
      setOnlineState("idle");
      setOnlineResp(null);
      setOnlineQuery("");
      return;
    }
    setOnlineState("loading");
    const timer = window.setTimeout(() => {
      void api.musicSearch(target)
        .then((r) => {
          if (onlineSeqRef.current !== seq) return;
          setOnlineResp(r);
          setOnlineQuery(target);
          setOnlineState("done");
        })
        .catch((e) => {
          if (onlineSeqRef.current !== seq) return;
          void api.nativeLog(`[队列网络搜索] 失败: ${e}`).catch(() => {});
          setOnlineResp(null);
          setOnlineState("error");
        });
    }, ONLINE_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [searchOpen, searchScope, query]);
  // 排序状态：null = 保持导入顺序。持久化到设置，下次打开还是上次的排法。
  // 直接订阅 settings 的 values（而不是 useState 惰性初始化）——
  // 组件可能先于快照 hydrate 挂载，那样会把默认值固化下来。
  const sort = useSettings((st): SortState => {
    const v = st.values.listSort as SortState | undefined;
    return v && typeof v.asc === "boolean" ? v : DEFAULT_SORT;
  });
  const setSortAndPersist = (next: SortState) => {
    useSettings.getState().set("listSort", next);
  };
  const toggleSort = (key: SortKey) => {
    const prev = sort;
    let next: SortState;
    if (prev.key !== key) next = { key, asc: true };
    else if (prev.asc) next = { key, asc: false };
    else next = { key: null, asc: true };
    setSortAndPersist(next);
  };
  // 列表正序 / 倒序（独立持久化，与表头排序互不干扰；仅默认顺序生效）。
  // 倒序只反转显示：序号与拖拽落盘都仍以真实正序 songs 为准。
  const listDesc = useSettings((st) => Boolean(st.values.listDesc));
  const toggleDesc = () => {
    const next = !listDesc;
    useSettings.getState().set("listDesc", next);
    if (listRef.current) listRef.current.scrollTop = 0;
  };

  const [deleting, setDeleting] = useState<Song[]>([]);
  const [creating, setCreating] = useState(false);
  const [renaming, setRenaming] = useState<{ id: string; name: string } | null>(null);
  const [newName, setNewName] = useState("");
  const menu = useContextMenu();

  // ---------------------------------------------------------------- 拖拽排序
  //
  // ⚠️ 用 **pointer 事件** 手写，**不用 HTML5 的 draggable/dragstart**。
  //
  //    原因：Tauri 2 默认 `dragDropEnabled: true`，在 Windows 上会替换
  //    WebView2 的拖放处理器 —— HTML5 DnD 的 dragstart/dragover/drop
  //    **全部收不到**（Tauri 文档原话："Disabling it is required to use
  //    HTML5 drag and drop on the frontend on Windows"）。
  //    而关掉它会让「拖文件进应用导入」失效（onDragDropEvent 收不到）。
  //    两者只能选一个，所以排序这边绕开 HTML5 DnD。
  //    鼠标事件不受 handler 替换影响 → 两个功能都能用。
  //
  // 只允许「默认顺序」时拖：搜索/表头排序时视图与真实顺序不一致，
  // 拖动会让人以为"怎么拖都不动"。canDrag = 两者都没开才允许。
  //
  // 状态：
  //   dragFrom = 被拖的歌曲 id
  //   dragOver = 当前落点（哪首歌的上/下方）→ 画插入指示线
  const reorderSongs = useApp((s) => s.reorderSongs);
  const [dragFrom, setDragFrom] = useState<string | null>(null);
  const [dragOver, setDragOver] = useState<{ id: string; pos: "before" | "after" } | null>(null);
  // 虚拟「在线音乐」页也支持拖排序：后端 reorder_songs 只重排在线歌在
  // d.songs 中的相对顺序、按原槽位回填，本地歌位置不动。
  const canDrag = !query.trim() && !sort.key;

  // 列表滚动容器：拖拽自动滚动每帧改它的 scrollTop（见下方 autoScroll）。
  const listRef = useRef<HTMLDivElement>(null);
  /** 拖拽时最新的指针 Y —— rAF 循环读它，不依赖会过期的闭包 */
  const pointerYRef = useRef(0);

  /** 正在拖的行元素列表（用于 pointermove 时判断位置）。
      每次 move 都重新查，避免拖拽中途列表被过滤/重排后引用过期。 */
  const rowEls = (): HTMLElement[] =>
    Array.from(document.querySelectorAll<HTMLElement>("[data-song-row]"));

  /** 根据鼠标位置找落点：在某个行的上半 → before，下半 → after。 */
  const hitRow = (y: number): { id: string; pos: "before" | "after" } | null => {
    for (const el of rowEls()) {
      const r = el.getBoundingClientRect();
      if (y >= r.top && y <= r.bottom) {
        return { id: el.dataset.songRow ?? "", pos: y < r.top + r.height / 2 ? "before" : "after" };
      }
    }
    return null;
  };

  /** 拖拽落点计算：把指针 Y 夹在列表可视范围内（拖出列表上下缘也保留落点），
      返回行命中结果。超过列表底时应贴最后一行、超过顶时贴第一行。 */
  const hitRowClamped = (
    y: number
  ): { id: string; pos: "before" | "after" } | null => {
    const rows = rowEls();
    if (rows.length === 0) return null;
    const first = rows[0].getBoundingClientRect();
    const last = rows[rows.length - 1].getBoundingClientRect();
    // 夹落在首末行之间，指针在列表外的空白处也能得到有效落点
    const clamped = Math.min(Math.max(y, first.top), Math.max(last.bottom - 0.5, first.top));
    return hitRow(clamped);
  };

  // 歌单胶囊是否溢出（决定要不要在右缘加渐隐提示）
  const stripRef = useRef<HTMLDivElement>(null);
  const [stripOverflow, setStripOverflow] = useState(false);

  const [canLeft, setCanLeft] = useState(false);
  const [canRight, setCanRight] = useState(false);
  // 自绘水平滚动条几何（thumb left/width）。原生 4px 条抓不住、丢了 grab 会触发
  // track 翻页 → 不跟手；所以关掉原生条，改自绘 thumb + pointer capture 拖动。
  const [stripGeom, setStripGeom] = useState({ left: 0, width: 0 });
  const [stripDragging, setStripDragging] = useState(false);
  // 平时隐藏，鼠标移到「滚动条轨道区」才显示；拖动中保持可见。
  // 参考原生滚动条"悬停才现身"的行为，避免常驻一根 4px 条破坏胶囊行美感。
  const [stripHover, setStripHover] = useState(false);
  const stripHideTimer = useRef<number>(0);

  const recalcStrip = () => {
    const el = stripRef.current;
    if (!el) return;
    const max = el.scrollWidth - el.clientWidth;
    const overflow = max > 2;
    setStripOverflow(overflow);
    setCanLeft(el.scrollLeft > 2);
    setCanRight(el.scrollLeft < max - 2);
    if (!overflow || el.scrollWidth <= 0) return;
    // thumb 宽度取 28%~60%：之前 min 12px 在窄面板里只剩一小截，视觉上细碎。
    const ratio = el.clientWidth / el.scrollWidth;
    setStripGeom({
      left: el.scrollLeft * ((el.clientWidth - el.clientWidth * ratio) / max),
      width: Math.max(el.clientWidth * 0.28, el.clientWidth * ratio),
    });
  };

  /** 自绘 thumb 拖动：pointer capture 后 pointermove 直接写 scrollLeft，不丢 grab。 */
  const onThumbDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    const el = stripRef.current;
    if (!el) return;
    e.preventDefault();
    e.stopPropagation();
    const thumb = e.currentTarget;
    thumb.setPointerCapture(e.pointerId);
    setStripDragging(true);
    const startX = e.clientX;
    const startLeft = el.scrollLeft;
    const max = el.scrollWidth - el.clientWidth;
    // 拖拽系数按 thumb 自身宽度算：thumb 位移 1px → 内容滚动 max/trackW px
    const trackW = Math.max(1, el.clientWidth - stripGeom.width);
    const move = (ev: PointerEvent) => {
      const dx = ev.clientX - startX;
      el.scrollLeft = Math.max(0, Math.min(max, startLeft + (dx / trackW) * max));
    };
    const up = () => {
      setStripDragging(false);
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
      try {
        thumb.releasePointerCapture(e.pointerId);
      } catch {
        // 已释放（元素被卸载等）
      }
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
  };

  /** 点 track（thumb 之外）翻一页 */
  const onTrackDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    const el = stripRef.current;
    if (!el) return;
    const rect = e.currentTarget.getBoundingClientRect();
    const x = e.clientX - rect.left;
    const dir = x < stripGeom.left ? -1 : 1;
    scrollStrip(dir);
  };

  /** 鼠标进入/离开轨道区：进入立即显示，离开延迟 180ms 隐藏（防抖，避免边缘抖动闪）。 */
  const showStrip = () => {
    window.clearTimeout(stripHideTimer.current);
    setStripHover(true);
  };
  const scheduleHideStrip = () => {
    window.clearTimeout(stripHideTimer.current);
    if (stripDragging) return; // 拖动中不隐藏
    stripHideTimer.current = window.setTimeout(() => setStripHover(false), 180);
  };
  useEffect(() => () => window.clearTimeout(stripHideTimer.current), []);

  const scrollStrip = (dir: 1 | -1) => {
    const el = stripRef.current;
    if (!el) return;
    el.scrollBy({ left: dir * Math.max(120, el.clientWidth * 0.7), behavior: "smooth" });
  };

  useEffect(() => {
    const el = stripRef.current;
    if (!el) return;
    recalcStrip();
    const ro = new ResizeObserver(recalcStrip);
    ro.observe(el);
    // 歌单增删会改变内容宽度，ro 对内容变化不敏感，这里再挂一层
    const mo = new MutationObserver(recalcStrip);
    mo.observe(el, { childList: true, subtree: true });
    return () => {
      ro.disconnect();
      mo.disconnect();
    };
  }, [playlists.length]);

  useEffect(() => {
    const focusSearch = () => setSearchOpen(true);
    window.addEventListener("aurora:focus-search", focusSearch);
    return () => window.removeEventListener("aurora:focus-search", focusSearch);
  }, []);

  const closeNameDialog = () => {
    setCreating(false);
    setRenaming(null);
    setNewName("");
  };

  const submitName = async () => {
    const name = newName.trim();
    try {
      if (renaming) {
        if (name) await renamePlaylist(renaming.id, name);
      } else {
        await createPlaylist(name || "新歌单");
      }
      closeNameDialog();
    } catch (e) {
      toast.error(`保存歌单名称失败：${e instanceof Error ? e.message : String(e)}`);
    }
  };

  const filtered = useMemo(() => {
    let list = songs;
    if (query.trim()) {
      const q = query.trim().toLowerCase();
      list = list.filter(
        (s) => s.title.toLowerCase().includes(q) || s.artist.toLowerCase().includes(q)
      );
    }
    // 表头排序。`localeCompare` 带 zh 让中文按拼音排，而不是按码位乱序。
    if (sort.key) {
      const dir = sort.asc ? 1 : -1;
      list = [...list].sort((a, b) => {
        switch (sort.key) {
          case "title":
            return a.title.localeCompare(b.title, "zh") * dir;
          case "artist":
            // 歌手相同再按歌名，避免同歌手的歌在每次重排时抖动
            return (
              (a.artist.localeCompare(b.artist, "zh") ||
                a.title.localeCompare(b.title, "zh")) * dir
            );
          case "duration":
            return ((a.duration || 0) - (b.duration || 0)) * dir;
          default:
            return 0;
        }
      });
    }
    // 倒序只作用于默认顺序（表头排序自带升降序）。搜索时同样跟随倒序，
    // 但 canDrag 已禁用搜索态拖拽，不会出现显示与落盘错位。
    if (listDesc && !sort.key) list = [...list].reverse();
    return list;
  }, [songs, query, sort, listDesc]);

  const totalMs = useMemo(() => songs.reduce((acc, s) => acc + (s.duration || 0), 0), [songs]);

  const songIndexMap = useMemo(() => new Map(songs.map((s, i) => [s.id, i])), [songs]);
  const activeSearchText = searchOpen ? query.trim() : "";
  const isDualSearch = activeSearchText.length > 0;
  const onlineVisible = onlineState === "done" && onlineQuery === activeSearchText
    ? topOnlineResults(onlineResp?.results ?? [])
    : [];
  const failedOnlineSources = (onlineResp?.sources ?? []).filter((x) => x.state === "timeout" || x.state === "error");
  const dragOverRef = useRef(dragOver);
  dragOverRef.current = dragOver;
  const dragMovedRef = useRef(false);

  // ---- 拖拽落盘 ----
  //
  // 🔴 始终以**完整正序**（songs = 真实队列顺序）落盘，正序/倒序共用同一套逻辑：
  //    ① 倒序显示时「目标行上方」= 正序中「目标行之后」，所以要翻转落点；
  //    ② 只传可见前 MAX_ROWS 首在倒序下会取到正序的尾部 400 首，
  //       后端会把未提到的前 N-400 首补到末尾 → 整份歌单乱序。
  //       传完整正序 id 列表后，rearrange_ids 原样保留其余所有位置。
  const dropAt = (targetId: string, pos: "before" | "after") => {
    const fromId = dragFrom;
    setDragFrom(null);
    setDragOver(null);
    if (!fromId || fromId === targetId) return;

    const ids = songs.map((s) => s.id);
    const from = ids.indexOf(fromId);
    const target = ids.indexOf(targetId);
    if (from < 0 || target < 0) return;

    const effectivePos =
      listDesc && !sort.key ? (pos === "before" ? "after" : "before") : pos;

    // 先摘出被拖的那首，再插到目标的前/后
    ids.splice(from, 1);
    const t = ids.indexOf(targetId);
    ids.splice(effectivePos === "before" ? t : t + 1, 0, fromId);

    void reorderSongs(currentId, ids);
  };

  // ---- 拖拽的 pointer 生命周期 ----
  //
  // 拖拽期间在 document 上挂 move/up（不挂在行上 —— 鼠标移出该行就丢了）。
  // pointerup 里用「最后一次 dragOver」落盘；没经过任何行（拖到列表外）则取消。
  //
  // 自动滚动：指针进入列表上/下边界的热区后，rAF 循环按距离加速滚动。
  // 否则 hitRow 只能命中视野内的行 → 只能同屏内调整排序，拖不到列表外。
  const dropAtRef = useRef(dropAt);
  dropAtRef.current = dropAt;

  useEffect(() => {
    if (!dragFrom) return;
    dragMovedRef.current = false;
    const EDGE = 44; // 热区高度（px）：进入距边界 44px 内开始滚动
    const MAX_SPEED = 18; // 每帧最大滚动量（px @60fps ≈ 1080px/s）
    let rafId = 0;

    /** 每帧一步：按 pointerY 距上/下边界的距离算滚动量，改了 scrollTop 就重算落点 */
    const tick = () => {
      const box = listRef.current;
      if (!box) {
        rafId = window.requestAnimationFrame(tick);
        return;
      }
      const r = box.getBoundingClientRect();
      const y = pointerYRef.current;
      let dy = 0;
      if (y < r.top + EDGE) {
        // 越靠近上边界越快；越出边界则按超出量继续加速（封顶 MAX_SPEED）
        const d = r.top + EDGE - y;
        dy = -Math.min(MAX_SPEED, Math.ceil((d / EDGE) * MAX_SPEED));
      } else if (y > r.bottom - EDGE) {
        const d = y - (r.bottom - EDGE);
        dy = Math.min(MAX_SPEED, Math.ceil((d / EDGE) * MAX_SPEED));
      }
      if (dy !== 0) {
        const before = box.scrollTop;
        box.scrollTop = Math.max(0, Math.min(box.scrollHeight - box.clientHeight, before + dy));
        if (box.scrollTop !== before) {
          // 滚动后视野变了，落点也跟着移动
          const hit = hitRowClamped(y);
          setDragOver((prev) => {
            if (!hit) return null;
            if (prev && prev.id === hit.id && prev.pos === hit.pos) return prev;
            return hit;
          });
        }
      }
      rafId = window.requestAnimationFrame(tick);
    };

    const onMove = (e: PointerEvent) => {
      pointerYRef.current = e.clientY;
      dragMovedRef.current = true;
      const hit = hitRowClamped(e.clientY);
      setDragOver((prev) => {
        if (!hit) return null; // 移出所有行 → 清掉插入线
        if (prev && prev.id === hit.id && prev.pos === hit.pos) return prev; // 没变，避免重渲染
        return hit;
      });
    };
    const finish = () => {
      window.cancelAnimationFrame(rafId);
    };
    const onUp = () => {
      finish();
      const over = dragOverRef.current;
      if (over) dropAtRef.current(over.id, over.pos);
      else {
        setDragFrom(null);
        setDragOver(null);
      }
    };
    // pointercancel：窗口失焦 / 系统打断 → 当作取消
    const onCancel = () => {
      finish();
      setDragFrom(null);
      setDragOver(null);
    };
    document.addEventListener("pointermove", onMove);
    document.addEventListener("pointerup", onUp);
    document.addEventListener("pointercancel", onCancel);
    // 从拖拽开始就启动滚动循环（没到热区时只是空转，一帧的事）；
    // rAF 只在有滚动时才写 state，不滚动时零渲染。
    rafId = window.requestAnimationFrame(tick);
    return () => {
      finish();
      document.removeEventListener("pointermove", onMove);
      document.removeEventListener("pointerup", onUp);
      document.removeEventListener("pointercancel", onCancel);
    };
    // dropAt 依赖 songs/listDesc/sort/currentId/reorderSongs，每次渲染重建没关系 ——
    // 拖拽期间列表不会变，用到的都是当次渲染的闭包值。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [dragFrom]);

  const doImportFiles = async () => {
    const picked = await openDialog({
      multiple: true,
      filters: [
        {
          name: "音频文件",
          extensions: ["mp3", "wav", "flac", "ogg", "m4a", "aac", "opus"],
        },
      ],
    });
    if (Array.isArray(picked) && picked.length) await importFiles(picked);
  };

  const doImportFolder = async () => {
    const picked = await openDialog({ directory: true, multiple: false });
    if (typeof picked === "string") await importFolder(picked);
  };

  // 手动「刷新曲库」：重扫已导入文件夹（relink 移动文件、刷新缺失软标记、补入新增音频），保留歌单引用
  const [refreshing, setRefreshing] = useState(false);
  const doRefreshLibrary = async () => {
    if (refreshing) return;
    setRefreshing(true);
    try {
      const res = await api.rescanFolders();
      if (res) {
        useApp.getState().applySnapshot(res.snapshot);
        toast.success(
          res.added > 0
            ? `曲库已刷新：新增 ${res.added} 首，已核对文件位置与缺失标记`
            : "曲库已刷新：已重新核对文件位置与缺失标记（无新增歌曲）"
        );
      } else {
        toast.error("刷新曲库失败，请稍后重试");
      }
    } catch (e) {
      toast.error(`刷新曲库失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setRefreshing(false);
    }
  };

  /** 在线歌一键下载：复用搜索页的 resolveTrack → downloadEnqueue，不弹窗、不重新搜索。 */
  const downloadOnlineSong = async (song: Song) => {
    const meta = song.online;
    if (!meta) return;
    try {
      const inflight = await findInFlightDownload(meta.sourceId, meta.trackId);
      if (inflight) {
        toast.info(`该曲目已在下载队列中（${inFlightLabel(inflight)}）：${song.title}`);
        return;
      }
      // 懒解析入队：秒级入队，后端 Worker 轮到时按当前下载设置音质现场解析直链并自动降级
      await api.downloadEnqueueByRef({
        sourceId: meta.sourceId,
        trackId: meta.trackId,
        title: song.title,
        artist: song.artist,
        album: song.album,
        durationSecs: song.duration > 0 ? Math.round(song.duration / 1000) : undefined,
      });
      toast.info(`已加入下载队列：${song.title}`);
    } catch (err) {
      toast.error(`加入下载队列失败：${err}`);
    }
  };

  const relocateSongFor = async (song: Song) => {
    try {
      const picked = await openDialog({
        multiple: false,
        title: "重新定位音频文件（保留歌单与记录）",
        filters: [{ name: "音频文件", extensions: ["mp3", "wav", "flac", "ogg", "m4a", "aac", "opus"] }],
      });
      if (typeof picked !== "string" || !picked) return;
      const snap = await api.relocateSong(song.id, picked);
      useApp.getState().applySnapshot(snap);
      toast.success("已重新定位到新文件（原 id、歌单顺序与播放记录保持不变）");
    } catch (e) {
      toast.error(`重新定位失败：${e instanceof Error ? e.message : String(e)}`);
    }
  };

  const rowMenu = (e: React.MouseEvent, song: Song) => {
    const inPlaylist = currentId !== LIBRARY_ID && currentId !== ONLINE_ID;
    menu.open(e, [
      { label: "播放", icon: <Play size={13} />, onSelect: () => void playFromList(songs, song.id, currentId) },
      ...(song.missing && !song.online
        ? [{
            label: "重新定位文件…",
            icon: <FolderSearch size={13} />,
            onSelect: () => void relocateSongFor(song).catch((err) => toast.error(String(err))),
          }]
        : []),
      ...(song.online
        ? [{
            label: "下载到本地",
            icon: <Download size={13} />,
            onSelect: () => void downloadOnlineSong(song),
          }]
        : []),
      {
        label: "添加到歌单",
        icon: <Plus size={13} />,
        onSelect: () => {},
        disabled: playlists.length === 0,
        // 直接在右侧展开所有歌单，不再弹对话框二次选择
        children: playlists.map((p) => ({
          label: `${p.name}（${p.songIds.length} 首）`,
          icon: <ListMusic size={12} />,
          disabled: p.songIds.includes(song.id),
          onSelect: () => void addToPlaylist(p.id, [song.id]),
        })),
      },
      { label: "编辑歌曲信息…", icon: <PenLine size={13} />, onSelect: () => onEditSongInfo([song]) },
      { label: "关联歌词文件…", icon: <FileMusic size={13} />, onSelect: () => void pickLyricFor(song) },
      { label: "补全歌词与封面…", icon: <Sparkles size={13} />, onSelect: () => onOpenEnrich([song.id]) },
      { label: "在文件夹中显示", icon: <FolderSearch size={13} />, onSelect: () => void api.revealPath(song.filepath) },
      { label: "", onSelect: () => {}, separator: true },
      ...(inPlaylist
        ? [{
            label: "从本歌单移除",
            icon: <X size={13} />,
            onSelect: () => void removeFromPlaylist(currentId, song.id),
          }]
        : []),
      {
        label: "从音乐库删除",
        icon: <Trash2 size={13} />,
        danger: true,
        onSelect: () => void removeSongs([song.id]),
      },
      {
        // 🔴 与上一项是两个动作：本地歌 → 文件进回收站；在线歌 → 直接清本地缓存（不进回收站）
        label: song.online ? "清除本地缓存…" : "删除本地文件…",
        icon: <FileX2 size={13} />,
        danger: true,
        onSelect: () => setDeleting([song]),
      },
    ]);
  };

  const pickLyricFor = async (song: Song) => {
    const picked = await openDialog({
      multiple: false,
      filters: [{ name: "歌词文件", extensions: ["lrc", "srt"] }],
    });
    if (typeof picked === "string") await attachLyric(song.id, picked);
  };

  const playlistMenu = (e: React.MouseEvent, id: string, name: string) => {
    menu.open(e, [
      {
        label: "重命名歌单…",
        onSelect: () => {
          setRenaming({ id, name });
          setNewName(name);
        },
      },
      {
        label: "删除歌单",
        danger: true,
        icon: <Trash2 size={13} />,
        onSelect: () => void deletePlaylist(id),
      },
    ]);
  };

  const playLocalSong = (song: Song) => {
    if (query.trim()) recordSearch(query);
    // 仅「正在播放本曲」时点击切换暂停；高亮但暂停中（尤其是缺失恢复/引擎装载不一致）走 playFromList 重新核查起播
    if (currentSong?.id === song.id && playing) toggle();
    else void playFromList(songs, song.id, currentId);
  };

  const runOnlineListen = async (r: SearchResult) => {
    if (r.effectiveQuality === null || onlineBusyKey) return;
    if (query.trim()) recordSearch(query);
    setOnlineBusyKey(`l:${r.sourceId}:${r.trackId}`);
    try {
      await listenToOnlineResult(r);
    } finally {
      setOnlineBusyKey(null);
    }
  };

  const runOnlineDownload = async (r: SearchResult) => {
    if (r.effectiveQuality === null || onlineBusyKey) return;
    if (query.trim()) recordSearch(query);
    setOnlineBusyKey(`d:${r.sourceId}:${r.trackId}`);
    try {
      await enqueueOnlineResult(r);
    } finally {
      setOnlineBusyKey(null);
    }
  };

  const renderSongRow = (song: Song) => {
    const isCurrent = currentSong?.id === song.id;
              // 插入指示线：拖到这一行时，看落点在它上方还是下方
              const overPos = dragOver?.id === song.id ? dragOver.pos : null;
              return (
                <SongRow
                  key={song.id}
                  song={song}
                  // 序号 = 真实正序位置（songs 下标 + 1）：
                  // 倒序显示时从上到下是 N…1，序号与正序严格一一对应，
                  // 拖动落盘后直接对照序号即可确认顺序。
                  num={(songIndexMap.get(song.id) ?? 0) + 1}
                  active={isCurrent}
                  playing={isCurrent && playing}
                  onPlay={() => {
                    if (isCurrent && playing) toggle();
                    else void playFromList(songs, song.id, currentId);
                  }}
                  onContext={(e) => rowMenu(e, song)}
                  // ---- 拖拽（pointer 实现，见 dragFrom 的注释） ----
                  wasDragged={() => dragMovedRef.current}
                  canDrag={canDrag}
                  dragging={dragFrom === song.id}
                  dropIndicator={overPos}
                  onHandleDown={() => setDragFrom(song.id)}
                  // 拖拽中禁止悬停详情：否则鼠标扫过的每一行都会在
                  // 220ms 后各弹一张卡片，叠成一堆（用户反馈截图）。
                  hoverEnabled={!dragFrom}
                />
              );
  };


  return (
    <aside className="relative flex w-[332px] shrink-0 flex-col overflow-hidden rounded-card glass">
      <div className="flex items-center justify-between px-4 pt-4">
        <div className="min-w-0">
          <div className="flex min-w-0 items-center gap-1.5">
            {/* 标题右边的下拉开关键已移除：下面的歌单胶囊条可以横向滚动，
                已经足够切换歌单，重复入口反而让人以为标题本身是个菜单。 */}
            <h2 className="truncate text-[14px] font-semibold tracking-tight text-ink">{dirName()}</h2>
            <span className="pill h-[19px] shrink-0 px-1.5 text-[10px]">{songs.length}</span>
          </div>
          <p className="mt-0.5 text-[10.5px] font-medium text-ink-3">
            {busy ? busy : `共 ${formatTime(totalMs, true)}`}
          </p>
        </div>
        <div className="flex items-center gap-1">
          <button
            className="icon-btn h-7 w-7"
            data-active={searchOpen}
            onClick={() => {
              if (searchOpen) closeSearch();
              else {
                setSearchOpen(true);
                window.setTimeout(() => searchInputRef.current?.focus(), 0);
              }
            }}
            title="搜索当前列表"
          >
            <Search size={14} strokeWidth={2.2} />
          </button>
          <button
            className="icon-btn h-7 w-7"
            onClick={() => onOpenEnrich(currentId === LIBRARY_ID ? [] : songs.map((s) => s.id))}
            title="补全歌词与封面"
          >
            <Sparkles size={14} strokeWidth={2.2} />
          </button>
          <button className="icon-btn h-7 w-7" onClick={(e) => onOpenDownload(e.currentTarget)} title="网络导入">
            <Disc3 size={14} strokeWidth={2.2} />
          </button>
        </div>
      </div>

      <AnimatePresence initial={false}>
        {searchOpen && (
          <motion.div
            initial={{ height: 0, opacity: 0 }}
            animate={{ height: "auto", opacity: 1 }}
            exit={{ height: 0, opacity: 0 }}
            transition={{ duration: 0.24, ease: [0.22, 1, 0.36, 1] }}
            className="overflow-hidden px-4"
          >
            <div className={cn(
              "mt-2 flex items-center gap-2 rounded-ctl bg-white/60 px-3 py-1.5 ring-1 transition-shadow",
              inputFocused ? "ring-accent/40" : "ring-white/70"
            )}>
              <Search size={12} className="text-ink-3" />
              <input
                ref={searchInputRef}
                autoFocus
                value={query}
                onFocus={() => setInputFocused(true)}
                onBlur={() => setInputFocused(false)}
                onCompositionStart={() => { composingRef.current = true; }}
                onCompositionEnd={() => { composingRef.current = false; }}
                onChange={(e) => setQuery(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Escape") {
                    e.stopPropagation();
                    if (query) setQuery("");
                    else closeSearch();
                  } else if (e.key === "Enter") {
                    e.preventDefault();
                    const q = query.trim();
                    if (!q) return;
                    recordSearch(q);
                    // 回车只播放（本地第一条 / 网络首条可播），绝不触发下载
                    if (searchScope !== "online" && filtered.length > 0) {
                      playLocalSong(filtered[0]);
                    } else if (searchScope !== "local" && onlineState === "done" && onlineQuery === q) {
                      const first = firstPlayableOnline(onlineResp?.results ?? []);
                      if (first) void runOnlineListen(first);
                    }
                  }
                }}
                placeholder="搜索本地或网络歌曲"
                className="w-full bg-transparent text-[12px] font-medium text-ink outline-none placeholder:text-ink-3"
              />
            </div>
            <div className="mt-1.5 flex items-center justify-between gap-2 pb-1">
              <div className="flex items-center gap-1 rounded-full bg-white/45 p-0.5">
                {SCOPE_OPTIONS.map((sc) => (
                  <button
                    key={sc.key}
                    type="button"
                    onClick={() => setSearchScope(sc.key)}
                    className={cn(
                      "rounded-full px-2.5 py-0.5 text-[10px] font-semibold transition-colors",
                      searchScope === sc.key
                        ? "bg-white text-accent-deep shadow-[0_1px_4px_-1px_rgba(30,32,80,0.2)]"
                        : "text-ink-3 hover:text-ink-2"
                    )}
                  >
                    {sc.label}
                  </button>
                ))}
              </div>
              <span className="truncate text-[9.5px] text-ink-3">
                {searchScope === "local" ? "只搜当前列表" : searchScope === "online" ? "只搜网络歌曲" : "本地 + 网络一起搜"}
              </span>
            </div>

            {/* 最近搜索记录：光标在输入栏且关键词为空时展示（最多 5 条） */}
            {inputFocused && !query.trim() && recentSearches.length > 0 && (
              <div
                data-testid="recent-searches"
                className="mb-1.5 rounded-[10px] border border-white/70 bg-white/55 px-2 py-1.5"
              >
                <div className="flex items-center justify-between px-1 pb-1">
                  <span className="flex items-center gap-1 text-[9.5px] font-semibold text-ink-3">
                    <History size={10} /> 最近搜索
                  </span>
                  <button
                    type="button"
                    onMouseDown={(e) => { e.preventDefault(); e.stopPropagation(); }}
                    onClick={() => {
                      useSettings.getState().set(SEARCH_HISTORY_SETTING_KEY, []);
                      searchInputRef.current?.focus();
                    }}
                    className="text-[9px] text-ink-3 transition-colors hover:text-accent-deep"
                  >
                    清空
                  </button>
                </div>
                <div className="flex flex-col gap-0.5">
                  {recentSearches.slice(0, SEARCH_HISTORY_LIMIT).map((term) => (
                    <div
                      key={term}
                      role="button"
                      tabIndex={-1}
                      data-history-item={term}
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => {
                        recordSearch(term);
                        setQuery(term);
                        searchInputRef.current?.focus();
                      }}
                      className="group flex cursor-pointer items-center gap-1.5 rounded-[7px] px-1.5 py-1 text-left text-[11px] text-ink-2 transition-colors hover:bg-white/80"
                    >
                      <Clock size={11} className="shrink-0 text-ink-3" />
                      <span className="min-w-0 flex-1 truncate">{term}</span>
                      <button
                        type="button"
                        title="删除这条记录"
                        aria-label={`删除搜索记录 ${term}`}
                        onMouseDown={(e) => { e.preventDefault(); e.stopPropagation(); }}
                        onClick={(e) => {
                          e.stopPropagation();
                          useSettings.getState().set(
                            SEARCH_HISTORY_SETTING_KEY,
                            removeSearchHistory(recentSearches, term)
                          );
                          searchInputRef.current?.focus();
                        }}
                        className="rounded p-0.5 text-ink-3 opacity-60 transition hover:bg-black/5 hover:text-ink group-hover:opacity-100"
                      >
                        <X size={10} />
                      </button>
                    </div>
                  ))}
                </div>
              </div>
            )}
          </motion.div>
        )}
      </AnimatePresence>

      {/*
        歌单胶囊行。
        · 滚动区用 `min-w-0 flex-1`：flex 子项默认 min-width:auto，
          歌单一多就会把整行撑破面板（之前名字长一点就挤出窗口）。
        · 「+ 新建」放在滚动区**外面**：歌单再多也不会被滚走、被挤掉。
        · 每个胶囊 max-w + truncate：名字再长也只是一个圆角条，不会撑爆行。
        · 溢出时右缘渐隐，提示"还能往右滚"。
      */}
      {/* pb-4 + strip pb-1：给下方自绘滚动条（轨道 8px + 条 4px）留足呼吸空间，
          否则轨道紧贴胶囊行（用户反馈"挨得太近"）。
          左侧 pl-2（8px）而非 px-4：左移箭头出现时，它左边还留着 16px 空白，
          把这一半让给胶囊行，滚动条可显示宽度多 8px。右侧保持 pr-4，+ 按钮不动。 */}
      <div className="mt-2 flex items-center gap-1 pb-4 pl-2 pr-4">
        {/* 左右箭头**常驻占位**（固定 20px，不条件渲染）：
            之前按 canLeft/canRight 条件增删，滚动时箭头一出现/消失，
            胶囊行宽度跟着变 → 整个 strip 重排、视觉跳。现在只切 visibility。
            左侧缩进固定收紧，不跟 canLeft 变化，避免滚动时再跳一次。 */}
        <button
          className={cn(
            "icon-btn h-6 w-5 shrink-0",
            !(stripOverflow && canLeft) && "invisible"
          )}
          disabled={!(stripOverflow && canLeft)}
          onClick={() => scrollStrip(-1)}
          title="左边的歌单"
        >
          <ChevronLeft size={12} strokeWidth={2.6} />
        </button>
        <div className="relative min-w-0 flex-1">
          <div
            ref={stripRef}
            onWheel={(e) => {
              // 竖滚轮转横向：鼠标在胶囊行上时不用去够滚动条
              if (Math.abs(e.deltaY) > Math.abs(e.deltaX)) {
                stripRef.current?.scrollBy({ left: e.deltaY, behavior: "smooth" });
              }
            }}
            onScroll={recalcStrip}
            className="chip-strip flex items-center gap-1.5 overflow-x-auto pr-0.5 pb-1"
            style={
              stripOverflow
                ? {
                    maskImage:
                      "linear-gradient(90deg, #000 0, #000 calc(100% - 14px), transparent 100%)",
                    WebkitMaskImage:
                      "linear-gradient(90deg, #000 0, #000 calc(100% - 14px), transparent 100%)",
                  }
                : undefined
            }
          >
            <button
              className="pill h-7 shrink-0 px-2.5"
              data-active={currentId === LIBRARY_ID}
              onClick={() => {
                if (searchOpen) closeSearch();
                void goTo(LIBRARY_ID);
              }}
            >
              全部音乐
            </button>
            {/* 虚拟「在线音乐」：固定第二位，按 song.online 实时过滤。
                不加右键菜单、不落盘为真实歌单，所以不会出现在 playlists 里。 */}
            <button
              className="pill h-7 shrink-0 px-2.5"
              data-active={currentId === ONLINE_ID}
              onClick={() => {
                if (searchOpen) closeSearch();
                void goTo(ONLINE_ID);
              }}
              title={`在线音乐 · ${onlineCount} 首（按 song.online 实时过滤）`}
            >
              <Cloud size={12} strokeWidth={2.1} className="mr-1" />
              在线音乐
            </button>
            {playlists.map((p) => (
              <button
                key={p.id}
                className="pill h-7 max-w-[132px] shrink-0 truncate px-2.5"
                data-active={currentId === p.id}
                onClick={() => {
                  if (searchOpen) closeSearch();
                  void goTo(p.id);
                }}
                onContextMenu={(e) => playlistMenu(e, p.id, p.name)}
                title={`${p.name} · ${p.songIds.length} 首`}
              >
                {p.name}
              </button>
            ))}
          </div>
          {/* 自绘水平滚动条：原生条已隐藏（.chip-strip 的 scrollbar-width:none）。
              thumb 视觉 4px、判定区透明加高到 12px，抓不住/丢 grab 的问题消失。 */}
          {stripOverflow && (
            <div
              className="absolute inset-x-0 bottom-0 z-10 h-2 cursor-pointer"
              style={{ transform: "translateY(4px)" }}
              onPointerDown={onTrackDown}
              onMouseEnter={showStrip}
              onMouseLeave={scheduleHideStrip}
              aria-hidden
            >
              <div
                className="chip-strip-thumb absolute bottom-0 left-0 h-1 cursor-grab rounded-full active:cursor-grabbing"
                data-visible={stripHover || stripDragging}
                data-dragging={stripDragging}
                style={{ left: stripGeom.left, width: stripGeom.width }}
                onPointerDown={onThumbDown}
              />
            </div>
          )}
        </div>
        <button
          className={cn(
            "icon-btn h-6 w-5 shrink-0",
            !(stripOverflow && canRight) && "invisible"
          )}
          disabled={!(stripOverflow && canRight)}
          onClick={() => scrollStrip(1)}
          title="右边的歌单"
        >
          <ChevronRight size={12} strokeWidth={2.6} />
        </button>
        <button
          className="icon-btn h-7 w-7 shrink-0"
          onClick={() => {
            setNewName("");
            setCreating(true);
          }}
          title="新建歌单"
        >
          <Plus size={13} strokeWidth={2.4} />
        </button>
      </div>

      {/* 表头：点击列名排序，再点一次反向。
          列宽刻意和 SongRow 对齐 —— [封面 28px] [歌名 flex-1] [时长] [更多 24px]，
          左右 px-2 与 gap-2 也保持一致，否则表头文字会和内容错位。
          行内不显示歌手（在悬停浮层里），但表头给一个"歌手"入口：
          按歌手排序是真实需求，不需要为此在行里多占一列。 */}
      {(!isDualSearch || searchScope === "local") && (
      <div className="mt-1 flex h-6 shrink-0 items-center gap-2 px-4 text-[10px] font-semibold text-ink-3">
        <button
          className={cn(
            "icon-btn h-5 w-7 shrink-0",
            listDesc && !sort.key && "text-accent-deep"
          )}
          disabled={Boolean(sort.key)}
          onClick={toggleDesc}
          title={
            sort.key
              ? "先取消表头排序再切换正序 / 倒序"
              : listDesc
                ? "当前倒序 · 点击切回正序"
                : "当前正序 · 点击切换倒序"
          }
        >
          <ArrowDownUp size={11} strokeWidth={2.3} />
        </button>
        <SortHeader
          label="标题"
          active={sort.key === "title"}
          asc={sort.asc}
          onClick={() => toggleSort("title")}
          className="shrink-0"
        />
        <SortHeader
          label="歌手"
          active={sort.key === "artist"}
          asc={sort.asc}
          onClick={() => toggleSort("artist")}
          className="shrink-0"
        />
        <span className="min-w-0 flex-1" />
        <SortHeader
          label="时长"
          active={sort.key === "duration"}
          asc={sort.asc}
          onClick={() => toggleSort("duration")}
          className="shrink-0"
        />
        <span className="w-6 shrink-0" />
      </div>

      )}

      {/* 列表 */}
      <div ref={listRef} className="scroll-thin mt-1 min-h-0 flex-1 overflow-y-auto px-2">
        {isDualSearch ? (
          <div className="flex flex-col gap-1 pb-2" data-testid="dual-search">
            {searchScope !== "online" && (
              <section data-testid="local-section">
                <div className="flex items-center justify-between px-2 pb-1 pt-1 text-[10.5px] font-semibold text-ink-3">
                  <span>本地曲库</span>
                  <span className="tabular-nums">{filtered.length}</span>
                </div>
                {filtered.length === 0 ? (
                  <p className="px-2 py-2 text-[10.5px] text-ink-3">本地列表没有匹配「{activeSearchText}」的歌曲</p>
                ) : (
                  <div className="flex flex-col gap-0.5">
                    {filtered.slice(0, MAX_ROWS).map(renderSongRow)}
                  </div>
                )}
              </section>
            )}

            {searchScope !== "local" && (
              <section data-testid="online-section" className={cn(searchScope === "online" && "pt-1")}>
                <div className="flex items-center justify-between px-2 pb-1 pt-1.5 text-[10.5px] font-semibold text-ink-3">
                  <span>网络结果{onlineState === "done" && onlineVisible.length > 0 ? `（前 ${onlineVisible.length} 条）` : ""}</span>
                  {onlineState === "loading" && <Loader2 size={12} className="animate-spin text-accent-deep" />}
                </div>

                {(onlineState === "loading" || onlineState === "idle") && (
                  <div className="flex items-center gap-2 rounded-[10px] bg-white/35 px-2.5 py-2.5 text-[10.5px] text-ink-3">
                    <Loader2 size={13} className="animate-spin text-accent-deep" />
                    正在搜索网络歌曲…
                  </div>
                )}
                {onlineState === "error" && (
                  <p className="rounded-[10px] bg-white/35 px-2.5 py-2 text-[10.5px] text-ink-3">
                    网络搜索暂不可用{searchScope === "all" ? "（上方本地结果不受影响）" : "，请稍后重试"}
                  </p>
                )}
                {onlineState === "done" && onlineVisible.length === 0 && (
                  <p className="rounded-[10px] bg-white/35 px-2.5 py-2 text-[10.5px] text-ink-3">
                    网上没有找到相关歌曲{failedOnlineSources.length > 0 ? "（部分平台未响应）" : ""}
                  </p>
                )}
                {onlineVisible.length > 0 && (
                  <div className="flex flex-col gap-0.5">
                    {onlineVisible.map((r) => (
                      <OnlineResultRow
                        key={`${r.sourceId}:${r.trackId}`}
                        item={r}
                        inLibrary={isAlreadyInLibrary(libraryKeySet, r.title, r.artist)}
                        busyKey={onlineBusyKey}
                        onListen={() => void runOnlineListen(r)}
                        onDownload={() => void runOnlineDownload(r)}
                      />
                    ))}
                    {failedOnlineSources.length > 0 && (
                      <p className="px-2 pt-1 text-[9.5px] text-ink-3">部分平台未响应，网络结果可能不全</p>
                    )}
                  </div>
                )}

                {onSearchOnlineMore && (
                  <button
                    type="button"
                    onClick={(e) => {
                      recordSearch(activeSearchText);
                      onSearchOnlineMore(e.currentTarget, activeSearchText);
                    }}
                    className="mt-1.5 flex w-full items-center justify-center gap-1 rounded-[9px] bg-white/50 py-1.5 text-[10.5px] font-semibold text-accent-deep transition-colors hover:bg-white/80"
                  >
                    查看更多网络结果
                    <ChevronRight size={12} />
                  </button>
                )}
              </section>
            )}
          </div>
        ) : filtered.length === 0 ? (
          <div className="flex h-full flex-col items-center justify-center gap-2 px-6 text-center">
            <ListMusic size={22} className="text-ink-3/60" strokeWidth={1.6} />
            <p className="text-[12.5px] font-medium text-ink-2">
              {query ? "没有匹配的歌曲" : "这里还没有歌"}
            </p>
            {!query && (
              currentId === ONLINE_ID ? (
                <button
                  className="pill press mt-1 h-7"
                  onClick={(e) => onOpenDownload(e.currentTarget, "search")}
                >
                  <Cloud size={12} strokeWidth={2.1} /> 去添加在线听
                </button>
              ) : (
                <button className="pill press mt-1 h-7" onClick={doImportFiles}>
                  <Plus size={12} /> 导入音频
                </button>
              )
            )}
          </div>
        ) : (
          <div className="flex flex-col gap-0.5 pb-2">
            {filtered.length > MAX_ROWS && (
              <div className="mb-1 rounded-[8px] bg-white/45 px-2.5 py-1.5 text-[10.5px] text-ink-3">
                仅显示前 {MAX_ROWS} 首（当前筛选共 {filtered.length} 首）；拖拽排序请清空搜索/排序筛选后操作，或用上方搜索缩小范围。
              </div>
            )}
            {filtered.slice(0, MAX_ROWS).map(renderSongRow)}
          </div>
        )}
      </div>

      {/* 底部导入与刷新：三按钮同排，紧凑内边距保证「导入文件夹」文字不换行 */}
      <div className="grid grid-cols-[1fr_1.15fr_1fr] gap-1.5 border-t border-[var(--line)] px-2.5 py-3">
        <Button
          variant="glass"
          size="sm"
          className="gap-1 whitespace-nowrap px-1 text-[11px]"
          disabled={busy !== null || refreshing}
          onClick={doImportFiles}
        >
          <Plus size={12} strokeWidth={2.4} /> 导入文件
        </Button>
        <Button
          variant="glass"
          size="sm"
          className="gap-1 whitespace-nowrap px-1 text-[11px]"
          disabled={busy !== null || refreshing}
          onClick={doImportFolder}
        >
          <FolderSearch size={12} strokeWidth={2.2} /> 导入文件夹
        </Button>
        <Button
          variant="glass"
          size="sm"
          className="gap-1 whitespace-nowrap px-1 text-[11px]"
          title="重新扫描已导入文件夹：自动重定位移动过的文件、更新缺失状态并补入新增歌曲"
          disabled={busy !== null || refreshing}
          onClick={() => void doRefreshLibrary()}
        >
          {refreshing ? (
            <Loader2 size={12} className="animate-spin" />
          ) : (
            <RefreshCw size={12} strokeWidth={2.2} />
          )}
          {refreshing ? "刷新中" : "刷新曲库"}
        </Button>
      </div>

      <Dialog
        open={creating || Boolean(renaming)}
        onClose={closeNameDialog}
        title={renaming ? "重命名歌单" : "新建歌单"}
        description={renaming ? "改名只影响显示，不会改动里面的歌曲。" : "给这组音乐起一个名字，之后可以随时改名。"}
        width={400}
        footer={
          <>
            <Button variant="ghost" size="sm" onClick={closeNameDialog}>
              取消
            </Button>
            <Button variant="accent" size="sm" onClick={() => void submitName()}>
              {renaming ? "重命名" : "创建"}
            </Button>
          </>
        }
      >
        <input
          autoFocus
          value={newName}
          onChange={(e) => setNewName(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") void submitName();
          }}
          placeholder="例如：夜间通勤"
          className="w-full rounded-ctl bg-white/70 px-3.5 py-2.5 text-[13px] font-medium text-ink outline-none ring-1 ring-white/80 placeholder:text-ink-3 focus:ring-2 focus:ring-[var(--accent-soft)]"
        />
      </Dialog>


      <DeleteLocalDialog targets={deleting} onClose={() => setDeleting([])} />

      {menu.node}
    </aside>
  );
}

/**
 * 表头的一列：可点击切换排序。
 *
 * 三态图标（用户一眼能看出"这一列能不能排、现在是正序还是倒序"）：
 * - 未激活：`⇅` 淡色，提示可点
 * - 升序：`↑`
 * - 降序：`↓`
 */
function SortHeader({
  label,
  active,
  asc,
  onClick,
  className,
}: {
  label: string;
  active: boolean;
  asc: boolean;
  onClick(): void;
  className?: string;
}) {
  const Icon = !active ? ChevronsUpDown : asc ? ArrowUp : ArrowDown;
  return (
    <button
      onClick={onClick}
      title={active ? `按${label}排序（再点一次${asc ? "倒序" : "取消"}）` : `按${label}排序`}
      className={cn(
        "flex items-center gap-0.5 rounded-[6px] px-1 py-0.5 transition-colors hover:bg-white/50",
        active ? "text-accent-deep" : "text-ink-3 hover:text-ink-2",
        className
      )}
    >
      <span>{label}</span>
      <Icon size={10} strokeWidth={2.6} className={active ? "" : "opacity-50"} />
    </button>
  );
}

function SongRow({
  song,
  num,
  active,
  playing,
  onPlay,
  wasDragged,
  onContext,
  canDrag,
  dragging,
  dropIndicator,
  onHandleDown,
  hoverEnabled,
}: {
  song: Song;
  num: number;
  active: boolean;
  playing: boolean;
  onPlay(): void;
  wasDragged?(): boolean;
  onContext(e: React.MouseEvent): void;
  /** 只有「默认顺序」时才能拖（搜索/表头排序时禁） */
  canDrag: boolean;
  /** 正在被拖的那一行（半透明） */
  dragging: boolean;
  /** 这一行上方 / 下方要画插入线 */
  dropIndicator: "before" | "after" | null;
  /** 鼠标按住拖拽手柄 → 开始拖 */
  onHandleDown(): void;
  /** 是否允许弹悬停详情（拖拽中为 false —— 否则扫过的行会叠一堆卡片） */
  hoverEnabled: boolean;
}) {
  // 悬停详情：鼠标停留 220ms 才出，避免扫过列表时闪。
  // 🔴 浮层（睡眠定时/音效等）打开时一律不弹：
  //    浮层带 backdrop-blur + 遮罩，鼠标"看起来在列表上"其实被遮罩挡着，
  //    React 的 mouseEnter 仍会按几何位置命中 → 详情卡弹出来却收不回去
  //    （遮罩 pointer-events-none，行永远收不到 mouseleave），一直挂着遮挡视觉。
  const hasCover = useHasCover(song.filepath);
  const [hover, setHover] = useState<{ x: number; y: number } | null>(null);
  const timer = useRef<number>(0);

  /** 有任何全局浮层（睡眠定时等）打开时，禁止悬停详情 */
  const overlayBlocking = () =>
    document.documentElement.dataset.sleepOpen === "1" ||
    document.documentElement.dataset.overlayOpen === "1";

  const showDetail = (e: React.MouseEvent<HTMLButtonElement>) => {
    // 仅「行首封面/序号块」悬停触发；保留 220ms 停留阈值防止扫过封面列时闪卡。
    // 定时器到点时再查一次：220ms 内可能刚打开了浮层或进入拖拽。
    if (!hoverEnabled || overlayBlocking()) return;
    const rect = e.currentTarget.getBoundingClientRect();
    const x = rect.left;
    const y = rect.top;
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => {
      if (overlayBlocking()) return;
      setHover({ x, y });
    }, 220);
  };
  const hideDetail = () => {
    window.clearTimeout(timer.current);
    setHover(null);
  };
  useEffect(() => () => window.clearTimeout(timer.current), []);

  // 一旦进入拖拽（或从可悬停切到不可悬停），立刻清掉已经挂着的详情卡，
  // 否则拖起来之后那张卡还悬在半空。
  useEffect(() => {
    if (!hoverEnabled) {
      window.clearTimeout(timer.current);
      setHover(null);
    }
  }, [hoverEnabled]);

  // 全局兜底：浮层打开 / 鼠标离开窗口 / 窗口失焦 时，立刻收掉详情卡。
  // 遮罩 pointer-events-none 时行收不到 mouseleave，只能靠这些信号兜底。
  useEffect(() => {
    if (!hover) return;
    const close = () => {
      window.clearTimeout(timer.current);
      setHover(null);
    };
    const onOverlay = () => close();
    const onMouseOut = (e: MouseEvent) => {
      // 鼠标移出整个文档（relatedTarget 为空）才算离开，行间移动不算
      if (!e.relatedTarget) close();
    };
    document.addEventListener("pointerleave", onMouseOut as unknown as EventListener);
    window.addEventListener("blur", close);
    document.addEventListener("overlay-open", onOverlay);
    return () => {
      document.removeEventListener("pointerleave", onMouseOut as unknown as EventListener);
      window.removeEventListener("blur", close);
      document.removeEventListener("overlay-open", onOverlay);
    };
  }, [hover]);

  return (
    <div
      onClick={(e) => {
        if (e.detail !== 1) return;
        if (wasDragged?.()) return;
        onPlay();
      }}
      onContextMenu={onContext}
      // data-song-row：pointermove 时据此定位「鼠标在哪一行」
      // （见 QueuePanel 的 hitRow；不要用 draggable，Tauri 会拦 HTML5 DnD）
      data-song-row={song.id}
      className={cn(
        // 行高 38：用户两次要求收紧，从 50 → 44 → 38。
        // 38 + 28px 封面 = 上下各 5px，是「还能看清封面、但不浪费纵向空间」的下限。
        // 再小封面就要缩到 24，一排放 8-9 首也认不清了。
        "group relative flex h-[38px] cursor-pointer items-center gap-2 rounded-[10px] px-2 transition-colors duration-200",
        active ? "bg-white/62 shadow-[inset_0_1px_0_rgba(255,255,255,0.9)]" : "hover:bg-white/35",
        // 被拖的那行淡出，提示"它正在移动"
        dragging && "opacity-35",
        // 落点插入线：上边界 / 下边界一条强调色细线
        dropIndicator === "before" && "before:absolute before:inset-x-1 before:top-0 before:h-[2px] before:rounded-full before:bg-accent",
        dropIndicator === "after" && "after:absolute after:inset-x-1 after:bottom-0 after:h-[2px] after:rounded-full after:bg-accent"
      )}
    >
      {/* 封面 / 序号二选一，宽度固定 —— 切换时整行不跳动。
          没有内嵌封面时**不显示首字母色块**：色相是按标题哈希出来的，
          跟歌本身无关，一排彩色方块比没有更难认。 */}
      {/* 详情卡只在行首封面/序号上触发：找歌扫列表经过歌名/时长不弹窗，不挡视线 */}
      <button
        className="group/cover relative flex h-7 w-7 shrink-0 items-center justify-center"
        onMouseEnter={showDetail}
        onMouseLeave={hideDetail}
        onClick={(e) => {
          e.stopPropagation();
          hideDetail();
          onPlay();
        }}
      >
        {hasCover ? (
          <>
            <SongAvatar song={song} size={28} rounded="rounded-[8px]" className="queue-cover" hideWhenEmpty />
            {!active && (
              <span className="absolute inset-0 z-20 flex items-center justify-center rounded-[8px] bg-[rgba(24,26,48,0.42)] opacity-0 transition-opacity duration-200 group-hover/cover:opacity-100">
                <Play size={12} className="text-white" strokeWidth={2.4} fill="currentColor" />
              </span>
            )}
            {active && (
              <span className="absolute inset-0 z-20 flex items-center justify-center rounded-[8px] bg-[rgba(24,26,48,0.46)]">
                {playing ? (
                  <span className="flex items-end gap-[2px]">
                    {[0, 1, 2].map((i) => (
                      <span
                        key={i}
                        className="eq-bar-sm h-[12px] w-[2.5px] rounded-full bg-white"
                        style={{ animationDuration: `${1 + i * 0.16}s` }}
                      />
                    ))}
                  </span>
                ) : (
                  <Play size={13} className="text-white" strokeWidth={2.4} fill="currentColor" />
                )}
              </span>
            )}
          </>
        ) : active ? (
          // 无封面但在播：只显示播放指示，不造色块
          <span className="flex items-end gap-[2px]">
            {playing ? (
              [0, 1, 2].map((i) => (
                <span
                  key={i}
                  className="eq-bar-sm h-[12px] w-[2.5px] rounded-full bg-accent-deep"
                  style={{ animationDuration: `${1 + i * 0.16}s` }}
                />
              ))
            ) : (
              <Play size={13} className="text-accent-deep" strokeWidth={2.4} fill="currentColor" />
            )}
          </span>
        ) : (
          // 无封面且不播：显示序号，hover 变成播放图标
          <>
            <span className="text-[10.5px] font-semibold tabular-nums text-ink-3/70 transition-opacity duration-200 group-hover/cover:opacity-0">
              {num}
            </span>
            <Play
              size={12}
              className="absolute text-ink opacity-0 transition-opacity duration-200 group-hover/cover:opacity-100"
              strokeWidth={2.4}
              fill="currentColor"
            />
          </>
        )}
      </button>

      <div className="min-w-0 flex-1">
        {/* 列表只显示歌名。
            之前第二行放「艺术家 · 有歌词」，别人用的时候看不懂那是啥，
            而且文件名里带署名（`歌名-五年`）时会被拆得乱七八糟。
            详情统一放到鼠标悬停的浮层里，需要时再看。 */}
        <div className="flex min-w-0 items-center gap-1.5">
          <p
            className={cn(
              "min-w-0 truncate text-[12.5px] font-semibold leading-tight",
              song.missing ? "text-ink-3" : active ? "text-accent-deep" : "text-ink"
            )}
          >
            {song.title}
          </p>
          {song.missing && (
            <span
              className="shrink-0 rounded-full bg-black/5 px-1.5 py-[1.5px] text-[9px] font-semibold leading-none text-ink-3"
              title={
                song.online
                  ? "本地缓存已清理（索引与歌单收藏已保留），点击将自动重新缓存并播放"
                  : `文件暂不在原位置（索引与歌单已保留，可右键「重新定位文件…」）：${song.filepath}`
              }
            >
              缺失
            </span>
          )}
          {/* 在线收听标识：缓存在本地可离线播；缓存已清理时提示点击自动重下 */}
          {song.online && (
            <span
              className="flex shrink-0 items-center gap-0.5 rounded-full bg-accent/12 px-1.5 py-[1.5px] text-[9px] font-semibold leading-none text-accent-deep"
              title={
                song.missing
                  ? `在线收听（本地缓存已清理 · ${song.online.sourceId}，点击将自动重新缓存）`
                  : `在线收听（已缓存到本地 · ${song.online.sourceId}${song.online.quality ? " · " + song.online.quality : ""}），缓存文件可离线播放`
              }
            >
              <Cloud size={9} strokeWidth={2.2} />
              在线
            </span>
          )}
        </div>
      </div>

      <span className="shrink-0 text-[10.5px] font-medium tabular-nums text-ink-3">
        {song.duration > 0 ? formatTime(song.duration) : "--:--"}
      </span>

      {/* 拖拽手柄：放在**最右侧、时长之后**（原来是插在最左边，会凭空多出
          一列 16px，整列封面右移 — 用户说"前面留着一块空白视觉上不对劲"）。
          收在这里和「…」按钮并排，都是 hover 才显形，不占常驻宽度。

          🔴 用 span 不用 button —— 避免多一个 tab 焦点、也不触发按钮语义。
          🔴 拖拽**只能从这里开始**（onPointerDown）——
             整行 pointerdown 会和「点击播放 / 右键菜单」抢事件。
          只有默认顺序时才有（canDrag），筛选/表头排序时整个不渲染。 */}
      {canDrag && (
        <span
          className="flex h-6 w-4 shrink-0 cursor-grab items-center justify-center text-ink-3/55 opacity-0 transition-opacity group-hover:opacity-100 active:cursor-grabbing"
          title="拖动调整顺序"
          aria-hidden
          onPointerDown={(e) => {
            // 只认鼠标左键（中键/右键不触发拖拽）
            if (e.button !== 0) return;
            e.preventDefault(); // 阻止文字选择/默认拖拽
            onHandleDown();
          }}
        >
          <GripVertical size={13} strokeWidth={2} />
        </span>
      )}

      <button
        className="icon-btn h-6 w-6 opacity-0 transition-opacity group-hover:opacity-100"
        onClick={onContext}
        title="更多"
      >
        <MoreHorizontal size={14} />
      </button>

      {/* 悬停详情：艺术家 / 专辑 / 时长 / 是否有歌词 / 文件格式 */}
      <SongHoverCard song={song} pos={hover} />
    </div>
  );
}

/**
 * 歌曲悬停详情卡。
 *
 * 用 fixed 定位跟着鼠标走，不用 transform 浮层 ——
 * 列表是 `overflow-y-auto`，绝对定位的卡片会被裁掉。
 * 只在鼠标真正停下时才出现（延迟 220ms），避免扫过列表时闪个不停。
 */
function SongHoverCard({
  song,
  pos,
}: {
  song: Song;
  pos: { x: number; y: number } | null;
}) {
  // 必须走 portal：列表容器是 overflow-y-auto，
  // 即使 position:fixed 也可能被祖先的 transform/contain 裁剪掉。
  return createPortal(
    <AnimatePresence>
      {pos && (
        <motion.div
            initial={{ opacity: 0, y: 4 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0 }}
            transition={{ duration: 0.14 }}
            style={{
              position: "fixed",
              // 锚定封面位置（不随鼠标抖动）：展开到封面左侧，往右展开会盖住歌名。
              left: Math.max(8, pos.x - 232),
              top: Math.max(8, Math.min(pos.y - 4, window.innerHeight - 132)),
            }}
          className="queue-tip pointer-events-none z-[140] w-[224px] rounded-[12px] border border-white/70 bg-[rgba(255,255,255,0.96)] p-2.5 shadow-[0_20px_40px_-20px_rgba(30,32,80,0.55)] backdrop-blur-xl"
        >
          <p className="truncate text-[11.5px] font-semibold text-ink">{song.title}</p>
          <dl className="mt-1.5 space-y-[3px] text-[10px] leading-snug">
            <DetailRow label="艺术家" value={song.artist || "—"} />
            {song.album && <DetailRow label="专辑" value={song.album} />}
            <DetailRow
              label="时长"
              value={song.duration > 0 ? formatTime(song.duration) : "—"}
            />
            <DetailRow label="歌词" value={song.lrcPath ? "有" : "无"} />
          </dl>
        </motion.div>
      )}
    </AnimatePresence>,
    document.body
  );
}

function DetailRow({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex items-baseline gap-2">
      <dt className="w-[34px] shrink-0 text-ink-3">{label}</dt>
      <dd className="min-w-0 flex-1 truncate font-medium text-ink-2">{value}</dd>
    </div>
  );
}


/**
 * 网络搜索结果紧凑行（右侧栏宽度约 300px）：
 * 左封面 32px + 歌名/歌手与来源 + 「库中已有」徽标，右侧「在线听」与「下载」图标按钮。
 * 单击主区域 = 在线听（不下载）；「库中已有」只打标不隐藏（方便重下更高音质版本）。
 */
function OnlineResultRow({
  item,
  inLibrary,
  busyKey,
  onListen,
  onDownload,
}: {
  item: SearchResult;
  inLibrary: boolean;
  busyKey: string | null;
  onListen(): void;
  onDownload(): void;
}) {
  const cover = useRemoteCover(item.coverUrl || undefined, "https://music.163.com/");
  const noAudio = item.effectiveQuality === null;
  const rowKeyL = `l:${item.sourceId}:${item.trackId}`;
  const rowKeyD = `d:${item.sourceId}:${item.trackId}`;
  const busy = busyKey !== null;

  return (
    <div
      data-online-row={`${item.sourceId}:${item.trackId}`}
      className={cn(
        "flex items-center gap-2 rounded-[10px] px-2 py-1.5 transition-colors hover:bg-white/45",
        noAudio && "opacity-55"
      )}
    >
      <button
        type="button"
        className="flex min-w-0 flex-1 items-center gap-2 text-left outline-none"
        disabled={noAudio}
        onClick={onListen}
        title={noAudio ? item.note || "当前音源暂无可用音频" : "点击在线听（验证可播后才入列表）"}
      >
        <span className="flex h-8 w-8 shrink-0 items-center justify-center overflow-hidden rounded-[8px] bg-[linear-gradient(150deg,var(--accent-soft),rgba(255,255,255,0.7))]">
          {cover.url ? (
            <img src={cover.url} alt="" className="h-full w-full object-cover" draggable={false} />
          ) : (
            <Music4 size={14} className="text-accent-deep/70" strokeWidth={1.8} />
          )}
        </span>
        <span className="min-w-0 flex-1">
          <span className="flex items-center gap-1">
            <span className="truncate text-[11.5px] font-semibold text-ink">{item.title}</span>
            {inLibrary && (
              <span className="shrink-0 rounded bg-white/75 px-1 py-px text-[9px] font-medium text-ink-3 ring-1 ring-white/80">
                库中已有
              </span>
            )}
          </span>
          <span className="mt-0.5 block truncate text-[9.5px] text-ink-3">
            {noAudio ? (
              <span className="text-[#B71F35]">无可用音源</span>
            ) : (
              `${item.artist || "未知歌手"} · ${item.sourceName} · ${item.durationSecs > 0 ? formatTime(item.durationSecs * 1000) : "--:--"}`
            )}
          </span>
        </span>
      </button>

      <button
        type="button"
        data-online-action="listen"
        disabled={noAudio || busy}
        onClick={onListen}
        title="在线听"
        className="flex h-7 w-7 shrink-0 items-center justify-center rounded-full bg-accent-soft text-accent-deep transition hover:brightness-95 disabled:cursor-not-allowed disabled:opacity-40"
      >
        {busyKey === rowKeyL ? <Loader2 size={12} className="animate-spin" /> : <Headphones size={12} />}
      </button>
      <button
        type="button"
        data-online-action="download"
        disabled={noAudio || busy}
        onClick={onDownload}
        title="下载到本地（加入下载队列）"
        className="flex h-7 w-7 shrink-0 items-center justify-center rounded-full bg-white/60 text-ink-2 transition hover:bg-white/90 disabled:cursor-not-allowed disabled:opacity-40"
      >
        {busyKey === rowKeyD ? <Loader2 size={12} className="animate-spin" /> : <Download size={12} />}
      </button>
    </div>
  );
}
