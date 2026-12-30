import { useMemo, useState } from "react";
import {
  BarChart3,
  CalendarDays,
  Clock,
  Disc3,
  Flame,
  Headphones,
  Moon,
  Music2,
  Sparkles,
  Timer,
  TrendingUp,
} from "lucide-react";
import { Dialog } from "./ui/Dialog";
import { cn } from "@/lib/utils";
import { useApp } from "@/store/app";
import { useAchievements } from "@/store/achievements";
import { formatDuration } from "@/lib/achievements";

interface Props {
  open: boolean;
  anchor?: HTMLElement | null;
  onClose(): void;
}

/** 最近 N 天的日期 key（本地时区，含今天），从旧到新 */
function lastDays(n: number): string[] {
  const out: string[] = [];
  const now = new Date();
  for (let i = n - 1; i >= 0; i--) {
    const d = new Date(now.getFullYear(), now.getMonth(), now.getDate() - i);
    const y = d.getFullYear();
    const m = String(d.getMonth() + 1).padStart(2, "0");
    const dd = String(d.getDate()).padStart(2, "0");
    out.push(`${y}-${m}-${dd}`);
  }
  return out;
}

/** 把毫秒折算成「分钟」给柱状图高度用 */
function toMinutes(ms: number): number {
  return Math.max(0, ms / 60000);
}

/** 图表柱子固定高（px）：容器高度与柱子绘图区解耦，文字永远不被压缩到 */
const BAR_BOX_H = 150;
/** 柱顶值标注占用的高度 */
const BAR_TOP_H = 16;
const BAR_DRAW_H = BAR_BOX_H - BAR_TOP_H;

/**
 * 听歌统计页 —— 只读报表，基于 achievements.json（已有累计数据）与当前音乐库。
 * 不写任何数据、不改播放行为。
 */
export function StatsPanel({ open, anchor, onClose }: Props) {
  const data = useAchievements((s) => s.data);
  const tick = useAchievements((s) => s.tick);
  void tick; // 数据原地更新，靠 tick 触发重算
  const songs = useApp((s) => s.songs);
  /** 悬停/选中的柱子下标（显示详情条） */
  const [hoverBar, setHoverBar] = useState<number | null>(null);

  const stats = useMemo(() => {
    const plays = data.counters.songPlays ?? {};
    const songMs = data.counters.songMs ?? {};
    const dayMs = data.counters.dayMs ?? {};
    const daySongs = data.counters.daySongs ?? {};
    const songMeta = data.songMeta ?? {};
    const songById = new Map(songs.map((s) => [s.id, s]));

    // ---- 最常听歌曲 / 歌手（历史事实保留：移出曲库的歌不凭空消失，用最后快照兜底） ----
    const topSongIds = Object.entries(plays)
      .sort((a, b) => b[1] - a[1])
      .slice(0, 8)
      .map(([id, count]) => {
        const song = songById.get(id) ?? null;
        const snap = songMeta[id];
        return {
          id,
          count,
          title: song?.title || snap?.title || "历史播放曲目",
          artist: song?.artist ?? snap?.artist ?? "",
          removed: !song,
        };
      });

    const artistPlays = new Map<string, { count: number; ms: number }>();
    const allSongIds = new Set([...Object.keys(plays), ...Object.keys(songMs)]);
    for (const id of allSongIds) {
      const song = songById.get(id);
      const name = song?.artist || songMeta[id]?.artist || "未知艺术家";
      const cur = artistPlays.get(name) ?? { count: 0, ms: 0 };
      cur.count += plays[id] ?? 0;
      cur.ms += songMs[id] ?? 0;
      artistPlays.set(name, cur);
    }
    const topArtists = [...artistPlays.entries()]
      .filter(([, v]) => v.count > 0)
      .sort((a, b) => b[1].count - a[1].count)
      .slice(0, 8)
      .map(([name, v]) => ({ name, ...v }));

    // ---- 最近 14 天曲线 ----
    const days = lastDays(14);
    const bars = days.map((k) => ({
      key: k,
      label: k.slice(5),
      ms: dayMs[k] ?? 0,
      count: (daySongs[k] ?? []).length,
    }));
    const maxMs = Math.max(...bars.map((b) => b.ms), 1);
    const activeDays = bars.filter((b) => b.ms > 0).length;
    const sum14 = bars.reduce((a, b) => a + b.ms, 0);
    const avg14 = sum14 / 14;

    // ---- 周几分布（全部历史 dayMs 按星期聚合）----
    const weekday = [0, 0, 0, 0, 0, 0, 0];
    for (const [k, ms] of Object.entries(dayMs)) {
      const d = new Date(`${k}T00:00:00`);
      if (!Number.isNaN(d.getTime())) weekday[(d.getDay() + 6) % 7] += ms; // 周一=0
    }
    const maxWeekday = Math.max(...weekday, 1);
    const weekdayTotal = weekday.reduce((a, b) => a + b, 0);

    // ---- 累计 ----
    const totalSongs = Object.values(plays).reduce((a, b) => a + b, 0);
    const today = lastDays(1)[0];
    const todayMs = dayMs[today] ?? 0;
    const songMsValues = Object.values(songMs);
    const totalSongMs = songMsValues.reduce((a, b) => a + b, 0);
    // 曲目均时：分子分母同为 songMs 口径（有播放时长的曲目平均累计听多久），不与 listeningMs 混用
    const avgPerPlay = songMsValues.length > 0 ? totalSongMs / songMsValues.length : 0;

    // 历史上听歌最多的一天（持久化增量字段，不受 dayMs 400 天裁剪影响）
    const bestDayKey = data.bestDayKey || "";
    const bestDayMs = data.bestDayMs || 0;

    // 本月听歌时长
    const monthPrefix = today.slice(0, 7);
    const monthMs = Object.entries(dayMs)
      .filter(([k]) => k.startsWith(monthPrefix))
      .reduce((a, [, ms]) => a + ms, 0);

    return {
      topSongIds,
      topArtists,
      bars,
      maxMs,
      activeDays,
      sum14,
      avg14,
      weekday,
      maxWeekday,
      weekdayTotal,
      totalSongs,
      todayMs,
      avgPerPlay,
      bestDayKey,
      bestDayMs,
      monthMs,
    };
  }, [data, songs, tick]);

  const hovered = hoverBar !== null ? stats.bars[hoverBar] : null;

  return (
    <Dialog
      open={open}
      onClose={onClose}
      anchor={anchor}
      title="听歌统计"
      width={860}
      height="min(720px, calc(100dvh - 3rem))"
      bodyClassName="flex flex-col"
    >
      <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto pr-1">
        {/* 概览四卡 */}
        <div className="grid shrink-0 grid-cols-4 gap-2">
          {[
            { icon: <Clock size={13} />, label: "累计时长", value: formatDuration(data.listeningMs) },
            { icon: <Music2 size={13} />, label: "不同歌曲", value: `${data.uniqueSongs.length} 首` },
            { icon: <Headphones size={13} />, label: "累计播放", value: `${stats.totalSongs} 次` },
            { icon: <Flame size={13} />, label: "今天已听", value: stats.todayMs > 0 ? formatDuration(stats.todayMs) : "—" },
          ].map((c) => (
            <div key={c.label} className="rounded-[12px] border border-white/60 bg-white/45 px-3 py-2.5">
              <div className="flex items-center gap-1 text-[10.5px] font-medium text-ink-3">
                {c.icon}
                {c.label}
              </div>
              <div className="mt-0.5 truncate text-[15px] font-bold tabular-nums text-ink">{c.value}</div>
            </div>
          ))}
        </div>

        {/* 最近 14 天柱状图 —— 加高到 150px 绘图区，文字永不被压缩 */}
        <div className="shrink-0 rounded-[12px] border border-white/60 bg-white/45 px-4 py-3">
          <div className="flex items-center justify-between gap-2">
            <p className="flex items-center gap-1.5 text-[11.5px] font-semibold text-ink-2">
              <BarChart3 size={13} strokeWidth={2.2} />
              最近 14 天听歌时长
            </p>
            <div className="flex items-center gap-3 text-[10px] font-medium text-ink-3">
              <span>
                有听歌 {stats.activeDays}/14 天
              </span>
              <span className="text-ink-2">日均 {formatDuration(stats.avg14)}</span>
            </div>
          </div>

          <div className="mt-2 flex items-end gap-1" style={{ height: BAR_BOX_H }}>
            {stats.bars.map((b, i) => {
              // 柱高在「顶部留 16px 标签区」之后计算，避免顶到标题
              const h = b.ms > 0 ? Math.max(3, Math.round((b.ms / stats.maxMs) * BAR_DRAW_H)) : 2;
              const active = hoverBar === i;
              return (
                <div
                  key={b.key}
                  className={cn(
                    "group relative flex h-full min-w-0 flex-1 cursor-default flex-col items-center justify-end gap-1 rounded-[6px] px-0.5 transition-colors",
                    active && "bg-white/40"
                  )}
                  onMouseEnter={() => setHoverBar(i)}
                  onMouseLeave={() => setHoverBar((cur) => (cur === i ? null : cur))}
                  onFocus={() => setHoverBar(i)}
                  onClick={() => setHoverBar((cur) => (cur === i ? null : i))}
                  tabIndex={0}
                  title={`${b.key} · ${b.ms > 0 ? formatDuration(b.ms) : "未听歌"}${b.count ? ` · ${b.count} 首` : ""}`}
                >
                  {/* 柱顶值（仅当前选中/悬停时显示，平时不塞满文字） */}
                  <span
                    className={cn(
                      "pointer-events-none absolute left-1/2 -translate-x-1/2 whitespace-nowrap text-[8px] font-semibold tabular-nums transition-opacity",
                      active ? "opacity-100 text-ink" : "opacity-0"
                    )}
                    style={{ bottom: h + 18 }}
                  >
                    {b.ms > 0 ? `${Math.round(toMinutes(b.ms))}分` : ""}
                  </span>
                  <div
                    className={cn(
                      "w-full rounded-t-[4px] transition-all",
                      b.ms > 0
                        ? "bg-[linear-gradient(180deg,var(--accent),var(--accent-deep))]"
                        : "bg-[rgba(120,126,180,0.18)]"
                    )}
                    style={{ height: `${h}px` }}
                  />
                  <span
                    className={cn(
                      "shrink-0 text-[8.5px] leading-none tabular-nums transition-colors",
                      active ? "font-semibold text-ink" : "text-ink-3"
                    )}
                  >
                    {b.label}
                  </span>
                </div>
              );
            })}
          </div>

          {/* 选中/悬停详情条：展开显示该日完整信息 */}
          <div className="mt-2 flex min-h-[18px] items-center gap-3 text-[10px] text-ink-3">
            {hovered ? (
              <>
                <span className="font-semibold text-ink">{hovered.key}</span>
                <span>听歌 {hovered.ms > 0 ? formatDuration(hovered.ms) : "0 分钟"}</span>
                <span>{hovered.count > 0 ? `${hovered.count} 首` : "未听歌"}</span>
                {hovered.ms > 0 && (
                  <span className="text-ink-3">
                    较 14 天日均 {hovered.ms >= stats.avg14 ? "高" : "低"}{" "}
                    {Math.round(Math.abs((hovered.ms - stats.avg14) / Math.max(stats.avg14, 1)) * 100)}%
                  </span>
                )}
              </>
            ) : (
              <span className="text-ink-3">鼠标移到柱子上查看当天详情 · 单日最高 {formatDuration(stats.maxMs)}</span>
            )}
          </div>
        </div>

        <div className="grid shrink-0 grid-cols-2 gap-2.5">
          {/* 最常听歌曲 */}
          <div className="rounded-[12px] border border-white/60 bg-white/45 px-4 py-3">
            <p className="flex items-center gap-1.5 text-[11.5px] font-semibold text-ink-2">
              <Disc3 size={13} strokeWidth={2.2} />
              最常听歌曲
            </p>
            {stats.topSongIds.length === 0 ? (
              <p className="mt-3 text-[11px] text-ink-3">还没有播放记录</p>
            ) : (
              <ul className="mt-2 space-y-1.5">
                {stats.topSongIds.map((x, i) => (
                  <li key={x.id} className="flex items-center gap-2">
                    <span className="w-4 shrink-0 text-[10px] font-bold tabular-nums text-ink-3">{i + 1}</span>
                    <span className="min-w-0 flex-1 truncate text-[12px] font-medium text-ink">
                      {x.title}
                      <span className="ml-1 text-[10.5px] font-normal text-ink-3">{x.artist}</span>
                      {x.removed && <span className="ml-1 text-[10px] font-normal text-ink-3">（已移出）</span>}
                    </span>
                    <span className="shrink-0 text-[10.5px] tabular-nums text-ink-2">{x.count} 次</span>
                  </li>
                ))}
              </ul>
            )}
          </div>

          {/* 最常听歌手 + 周几分布 */}
          <div className="flex flex-col gap-2.5">
            <div className="rounded-[12px] border border-white/60 bg-white/45 px-4 py-3">
              <p className="flex items-center gap-1.5 text-[11.5px] font-semibold text-ink-2">
                <Sparkles size={13} strokeWidth={2.2} />
                最常听歌手
              </p>
              {stats.topArtists.length === 0 ? (
                <p className="mt-3 text-[11px] text-ink-3">还没有播放记录</p>
              ) : (
                <ul className="mt-2 space-y-1.5">
                  {stats.topArtists.map((a, i) => (
                    <li key={a.name} className="flex items-center gap-2">
                      <span className="w-4 shrink-0 text-[10px] font-bold tabular-nums text-ink-3">{i + 1}</span>
                      <span className="min-w-0 flex-1 truncate text-[12px] font-medium text-ink">{a.name}</span>
                      <span className="shrink-0 text-[10.5px] tabular-nums text-ink-2">
                        {a.count} 次 · {formatDuration(a.ms)}
                      </span>
                    </li>
                  ))}
                </ul>
              )}
            </div>

            <div className="rounded-[12px] border border-white/60 bg-white/45 px-4 py-3">
              <p className="text-[11.5px] font-semibold text-ink-2">一周里最常听</p>
              <div className="mt-2 flex items-end gap-1.5">
                {["一", "二", "三", "四", "五", "六", "日"].map((d, i) => {
                  const h = Math.max(3, Math.round((stats.weekday[i] / stats.maxWeekday) * 48));
                  return (
                    <div key={d} className="flex flex-1 flex-col items-center gap-1">
                      <div
                        className={cn(
                          "w-full rounded-t-[3px]",
                          stats.weekday[i] > 0 ? "bg-accent/70" : "bg-[rgba(120,126,180,0.18)]"
                        )}
                        style={{ height: `${h}px` }}
                        title={stats.weekday[i] > 0 ? formatDuration(stats.weekday[i]) : "—"}
                      />
                      <span className="text-[9px] text-ink-3">{d}</span>
                    </div>
                  );
                })}
              </div>
              <p className="mt-2 text-[10px] text-ink-3">
                近 400 天合计 {formatDuration(stats.weekdayTotal)}
                {stats.weekdayTotal > 0 && (
                  <>
                    {" "}· 日均 {formatDuration(stats.weekdayTotal / 7)}
                  </>
                )}
              </p>
            </div>
          </div>
        </div>

        {/* 更多明细 */}
        <div className="shrink-0 rounded-[12px] border border-white/60 bg-white/45 px-4 py-3">
          <p className="flex items-center gap-1.5 text-[11.5px] font-semibold text-ink-2">
            <CalendarDays size={13} strokeWidth={2.2} />
            详细数据
          </p>
          <div className="mt-2 grid grid-cols-3 gap-x-4 gap-y-2">
            {[
              {
                icon: <Timer size={12} />,
                label: "最长连续听歌",
                value: `${Math.max(data.longestStreakDays ?? 0, data.streakDays)} 天`,
              },
              {
                icon: <TrendingUp size={12} />,
                label: "曲目均时",
                value: stats.avgPerPlay > 0 ? formatDuration(stats.avgPerPlay) : "—",
              },
              {
                icon: <Moon size={12} />,
                label: "深夜听歌",
                value: data.nightMs > 0 ? formatDuration(data.nightMs) : "—",
              },
              {
                icon: <Flame size={12} />,
                label: "本月累计",
                value: formatDuration(stats.monthMs),
              },
              {
                icon: <Headphones size={12} />,
                label: "近 14 天累计",
                value: formatDuration(stats.sum14),
              },
              {
                icon: <BarChart3 size={12} />,
                label: "历史最高单日",
                value: stats.bestDayMs > 0 ? `${formatDuration(stats.bestDayMs)}（${stats.bestDayKey.slice(5)}）` : "—",
              },
            ].map((it) => (
              <div key={it.label} className="flex items-center gap-2 rounded-[10px] bg-white/45 px-2.5 py-1.5">
                <span className="text-ink-3">{it.icon}</span>
                <div className="min-w-0 flex-1">
                  <p className="truncate text-[9.5px] text-ink-3">{it.label}</p>
                  <p className="truncate text-[11.5px] font-semibold tabular-nums text-ink">{it.value}</p>
                </div>
              </div>
            ))}
          </div>
        </div>

        <p className="px-1 text-[10px] leading-relaxed text-ink-3">
          统计数据来自本地听歌成就引擎（仅累计真实播放时长，暂停/拖动不计）。
        </p>
      </div>
    </Dialog>
  );
}
