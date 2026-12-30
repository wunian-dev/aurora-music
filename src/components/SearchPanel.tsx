import { AnimatePresence, motion } from "framer-motion";
import {
  AlertCircle,
  ArrowLeft,
  CheckCircle2,
  CloudOff,
  History,
  Loader2,
  Music4,
  Search,
  TimerOff,
  TriangleAlert,
  Download,
  Flame,
  Headphones,
  RefreshCw,
  X,
} from "lucide-react";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type RefObject,
} from "react";
import { api } from "@/lib/api";
import { useRemoteCover } from "@/lib/cover";
import { formatTime } from "@/lib/format";
import {
  QUALITY_LABEL,
  type ChartPlatform,
  type ChartResponse,
  type ChartSong,
  type Quality,
  type SearchResponse,
  type SearchResult,
  type SourceState,
  type SourceStatus,
} from "@/lib/types";
import { cn } from "@/lib/utils";
import { useEscLayer } from "@/lib/escStack";
import { Badge } from "./ui/Badge";
import { Button } from "./ui/Button";
import { Command, CommandItem } from "./ui/Command";

// ---------------------------------------------------------------- 搜索历史

const HISTORY_KEY = "aurora.searchHistory";
const HISTORY_MAX = 5;

function loadHistory(): string[] {
  try {
    const raw = localStorage.getItem(HISTORY_KEY);
    if (!raw) return [];
    const arr = JSON.parse(raw);
    return Array.isArray(arr) ? arr.filter((x) => typeof x === "string").slice(0, HISTORY_MAX) : [];
  } catch {
    // 存储损坏不该让搜索不能用
    return [];
  }
}

function pushHistory(prev: string[], keyword: string): string[] {
  const k = keyword.trim();
  if (!k) return prev;
  // 去重后插到最前，只保留最近 HISTORY_MAX 条
  return [k, ...prev.filter((x) => x !== k)].slice(0, HISTORY_MAX);
}

function saveHistory(list: string[]) {
  try {
    localStorage.setItem(HISTORY_KEY, JSON.stringify(list));
  } catch (e) {
    console.warn("[search] 保存搜索历史失败:", e);
  }
}

/** 搜索中 / 无结果 / 部分源失败 / 完成 —— 四种状态都要有明确反馈 */
type Phase = "idle" | "searching" | "done";

interface Props {
  preferred: Quality;
  /** 弹窗没打开时不要发榜单请求 */
  active?: boolean;
  /**
   * 选中某条结果 → 交给下载队列。
   * `fromChart` = 这次搜索由榜单进入；此时调用方不要自动切到队列页。
   */
  onDownload(result: SearchResult, fromChart: boolean): Promise<void> | void;
  /** 在线收听：预检真能播后加入歌曲列表（缓存到本地） */
  onListen(result: SearchResult): Promise<void> | void;
  /** 外部（队列栏「查看更多网络结果」）请求带词自动搜索一次 */
  initialSearch?: { query: string; nonce: number } | null;
}

export function SearchPanel({ preferred, active = true, onDownload, onListen, initialSearch = null }: Props) {
  const [query, setQuery] = useState("");
  const [phase, setPhase] = useState<Phase>("idle");
  const [resp, setResp] = useState<SearchResponse | null>(null);
  const [error, setError] = useState("");
  const [selected, setSelected] = useState(-1);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [history, setHistory] = useState<string[]>(() => loadHistory());
  const [historyOpen, setHistoryOpen] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);
  const wrapRef = useRef<HTMLDivElement>(null);

  // 热榜是只读发现入口：加载失败只影响这块空态，不影响搜索/下载/在线播放。
  const [charts, setCharts] = useState<ChartResponse | null>(null);
  const [chartsBusy, setChartsBusy] = useState(false);
  const [chartTab, setChartTab] = useState("netease");
  const [chartsError, setChartsError] = useState("");
  const chartScrollTop = useRef(0);
  const chartScrollLock = useRef(false);
  const chartListRef = useRef<HTMLDivElement>(null);
  /** 本次搜索是否由榜单触发：决定下载后是否留在结果页。 */
  const fromChartRef = useRef(false);
  const runSeq = useRef(0);

  const loadCharts = useCallback(async (force: boolean) => {
    setChartsBusy(true);
    setChartsError("");
    try {
      const r = await api.musicCharts(force);
      setCharts(r);
    } catch (e) {
      // 榜单不是核心链路：失败只留一行提示，绝不影响搜索。
      setChartsError(String(e));
    } finally {
      setChartsBusy(false);
    }
  }, []);

  useEffect(() => {
    if (active) void loadCharts(false);
  }, [active, loadCharts]);

  // 点搜索框以外的地方就收起历史
  useEffect(() => {
    if (!historyOpen) return;
    const onDown = (e: MouseEvent) => {
      if (!wrapRef.current?.contains(e.target as Node)) setHistoryOpen(false);
    };
    window.addEventListener("mousedown", onDown);
    return () => {
      window.removeEventListener("mousedown", onDown);
    };
  }, [historyOpen]);

  useEscLayer(historyOpen, () => setHistoryOpen(false));

  const run = useCallback(
    async (q: string, fromChart = false) => {
      const text = q.trim();
      if (!text) return;
      const seq = ++runSeq.current;
      fromChartRef.current = fromChart;
      // 榜单 DOM 即将卸载；先记下滚动位置，返回时才能「原样」恢复。
      // 卸载瞬间浏览器会把 scrollTop 清成 0，所以锁定写入，别让 0 覆盖记录。
      if (chartListRef.current) {
        chartScrollTop.current = chartListRef.current.scrollTop;
        chartScrollLock.current = true;
      }
      setPhase("searching");
      setError("");
      setSelected(-1);
      setHistoryOpen(false);
      // 只在真正发起搜索时记历史（不是每敲一个字）
      setHistory((prev) => {
        const next = pushHistory(prev, text);
        saveHistory(next);
        return next;
      });
      try {
        const r = await api.musicSearch(text, preferred);
        if (seq !== runSeq.current) return;
        setResp(r);
        setPhase("done");
        // 默认高亮第一条有音频的
        const i = r.results.findIndex((x) => x.effectiveQuality !== null);
        setSelected(i);
      } catch (e) {
        if (seq !== runSeq.current) return;
        // 聚合层理论上不抛错（单源失败走 sources），走到这里说明是 IPC 层问题
        setError(String(e));
        setPhase("done");
        setResp(null);
      }
    },
    [preferred]
  );

  // 带词自动搜索：按 nonce 去重（StrictMode 双执行也只跑一次；普通重开弹窗不重放旧词）
  const lastInitialNonceRef = useRef(0);
  useEffect(() => {
    if (!active || !initialSearch) return;
    if (initialSearch.nonce <= lastInitialNonceRef.current) return;
    const text = initialSearch.query.trim();
    if (!text) return;
    lastInitialNonceRef.current = initialSearch.nonce;
    setQuery(text);
    void run(text, false);
  }, [active, initialSearch, run]);

  // 偏好音质变了：已有结果要按新链重算「实得音质」。
  // 不重新搜索（浪费请求），本地用同一套语义重算。
  const results = useMemo(() => recalc(resp?.results ?? [], preferred), [resp, preferred]);

  const pick = useCallback(
    async (r: SearchResult) => {
      if (r.effectiveQuality === null) {
        // 原因已经写在行里了，这里不再弹 toast —— 之前那个 toast
        // 还被弹窗挡在底层，用户以为点了没反应
        return;
      }
      const key = `${r.sourceId}:${r.trackId}`;
      setBusyId(key);
      try {
        await onDownload(r, fromChartRef.current);
      } finally {
        setBusyId(null);
      }
    },
    [onDownload]
  );

  // 在线收听（预检 + 缓存中）：按行 key 记 busy，防重复点击
  const [listenBusyId, setListenBusyId] = useState<string>("");
  const listen = useCallback(
    async (r: SearchResult) => {
      const key = `${r.sourceId}:${r.trackId}`;
      if (listenBusyId) return;
      setListenBusyId(key);
      try {
        await onListen(r);
      } finally {
        setListenBusyId("");
      }
    },
    [listenBusyId, onListen]
  );

  const failed = resp?.sources.filter((s) => s.state === "timeout" || s.state === "error") ?? [];

  /**
   * 回到榜单：只清空搜索态，榜单数据 / 平台标签 / 滚动位置全部保留。
   * 这样用户可以从同一位置继续点下一首，反复对照添加在线或下载。
   */
  const backToCharts = useCallback(() => {
    runSeq.current++;
    setQuery("");
    setPhase("idle");
    setResp(null);
    setError("");
    setSelected(-1);
    setHistoryOpen(false);
    setBusyId(null);
    setListenBusyId("");
    fromChartRef.current = false;
  }, []);

  // 榜单 DOM 在搜索时卸载；回到 idle 后把滚动位置放回去。
  useLayoutEffect(() => {
    if (phase === "idle" && chartListRef.current) {
      chartListRef.current.scrollTop = chartScrollTop.current;
      // 恢复完成后才允许 onScroll 继续记录，避免卸载前的 0 回写。
      requestAnimationFrame(() => {
        chartScrollLock.current = false;
      });
    }
  }, [phase]);

  return (
    // 高度靠自身撑开：ScrollBody 是滚动容器而非 flex 父级，
    // 子元素的 `h-full` / `flex-1` 拿不到可用高度。
    // 这里直接给结果区一个与弹窗匹配的高度（767 外框 - 头部/搜索框/状态条/内边距）。
    <div className="flex min-h-full flex-col">
      {/* 搜索框 */}
      <div
        ref={wrapRef}
        className="relative flex items-center gap-2 rounded-ctl bg-white/65 px-3 py-2 ring-1 ring-white/80 focus-within:ring-2 focus-within:ring-[var(--accent-soft)]"
      >
        <Search size={14} className="shrink-0 text-ink-3" />
        <input
          ref={inputRef}
          data-command-input
          value={query}
          onChange={(e) => {
            const v = e.target.value;
            setQuery(v);
            setHistoryOpen(true);
            // 清空输入框时回到榜单态，避免残留旧结果/空白分支
            if (!v.trim() && phase !== "idle") {
              runSeq.current++;
              setPhase("idle");
              setResp(null);
              setError("");
              setSelected(-1);
            }
          }}
          onFocus={() => setHistoryOpen(true)}
          // 不用 onBlur 关下拉：点历史项时 blur 会先触发，
          // 下拉消失导致点击落空。改成点外部关闭（见 wrapRef 的监听）。
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              // 输入框回车永远搜索当前关键词，绝不触发旧结果高亮行下载
              e.preventDefault();
              e.stopPropagation();
              setHistoryOpen(false);
              void run(query);
            }
          }}
          placeholder="搜索歌名、歌手，例如「晴天」或「周杰伦」"
          className="w-full bg-transparent text-[12.5px] font-medium text-ink outline-none placeholder:text-ink-3"
        />
        <Button
          variant="soft"
          size="xs"
          className="shrink-0 whitespace-nowrap"
          disabled={phase === "searching" || !query.trim()}
          onClick={() => void run(query)}
        >
          {phase === "searching" ? <Loader2 size={12} className="animate-spin" /> : "搜索"}
        </Button>

        {/* 搜索历史：最近 5 条，点一下直接填进输入框并搜索 */}
        <AnimatePresence>
          {historyOpen && history.length > 0 && (
            <motion.div
              initial={{ opacity: 0, y: -4 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: -4 }}
              transition={{ duration: 0.15 }}
              className="search-history-menu absolute left-0 right-0 top-[calc(100%+4px)] z-[135] overflow-hidden rounded-[12px] border border-white/70 bg-[rgba(255,255,255,0.95)] p-1 backdrop-blur-xl shadow-[0_22px_44px_-24px_rgba(30,32,80,0.55)]"
            >
              <div className="flex items-center px-2 pb-1 pt-1">
                <span className="text-[9.5px] font-semibold tracking-wide text-ink-3">
                  最近搜索
                </span>
                <button
                  className="ml-auto text-[9.5px] font-medium text-ink-3 transition-colors hover:text-[#B71F35]"
                  // 用 onMouseDown 而不是 onClick：onBlur 会先触发把下拉关掉
                  onMouseDown={(e) => {
                    e.preventDefault();
                    setHistory([]);
                    saveHistory([]);
                  }}
                >
                  清空
                </button>
              </div>
              {history.map((h) => (
                <div
                  key={h}
                  className="search-history-item group/h flex cursor-pointer items-center gap-2 rounded-[8px] px-2 py-[6px] text-[11.5px] font-medium text-ink-2 transition-colors hover:bg-white/80 hover:text-ink"
                  onMouseDown={(e) => {
                    e.preventDefault();
                    setQuery(h);
                    setHistoryOpen(false);
                    void run(h);
                  }}
                >
                  <History size={11} className="shrink-0 text-ink-3" />
                  <span className="min-w-0 flex-1 truncate">{h}</span>
                  <button
                    className="shrink-0 opacity-0 transition-opacity group-hover/h:opacity-100"
                    onMouseDown={(e) => {
                      e.preventDefault();
                      e.stopPropagation();
                      setHistory((prev) => {
                        const next = prev.filter((x) => x !== h);
                        saveHistory(next);
                        return next;
                      });
                    }}
                  >
                    <X size={10} className="text-ink-3 hover:text-[#B71F35]" />
                  </button>
                </div>
              ))}
            </motion.div>
          )}
        </AnimatePresence>
      </div>

      {/* 源状态条：成功的静默，失败/超时的显式列出 */}
      {resp && phase === "done" && (
        <SourceStrip sources={resp.sources} elapsedMs={resp.elapsedMs} />
      )}

      {/* 错误（IPC 层） */}
      {error && (
        <div className="mt-3 flex items-start gap-2 rounded-ctl bg-[rgba(240,67,92,0.1)] px-3 py-2 text-[11.5px] font-medium leading-relaxed text-[#B71F35]">
          <TriangleAlert size={13} className="mt-0.5 shrink-0" />
          {error}
        </div>
      )}

      {/* 结果区：高度跟弹窗对齐，条数少时下方是列表底而非整片空白 */}
      <div className="mt-2 flex min-h-0 flex-1 flex-col">
        {/* 所有结果态都能一键回榜；榜单数据/标签/滚动位置不重置 */}
        {phase !== "idle" && (
          <div className="mb-1.5 flex shrink-0 items-center gap-1.5">
            <button
              type="button"
              onClick={backToCharts}
              className="pill flex h-7 items-center gap-1 px-2.5 text-[10.5px]"
            >
              <ArrowLeft size={11} />
              返回榜单
            </button>
            <span className="truncate text-[10px] text-ink-3">
              {fromChartRef.current ? "继续对照榜单添加歌曲" : "可返回热歌榜继续找歌"}
            </span>
          </div>
        )}

        <AnimatePresence mode="wait" initial={false}>
          {/* 还没搜过：展示各平台热歌榜。只做「发现 → 填入搜索框」，
              不接下载队列，也不碰在线播放列表。 */}
          {phase === "idle" && !resp && (
            <motion.div
              key="idle"
              initial={{ opacity: 0 }}
              animate={{ opacity: 1 }}
              exit={{ opacity: 0 }}
              className="flex min-h-0 flex-1 flex-col"
            >
              <HotCharts
                charts={charts}
                busy={chartsBusy}
                error={chartsError}
                tab={chartTab}
                listRef={chartListRef}
                initialScrollTop={chartScrollTop.current}
                onScrollTop={(top) => {
                  if (!chartScrollLock.current) chartScrollTop.current = top;
                }}
                onTab={setChartTab}
                onRefresh={() => void loadCharts(true)}
                onPick={(song) => {
                  setQuery(song.query);
                  setHistoryOpen(false);
                  void run(song.query, true);
                }}
                onExample={(k) => {
                  setQuery(k);
                  void run(k);
                }}
              />
            </motion.div>
          )}

          {phase === "searching" && (
            <motion.div
              key="loading"
              initial={{ opacity: 0 }}
              animate={{ opacity: 1 }}
              exit={{ opacity: 0 }}
              className="flex flex-col gap-1.5"
            >
              {[0, 1, 2].map((i) => (
                <div
                  key={i}
                  className="flex items-center gap-2.5 rounded-[11px] bg-white/35 px-2.5 py-2"
                  style={{ opacity: 1 - i * 0.22 }}
                >
                  <div className="h-9 w-9 shrink-0 animate-pulse rounded-[9px] bg-white/70" />
                  <div className="flex-1 space-y-1.5">
                    <div className="h-2.5 w-2/5 animate-pulse rounded bg-white/80" />
                    <div className="h-2 w-1/4 animate-pulse rounded bg-white/60" />
                  </div>
                </div>
              ))}
              <p className="mt-1 text-center text-[10.5px] text-ink-3">
                正在并发查询各音源…
              </p>
            </motion.div>
          )}

          {phase === "done" && results.length === 0 && !error && (
            <motion.div
              key="empty"
              initial={{ opacity: 0, y: 4 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0 }}
              className="flex flex-1 flex-col items-center justify-center gap-2 py-12 text-center"
            >
              {failed.length > 0 ? (
                <>
                  <CloudOff size={24} className="text-ink-3/55" strokeWidth={1.6} />
                  <p className="text-[12.5px] font-medium text-ink-2">所有音源都没有返回结果</p>
                  <p className="max-w-[320px] text-[10.5px] leading-relaxed text-ink-3">
                    {failed.map((s) => s.sourceName).join("、")} 不可用，可以稍后重试或换关键词
                  </p>
                </>
              ) : (
                <>
                  <Music4 size={24} className="text-ink-3/55" strokeWidth={1.6} />
                  <p className="text-[12.5px] font-medium text-ink-2">没有找到「{resp?.query}」</p>
                  <p className="text-[10.5px] text-ink-3">试试只输歌名，或换个拼写</p>
                </>
              )}
            </motion.div>
          )}

          {phase === "done" && results.length > 0 && (
            <motion.div
              key="list"
              initial={{ opacity: 0 }}
              animate={{ opacity: 1 }}
              exit={{ opacity: 0 }}
              // 列表必须自己形成滚动上下文：外层给了固定高度，
              // 但 Command 是 flex 子项，内容多时会撑破而不是滚动。
              className="flex h-full min-h-0 flex-col overflow-hidden"
            >
              <Command
                selected={selected}
                count={results.length}
                onSelect={setSelected}
                onConfirm={(i) => void pick(results[i])}
                // 行保持自然高度不拉伸；容器撑满并自己滚动。
                className="h-full min-h-0 flex-1 overflow-y-auto pr-0.5"
              >
                {results.map((r, i) => (
                  <ResultRow
                    key={`${r.sourceId}:${r.trackId}`}
                    result={r}
                    index={i}
                    selected={selected === i}
                    busy={busyId === `${r.sourceId}:${r.trackId}`}
                    onHover={() => setSelected(i)}
                    onRun={() => void pick(r)}
                    onListen={() => void listen(r)}
                    listenBusy={listenBusyId === `${r.sourceId}:${r.trackId}`}
                    listening={listenBusyId !== ""}
                  />
                ))}
              </Command>
            </motion.div>
          )}
        </AnimatePresence>
      </div>
    </div>
  );
}

// ---------------------------------------------------------------- 当前热歌榜

const CHART_TABS: { id: string; label: string }[] = [
  { id: "netease", label: "网易云" },
  { id: "kugou", label: "酷狗" },
  { id: "qqmusic", label: "QQ 音乐" },
];

function HotCharts({
  charts,
  busy,
  error,
  tab,
  listRef,
  initialScrollTop,
  onScrollTop,
  onTab,
  onRefresh,
  onPick,
  onExample,
}: {
  charts: ChartResponse | null;
  busy: boolean;
  error: string;
  tab: string;
  listRef: RefObject<HTMLDivElement>;
  initialScrollTop: number;
  onScrollTop(top: number): void;
  onTab(id: string): void;
  onRefresh(): void;
  onPick(song: ChartSong): void;
  onExample(keyword: string): void;
}) {
  // AnimatePresence 切换后榜单是「晚挂载」的，父级 layout effect 拿不到 ref；
  // 这里在榜单列表真正挂载的第一帧恢复滚动位置。
  useLayoutEffect(() => {
    if (listRef.current) listRef.current.scrollTop = initialScrollTop;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const platforms = charts?.platforms ?? [];
  const active: ChartPlatform | undefined =
    platforms.find((p) => p.sourceId === tab) ?? platforms[0];
  const songs = active?.songs ?? [];
  const updated = charts?.fetchedAtMs
    ? new Date(charts.fetchedAtMs).toLocaleTimeString("zh-CN", {
        hour: "2-digit",
        minute: "2-digit",
      })
    : "";

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {/* 标题 / 状态 / 刷新：榜单只读，刷新只重写缓存，不碰下载与播放 */}
      <div className="flex items-center gap-1.5">
        <Flame size={14} className="shrink-0 text-accent-deep" strokeWidth={2} />
        <span className="text-[12px] font-semibold text-ink">当前热歌</span>
        {(charts?.stale || error) && (
          <Badge tone="warn" title={error || "部分平台展示的是缓存"}>
            缓存
          </Badge>
        )}
        {updated && <span className="text-[10px] tabular-nums text-ink-3">{updated} 更新</span>}
        <button
          type="button"
          title="重新拉取热歌榜"
          disabled={busy}
          onClick={onRefresh}
          className="ml-auto flex h-6 items-center gap-1 rounded-[8px] px-1.5 text-[10px] font-medium text-ink-3 transition-colors hover:bg-white/70 hover:text-ink disabled:opacity-50"
        >
          <RefreshCw size={11} className={busy ? "animate-spin" : ""} />
          刷新
        </button>
      </div>

      {/* 分平台榜：只切数据源，不融合排名 */}
      <div className="mt-2 flex items-center gap-1">
        {CHART_TABS.map((t) => {
          const p = platforms.find((x) => x.sourceId === t.id);
          return (
            <button
              key={t.id}
              type="button"
              className="pill h-7 gap-1 px-2.5 text-[10.5px]"
              data-active={(active?.sourceId ?? tab) === t.id}
              onClick={() => onTab(t.id)}
            >
              {t.label}
              {p && p.state !== "ok" && <span className="text-[9px] opacity-70">!</span>}
            </button>
          );
        })}
      </div>

      {/* 榜单项：点击 = 填入搜索框 + 立即搜索；没有下载/播放按钮 */}
      <div
        ref={listRef}
        onScroll={(e) => onScrollTop(e.currentTarget.scrollTop)}
        className="dialog-scroll mt-2 min-h-0 flex-1 overflow-y-auto pr-0.5"
      >
        {busy && !charts ? (
          <div className="flex flex-col gap-1.5">
            {[0, 1, 2, 3].map((i) => (
              <div
                key={i}
                className="flex items-center gap-2.5 rounded-[11px] bg-white/35 px-2.5 py-2"
                style={{ opacity: 1 - i * 0.16 }}
              >
                <div className="h-2.5 w-4 animate-pulse rounded bg-white/80" />
                <div className="h-2.5 w-1/3 animate-pulse rounded bg-white/80" />
              </div>
            ))}
          </div>
        ) : songs.length > 0 ? (
          <div className="flex flex-col gap-1">
            {active.state !== "ok" && (
              <p className="rounded-[9px] bg-[rgba(192,138,46,0.12)] px-2 py-1 text-[10px] font-medium text-[#8A6114]">
                {active.message} · 展示上次结果
              </p>
            )}
            <p className="px-1 text-[10px] font-medium text-ink-3">
              {active.chartName || "热歌榜"} · 点击填入并搜索
            </p>
            {songs.map((s) => (
              <button
                key={`${active.sourceId}:${s.rank}:${s.title}`}
                type="button"
                title={`搜索「${s.query}」`}
                onClick={() => onPick(s)}
                className="group flex items-center gap-2.5 rounded-[11px] bg-white/38 px-2.5 py-[7px] text-left transition-colors hover:bg-white/75"
              >
                <span
                  className={cn(
                    "w-5 shrink-0 text-[11px] font-semibold tabular-nums",
                    s.rank <= 3 ? "text-accent-deep" : "text-ink-3"
                  )}
                >
                  {String(s.rank).padStart(2, "0")}
                </span>
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-[12px] font-semibold text-ink">{s.title}</span>
                  <span className="block truncate text-[10px] font-medium text-ink-2">
                    {s.artist || "未知歌手"}
                  </span>
                </span>
                <Search
                  size={12}
                  className="shrink-0 text-ink-3 opacity-0 transition-opacity group-hover:opacity-100"
                />
              </button>
            ))}
          </div>
        ) : (
          <div className="flex flex-col items-center justify-center gap-2 py-8 text-center">
            <Music4 size={22} className="text-ink-3/45" strokeWidth={1.6} />
            <p className="text-[12px] font-medium text-ink-2">
              {error || active?.message || "当前平台暂无榜单"}
            </p>
            <p className="text-[10.5px] text-ink-3">输入歌名或歌手开始搜索，或试试：</p>
            <div className="flex flex-wrap items-center justify-center gap-1.5">
              {["晴天", "周杰伦", "陈奕迅 十年"].map((k) => (
                <button key={k} className="pill h-6 px-2 text-[10.5px]" onClick={() => onExample(k)}>
                  {k}
                </button>
              ))}
            </div>
          </div>
        )}
      </div>

      <p className="mt-1.5 shrink-0 text-[9.5px] leading-snug text-ink-3">
        榜单仅用于发现歌曲：填入搜索框后按现有音源搜索，不会直接下载或加入播放列表。
      </p>
    </div>
  );
}

// ---------------------------------------------------------------- 单条结果

function ResultRow({
  result,
  index,
  selected,
  busy,
  onHover,
  onRun,
  onListen,
  listenBusy,
  listening,
}: {
  result: SearchResult;
  index: number;
  selected: boolean;
  busy: boolean;
  onHover(): void;
  onRun(): void;
  onListen(): void;
  listenBusy: boolean;
  listening: boolean;
}) {
  // 远程封面：后端代取（带 Referer，避免 CDN 403）→ 已经是 data: URL。
  // 拿不到就用底色 + 音符图标兜底，不留白。
  const cover = useRemoteCover(result.coverUrl || undefined, "https://music.163.com/");
  const noAudio = result.effectiveQuality === null;

  return (
    <CommandItem
      index={index}
      selected={selected}
      onHover={onHover}
      onRun={onRun}
      disabled={busy}
      // 拿不到音频的行整行压暗：一眼就能跳过，不必点进去才知道
      className={noAudio ? "opacity-60" : undefined}
    >
      {/* 封面缩略图 */}
      <div className="blend-cover relative flex h-9 w-9 shrink-0 items-center justify-center overflow-hidden rounded-[9px] bg-[linear-gradient(150deg,var(--accent-soft),rgba(255,255,255,0.7))]">
        {cover.url ? (
          <img src={cover.url} alt="" className="h-full w-full object-cover" draggable={false} />
        ) : (
          <Music4 size={14} className="text-accent-deep/70" strokeWidth={1.8} />
        )}
      </div>

      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-1.5">
          <p className="truncate text-[12px] font-semibold text-ink">{result.title}</p>
          {result.downgraded && (
            <Badge tone="warn" title={`缺少${QUALITY_LABEL[result.requestedQuality]}，将下载${QUALITY_LABEL[result.effectiveQuality!]}`}>
              降级
            </Badge>
          )}
        </div>
        <div className="flex items-center gap-1.5">
          <p className="truncate text-[10.5px] font-medium text-ink-2">
            {result.artist || "未知艺术家"}
            {result.album ? ` · ${result.album}` : ""}
          </p>
          <span className="shrink-0 text-[10px] tabular-nums text-ink-3">
            {result.durationSecs > 0 ? formatTime(result.durationSecs * 1000) : "--:--"}
          </span>
        </div>
        {/* 拿不到音频时，原因直接写在行里 —— 之前要点击弹 toast 才发现，
            而那个 toast 还被弹窗挡着 */}
        {noAudio && (
          <p className="mt-[1px] truncate text-[9.5px] font-medium text-[#B71F35]">
            {unavailableReason(result)}
          </p>
        )}
      </div>

      {/* 音质标签 */}
      <div className="flex shrink-0 items-center gap-1">
        {noAudio ? (
          <Badge tone="danger" title={unavailableReason(result)}>
            不可下载
          </Badge>
        ) : (
          result.availableQualities.slice(0, 3).map((q) => (
            <Badge
              key={q}
              tone={q === result.effectiveQuality ? "accent" : "default"}
              title={result.qualitiesProbed ? "实测可用" : "未探测，以实际下载为准"}
            >
              {QUALITY_LABEL[q]}
            </Badge>
          ))
        )}
        {!result.qualitiesProbed && !noAudio && (
          <Badge tone="muted" title="这条还没探测音质">
            推断
          </Badge>
        )}
      </div>

      <Badge tone="default" className="shrink-0">
        {result.sourceName}
      </Badge>

      {/* 在线收听：预检能播才入列表（缓存到本地），失败不入列 */}
      <button
        type="button"
        data-row-action
        title="在线收听（先验证能播，再加入歌曲列表）"
        disabled={noAudio || listenBusy || listening}
        onMouseDown={(e) => {
          // 阻止 CommandItem 的 onRun（下载）
          e.preventDefault();
          e.stopPropagation();
        }}
        onClick={(e) => {
          e.stopPropagation();
          onListen();
        }}
        className={cn(
          "ml-0.5 flex h-7 shrink-0 items-center gap-1 rounded-[9px] px-2 text-[10px] font-semibold transition-colors",
          "bg-accent/10 text-accent-deep hover:bg-accent/20",
          (noAudio || listening) && "cursor-not-allowed opacity-40"
        )}
      >
        {listenBusy ? <Loader2 size={11} className="animate-spin" /> : <Headphones size={11} />}
        在线收听
      </button>

      <span className="flex h-7 w-7 shrink-0 items-center justify-center rounded-[9px] text-ink-3">
        {busy ? (
          <Loader2 size={13} className="animate-spin" />
        ) : selected && !noAudio ? (
          <Download size={13} className="text-accent-deep" />
        ) : null}
      </span>
    </CommandItem>
  );
}

/**
 * 展示「为什么下不了」。
 * 优先用后端实测返回的具体原因（`note`：区分未登录、会员/付费权益受限、版权/格式缺失、脚本未声明等），
 * 后端没给原因时才退到中性兜底文案——绝不能对已登录用户硬说「需登录」。
 */
function unavailableReason(r: SearchResult): string {
  if (r.note && r.note.trim()) return r.note.trim();
  if (r.sourceId === "qqmusic") return "QQ 音乐该曲目未返回可下载音频（可能需会员权益或版权受限，可换其它平台结果）";
  if (r.sourceId === "kugou") return "酷狗该曲目未返回可下载音频（可能需付费/VIP 或版权受限，可换其它平台结果）";
  if (r.sourceId === "netease") return "网易云该曲目未返回可下载音频（可能需会员或版权受限，可换其它平台结果）";
  if (r.sourceId === "kuwo" || r.sourceId === "migu") {
    return `${r.sourceId === "kuwo" ? "酷我" : "咪咕"}需当前启用的自定义音源脚本支持取链（可在 设置 → 音源脚本 查看）`;
  }
  return "该音源没有提供可下载的音频";
}

// ---------------------------------------------------------------- 源状态

const STATE_META: Record<SourceState, { icon: React.ReactNode; tone: "success" | "muted" | "danger" | "warn"; text: string }> = {
  ok: { icon: <CheckCircle2 size={10} />, tone: "success", text: "正常" },
  empty: { icon: <CheckCircle2 size={10} />, tone: "muted", text: "无结果" },
  timeout: { icon: <TimerOff size={10} />, tone: "warn", text: "超时" },
  error: { icon: <AlertCircle size={10} />, tone: "danger", text: "不可用" },
};

function SourceStrip({ sources, elapsedMs }: { sources: SourceStatus[]; elapsedMs: number }) {
  return (
    <div className="mt-2 flex flex-wrap items-center gap-1.5">
      {sources.map((s) => {
        const m = STATE_META[s.state];
        return (
          <Badge
            key={s.sourceId}
            tone={m.tone}
            title={`${s.message} · ${s.elapsedMs}ms`}
            className="h-[19px] px-1.5 text-[9.5px]"
          >
            {m.icon}
            {s.sourceName}
            {s.state === "ok" ? ` · ${s.count}` : ` · ${m.text}`}
          </Badge>
        );
      })}
      <span className="ml-auto text-[9.5px] tabular-nums text-ink-3">{elapsedMs}ms</span>
    </div>
  );
}

/**
 * 前端本地重算「实得音质」。
 *
 * 后端已经算过一次，但如果用户搜完后改了音质偏好，不该再搜一遍
 * （那是几十次网络请求）。这里用与 Rust `apply_chain` **完全相同**的语义重算：
 * 链里第一个出现在可用列表的档位 = 实得音质；请求档位不在列表里 = 降级。
 */
function recalc(results: SearchResult[], preferred: Quality): SearchResult[] {
  const order: Quality[] = ["master", "lossless", "high", "standard", "low"];
  const start = order.indexOf(preferred);
  const chain = order.slice(start < 0 ? 0 : start);
  return results.map((r) => {
    const effective = chain.find((q) => r.availableQualities.includes(q)) ?? null;
    return {
      ...r,
      requestedQuality: preferred,
      effectiveQuality: effective,
      downgraded: effective !== null && !r.availableQualities.includes(preferred),
    };
  });
}
