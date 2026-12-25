import { listen } from "@tauri-apps/api/event";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { AnimatePresence, motion } from "framer-motion";
import { ArrowDownToLine,
  ArrowRight,
  CheckCircle2,
  CircleSlash,
  CloudDownload,
  Download,
  Gauge,
  Link2,
  Loader2,
  Music2,
  Search,
  Pause,
  Play,
  RotateCcw,
  Sparkles,
  Trash2,
  TriangleAlert,
  X,
  FolderOpen,
  ShieldAlert,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { usePlayer } from "@/store/player";
import { api } from "@/lib/api";
import { useRemoteCover } from "@/lib/cover";
import { formatSize, formatTime } from "@/lib/format";
import {
  QUALITY_LABEL,
  type DownloadSettings,
  type DownloadTask,
  type PlatformCapability,
  type Quality,
  type QueueStats,
  type RemoteSong,
  type SearchResult,
  type TaskState,
} from "@/lib/types";
import { cn } from "@/lib/utils";
import { useApp } from "@/store/app";
import { toast } from "@/store/toast";
import { SearchPanel } from "./SearchPanel";
import { Button } from "./ui/Button";
import { Dialog } from "./ui/Dialog";
import { Progress } from "./ui/Progress";
import { Select } from "./ui/Select";
import { Switch } from "./ui/Switch";

export type DownloadTab = "search" | "import" | "queue";

interface Props {
  open: boolean;
  onClose(): void;
  /** 触发按钮，弹窗以它为锚点「长出来 / 缩回去」 */
  anchor?: HTMLElement | null;
  /** 这次打开要落在哪个页签。每次从关闭→打开时生效，不打断弹窗内切页。 */
  initialTab?: DownloadTab;
}

const STATIC_PLATFORMS: PlatformCapability[] = [
  { key: "netease", name: "网易云音乐", audio: true, lyrics: true, needsLogin: false, note: "完整支持 · 音频 + 歌词" },
  { key: "kugou", name: "酷狗音乐", audio: true, lyrics: true, needsLogin: false, note: "分享链解析" },
  { key: "qqmusic", name: "QQ 音乐", audio: false, lyrics: true, needsLogin: true, note: "仅歌词（音频需登录）" },
  { key: "qishui", name: "汽水音乐", audio: false, lyrics: false, needsLogin: false, note: "接口限制，暂不支持" },
];

const QUALITY_OPTIONS: { value: Quality; label: string; hint?: string }[] = [
  { value: "master", label: "超清母带", hint: "Hi-Res" },
  { value: "lossless", label: "无损", hint: "FLAC" },
  { value: "high", label: "高品质", hint: "320k" },
  { value: "standard", label: "标准", hint: "128k" },
];

/** 任务状态 → 视觉语气。避免在 JSX 里堆 if */
const STATE_TONE: Record<TaskState, { dot: string; text: string }> = {
  queued: { dot: "bg-[rgba(120,126,180,0.75)]", text: "text-ink-3" },
  preprocess: { dot: "bg-[#C08A2E] animate-pulse", text: "text-[#8A6114]" },
  downloading: { dot: "bg-[var(--accent)] animate-pulse", text: "text-accent-deep" },
  postprocess: { dot: "bg-[#C08A2E] animate-pulse", text: "text-[#8A6114]" },
  retrying: { dot: "bg-[#C08A2E] animate-pulse", text: "text-[#8A6114]" },
  paused: { dot: "bg-[rgba(120,126,180,0.75)]", text: "text-ink-3" },
  cancelled: { dot: "bg-[rgba(120,126,180,0.55)]", text: "text-ink-3" },
  failed: { dot: "bg-[#F0435C]", text: "text-[#B71F35]" },
  completed: { dot: "bg-[#11A67F]", text: "text-[#0B7B5C]" },
  skipped: { dot: "bg-[#11A67F]", text: "text-[#0B7B5C]" },
};

const STATE_LABEL: Record<TaskState, string> = {
  queued: "排队中",
  preprocess: "解析中",
  downloading: "下载中",
  postprocess: "写入标签",
  retrying: "等待重试",
  paused: "已暂停",
  cancelled: "已取消",
  failed: "失败",
  completed: "已完成",
  skipped: "已存在",
};

export function DownloadDialog({ open, onClose, anchor, initialTab = "search" }: Props) {
  const [tab, setTab] = useState<DownloadTab>(initialTab);
  const [link, setLink] = useState("");
  const [parsing, setParsing] = useState(false);
  const [remote, setRemote] = useState<RemoteSong | null>(null);
  const [error, setError] = useState("");

  const [tasks, setTasks] = useState<DownloadTask[]>([]);
  const [stats, setStats] = useState<QueueStats | null>(null);
  const [settings, setSettings] = useState<DownloadSettings | null>(null);
  const [platforms, setPlatforms] = useState<PlatformCapability[]>(STATIC_PLATFORMS);
  const applySnapshot = useApp((s) => s.applySnapshot);

  // 「在线音乐」空态按钮会带 initialTab="search" 直达搜索页。
  // 只在打开（或入口明确换页签）时落位，弹窗内手动切页不会被拽回去。
  useEffect(() => {
    if (open) setTab(initialTab);
  }, [open, initialTab]);

  // ---------------------------------------------------------- 队列订阅
  const refreshList = useCallback(async () => {
    try {
      const [list, st] = await api.downloadList();
      setTasks(list);
      setStats(st);
    } catch (e) {
      console.warn("拉取下载队列失败:", e);
    }
  }, []);

  useEffect(() => {
    if (!open) return;
    void refreshList();
    void api
      .downloadSettingsGet()
      .then(setSettings)
      .catch((e) => console.warn("读取下载设置失败:", e));
    void api
      .downloadPlatforms()
      .then(setPlatforms)
      .catch((e) => console.warn("读取平台能力失败:", e));

    // listen() 返回 Promise：cleanup 早于 resolve 时也要退订，避免 StrictMode 残留监听
    let disposed = false;
    const unsubs: Array<() => void> = [];
    const keep = (fn: () => void) => {
      if (disposed) fn();
      else unsubs.push(fn);
    };
    // 明细事件只更新单条任务，避免整个列表重渲染。
    // 🔴 完成入库 / 失败提示由 App 层常驻订阅唯一负责（一键静默下载时弹窗没打开），
    //    这里只管展示，不再重复调 downloadIngest 或弹 toast。
    void listen<{ kind: string; task: DownloadTask; stats: QueueStats }>(
      "download:task",
      (e) => {
        if (disposed) return;
        const { task, stats } = e.payload;
        setStats(stats);
        setTasks((prev) => {
          const i = prev.findIndex((t) => t.id === task.id);
          if (i < 0) return [task, ...prev];
          const next = prev.slice();
          next[i] = task;
          return next;
        });
      }
    ).then(keep);

    void listen<[string, DownloadTask[], QueueStats]>("download:queue", (e) => {
      if (disposed) return;
      const [, list, st] = e.payload;
      setTasks(list);
      setStats(st);
    }).then(keep);

    return () => {
      disposed = true;
      unsubs.forEach((fn) => fn());
    };
  }, [open, refreshList]);

  // 关闭时清理瞬时状态，避免下次打开看到上一次的解析结果
  useEffect(() => {
    if (open) return;
    setRemote(null);
    setError("");
    setParsing(false);
    setLink("");
  }, [open]);

  // ---------------------------------------------------------- 解析 / 入队
  const resolve = async () => {
    if (!link.trim() || parsing) return;
    setParsing(true);
    setError("");
    setRemote(null);
    try {
      setRemote(await api.resolveLink(link));
    } catch (e) {
      setError(String(e));
    } finally {
      setParsing(false);
    }
  };

  const enqueue = async () => {
    if (!remote) return;
    try {
      await api.downloadEnqueue(remote);
      toast.info(`已加入下载队列：${remote.name}`);
      setLink("");
      setRemote(null);
      setTab("queue");
      void refreshList();
    } catch (e) {
      setError(String(e));
    }
  };

  /**
   * 搜索结果 → 下载队列。
   *
   * 走的是**已有入口**：`resolve_track`（拿 RemoteSong）→ `download_enqueue`。
   * 不新开下载方法，也不在搜索里直接下 —— 搜索只管列候选。
   */
  const downloadFromSearch = async (r: SearchResult, fromChart: boolean) => {
    try {
      const song = await api.resolveTrack(r.sourceId, r.trackId, r.requestedQuality, {
        name: r.title,
        artist: r.artist,
        album: r.album,
        durationSecs: r.durationSecs,
        coverUrl: r.coverUrl,
      });
      await api.downloadEnqueue(song);
      const actual = song.availableQuality;
      toast.info(
        actual && actual !== r.requestedQuality
          ? `已加入队列：${song.name}（${QUALITY_LABEL[r.requestedQuality]}不可用，将下载${QUALITY_LABEL[actual]}）`
          : `已加入队列：${song.name}`
      );
      // 榜单来源要保持结果页，方便连续对照榜单点下一首；
      // 手动搜索维持原行为：入队后跳到队列页。
      if (!fromChart) setTab("queue");
      void refreshList();
    } catch (e) {
      toast.error(`加入队列失败：${e}`);
    }
  };

  /**
   * 搜索结果 → 在线收听。
   * 后端先预检（Range 拉前 64KB 看是不是音频）+ 缓存到本地，通过才入库；
   * 失败时 toast 原因、不入列（不让"不能听的空壳"进列表）。
   */
  const listenSeqRef = useRef(0);

  const listenFromSearch = async (r: SearchResult) => {
    // 代次保护：连点两首不同的「在线收听」时，先到慢的请求完成后不能覆盖后点的歌
    const seq = ++listenSeqRef.current;
    try {
      const res = await api.onlineAdd({
        sourceId: r.sourceId,
        trackId: r.trackId,
        title: r.title,
        artist: r.artist,
        album: r.album,
        coverUrl: r.coverUrl,
        durationSecs: r.durationSecs,
      });
      if (seq !== listenSeqRef.current) return;
      // 搜索页操作结果统一走屏幕中央提示（用户正在操作，底部 toast 容易被漏掉）
      if (res.kind === "failed") {
        toast.center.error(res.message || "该音源暂时不可用，未加入列表");
        return;
      }
      const snap = await api.snapshot();
      if (seq !== listenSeqRef.current) return;
      applySnapshot(snap);
      if (!res.song) {
        toast.center.info(res.message || "已处理");
        return;
      }

      // 真正起播：不在队列就追加到播放队列尾部并播放，在队列则跳到下标播放。
      try {
        await usePlayer.getState().playSong(res.song);
      } catch (e) {
        toast.center.error(`已加入歌曲列表，但起播失败：${e}`);
        return;
      }
      if (seq !== listenSeqRef.current) return;
      const ps = usePlayer.getState();
      const title = res.song.title || r.title;
      const playingThis = ps.playing && (ps.playingSong?.id === res.song.id || ps.playingId === res.song.id);
      if (playingThis) {
        if (res.kind === "exists_local") {
          toast.center.success(`正在播放本地版：${title}`);
        } else if (res.kind === "already") {
          toast.center.success(`正在播放缓存歌曲：${title}`);
        } else {
          toast.center.success(`已开始播放：${title}`);
        }
      } else {
        toast.center.info(`已加入歌曲列表，但暂未起播：${title}${ps.audioError ? `（${ps.audioError}）` : "（请点播放键重试）"}`);
      }
    } catch (e) {
      if (seq === listenSeqRef.current) {
        toast.center.error(`在线收听失败：${e}`);
      }
    }
  };

  const settingsRef = useRef(settings);
  settingsRef.current = settings;
  const patchChainRef = useRef<Promise<void>>(Promise.resolve());
  const patchSettings = (patch: Partial<DownloadSettings>): Promise<void> => {
    const cur = settingsRef.current;
    if (!cur) return Promise.resolve();
    const prev = cur;
    const next = { ...cur, ...patch };
    settingsRef.current = next;
    setSettings(next);
    // 串行提交并基于最新草稿合并：快速连改两项不会互相覆盖或乱序回写
    patchChainRef.current = patchChainRef.current
      .catch(() => undefined)
      .then(() => api.downloadSettingsSet(settingsRef.current ?? next))
      .then((saved) => {
        settingsRef.current = saved;
        setSettings(saved);
      })
      .catch((e) => {
        settingsRef.current = prev;
        setSettings(prev);
        toast.error(`保存下载设置失败：${e}`);
      });
    return patchChainRef.current;
  };

  const activeCount = tasks.filter((t) =>
    ["preprocess", "downloading", "postprocess", "retrying", "queued"].includes(t.state)
  ).length;

  return (
    <Dialog
      open={open}
      onClose={onClose}
      anchor={anchor}
      width={722}
      height="min(767px, calc(100dvh - 3rem))"
      bodyClassName="flex flex-col"
      title={
        <span className="flex items-center gap-2">
          <Sparkles size={16} strokeWidth={2.2} className="text-accent-deep" />
          网络导入
          {activeCount > 0 && (
            <span className="pill h-[19px] px-1.5 text-[10px]">{activeCount} 进行中</span>
          )}
        </span>
      }
      description={
        tab === "search"
          ? "关键词并发搜索所有音源，合并去重后按可用音质排序。选中即可加入下载队列，音质不可用时自动降级。"
          : "粘贴分享文案或链接，自动识别平台并解析歌曲信息。下载在后台排队，可暂停/续传，音质不可用时自动降级。"
      }
      footer={
        <>
          <Button variant="ghost" size="sm" onClick={onClose}>
            关闭
          </Button>
          {tab === "search" && (
            <span className="mr-auto text-[10.5px] text-ink-3">
              ↑↓ 选择 · Enter 加入下载队列
            </span>
          )}
          {tab === "import" && remote && (
            <Button
              variant="accent"
              size="sm"
              onClick={() => void enqueue()}
              disabled={!remote.downloadable}
            >
              <Download size={13} strokeWidth={2.2} /> 加入下载队列
            </Button>
          )}
          {tab === "queue" && tasks.length > 0 && (
            <>
              <Button variant="ghost" size="sm" onClick={() => void api.downloadPauseAll().then(refreshList).catch((e) => toast.error(`全部暂停失败：${e}`))}>
                <Pause size={13} /> 全部暂停
              </Button>
              <Button variant="soft" size="sm" onClick={() => void api.downloadClearFinished().then(refreshList).catch((e) => toast.error(`清理失败：${e}`))}>
                <Trash2 size={13} /> 清理已结束
              </Button>
            </>
          )}
        </>
      }
    >
      {/* Tab 切换 */}
      <div className="mb-3 flex items-center gap-1">
        {(
          [
            ["search", "搜索", <Search key="s" size={13} />],
            ["import", "链接导入", <Link2 key="i" size={13} />],
            ["queue", `下载队列${tasks.length ? ` · ${tasks.length}` : ""}`, <CloudDownload key="q" size={13} />],
          ] as const
        ).map(([key, label, icon]) => (
          <button
            key={key}
            className="pill h-8 gap-1.5 px-3 text-[11.5px]"
            data-active={tab === key}
            onClick={() => setTab(key)}
          >
            {icon}
            {label}
          </button>
        ))}
        {settings && (
          <div className="ml-auto flex items-center gap-2">
            <span className="text-[10.5px] font-medium text-ink-3">音质</span>
            <Select<Quality>
              width={132}
              value={settings.preferredQuality}
              options={QUALITY_OPTIONS}
              onChange={(q) => void patchSettings({ preferredQuality: q })}
            />
          </div>
        )}
      </div>

      {/*
        内容区**定高**：三个页签各自内容差很多（搜索 509 / 导入 360 / 队列 563），
        以前切页签弹窗跟着一跳一跳，像被人拽了一下。
        外框高度由 Dialog 的 height 锁死，这里 flex-1 填满剩余空间，
        内容超出就在区内滚 —— 三态切换时窗口高度恒定。
      */}
      <div className="flex min-h-0 flex-1 flex-col overflow-y-auto pr-1 dialog-scroll">
      <AnimatePresence mode="wait">
        {tab === "search" ? (
          <motion.div
            key="search"
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            className="flex min-h-full flex-col"
          >
            <SearchPanel
              preferred={settings?.preferredQuality ?? "lossless"}
              active={open && tab === "search"}
              onDownload={downloadFromSearch}
              onListen={listenFromSearch}
            />
          </motion.div>
        ) : tab === "import" ? (
          <motion.div key="import" initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0 }}>
            <div className="flex items-center gap-2 rounded-ctl bg-white/65 px-3 py-2 ring-1 ring-white/80 focus-within:ring-2 focus-within:ring-[var(--accent-soft)]">
              <Link2 size={14} className="shrink-0 text-ink-3" />
              <input
                value={link}
                onChange={(e) => setLink(e.target.value)}
                onKeyDown={(e) => e.key === "Enter" && void resolve()}
                placeholder="粘贴分享链接，或直接输入网易云歌曲 ID"
                className="w-full bg-transparent text-[12.5px] font-medium text-ink outline-none placeholder:text-ink-3"
              />
              <Button
                variant="soft"
                size="xs"
                className="shrink-0 whitespace-nowrap"
                onClick={() => void resolve()}
                disabled={parsing || !link.trim()}
              >
                {parsing ? <Loader2 size={12} className="animate-spin" /> : "解析"}
              </Button>
            </div>

            {error && (
              <div className="mt-3 flex items-start gap-2 rounded-ctl bg-[rgba(240,67,92,0.1)] px-3 py-2 text-[11.5px] font-medium leading-relaxed text-[#B71F35]">
                <TriangleAlert size={13} className="mt-0.5 shrink-0" />
                {error}
              </div>
            )}

            {remote && <RemotePreview remote={remote} />}

            <PlatformGrid platforms={platforms} />
          </motion.div>
        ) : (
          <motion.div
            key="queue"
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            // min-h-full + flex-col：把「下载选项」压到正文区底部，
            // 否则它会跟着空态一起浮在中间，下面留一大块空
            className="flex min-h-full flex-col"
          >
            {tasks.length === 0 ? (
              <div className="flex flex-col items-center justify-center gap-2 py-12 text-center">
                <CloudDownload size={26} className="text-ink-3/50" strokeWidth={1.5} />
                <p className="text-[12.5px] font-medium text-ink-2">下载队列是空的</p>
                <p className="text-[11px] text-ink-3">切到「导入」粘贴链接，解析后加入队列</p>
                {settings && (
                  <p className="mt-2 flex max-w-[420px] items-start gap-1 text-[10px] leading-snug text-ink-3">
                    <ArrowDownToLine size={10} className="mt-[2px] shrink-0" />
                    <span>
                      无损不可用时会按「
                      {settings.fallbackChain.map((q) => QUALITY_LABEL[q]).join(" → ")}
                      」依次尝试，最终实际音质会标在任务上。
                    </span>
                  </p>
                )}
              </div>
            ) : (
              <div className="flex flex-col gap-1.5">
                {tasks.map((t) => (
                  <TaskRow key={t.id} task={t} onChanged={refreshList} />
                ))}
              </div>
            )}
            {settings && (
              <div className="mt-auto pt-3">
                <DownloadOptions settings={settings} patch={patchSettings} stats={stats} />
              </div>
            )}
          </motion.div>
        )}
      </AnimatePresence>
      </div>
    </Dialog>
  );
}

// ---------------------------------------------------------------- 解析预览

function RemotePreview({ remote }: { remote: RemoteSong }) {
  const cover = useRemoteCover(remote.coverUrl, "https://music.163.com/");
  const q = remote.availableQuality;

  return (
    <div className="mt-3 flex items-center gap-3 rounded-inner border border-white/60 bg-white/50 p-3">
      <div
        className="blend-cover relative flex h-14 w-14 shrink-0 items-center justify-center overflow-hidden rounded-[14px] text-white"
        style={{
          background: cover.url
            ? undefined
            : remote.platform === "netease"
              ? "linear-gradient(150deg,#FF6A6A,#C81E1E)"
              : remote.platform === "kugou"
                ? "linear-gradient(150deg,#5FA8FF,#1F5FD8)"
                : "linear-gradient(150deg,#FFD15C,#E08B00)",
          boxShadow: "0 12px 24px -14px rgba(30,32,80,0.6)",
        }}
      >
        {cover.url ? (
          <img src={cover.url} alt="" className="h-full w-full object-cover" draggable={false} />
        ) : (
          <Music2 size={22} strokeWidth={1.8} />
        )}
      </div>
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-1.5">
          <p className="truncate text-[13px] font-semibold text-ink">{remote.name}</p>
          <span className="pill h-[19px] shrink-0 px-1.5 text-[9.5px]">{remote.platformName}</span>
          {q && (
            <span className="pill h-[19px] shrink-0 px-1.5 text-[9.5px]" data-active="true">
              {QUALITY_LABEL[q]}
            </span>
          )}
        </div>
        <p className="truncate text-[11.5px] font-medium text-ink-2">
          {remote.artist || "未知歌手"}
          {remote.album ? ` · ${remote.album}` : ""}
        </p>
        <p className="mt-0.5 text-[10.5px] text-ink-3">
          {remote.duration > 0 ? formatTime(remote.duration) : "时长未知"}
          {remote.lyricText ? " · 含歌词" : " · 无歌词"}
          {remote.streams.length > 1 ? ` · ${remote.streams.length} 个音质可选` : ""}
        </p>
      </div>
      {!remote.downloadable && (
        <span className="max-w-[120px] shrink-0 text-right text-[10px] leading-snug text-[#B71F35]">
          {remote.note || "不可下载"}
        </span>
      )}
    </div>
  );
}

// ---------------------------------------------------------------- 平台能力

function PlatformGrid({ platforms }: { platforms: PlatformCapability[] }) {
  return (
    <div className="mt-4 grid grid-cols-2 gap-1.5">
      {platforms.map((p) => {
        const ok = p.audio && p.lyrics;
        const partial = !p.audio && p.lyrics;
        return (
          <div
            key={p.key}
            className={cn(
              "flex items-center gap-2 rounded-ctl px-2.5 py-1.5",
              ok ? "bg-white/50" : partial ? "bg-white/38" : "bg-white/22"
            )}
          >
            <span
              className={cn(
                "h-1.5 w-1.5 shrink-0 rounded-full",
                ok ? "bg-[#11A67F]" : partial ? "bg-[#C08A2E]" : "bg-[#C4344C]"
              )}
            />
            <span className="shrink-0 text-[11px] font-semibold text-ink-2">{p.name}</span>
            <span className="ml-auto truncate text-[10px] text-ink-3">{p.note}</span>
          </div>
        );
      })}
    </div>
  );
}

// ---------------------------------------------------------------- 任务行

function TaskRow({ task, onChanged }: { task: DownloadTask; onChanged(): Promise<void> }) {
  const ingestState = useApp((s) => s.ingestStatus[task.id]);
  const tone = STATE_TONE[task.state];
  const busy = ["preprocess", "downloading", "postprocess", "retrying"].includes(task.state);
  const indeterminate = task.state === "downloading" && task.total === 0;
  const cover = useRemoteCover(task.song.coverUrl, task.song.streams[0]?.referer);

  return (
    <div className="rounded-[14px] bg-white/45 px-3 py-2.5 ring-1 ring-white/60">
      <div className="flex items-center gap-2.5">
        <div
          className="blend-cover relative flex h-9 w-9 shrink-0 items-center justify-center overflow-hidden rounded-[10px] text-white"
          style={{
            background: cover.url
              ? undefined
              : "linear-gradient(150deg,var(--accent),var(--accent-deep))",
          }}
        >
          {cover.url ? (
            <img src={cover.url} alt="" className="h-full w-full object-cover" draggable={false} />
          ) : (
            <Music2 size={15} strokeWidth={1.9} />
          )}
        </div>

        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-1.5">
            <p className="truncate text-[12px] font-semibold text-ink">{task.song.name}</p>
            {task.actualQuality && (
              <span className="pill h-[17px] shrink-0 px-1.5 text-[9px]">
                {QUALITY_LABEL[task.actualQuality]}
              </span>
            )}
            {task.resumed && (
              <span className="pill h-[17px] shrink-0 px-1.5 text-[9px]">续传</span>
            )}
          </div>
          <div className="flex items-center gap-1.5">
            <span className={cn("h-1.5 w-1.5 shrink-0 rounded-full", tone.dot)} />
            <span className={cn("truncate text-[10.5px] font-medium", tone.text)}>
              {STATE_LABEL[task.state]}
              {task.message && task.state !== "completed" ? ` · ${task.message}` : ""}
            </span>
            {task.speed > 0 && task.state === "downloading" && (
              <span className="ml-auto shrink-0 text-[10px] tabular-nums text-ink-3">
                {formatSize(task.speed)}/s
              </span>
            )}
          </div>
        </div>

        <div className="flex shrink-0 items-center gap-0.5">
          {task.state === "downloading" || task.state === "queued" || task.state === "preprocess" ? (
            <button
              className="icon-btn h-7 w-7"
              title="暂停"
              onClick={() => void api.downloadPause(task.id).then(onChanged).catch((e) => toast.error(`操作失败：${e}`))}
            >
              <Pause size={13} />
            </button>
          ) : null}
          {task.state === "paused" && (
            <button
              className="icon-btn h-7 w-7"
              title="继续"
              onClick={() => void api.downloadResume(task.id).then(onChanged).catch((e) => toast.error(`操作失败：${e}`))}
            >
              <Play size={13} />
            </button>
          )}
          {(task.state === "failed" || task.state === "cancelled") && (
            <button
              className="icon-btn h-7 w-7"
              title="重试"
              onClick={() => void api.downloadRetry(task.id).then(onChanged).catch((e) => toast.error(`操作失败：${e}`))}
            >
              <RotateCcw size={13} />
            </button>
          )}
          {busy ? (
            <button
              className="icon-btn h-7 w-7"
              title="取消"
              onClick={() => void api.downloadCancel(task.id).then(onChanged).catch((e) => toast.error(`操作失败：${e}`))}
            >
              <X size={13} />
            </button>
          ) : (
            <button
              className="icon-btn h-7 w-7"
              title="移除"
              onClick={() => void api.downloadRemove(task.id).then(onChanged).catch((e) => toast.error(`操作失败：${e}`))}
            >
              <Trash2 size={13} />
            </button>
          )}
        </div>
      </div>

      {/* 进度条：下载中显示实时进度；**下载完成后保留**，固定在 100% 位置。
          用户要求"下载 100% 后不消失"——完成后整条变成全满的完成态，
          一眼能看出"这条已经走完"，而不是卡片突然短一截。 */}
      {busy || task.state === "paused" || task.state === "completed" ? (
        <div className="mt-2 flex items-center gap-2">
          {/* 左右两端的数字与进度条同行：卡片纵向少一行，队列长时滚动更快 */}
          <span className="shrink-0 text-[10px] tabular-nums text-ink-3">
            {task.state === "completed"
              ? formatSize(task.size || task.total || task.downloaded)
              : task.total > 0
                ? `${formatSize(task.downloaded)} / ${formatSize(task.total)}`
                : formatSize(task.downloaded)}
          </span>
          <div className="min-w-0 flex-1">
            <Progress
              value={task.state === "completed" ? 100 : task.progress}
              indeterminate={indeterminate && task.state !== "completed"}
              tone={task.state === "retrying" ? "danger" : "accent"}
            />
          </div>
          <span className="shrink-0 text-[10px] tabular-nums text-ink-3">
            {task.state === "completed"
              ? "100%"
              : `${task.attempt > 1 ? `第 ${task.attempt}/${task.maxAttempts} 次 · ` : ""}${
                  task.total > 0 ? `${Math.round(task.progress)}%` : ""
                }`}
          </span>
        </div>
      ) : null}

      {task.state === "completed" && (
        <>
          {(task.coverEmbedded || task.lrcPath || task.qualityTrail.length > 1) && (
            <div className="mt-1.5 flex items-center gap-1.5 text-[10px] text-ink-3">
              <CheckCircle2 size={11} className="text-[#11A67F]" />
              {task.coverEmbedded && <span>封面已内嵌</span>}
              {task.lrcPath && <span>{task.coverEmbedded ? "· " : ""}歌词已保存</span>}
              {task.qualityTrail.length > 1 && (
                <span className="truncate">
                  · 降级 {task.qualityTrail.map((q) => QUALITY_LABEL[q.requested]).join(" → ")}
                </span>
              )}
            </div>
          )}
          {/* 歌曲去向：让用户知道"下完的东西去哪了、能不能直接播"。
              常驻显示（不依赖入库回调是否已返回）—— 下载完成必然入库，
              后端有 path 去重，重复提示比"有时出现有时不出现"体验更差。 */}
          <div className="mt-1 flex items-center gap-1.5 text-[10px] text-[#0F7A5F]">
            <ArrowRight size={11} className="shrink-0" />
            <span>
              {ingestState === "failed"
                ? "文件已下载到本地，自动写入歌曲列表失败（重试任务可重新入库）"
                : ingestState === "ok"
                  ? "已下载并添加到歌曲列表，可直接播放"
                  : "已下载到本地，正在写入歌曲列表…"}
            </span>
          </div>
        </>
      )}
      {task.state === "failed" && task.error && (
        <>
          <div className="mt-1.5 flex items-start gap-1.5 rounded-[8px] bg-[rgba(240,67,92,0.09)] px-2 py-1 text-[10px] leading-snug text-[#B71F35]">
            <CircleSlash size={11} className="mt-0.5 shrink-0" />
            {task.error}
          </div>
          {/* 免责声明：失败原因可能来自第三方自定义音源脚本（其上游接口失效/限流），
              不是本软件内置源的问题 —— 明确标出来，避免用户误以为软件坏了 */}
          <p className="mt-1.5 flex items-start gap-1.5 text-[9.5px] leading-relaxed text-ink-3">
            <ShieldAlert size={11} className="mt-0.5 shrink-0 text-ink-3" />
            <span>
              网络波动或接口限流都可能导致失败；若启用了<b>自定义音源脚本</b>，也可能是其上游接口失效或链接过期。可稍后重试，或在「设置 → 音源脚本」中检查当前音源。
            </span>
          </p>
        </>
      )}
    </div>
  );
}

// ---------------------------------------------------------------- 下载选项

function DownloadOptions({
  settings,
  patch,
  stats,
}: {
  settings: DownloadSettings;
  patch(p: Partial<DownloadSettings>): Promise<void>;
  stats: QueueStats | null;
}) {
  const concurrencyOptions = [1, 2, 3, 4, 6].map((n) => ({
    value: String(n) as `${number}`,
    label: `${n} 个任务`,
    hint: n === 3 ? "推荐" : undefined,
  }));

  return (
    <div className="mt-4 rounded-inner border border-white/55 bg-white/35 p-3">
      <div className="flex items-center gap-1.5">
        <Gauge size={13} className="text-ink-3" strokeWidth={2.2} />
        <span className="text-[11.5px] font-semibold text-ink">下载选项</span>
        {stats && stats.bytesDone > 0 && (
          <span className="ml-auto text-[10px] text-ink-3">本次已下载 {formatSize(stats.bytesDone)}</span>
        )}
      </div>

      <div className="mt-2.5 grid grid-cols-2 gap-x-4 gap-y-2">
        <Row label="同时下载">
          <Select
            width={118}
            value={String(settings.concurrency) as `${number}`}
            options={concurrencyOptions}
            onChange={(v) => void patch({ concurrency: Number(v) })}
          />
        </Row>
        <Row label="音质不可用时">
          <Select<Quality>
            width={132}
            value={
              settings.fallbackChain.includes("low")
                ? "low"
                : settings.fallbackChain.includes("standard")
                  ? "standard"
                  : "high"
            }
            options={[
              { value: "high", label: "降到 320k 再试" },
              { value: "standard", label: "可降到 128k" },
              { value: "low", label: "可降到低音质" },
            ]}
            onChange={(v) => {
              const chain: Quality[] =
                v === "low"
                  ? ["master", "lossless", "high", "standard", "low"]
                  : v === "standard"
                    ? ["master", "lossless", "high", "standard"]
                    : ["master", "lossless", "high"];
              void patch({ fallbackChain: chain });
            }}
          />
        </Row>
        <Row label="内嵌封面">
          <Switch
            checked={settings.embedCover}
            onCheckedChange={(v) => void patch({ embedCover: v })}
            label="下载后把封面写入音频标签"
          />
        </Row>
        <Row label="保存歌词">
          <Switch
            checked={settings.saveLyrics}
            onCheckedChange={(v) => void patch({ saveLyrics: v })}
            label="下载后保存 .lrc 歌词文件"
          />
        </Row>
      </div>

      {/* 保存位置：整行，路径可能很长所以不塞进两列网格 */}
      <SaveDirRow settings={settings} patch={patch} />
    </div>
  );
}

/**
 * 下载保存位置。
 *
 * 空串 = 默认（`<AppData>/cache/songs`）。换目录只影响之后的任务，
 * 已下好的文件不搬 —— 搬文件会打断正在播放的句柄，库里旧路径也会失效。
 */
function SaveDirRow({
  settings,
  patch,
}: {
  settings: DownloadSettings;
  patch(p: Partial<DownloadSettings>): Promise<void>;
}) {
  const dataDir = useApp((s) => s.dataDir);
  const isCustom = Boolean(settings.saveDir);
  // 后端没回填时用 dataDir 拼一个默认值给用户看（不参与实际下载）
  const shown = isCustom
    ? settings.saveDir
    : dataDir
      ? `${dataDir}\\cache\\songs`
      : "默认（应用数据目录下的 cache/songs）";

  const pick = async () => {
    const picked = await openDialog({ directory: true, multiple: false, title: "选择下载保存位置" });
    if (typeof picked !== "string") return;
    await patch({ saveDir: picked });
    toast.success("下载位置已更新，之后的任务会存到这里");
  };

  return (
    <div className="mt-2 flex items-center gap-2 rounded-[10px] bg-white/45 px-2.5 py-1.5">
      <FolderOpen size={12} className="shrink-0 text-ink-3" strokeWidth={2.2} />
      <div className="min-w-0 flex-1">
        <p className="text-[10px] font-medium text-ink-3">保存位置</p>
        <p className="truncate text-[10.5px] font-medium text-ink-2" title={shown}>
          {shown}
        </p>
      </div>
      {isCustom && (
        <button
          className="shrink-0 text-[10px] font-medium text-ink-3 hover:text-ink"
          onClick={() => void patch({ saveDir: "" })}
          title="恢复默认保存位置"
        >
          默认
        </button>
      )}
      <Button variant="soft" size="xs" className="shrink-0" onClick={() => void pick()}>
        更改
      </Button>
    </div>
  );
}

function Row({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-2">
      <span className="text-[11px] font-medium text-ink-2">{label}</span>
      {children}
    </div>
  );
}
