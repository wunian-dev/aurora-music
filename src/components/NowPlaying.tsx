import { ArrowRight, Download, ListMusic, Moon, Pause, Play, Repeat, Repeat1, Shuffle, SkipBack, SkipForward, SlidersHorizontal, Subtitles, Volume1, Volume2, VolumeX, Cloud } from "lucide-react";
import { motion } from "framer-motion";
import { useEffect, useRef, useState } from "react";
import { AlbumArt } from "./AlbumArt";
import { BitPerfectPill } from "./BitPerfectPill";
import { ProgressBar } from "./ProgressBar";
import { Button } from "./ui/Button";
import { AnchorPopover } from "./ui/AnchorPopover";
import { EFFECT_MAP } from "@/lib/audio";
import { PLAY_MODE_META, usePlayer } from "@/store/player";
import { useSleepTimer } from "@/store/sleepTimer";
import { useSettings } from "@/store/settings";
import { api } from "@/lib/api";
import { native } from "@/lib/native";
import type { Song, TrackMeta } from "@/lib/types";
import { toast } from "@/store/toast";
import { cn, hashHue } from "@/lib/utils";
import { useLocalCover } from "@/lib/cover";

const MODE_ICON = {
  sequence: ListMusic,
  repeat_all: Repeat,
  repeat_one: Repeat1,
  shuffle: Shuffle,
} as const;

interface Props {
  /** 传回触发按钮本身，弹窗以它为锚点「长出来 / 缩回去」 */
  onOpenDownload(anchor?: HTMLElement): void;
  onOpenSettings(): void;
}

export function NowPlaying({ onOpenDownload, onOpenSettings }: Props) {
  const song = usePlayer((s) => s.current());
  const queue = usePlayer((s) => s.queue);
  const index = usePlayer((s) => s.index);
  const playing = usePlayer((s) => s.playing);
  const mode = usePlayer((s) => s.mode);
  const effect = usePlayer((s) => s.effect);
  const activeCustomPreset = usePlayer((s) => s.activeCustomPreset);
  const volume = usePlayer((s) => s.volume);
  const muted = usePlayer((s) => s.muted);
  const lyricsCount = usePlayer((s) => s.lyrics.length);
  const audioError = usePlayer((s) => s.audioError);

  const toggle = usePlayer((s) => s.toggle);
  const next = usePlayer((s) => s.next);
  const prev = usePlayer((s) => s.prev);
  const cycleMode = usePlayer((s) => s.cycleMode);
  const setVolume = usePlayer((s) => s.setVolume);
  const toggleMute = usePlayer((s) => s.toggleMute);

  const ModeIcon = MODE_ICON[mode];
  const effectName = activeCustomPreset ?? (EFFECT_MAP[effect]?.name ?? "标准");
  // 「下一首」预览方向随列表正/倒序：正序 index+1，倒序 index-1（与 player.next 一致）
  const listDesc = useSettings((s) => Boolean(s.values.listDesc));
  const nextDir = listDesc ? -1 : 1;
  const nextSong = (() => {
    if (index < 0 || queue.length === 0) return null;
    if (mode === "repeat_one") return queue[index] ?? null;
    if (mode === "shuffle") return null;
    const n = index + nextDir;
    if (n >= 0 && n < queue.length) return queue[n];
    if (mode === "repeat_all") return queue[nextDir > 0 ? 0 : queue.length - 1];
    return null;
  })();
  const nextHint = mode === "shuffle" ? "随机播放" : nextSong?.title ?? (song ? "已是本列表最后一首" : "—");

  const [showDeviceHint, setShowDeviceHint] = useState(false);
  // 当前曲目的容器信息（格式 / 位深 / 采样率）。读不到就静默隐藏，不影响播放。
  const [trackMeta, setTrackMeta] = useState<TrackMeta | null>(null);

  // ---- 睡眠定时器 ----
  const sleepMode = useSleepTimer((s) => s.mode);
  const sleepRemain = useSleepTimer((s) => s.remainMs);
  const setSleepMinutes = useSleepTimer((s) => s.setMinutes);
  const setSleepEndOfTrack = useSleepTimer((s) => s.setEndOfTrack);
  const cancelSleep = useSleepTimer((s) => s.cancel);
  const [sleepOpen, setSleepOpen] = useState(false);
  const sleepAnchor = useRef<HTMLButtonElement>(null);
  /** 浮层打开时给队列面板一个全局信号：暂停歌曲悬停详情，避免卡片残留遮挡 */
  useEffect(() => {
    if (sleepOpen) {
      document.documentElement.dataset.sleepOpen = "1";
      document.dispatchEvent(new Event("overlay-open"));
    } else {
      delete document.documentElement.dataset.sleepOpen;
    }
    return () => {
      delete document.documentElement.dataset.sleepOpen;
    };
  }, [sleepOpen]);
  /** 自定义分钟数（字符串；秒级支持到 1440 分钟 = 24 小时） */
  const [sleepCustom, setSleepCustom] = useState("");
  const customMinutes = Number(sleepCustom);
  const customSleepValid =
    sleepCustom.trim() !== "" &&
    Number.isFinite(customMinutes) &&
    customMinutes >= 1 &&
    customMinutes <= 1440;
  const applyCustomSleep = () => {
    if (!customSleepValid) return;
    setSleepMinutes(Math.round(customMinutes));
    setSleepCustom("");
    setSleepOpen(false);
  };
  const sleepActive = sleepMode !== "off";
  const sleepLabel =
    sleepMode === "duration"
      ? `${Math.max(1, Math.ceil(sleepRemain / 60000))} 分钟后暂停`
      : sleepMode === "end"
        ? "当前播完后暂停"
        : "";

  useEffect(() => {
    const path = song?.filepath;
    if (!path) {
      setTrackMeta(null);
      return;
    }
    let alive = true;
    api
      .trackMeta(path)
      .then((meta) => {
        if (alive) setTrackMeta(meta);
      })
      .catch((e) => {
        // 标签读不出来很常见（裸 WAV / 特殊容器），只记日志不打扰用户
        console.warn("[meta] 读取音轨信息失败:", e);
        if (alive) setTrackMeta(null);
      });
    return () => {
      alive = false;
    };
  }, [song?.filepath]);

  useEffect(() => {
    if (audioError) toast.error(audioError);
  }, [audioError]);

  // 播放中位置长时间不动 → 才认为可能有问题，给一个排查入口。
  //
  // 🔴 2026-12-11 修正误报：之前用 store 里的 `position` 判定，而它只在
  // 变化 >60ms 时才写入（player.ts 的节流），且 effect 依赖 [playing, song?.id]，
  // 切歌瞬间会重建。结果正常播放时也可能因为一次没轮到判定就误报。
  //
  // 现在改成：直接读引擎上报的实时位置（native 的 lastKnownPosition），
  // 并把"连续不动"的窗口拉长到 8 秒、要求至少 3 次采样都没动静才置位。
  // 一旦位置真的在走，立即清掉。
  useEffect(() => {
    if (!playing) {
      setShowDeviceHint(false);
      return;
    }
    let lastPos = native.getKnownPosition();
    let lastMove = performance.now();
    let stillTicks = 0;
    const timer = window.setInterval(() => {
      const st = usePlayer.getState();
      if (!st.playing) {
        // 暂停时不能保留之前的"卡住"计数：恢复播放后应该从零开始观察，
        // 否则暂停前攒的 2 次会和新攒的凑成 3 次，又变成误报。
        stillTicks = 0;
        lastMove = performance.now();
        setShowDeviceHint(false);
        return;
      }
      // 静音 / 音量极低是用户主动的选择，此时"听不到"很正常，
      // 不能借此弹"听不到声音"提示（那样很滑稽）。
      if (st.muted || st.volume < 5) {
        stillTicks = 0;
        lastMove = performance.now();
        setShowDeviceHint(false);
        return;
      }
      const pos = native.getKnownPosition();
      const dur = native.getKnownDuration();

      // 🔴 重建 / 切歌保护期：这段窗口里 pos 恒为 0 是**正常**的。
      //
      //    真实日志（切 44.1kHz 的《天台夜语》，设备只支持 48kHz）：
      //      376.443s 独占引擎启动: 请求 44100Hz / 实际 48000Hz
      //      376.469s 采样率检查: 源=44100Hz
      //      377.387s pos=910ms         ← 起来了
      //      380.035s MMCSS 重新注册     ← 又重建
      //      380.115s 切歌 → 下一首
      //    4 秒内连切 3 首，每次重建有 2-8 秒的协商空窗（WASAPI 独占）。
      //
      //    判据用「引擎还没拿到曲目」：`lastDuration === 0`。
      //    它在 playFile 里被清零、装载成功后才写入真实时长，
      //    正好圈出"还没有可播放内容"的区间。
      //    这段里**不累加 stillTicks**，并把计时基准推到现在，
      //    否则重建窗口会被误算成"卡了 8 秒"。
      if (dur <= 0) {
        lastPos = pos;
        lastMove = performance.now();
        stillTicks = 0;
        setShowDeviceHint(false);
        return;
      }

      // 位置归零或倒退：切歌/seek 的正常表现，重新起算，不算"卡住"。
      if (pos < lastPos) {
        lastPos = pos;
        lastMove = performance.now();
        stillTicks = 0;
        setShowDeviceHint(false);
        return;
      }

      if (pos > lastPos + 200) {
        // 位置真的在走（200ms 足够区分"在播"和"卡住"）
        lastPos = pos;
        lastMove = performance.now();
        stillTicks = 0;
        setShowDeviceHint(false);
      } else if (performance.now() - lastMove > 8000) {
        stillTicks += 1;
        // 连续 3 次（约 2.4 秒）都不动才确信卡住
        if (stillTicks >= 3) setShowDeviceHint(true);
      }
    }, 800);
    return () => window.clearInterval(timer);
  }, [playing, song?.id]);

  return (
    <section className="relative overflow-hidden rounded-panel glass px-7 py-6">
      {/* 内部洗色 */}
      <div
        className="pointer-events-none absolute inset-0 opacity-70"
        style={{
          background:
            "radial-gradient(70% 120% at 12% 0%, rgba(255,255,255,0.85), transparent 58%)," +
            "radial-gradient(60% 100% at 92% 8%, var(--accent-soft), transparent 60%)",
        }}
      />

      {/* 封面弥散光：挂在整个卡片上（不是封面元素上），
          这样它才能铺到卡片四边，而不是只在封面周围一小圈。
          由 section 的 overflow-hidden 兜底裁切，不会翻出边框。 */}
      <AlbumArtGlow song={song} playing={playing} />

      <div className="relative flex items-stretch gap-6">
        <AlbumArt song={song} playing={playing} className="relative z-10 h-[188px] w-[188px]" />

        <div className="flex min-w-0 flex-1 flex-col">
          <div className="flex flex-wrap items-center gap-2">
            <span className="pill" data-active={playing ? "true" : "false"}>
              <span
                className={cn(
                  "h-1.5 w-1.5 rounded-full",
                  playing ? "bg-white animate-breathe" : "bg-[var(--ink-3)]"
                )}
              />
              {playing ? "正在播放" : song ? "已暂停" : "待播放"}
            </span>
            {/* 播放模式**只在控制条**里点（左起第一个图标，就在播放键旁边）。
                这一行药丸全是只读状态，不混可点入口 —— 之前它一个按钮夹在
                一堆静态标签里，既不好点也让人猜"其它几个能不能点"。 */}
            <span className="pill" title={`播放模式：${PLAY_MODE_META[mode].label}`}>
              <ModeIcon size={12} strokeWidth={2.2} />
              {PLAY_MODE_META[mode].label}
            </span>
            {/* 音效同样只做展示，切换入口在「实时频谱」卡片底部 */}
            <span className="pill" title="当前音效（在「实时频谱」卡片底部切换）">
              <SlidersHorizontal size={12} strokeWidth={2.2} />
              {effectName}
            </span>
            {lyricsCount > 0 && (
              <span className="pill" title="已加载歌词行数">
                <Subtitles size={12} strokeWidth={2.2} />
                {lyricsCount} 行歌词
              </span>
            )}
            {/* 输出质量：绿点=完美比特，红点=已重采样/共享。
                详细原因与设备格式仍在设置 → 音频输出里 */}
            <BitPerfectPill />
            <span className="ml-auto hidden items-center gap-2 xl:flex">
              <Button
                size="xs"
                variant="ghost"
                className="border border-[var(--line)]"
                onClick={(e) => onOpenDownload(e.currentTarget)}
              >
                <Download size={12} strokeWidth={2.1} />
                网络导入
              </Button>
            </span>
          </div>

          <div className="mt-2.5 min-w-0">
            <div className="flex min-w-0 items-center gap-2">
              <h1 className="min-w-0 truncate text-[27px] font-semibold leading-[1.14] tracking-tightest text-ink">
                {song?.title ?? "还没有选歌"}
              </h1>
              {song?.online && (
                <span
                  className="flex shrink-0 items-center gap-0.5 rounded-full bg-accent/12 px-1.5 py-[2px] text-[9.5px] font-semibold leading-none text-accent-deep"
                  title={`在线收听（已缓存到本地 · ${song.online.sourceId}），可离线播放`}
                >
                  <Cloud size={9.5} strokeWidth={2.2} />
                  在线
                </span>
              )}
            </div>
            <p className="mt-1 truncate text-[13px] font-medium text-ink-2">
              {song ? song.artist || "未知艺术家" : "导入本地音频，或粘贴一首歌的分享链接"}
            </p>
            {(song?.album || trackMeta) && (
              <p className="mt-0.5 truncate text-[11px] font-medium text-ink-3">
                {song?.album}
                {/* 文件里读出的格式 / 位深一并显示：用户能确认标签真的读到了 */}
                {trackMeta?.format ? ` · ${trackMeta.format.toUpperCase()}` : ""}
                {trackMeta?.bitsPerSample && trackMeta?.sampleRate
                  ? ` · ${trackMeta.bitsPerSample}bit/${(trackMeta.sampleRate / 1000).toFixed(1)}kHz`
                  : ""}
              </p>
            )}
            <div className="mt-1.5 flex items-center gap-2">
              <p className="flex min-w-0 items-center gap-1 truncate text-[11px] font-medium text-ink-3">
                <ArrowRight size={11} strokeWidth={2.4} className="shrink-0 opacity-70" />
                <span className="truncate">
                  下一首 · {nextHint}
                </span>
              </p>
              {showDeviceHint && (
                <button
                  onClick={onOpenSettings}
                  className="shrink-0 rounded-[8px] bg-[rgba(240,67,92,0.12)] px-2 py-1 text-[10.5px] font-semibold text-[#B71F35]"
                  title="打开设置查看排查建议"
                >
                  听不到声音？点这里
                </button>
              )}
            </div>
          </div>

          <div className="mt-auto pt-3">
            <ProgressBar />

            <div className="mt-1.5 flex items-center justify-between gap-4">
              <div className="flex items-center gap-2">
                <button
                  className="icon-btn h-10 w-10 rounded-full glass-soft"
                  onClick={cycleMode}
                  title={`播放模式：${PLAY_MODE_META[mode].label} —— ${PLAY_MODE_META[mode].hint}`}
                >
                  <ModeIcon size={16} strokeWidth={2.1} />
                </button>

                <button
                  className="icon-btn h-10 w-10 rounded-full glass-soft"
                  onClick={() => prev()}
                  title="上一首"
                  disabled={!song}
                >
                  <SkipBack size={16} strokeWidth={2} fill="currentColor" />
                </button>

                <motion.button
                  whileHover={{ scale: 1.04 }}
                  whileTap={{ scale: 0.95 }}
                  transition={{ type: "spring", stiffness: 420, damping: 24 }}
                  onClick={toggle}
                  className={cn(
                    "flex h-[54px] w-[54px] items-center justify-center rounded-full text-white",
                    "shadow-[0_18px_34px_-16px_var(--accent-glow)]"
                  )}
                  style={{
                    background: "linear-gradient(180deg, var(--accent) 0%, var(--accent-deep) 100%)",
                  }}
                  title={playing ? "暂停（空格）" : "播放（空格）"}
                >
                  {playing ? (
                    <Pause size={21} strokeWidth={2.4} fill="currentColor" />
                  ) : (
                    <Play size={21} strokeWidth={2.4} fill="currentColor" className="ml-0.5" />
                  )}
                </motion.button>

                <button
                  className="icon-btn h-10 w-10 rounded-full glass-soft"
                  onClick={() => next()}
                  title="下一首"
                  disabled={!song}
                >
                  <SkipForward size={16} strokeWidth={2} fill="currentColor" />
                </button>
              </div>

              <div className="flex items-center gap-2">
                {/* 睡眠定时器：锚点浮层从按钮下方展开 */}
                <button
                  ref={sleepAnchor}
                  className={cn(
                    "icon-btn h-8 w-8",
                    sleepActive && "text-accent-deep"
                  )}
                  onClick={() => setSleepOpen((v) => !v)}
                  title={sleepActive ? `睡眠定时：${sleepLabel}` : "睡眠定时"}
                >
                  <Moon size={15} strokeWidth={2.1} fill={sleepActive ? "currentColor" : "none"} />
                </button>
                <button className="icon-btn h-8 w-8" onClick={toggleMute} title={muted ? "取消静音" : "静音"}>
                  {muted || volume === 0 ? (
                    <VolumeX size={15} strokeWidth={2.1} />
                  ) : volume < 50 ? (
                    <Volume1 size={15} strokeWidth={2.1} />
                  ) : (
                    <Volume2 size={15} strokeWidth={2.1} />
                  )}
                </button>
                <input
                  className="slider w-[86px]"
                  type="range"
                  min={0}
                  max={100}
                  value={muted ? 0 : volume}
                  onChange={(e) => setVolume(Number(e.target.value))}
                  style={{
                    ["--range-track" as string]: `linear-gradient(90deg, var(--accent) 0%, var(--accent) ${
                      muted ? 0 : volume
                    }%, rgba(120,126,180,0.22) ${muted ? 0 : volume}%)`,
                  }}
                  aria-label="音量"
                />
                <span className="w-7 text-right text-[11px] font-semibold tabular-nums text-ink-3">
                  {muted ? 0 : volume}
                </span>
              </div>
            </div>
          </div>
        </div>
      </div>

      <AnchorPopover
        open={sleepOpen}
        onClose={() => setSleepOpen(false)}
        anchor={sleepAnchor.current}
        width={300}
        label="睡眠定时"
      >
        <div className="flex flex-col p-3">
          <div className="flex items-center gap-2 px-1 pb-2">
            <Moon size={14} strokeWidth={2.2} className="text-accent-deep" />
            <p className="text-[13px] font-semibold text-ink">睡眠定时</p>
            {sleepActive && (
              <span className="ml-auto rounded-[6px] bg-accent/12 px-1.5 py-0.5 text-[10px] font-semibold text-accent-deep">
                {sleepMode === "duration"
                  ? (() => {
                      const s = Math.max(0, Math.round(sleepRemain / 1000));
                      const m = Math.floor(s / 60);
                      const sec = s % 60;
                      return `${m}:${String(sec).padStart(2, "0")}`;
                    })()
                  : "播完暂停"}
              </span>
            )}
          </div>
          <div className="grid grid-cols-3 gap-1.5">
            {[15, 30, 45, 60, 90].map((min) => (
              <button
                key={min}
                onClick={() => {
                  setSleepMinutes(min);
                  setSleepOpen(false);
                }}
                className="rounded-inner border border-white/60 bg-white/45 px-2 py-2 text-[12px] font-medium text-ink transition-colors hover:bg-white/70"
              >
                {min < 60 ? `${min} 分钟` : `${min / 60} 小时`}
              </button>
            ))}
            {/* 自定义分钟数：数字输入 + 应用按钮，替换原来的「2 小时」固定档 */}
            <div className="flex items-center gap-1 rounded-inner border border-white/60 bg-white/45 px-1.5 py-1">
              <input
                type="text"
                inputMode="numeric"
                autoComplete="off"
                value={sleepCustom}
                onChange={(e) => {
                  // 只接受纯数字（按键阶段就过滤掉其它字符）
                  const digits = e.target.value.replace(/\D/g, "");
                  // 最多 4 位（1440 分钟 = 24 小时）
                  setSleepCustom(digits.slice(0, 4));
                }}
                onKeyDown={(e) => {
                  if (e.key === "Enter") applyCustomSleep();
                }}
                placeholder="分钟"
                aria-label="自定义分钟数"
                className="w-full min-w-0 bg-transparent text-right text-[12px] font-medium tabular-nums text-ink outline-none placeholder:text-[11px] placeholder:text-ink-3"
              />
              <span className="shrink-0 text-[10px] text-ink-3">分</span>
              <button
                onClick={() => applyCustomSleep()}
                disabled={!customSleepValid}
                className="shrink-0 rounded-[6px] bg-accent px-1.5 py-1 text-[10.5px] font-semibold text-white transition-opacity disabled:opacity-40"
                title="按时长开始倒计时"
              >
                定
              </button>
            </div>
          </div>
          <button
            onClick={() => {
              setSleepEndOfTrack();
              setSleepOpen(false);
            }}
            className="mt-1.5 rounded-inner border border-white/60 bg-white/45 px-3 py-2 text-[12px] font-medium text-ink transition-colors hover:bg-white/70"
          >
            播完当前歌曲后暂停
          </button>
          {sleepActive && (
            <Button
              size="sm"
              variant="ghost"
              className="mt-1.5"
              onClick={() => {
                cancelSleep();
                setSleepOpen(false);
              }}
            >
              取消定时
            </Button>
          )}
          <p className="mt-2 px-1 text-[10.5px] leading-relaxed text-ink-3">
            到时会暂停播放；重新打开软件不会保留定时。
          </p>
        </div>
      </AnchorPopover>
    </section>
  );
}

/**
 * 封面弥散光 —— 从封面向右自然衰减到卡片中段，**没有任何可见边界**。
 *
 * 迭代记录（都是用户实测反馈）：
 *   ① 单层 blur 矩形      → 直线硬边
 *   ② 三层同心椭圆        → 下边缘积成一坨重色
 *   ③ 上移 + 降亮         → 铺不到底部
 *   ④ 整卡染色            → 太狠
 *   ⑤ 椭圆 + 水平遮罩截断 → 边界位置对了，但那条**竖直的截断线自己就是边界**
 *   ⑥ ← 现在：**彻底删掉水平遮罩**。
 *
 * 🔴 ⑤ 失败的教训（别再走回头路）：
 *    只要在卡片宽度某个百分比处加线性遮罩，就必然产生一条竖直边界。
 *    把渐隐段拉得再长（8% → 31%），也只是把"硬边"变成"可见的渐隐带"，
 *    知道往哪看就一定能看出来。
 *
 * 🔴 ⑥ 的做法：
 *    唯一使用的遮罩是**椭圆径向遮罩**，它的边缘本身就是全透明的，
 *    没有"边"这个概念 —— 光是在椭圆中心最亮、向外连续衰减到零。
 *    范围靠**层尺寸**控制，不靠遮罩截断：
 *    最外层只到卡片中部（宽 ~155%），衰减在到达之前就已经归零。
 *
 *    另外把最外层的 blur 提到 100px：模糊半径越大，
 *    边缘的密度梯度越平缓，"消失得越无痕"。
 */
function AlbumArtGlow({ song, playing }: { song: Song | null; playing: boolean }) {
  const cover = useLocalCover(song?.filepath);
  // 同 AlbumArt：新歌封面还在 loading 时保留上一张封面光，避免背景先变
  // 色相渐变再跳回封面图（切歌时「闪两次」的另一半来源）。
  const lastUrlRef = useRef<string | null>(null);
  if (cover.url) lastUrlRef.current = cover.url;
  const glowUrl = cover.url ?? (cover.loading ? lastUrlRef.current : null);
  const seed = song ? `${song.title}${song.artist}` : "aurora";
  const hue = hashHue(seed, 44, 252);

  /** 填充：有封面用封面本身（光色随之变化），否则用同色相渐变 */
  const fill = (): React.CSSProperties =>
    glowUrl
      ? {
          backgroundImage: `url("${glowUrl}")`,
          backgroundSize: "cover",
          backgroundPosition: "center",
        }
      : {
          background: `radial-gradient(70% 70% at 34% 28%, hsl(${hue + 18} calc(96% * var(--hue-sat, 1)) 74%), transparent 75%),
                       radial-gradient(64% 64% at 70% 74%, hsl(${hue + 46} calc(88% * var(--hue-sat, 1)) 64%), transparent 72%)`,
        };

  /**
   * 椭圆遮罩：唯一的遮罩，边缘全透明。
   *
   * 停靠点从 0% 一路铺到 100%，衰减段占 62%，
   * 曲线接近余弦衰减（先慢后快再慢），这是光源扩散的自然形态。
   */
  // 正圆（circle）而不是椭圆：椭圆在长短轴上的衰减速度不同，
  // 靠近边角处会出现"形状感"。圆形衰减各向同性，看不出方向。
  const softMask =
    "radial-gradient(circle closest-side at 50% 50%, #000 0%, rgba(0,0,0,0.96) 12%, rgba(0,0,0,0.86) 26%, rgba(0,0,0,0.68) 40%, rgba(0,0,0,0.44) 55%, rgba(0,0,0,0.22) 70%, rgba(0,0,0,0.08) 84%, transparent 100%)";

  const layer = (o: {
    key: string;
    w: string;
    h: string;
    x: string;
    y: string;
    blur: number;
    opacity: number;
    z: number;
  }) => (
    <div
      key={o.key}
      aria-hidden
      className="pointer-events-none absolute"
      style={{
        width: o.w,
        height: o.h,
        left: o.x,
        top: o.y,
        // 用 translate 把圆心对准封面中心（不使用百分比定位，见下方 c 参数）
        transform: "translate(-50%, -50%)",
        opacity: o.opacity,
        zIndex: o.z,
        maskImage: softMask,
        WebkitMaskImage: softMask,
        filter: `blur(${o.blur}px) saturate(1.45) brightness(1.06)`,
        ...fill(),
      }}
    />
  );

  return (
    <div
      aria-hidden
      className="pointer-events-none absolute inset-0 z-0 overflow-hidden"
      style={{
        opacity: playing ? 1 : 0.76,
        transition: "opacity 800ms cubic-bezier(0.22,1,0.36,1)",
      }}
    >
      {[
        // ① 外圈：宽度只到卡片中部附近，blur 放大到 100px。
        //    因为椭圆边缘是全透明的，光在到这里之前就已经衰减到 0，
        //    不需要任何水平裁切就能"自然消失"。
        //    浓度 0.15 只负责铺底，不负责可见颜色。
        layer({
          key: "wide",
          w: `${188 * 6.8}px`,
          h: `${188 * 6.8}px`,
          x: "122px",
          y: "118px",
          blur: 100,
          opacity: 0.15,
          z: 1,
        }),
        // ② 主体：真正看得见的那片颜色，比外圈小一圈
        layer({
          key: "mid",
          w: `${188 * 4.2}px`,
          h: `${188 * 4.2}px`,
          x: "122px",
          y: "118px",
          blur: 60,
          opacity: 0.22,
          z: 2,
        }),
        // ③ 贴封面：最小，保证封面边缘过渡自然、不发白
        layer({
          key: "near",
          w: `${188 * 2.8}px`,
          h: `${188 * 2.8}px`,
          x: "122px",
          y: "118px",
          blur: 26,
          opacity: 0.3,
          z: 3,
        }),
      ]}
    </div>
  );
}
