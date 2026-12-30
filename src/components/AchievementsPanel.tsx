import { useEffect, useMemo, useRef, useState } from "react";
import { Clock, Disc3, Flame, Sparkles, Trophy } from "lucide-react";
import { Dialog } from "./ui/Dialog";
import { cn } from "@/lib/utils";
import { useAchievements, snapshotData } from "@/store/achievements";
import { triggerCelebration, type TrophyTierKey } from "@/store/achievementCelebration";
import { TrophyArt, TrophyBadge } from "./TrophyArt";
import {
  HIDDEN_ACHIEVEMENTS,
  SONG_TIERS,
  STREAK_TIERS,
  TIME_TIERS,
  currentTierIndex,
  effectiveStreakDays,
  formatDuration,
  formatThreshold,
  isHiddenUnlocked,
  isAchievementUnread,
  isTierUnlocked,
  EMPTY_DATA,
  tierHonor,
  type AchievementData,
  type Honor,
} from "@/lib/achievements";

interface Props {
  open: boolean;
  /** 侧栏「成就」按钮：作为展开/收起的原点（与体检/设置同套液体感动效） */
  anchor?: HTMLElement | null;
  onClose(): void;
}

/** 详情弹窗里展示的一张成就卡 */
interface DetailCard {
  id: string;
  kind: "time" | "songs" | "streak" | "hidden";
  name: string;
  honor: Honor;
  /** 条件文案（隐藏成就恒为 ???，不剧透） */
  condition?: string;
  /** 已达成时间戳（ms；0 = 刚达成未记录） */
  at?: number;
}

/** 段位状态：已解锁 / 当前段位 / 未解锁（unlocked 记录为准；回退按数值判定防旧数据） */
function tierState(
  idx: number,
  current: number,
  data: AchievementData,
  id: string,
  threshold: number,
  value: number
) {
  if (isTierUnlocked(data, id) || value >= threshold) return "done" as const;
  return idx === current ? "current" : "locked";
}

function Stars({ n, size = 10 }: { n: number; size?: number }) {
  return (
    <span className="inline-flex items-center gap-[1px] leading-none" aria-label={`${n} 星`}>
      {Array.from({ length: n }, (_, i) => (
        <span key={i} style={{ fontSize: size }} className="text-[#E8B84B]">
          ★
        </span>
      ))}
    </span>
  );
}

/** 未读小红点（与侧栏体检的 dot 同款、同色），点开详情卡后消失 */
function UnreadDot() {
  return (
    <span
      className="ml-1 inline-block h-[6px] w-[6px] shrink-0 rounded-full bg-[#F0435C]"
      aria-label="未读成就"
    />
  );
}

function TierRow({
  tier,
  idx,
  current,
  data,
  kind,
  value,
  onClick,
}: {
  tier: { id: string; level: number; name: string; threshold: number };
  idx: number;
  current: number;
  data: AchievementData;
  kind: "time" | "songs" | "streak";
  value: number;
  onClick?: (el: HTMLElement) => void;
}) {
  const st = tierState(idx, current, data, tier.id, tier.threshold, value);
  const unlocked = st === "done";
  const isCurrent = st === "current";
  const pct = Math.max(0, Math.min(100, (value / tier.threshold) * 100));
  const honor = tierHonor(kind, tier.level);
  return (
    <li
      className={cn(
        "flex items-center gap-2 rounded-[10px] px-2 py-1.5 transition-colors",
        unlocked && "cursor-pointer bg-white/55 hover:bg-white/75",
        isCurrent && "bg-white/75 ring-1 ring-white/80",
        !unlocked && !isCurrent && "opacity-60"
      )}
      onClick={unlocked ? (e) => onClick?.(e.currentTarget) : undefined}
    >
      {unlocked ? (
        <span className="flex h-7 w-7 shrink-0 items-center justify-center rounded-full bg-white/70">
          <TrophyArt tier={honor.tier} size={20} ribbons={false} />
        </span>
      ) : (
        <span
          className={cn(
            "flex h-6 w-6 shrink-0 items-center justify-center rounded-full text-[10px] font-bold",
            isCurrent ? "bg-accent-soft text-accent-deep" : "bg-white/70 text-ink-3"
          )}
        >
          {tier.level}
        </span>
      )}
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-1.5">
          <span
            className={cn(
              "truncate text-[11.5px] font-semibold",
              unlocked ? "text-ink" : isCurrent ? "text-accent-deep" : "text-ink-3"
            )}
          >
            {tier.name}
          </span>
          {unlocked && <Stars n={honor.stars} />}
          {unlocked && isAchievementUnread(data, tier.id) && <UnreadDot />}
        </div>
        {isCurrent && !unlocked && (
          <div className="mt-1 h-1 w-full overflow-hidden rounded-full bg-white/70">
            <div
              className="h-full rounded-full bg-accent transition-[width] duration-500"
              style={{ width: `${pct}%` }}
            />
          </div>
        )}
      </div>
      <span className="shrink-0 text-right text-[10px] tabular-nums text-ink-3">
        {unlocked ? "已达成" : isCurrent ? `${Math.min(99, Math.floor(pct))}%` : formatThreshold(tier.threshold, kind)}
      </span>
    </li>
  );
}

function Section({
  icon,
  title,
  subtitle,
  children,
}: {
  icon: React.ReactNode;
  title: string;
  subtitle: string;
  children: React.ReactNode;
}) {
  return (
    <div className="flex min-w-0 flex-col rounded-[14px] border border-white/60 bg-white/35 p-2.5">
      <div className="mb-1.5 flex items-center gap-1.5 px-0.5">
        <span className="text-accent-deep">{icon}</span>
        <span className="text-[11.5px] font-semibold text-ink-2">{title}</span>
        <span className="ml-auto text-[10px] font-semibold tabular-nums text-ink-3">{subtitle}</span>
      </div>
      <ul className="space-y-0.5">{children}</ul>
    </div>
  );
}

/** 居中大窗口：宽屏三栏排开（时长 / 歌曲 / 连续），隐藏成就四~五列网格，减少滚动 */
export function AchievementsPanel({ open, anchor, onClose }: Props) {
  const tick = useAchievements((s) => s.tick);
  const loaded = useAchievements((s) => s.loaded);
  const data = useMemo<AchievementData>(() => (open ? snapshotData() : EMPTY_DATA), [open, tick]);
  void tick;
  void loaded;

  const [detail, setDetail] = useState<DetailCard | null>(null);
  useEffect(() => {
    if (!open) setDetail(null);
  }, [open]);
  const markSeen = useAchievements((s) => s.markSeen);
  /** 详情卡锚点：被点击的那张成就条目（详情卡从它那里展开 / 缩回去） */
  const detailAnchor = useRef<HTMLElement | null>(null);
  /** 点开某张已解锁成就卡：弹出详情卡 + 立即标已读（红点消失） */
  const openDetail = (c: DetailCard, el?: HTMLElement | null) => {
    detailAnchor.current = el ?? null;
    setDetail(c);
    markSeen(c.id);
  };

  const timeIdx = currentTierIndex(TIME_TIERS, data.listeningMs);
  const songIdx = currentTierIndex(SONG_TIERS, data.uniqueSongs.length);
  const streakIdx = currentTierIndex(STREAK_TIERS, data.longestStreakDays);
  const effStreak = effectiveStreakDays(data);
  const hiddenUnlocked = HIDDEN_ACHIEVEMENTS.filter((h) => isHiddenUnlocked(data, h.id)).length;

  /** 回放达成动画（与解锁时的动画联动）：同一成就 2.5 秒内限流 */
  const replay = (c: DetailCard) => {
    const ok = triggerCelebration({
      id: c.id,
      name: c.name,
      tier: c.honor.tier,
      stars: c.honor.stars,
      kind: c.kind,
      replay: true,
    });
    if (!ok) return;
    setDetail(null);
  };

  return (
    <>
      <Dialog
        open={open}
        onClose={onClose}
        anchor={anchor}
        title="听歌成就"
        width={980}
        height="min(700px, calc(100dvh - 3rem))"
        bodyClassName="flex flex-col"
      >
        <div className="flex min-h-0 flex-1 flex-col gap-3">
          {/* 概览三卡 */}
          <div className="grid shrink-0 grid-cols-3 gap-2">
            {[
              {
                icon: <Clock size={13} />,
                label: "累计时长",
                value: formatDuration(data.listeningMs),
                sub: TIME_TIERS[Math.max(0, timeIdx)]?.name ?? "初听者",
              },
              {
                icon: <Disc3 size={13} />,
                label: "不同歌曲",
                value: `${data.uniqueSongs.length} 首`,
                sub: SONG_TIERS[Math.max(0, songIdx)]?.name ?? "未上榜",
              },
              {
                icon: <Flame size={13} />,
                label: "连续天数",
                value: `${effStreak} 天`,
                sub: STREAK_TIERS[Math.max(0, streakIdx)]?.name ?? "未上榜",
              },
            ].map((c) => (
              <div
                key={c.label}
                className="rounded-[12px] border border-white/60 bg-white/45 px-3 py-2.5"
              >
                <div className="flex items-center gap-1 text-[10.5px] font-medium text-ink-3">
                  {c.icon}
                  {c.label}
                </div>
                <div className="mt-0.5 truncate text-[15px] font-bold tabular-nums text-ink">{c.value}</div>
                <div className="truncate text-[10px] text-ink-3">{c.sub}</div>
              </div>
            ))}
          </div>

          {/* 三个段位栏：宽屏三列并排，一屏看完 */}
          <div className="grid min-h-0 flex-1 grid-cols-3 gap-2.5 overflow-y-auto">
            <Section
              icon={<Trophy size={12} />}
              title="时长段位"
              subtitle={`${Math.max(0, timeIdx + 1)}/${TIME_TIERS.length}`}
            >
              {TIME_TIERS.map((t, i) => (
                <TierRow
                  key={t.id}
                  tier={t}
                  idx={i}
                  current={timeIdx}
                  data={data}
                  kind="time"
                  value={data.listeningMs}
                  onClick={(el) =>
                    openDetail({
                      id: t.id,
                      kind: "time",
                      name: t.name,
                      honor: tierHonor("time", t.level),
                      condition: `累计播放 ${formatThreshold(t.threshold, "time")}`,
                      at: data.unlocked[t.id],
                    }, el)
                  }
                />
              ))}
            </Section>

            <Section
              icon={<Disc3 size={12} />}
              title="歌曲段位"
              subtitle={`${Math.max(0, songIdx + 1)}/${SONG_TIERS.length}`}
            >
              {SONG_TIERS.map((t, i) => (
                <TierRow
                  key={t.id}
                  tier={t}
                  idx={i}
                  current={songIdx}
                  data={data}
                  kind="songs"
                  value={data.uniqueSongs.length}
                  onClick={(el) =>
                    openDetail({
                      id: t.id,
                      kind: "songs",
                      name: t.name,
                      honor: tierHonor("songs", t.level),
                      condition: `听过 ${t.threshold} 首不同歌曲`,
                      at: data.unlocked[t.id],
                    }, el)
                  }
                />
              ))}
              <div className="mt-2 rounded-[10px] border border-white/50 bg-white/30 p-2">
                <p className="text-[10px] leading-relaxed text-ink-3">
                  单曲有效播放满 15 秒（短曲按 1/4 时长）或完整听完计入「不同歌曲数」，与当前浏览哪个歌单无关；总时长始终按真实播放累计。
                </p>
              </div>
            </Section>

            <Section
              icon={<Flame size={12} />}
              title="连续天数"
              subtitle={`${Math.max(0, streakIdx + 1)}/${STREAK_TIERS.length}`}
            >
              {STREAK_TIERS.map((t, i) => (
                <TierRow
                  key={t.id}
                  tier={t}
                  idx={i}
                  current={streakIdx}
                  data={data}
                  kind="streak"
                  value={data.longestStreakDays}
                  onClick={(el) =>
                    openDetail({
                      id: t.id,
                      kind: "streak",
                      name: t.name,
                      honor: tierHonor("streak", t.level),
                      condition: `连续 ${t.threshold} 天有播放`,
                      at: data.unlocked[t.id],
                    }, el)
                  }
                />
              ))}
              <div className="mt-2 rounded-[10px] border border-white/50 bg-white/30 p-2">
                <p className="text-[10px] leading-relaxed text-ink-3">
                  当前连续 {effStreak} 天 · 历史最长 {data.longestStreakDays} 天（段位进度按历史最长记录，断签不倒退）。今天尚未播放时保留昨日连续，隔日断签归零。
                </p>
              </div>
            </Section>
          </div>

          {/* 隐藏成就：未解锁灰色 ??? 占位，不显示条件 */}
          <div className="shrink-0 rounded-[14px] border border-white/60 bg-white/35 p-2.5">
            <div className="mb-1.5 flex items-center gap-1.5 px-0.5">
              <span className="text-accent-deep">
                <Sparkles size={12} />
              </span>
              <span className="text-[11.5px] font-semibold text-ink-2">隐藏成就</span>
              <span className="ml-auto text-[10px] font-semibold tabular-nums text-ink-3">
                {hiddenUnlocked}/{HIDDEN_ACHIEVEMENTS.length}
              </span>
            </div>
            <div className="grid grid-cols-4 gap-1.5 sm:grid-cols-5">
              {HIDDEN_ACHIEVEMENTS.map((h) => {
                const on = isHiddenUnlocked(data, h.id);
                return (
                  <button
                    key={h.id}
                    type="button"
                    title={on ? "点击查看详情" : "尚未解锁"}
                    onClick={(e) => {
                      if (!on) return;
                      openDetail(
                        {
                          id: h.id,
                          kind: "hidden",
                          name: h.name,
                          honor: h.honor,
                          // 已解锁 → 展示真实条件（让成就「值」）；未解锁点不进来
                          condition: h.condition,
                          at: data.hidden[h.id],
                        },
                        e.currentTarget
                      );
                    }}
                    className={cn(
                      "flex items-center gap-1.5 rounded-[9px] border px-2 py-1.5 text-left transition-colors",
                      on
                        ? "border-white/70 bg-white/70 hover:bg-white/85"
                        : "border-dashed border-white/50 bg-white/25 opacity-60"
                    )}
                  >
                    <span
                      className={cn(
                        "flex h-6 w-6 shrink-0 items-center justify-center rounded-full",
                        on ? "bg-white/70" : "bg-white/60 text-ink-3"
                      )}
                    >
                      {on ? <TrophyArt tier={h.honor.tier} size={16} ribbons={false} /> : <span className="text-[9px] font-bold">?</span>}
                    </span>
                    <span
                      className={cn(
                        "min-w-0 flex-1 truncate text-[10.5px] font-semibold",
                        on ? "text-ink" : "text-ink-3"
                      )}
                    >
                      {on ? h.name : "???"}
                    </span>
                    {on && isAchievementUnread(data, h.id) && <UnreadDot />}
                    {on && <Stars n={h.honor.stars} size={8} />}
                  </button>
                );
              })}
            </div>
          </div>
        </div>
      </Dialog>

      {/* 成就详情大卡片：屏幕中间，底部「播放达成动画」与中央庆祝动画联动 */}
      <Dialog
        open={Boolean(detail)}
        onClose={() => setDetail(null)}
        width={380}
        title={undefined}
        anchor={detailAnchor.current}
      >
        {detail && (
          <div className="flex flex-col items-center pb-1 text-center">
            <div className="mt-1">
              <TrophyBadge tier={detail.honor.tier as TrophyTierKey} size={64} />
            </div>
            <div className="mt-3">
              <Stars n={detail.honor.stars} size={15} />
            </div>
            <p className="mt-2 text-[18px] font-bold tracking-tight text-ink">{detail.name}</p>
            <span className="mt-1.5 rounded-full bg-white/60 px-2.5 py-[3px] text-[10px] font-semibold text-ink-3">
              {detail.kind === "hidden"
                ? "隐藏成就"
                : detail.kind === "time"
                  ? "时长段位"
                  : detail.kind === "songs"
                    ? "歌曲段位"
                    : "连续天数"}
              {" · "}
              {detail.honor.tier === "silver" ? "银杯" : detail.honor.tier === "gold" ? "金杯" : "极光·铂金杯"}
            </span>
            {detail.condition && (
              <div className="mt-3 w-full rounded-[10px] border border-white/60 bg-white/45 px-3 py-2">
                {detail.kind === "hidden" && (
                  <p className="mb-0.5 text-[9.5px] font-semibold tracking-wide text-accent-deep">
                    隐藏成就 · 达成条件公开
                  </p>
                )}
                <p className="text-[11.5px] leading-relaxed text-ink-2">{detail.condition}</p>
              </div>
            )}
            {detail.at ? (
              <p className="mt-1 text-[10px] text-ink-3">
                达成于{" "}
                {new Date(detail.at).toLocaleDateString("zh-CN", {
                  year: "numeric",
                  month: "2-digit",
                  day: "2-digit",
                })}
              </p>
            ) : null}

            <div className="mt-4 flex w-full flex-col gap-2">
              <button
                type="button"
                className="w-full rounded-[12px] bg-accent px-3 py-2.5 text-[12.5px] font-semibold text-white transition-colors hover:bg-accent-deep"
                onClick={() => replay(detail)}
              >
                播放达成动画
              </button>
            </div>
          </div>
        )}
      </Dialog>
    </>
  );
}
