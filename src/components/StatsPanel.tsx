import { useMemo } from "react";
import { BarChart3, Clock, Disc3, Flame, Headphones, Music2, Sparkles } from "lucide-react";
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

/**
 * 听歌统计页 —— 只读报表，基于 achievements.json（已有累计数据）与当前音乐库。
 * 不写任何数据、不改播放行为。
 */
export function StatsPanel({ open, anchor, onClose }: Props) {
  const data = useAchievements((s) => s.data);
  const tick = useAchievements((s) => s.tick);
  void tick; // 数据原地更新，靠 tick 触发重算
  const songs = useApp((s) => s.songs);

  const stats = useMemo(() => {
    const plays = data.counters.songPlays ?? {};
    const songMs = data.counters.songMs ?? {};
    const dayMs = data.counters.dayMs ?? {};
    const daySongs = data.counters.daySongs ?? {};
    const songById = new Map(songs.map((s) => [s.id, s]));

    // ---- 最常听歌曲 / 歌手 ----
    const topSongIds = Object.entries(plays)
      .sort((a, b) => b[1] - a[1])
      .slice(0, 6)
      .map(([id, count]) => ({ id, count, song: songById.get(id) ?? null }))
      .filter((x) => x.song);

    const artistPlays = new Map<string, { count: number; ms: number }>();
    for (const [id, count] of Object.entries(plays)) {
      const song = songById.get(id);
      if (!song) continue;
      const name = song.artist || "未知艺术家";
      const cur = artistPlays.get(name) ?? { count: 0, ms: 0 };
      cur.count += count;
      cur.ms += songMs[id] ?? 0;
      artistPlays.set(name, cur);
    }
    const topArtists = [...artistPlays.entries()]
      .sort((a, b) => b[1].count - a[1].count)
      .slice(0, 6)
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

    // ---- 周几分布（全部历史 dayMs 按星期聚合）----
    const weekday = [0, 0, 0, 0, 0, 0, 0];
    for (const [k, ms] of Object.entries(dayMs)) {
      const d = new Date(`${k}T00:00:00`);
      if (!Number.isNaN(d.getTime())) weekday[(d.getDay() + 6) % 7] += ms; // 周一=0
    }
    const maxWeekday = Math.max(...weekday, 1);

    // ---- 累计 ----
    const totalSongs = Object.values(plays).reduce((a, b) => a + b, 0);
    const today = lastDays(1)[0];
    const todayMs = dayMs[today] ?? 0;

    return { topSongIds, topArtists, bars, maxMs, weekday, maxWeekday, totalSongs, todayMs };
  }, [data, songs]);

  return (
    <Dialog
      open={open}
      onClose={onClose}
      anchor={anchor}
      title="听歌统计"
      width={820}
      height="min(680px, calc(100dvh - 3rem))"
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

        {/* 最近 14 天曲线 */}
        <div className="shrink-0 rounded-[12px] border border-white/60 bg-white/45 px-4 py-3">
          <div className="flex items-center justify-between">
            <p className="flex items-center gap-1.5 text-[11.5px] font-semibold text-ink-2">
              <BarChart3 size={13} strokeWidth={2.2} />
              最近 14 天听歌时长
            </p>
            <span className="text-[10px] font-medium text-ink-3">
              单日最高 {formatDuration(stats.maxMs)}
            </span>
          </div>
          <div className="mt-2 flex h-[96px] items-end gap-1">
            {stats.bars.map((b) => {
              const h = Math.max(2, Math.round((b.ms / stats.maxMs) * 96));
              return (
                <div key={b.key} className="group relative flex min-w-0 flex-1 flex-col items-center gap-1">
                  <div
                    className={cn(
                      "w-full rounded-t-[4px] transition-colors",
                      b.ms > 0 ? "bg-[linear-gradient(180deg,var(--accent),var(--accent-deep))]" : "bg-[rgba(120,126,180,0.18)]"
                    )}
                    style={{ height: b.ms > 0 ? `${h}px` : "2px" }}
                    title={`${b.key} · ${b.ms > 0 ? formatDuration(b.ms) : "未听歌"}${b.count ? ` · ${b.count} 首` : ""}`}
                  />
                  <span className="text-[8.5px] tabular-nums text-ink-3">{b.label}</span>
                </div>
              );
            })}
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
                      {x.song?.title}
                      <span className="ml-1 text-[10.5px] font-normal text-ink-3">{x.song?.artist}</span>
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
                      <span className="shrink-0 text-[10.5px] tabular-nums text-ink-2">{a.count} 次</span>
                    </li>
                  ))}
                </ul>
              )}
            </div>

            <div className="rounded-[12px] border border-white/60 bg-white/45 px-4 py-3">
              <p className="text-[11.5px] font-semibold text-ink-2">一周里最常听</p>
              <div className="mt-2 flex items-end gap-1.5">
                {["一", "二", "三", "四", "五", "六", "日"].map((d, i) => {
                  const h = Math.max(3, Math.round((stats.weekday[i] / stats.maxWeekday) * 36));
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
            </div>
          </div>
        </div>

        <p className="px-1 text-[10px] leading-relaxed text-ink-3">
          统计数据来自本地听歌成就引擎（仅累计真实播放时长，暂停/拖动不计）。
        </p>
      </div>
    </Dialog>
  );
}
