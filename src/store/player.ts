import { create } from "zustand";
import { BAND_COUNT, EFFECT_MAP, engine, foldGains10, type EffectKey } from "@/lib/audio";
import { api } from "@/lib/api";
import { native } from "@/lib/native";
import { prefetchLocalCover } from "@/lib/cover";
import type { LyricLine, Song } from "@/lib/types";
import { useSettings } from "./settings";
import { toast } from "./toast";
// 听歌成就（纯娱乐统计；独立模块，失败不影响播放）
import { notePause, noteSongStart, noteTick, noteTrackFinished } from "./achievements";
import { useSleepTimer } from "./sleepTimer";

export type PlayMode = "sequence" | "repeat_all" | "repeat_one" | "shuffle";

export const PLAY_MODE_META: Record<PlayMode, { label: string; hint: string }> = {
  sequence: { label: "顺序播放", hint: "播完最后一首自动停止" },
  repeat_all: { label: "列表循环", hint: "播完自动回到第一首" },
  repeat_one: { label: "单曲循环", hint: "始终重复当前曲目" },
  shuffle: { label: "随机播放", hint: "随机挑一首接着放" },
};

const lyricCache = new Map<string, { lines: LyricLine[]; staticText: boolean }>();

/** 自定义 EQ 预设（存 settings.customPresets；name 唯一） */
export interface CustomPreset {
  name: string;
  gains: number[];
  stages: Record<string, unknown>;
}

/**
 * EQ 旁路判定（前后端与重启恢复共用同一口径）：
 * - 内置非「标准」预设恒启用；
 * - 「标准」下若 6 段增益不全为 0（例如套用了自定义预设或手拖了滑块），同样启用；
 * - 增益全 0 且选「标准」才是真旁路（比特完美判定要求 EQ 真旁路）。
 * 动态链不受 EQ 旁路影响：stages 直接发给 Rust，由后端按 `stage_active` 判定。
 */
export function isEqEnabledFor(effect: EffectKey, gains: number[]): boolean {
  return effect !== "standard" || gains.some((g) => Number(g) !== 0);
}

interface PlayerState {
  queue: Song[];
  queueSourceId: string;
  index: number;
  playing: boolean;
  position: number;
  duration: number;
  volume: number;
  muted: boolean;
  mode: PlayMode;
  effect: EffectKey;
  /** 当前套用的自定义预设名（仅用于展示与重启标记；DSP 开关由 gains/stages 决定） */
  activeCustomPreset: string | null;
  gains: number[];
  /** 当前动态链强度（localStages 持久化用；setEffect 时为预设 stages，缺省空对象） */
  stages: Record<string, unknown>;
  /** 自定义预设列表（settings.customPresets） */
  customPresets: CustomPreset[];
  lyrics: LyricLine[];
  lyricIndex: number;
  lyricPath: string;
  /** 当前歌词是否为纯文本（无时间轴）→ 歌词区静态展示 */
  lyricStatic: boolean;
  audioError: string | null;
  lyricsWindowOpen: boolean;
  /**
   * **真正在播的那首歌**的 id。队列/歌单可以随便换，这个值不动。
   *
   * 之前没有它：切歌单后 `index` 被重置成新歌单的第一首，
   * 界面（标题、封面、列表高亮）跟着变成那首，而引擎里放的根本没变 ——
   * "显示在播 A，耳朵听到 B"。
   */
  playingId: string;
  /** 在播曲目的完整对象。切到不含它的歌单后，queue 里已经没有它，
   *  只能靠这份快照继续显示歌名/封面/歌词。 */
  playingSong: Song | null;

  hydrate(settings: Record<string, unknown>): void;
  setQueue(songs: Song[], sourceId: string, preferredId?: string): void;
  /** 只准备好曲目（加载源与歌词），不自动播放 —— 用于启动恢复。
   *  resumeMs > 0 时恢复上次播放进度（仅显示 + 记录待续播位置，真正 seek 在起播时做）。 */
  prepare(songId: string, resumeMs?: number, allSongs?: Song[]): Promise<void>;
  /** 播放记忆的待续播位置（prepare 设入，playIndex 消费后清零） */
  pendingResumeMs: number;
  playIndex(i: number): Promise<void>;
  /** 从指定可见列表点播某曲（以该列表作为本次播放上下文队列，按 id 定位，避免过滤后索引错位） */
  playFromList(list: Song[], songId: string, sourceId?: string): Promise<void>;
  playSong(song: Song): Promise<void>;
  toggle(): void;
  stop(): void;
  next(auto?: boolean): void;
  prev(): void;
  seek(ms: number): Promise<void>;
  setVolume(v: number): void;
  toggleMute(): void;
  cycleMode(): void;
  setMode(mode: PlayMode): void;
  setEffect(key: EffectKey): void;
  setGains(gains: number[]): void;
  /** 设置动态链强度（音效面板滑块用；同时持久化到 settings.effectStages） */
  setStages(stages: Record<string, unknown>): void;
  /** 保存当前 6 段增益 + 动态链为自定义预设（同名覆盖） */
  saveCustomPreset(name: string): void;
  /** 套用自定义预设（增益 + 动态链） */
  applyCustomPreset(name: string): void;
  /** 重命名自定义预设 */
  renameCustomPreset(from: string, to: string): void;
  /** 删除自定义预设 */
  removeCustomPreset(name: string): void;
  /** 导入自定义预设（合并，同名覆盖） */
  importCustomPresets(list: CustomPreset[]): void;
  attachLyrics(songId: string, path: string): Promise<void>;
  /** 给指定曲目载入指定歌词文件（不调后端，仅刷新界面状态）。
   *  用于"关联歌词"——后端已经保存过了，这里只负责让界面立刻显示。 */
  reloadLyricsFor(songId: string, path: string): Promise<void>;
  reloadLyrics(song: Song): Promise<void>;
  setLyricsWindowOpen(open: boolean): void;
  current(): Song | null;
}

let loadToken = 0;
/** 歌词加载代次：后一次歌词请求（自动加载或手动关联）使旧请求的结果作废 */
let lyricsToken = 0;
/** 音量下发的 rAF 句柄：拖动时一帧只发一次 IPC */
let volumeRaf = 0;

/**
 * 播放记忆：把「当前歌 + 进度」写进设置。
 *
 * 只在 songId 非空、pos 有效时写；`lastPosition` 是 0 也要写（歌换了，从 0 开始）。
 * `immediate` 用于切歌 / 暂停 / seek / 关闭窗口 —— 这些时刻必须落盘，
 * 不能等 320ms 防抖（进程随时可能退）。
 */
function savePlaybackMemory(songId: string, posMs: number, immediate = false): void {
  if (!songId) return;
  const pos = Math.max(0, Math.round(posMs));
  const settings = useSettings.getState();
  settings.set("lastSongId", songId);
  settings.set("lastPosition", pos);
  if (immediate) {
    void settings.flush().catch(() => undefined);
  }
}

/** 播放记忆：tick 时按 3s 节流写 lastPosition，避免每 100ms 都刷设置 */
let lastMemoryWrite = 0;
/** 引擎最近一次实际起播成功的曲目 id：成就记账只认它，避免起播准备/下载期旧歌时长串给新歌 */
let committedPlaySongId = "";
function notePlaybackProgress(songId: string, posMs: number): void {
  if (!songId) return;
  const now = performance.now();
  if (now - lastMemoryWrite < 3000) return;
  lastMemoryWrite = now;
  const settings = useSettings.getState();
  settings.set("lastSongId", songId);
  settings.set("lastPosition", Math.max(0, Math.round(posMs)));
}

export const usePlayer = create<PlayerState>((set, get) => ({
  queue: [],
  queueSourceId: "",
  index: -1,
  playing: false,
  position: 0,
  duration: 0,
  volume: 72,
  muted: false,
  mode: "sequence",
  effect: "standard",
  activeCustomPreset: null,
  gains: new Array(BAND_COUNT).fill(0),
  stages: {},
  customPresets: [],
  lyrics: [],
  lyricIndex: -1,
  lyricPath: "",
  lyricStatic: false,
  audioError: null,
  lyricsWindowOpen: false,
  playingId: "",
  playingSong: null,
  pendingResumeMs: 0,

  hydrate(settings) {
    const volume = Number(settings.volume ?? 72);
    const mode = (settings.playMode as PlayMode) ?? "sequence";
    const effect = (settings.effect as EffectKey) ?? "standard";
    const rawGains = settings.eqGains as number[] | undefined;
    // 老版本存的可能是 10 段，foldGains10 会转成 6 段
    const gains =
      Array.isArray(rawGains) && rawGains.length > 0
        ? foldGains10(rawGains.map((g) => Number(g) || 0))
        : EFFECT_MAP[effect]?.gains.slice() ?? new Array(BAND_COUNT).fill(0);
    // 自定义预设（防脏数据：过滤掉缺字段的项）
    const rawPresets = Array.isArray(settings.customPresets)
      ? (settings.customPresets as CustomPreset[])
      : [];
    const customPresets: CustomPreset[] = rawPresets
      .filter((p) => p && typeof p.name === "string" && Array.isArray(p.gains))
      .map((p) => ({
        name: p.name,
        gains: foldGains10(p.gains.map((g) => Number(g) || 0)).slice(0, BAND_COUNT),
        stages: (p.stages && typeof p.stages === "object" ? p.stages : {}) as Record<string, unknown>,
      }));
    // 动态链：用户在面板上拖过的值优先，没有才用预设 stages
    const rawStages = settings.effectStages;
    const stages =
      rawStages && typeof rawStages === "object"
        ? (rawStages as Record<string, unknown>)
        : ((EFFECT_MAP[effect]?.stages ?? {}) as Record<string, unknown>);

    const activeCustomPreset =
      typeof settings.activeCustomPreset === "string" &&
      customPresets.some((p) => p.name === settings.activeCustomPreset)
        ? (settings.activeCustomPreset as string)
        : null;

    set({
      volume,
      mode,
      effect,
      activeCustomPreset,
      gains,
      stages,
      customPresets,
      lyricsWindowOpen: Boolean(settings.lyricsWindowOpen ?? false),
    });
    engine.setVolume(volume);
    // 🔴 必须同时下发给 Rust：实际播放走 native 链路，只设 Web Audio
    // 等于没设。以前漏了这句，导致界面显示的音量和真实音量不一致
    // （界面 0 但引擎 100，或反过来），拖音量条也"慢半拍"。
    void native.setVolume(volume).catch((e) => console.error("[volume] 下发失败", e));
    engine.applyEffect(effect, effect === "standard" ? gains : undefined);

    // 🔴 必须把「音效 + 增益」下发到 Rust。
    //
    // 以前只有 setEffect() 会下发，启动时走的是 hydrate()，后端 `eq.enabled`
    // 一直是构造时的 false —— 界面显示「现场氛围」，声音也确实是处理过的（
    // 那是另一条链路），但比特完美判定读到 EQ=关闭，于是误报「EQ 旁路」。
    // 这里补一次，和后端保持一致。
    void native
      .setEq(isEqEnabledFor(effect, gains), gains)
      .catch((e) => console.error("[eq] 启动同步失败", e));
    void native
      .setDynamics(stages)
      .catch((e) => console.error("[dynamics] 启动同步失败", e));
  },

  setQueue(songs, sourceId, preferredId) {
    const state = get();
    let index = -1;
    // 优先认「播放器实际在播的那首」，其次是调用方给的偏好
    const anchorId = state.playingId || (state.current()?.id ?? "");
    if (anchorId) index = songs.findIndex((s) => s.id === anchorId);
    if (index < 0 && preferredId) {
      index = songs.findIndex((s) => s.id === preferredId);
    }
    if (index < 0 && state.queueSourceId === sourceId) {
      const cur = state.current();
      if (cur) index = songs.findIndex((s) => s.id === cur.id);
    }
    // 关键：**在播的那首歌不在新歌单里时，不要自动选中第一首**。
    // 选中第一首会让界面显示"在播 X"，而引擎还在放原来那首；
    // index = -1 表示"这个歌单里没有正在播放的曲目"，列表不高亮任何一项，
    // 头部的歌名/封面/歌词继续跟真正在播的那首走。
    set({ queue: songs, queueSourceId: sourceId, index });
  },

  async prepare(songId, resumeMs = 0, allSongs) {
    let q = get().queue;
    let i = q.findIndex((s) => s.id === songId);
    // 浏览视图与播放队列解耦后：上次听的歌未必落在「上次浏览的歌单」里。
    // 若当前队列找不到，回退到全曲库作为播放上下文恢复上次曲目，保证播放记忆不丢。
    if (i < 0 && allSongs && allSongs.length > 0) {
      const ai = allSongs.findIndex((s) => s.id === songId);
      if (ai >= 0) {
        q = allSongs.slice();
        i = ai;
        set({ queue: q, queueSourceId: "__library__" });
      }
    }
    if (i < 0) return;
    const song = q[i];
    // 续播位置：仅当在歌曲时长内（留 3s 余量）才接受；否则按从头处理
    const dur = song.duration || 0;
    const resume = resumeMs > 0 && (dur <= 0 || resumeMs < dur - 3000) ? Math.round(resumeMs) : 0;
    set({
      index: i,
      position: resume,
      duration: dur,
      lyrics: [],
      lyricIndex: -1,
      pendingResumeMs: resume,
    });
    engine.setKnownDuration(song.duration || 0);
    // 注意：这里**不碰引擎**。prepare 只表示选中了这首歌，
    // 引擎的启动/装载统一由 playIndex 负责 —— 否则会在引擎未启动时
    // 投递 Load 命令而静默失败（表现为首次点播放毫无反应）。
    set({ playingSong: song });
    void get().reloadLyrics(song);
  },

  async playIndex(i) {
    const { queue } = get();
    let song = queue[i];
    if (!song) return;
    // 注：即使索引里带着旧的 missing 标记也不直接拒绝——用户可能已把文件放回原处或移到其它已导入目录，
    // 统一交给下方 try 内的 resolveSongForPlay 按磁盘实况判定（能 relink 就直接播，找不到才标灰提醒）。

    // 消费「播放记忆」的待续播位置：只在恢复后第一次起播（同一首歌）时生效。
    // 用户主动点另一首歌不会带这个值（prepare 时只对 lastSongId 设过）。
    let resumeMs =
      get().pendingResumeMs > 0 && get().playingSong?.id === song.id
        ? get().pendingResumeMs
        : 0;
    if (resumeMs > 0) set({ pendingResumeMs: 0 });

    const token = ++loadToken;

    // 切歌窗口内屏蔽「上一首末尾残留 pos」写进进度条：
    // 切歌命令是异步投递的，load 生效前 nativePosition 可能仍返回旧曲末尾，
    // 不挡就会被写进 store → 进度条满格、歌词回到开头（实测截图）。
    suppressTailUntil = performance.now() + 1500;
    // 预取新歌封面：让封面 IPC 与切歌重建并行，别等首帧渲染后才去拉 →
    // 否则画面会「先无图（渐变兜底）→ 再出图」闪两次。
    prefetchLocalCover(song.filepath, {
      name: song.title,
      artist: song.artist,
      album: song.album,
    });
    // 同窗口内屏蔽「后端重建期瞬时 playing=false」写回 store，
    // 否则「正在播放」药丸在切歌瞬间先闪成「已暂停」再闪回「正在播放」。
    switchWindowUntil = performance.now() + 2500;

    set({
      index: i,
      playingId: song.id,
      playingSong: song,
      position: 0,
      duration: song.duration || 0,
      lyricIndex: -1,
      lyrics: [],
      lyricPath: "",
      lyricStatic: false,
      audioError: null,
      playing: true,
    });
    engine.setKnownDuration(song.duration || 0);
    // 播放次数与播放记忆只在真正起播成功后记账（移到下方 playFile 成功之后），
    // 避免探测/打开失败白记一次播放并清掉上一首的续播进度。

    // 续播（播放记忆）：是「恢复上次位置」，不是用户切歌 → 解除残留屏蔽
    if (resumeMs > 0) suppressTailUntil = 0;

    try {
      // 本地歌起播实时预检（2026-12-30）：
      // 软件开着时外部移动/删除文件，内存索引可能还是旧状态。起播前先核实磁盘实况：
      // - 原路径在 / 已恢复到原路径 → 正常播（顺带清旧 missing 标灰）；
      // - 移到了其它已导入文件夹 → 后端自动 relink 保原 id，这里换用新路径直接播；
      // - 确实缺失 → 引擎硬暂停静音 + 列表同步置灰 + 明确提醒，绝不投递给引擎空转播出杂音。
      if (!song.online && typeof api.resolveSongForPlay === "function") {
        const r = await api.resolveSongForPlay(song.id).catch((e) => {
          void native.log(`resolveSongForPlay 调用失败: ${e}`);
          return null;
        });
        if (token !== loadToken) return;
        if (r) {
          if (r.status === "missing" || (r.song?.missing && !r.song?.online)) {
            await native.pause().catch(() => {});
            if (token !== loadToken) return;
            switchWindowUntil = 0;
            suppressTailUntil = 0;
            const { useApp } = await import("./app");
            if (token !== loadToken) return;
            useApp.getState().applySnapshot(r.snapshot);
            usePlayer.setState({
              playing: false,
              position: 0,
              audioError: null,
            });
            void native.log(`playIndex 拦截缺失文件（已标灰并硬暂停）: ${song.filepath}`);
            toast.error(`「${song.title}」音频文件缺失，已在列表标灰（可右键重新定位，或点底部「刷新曲库」自动查找）`);
            return;
          }
          if (r.status === "relocated" && r.song && r.song.filepath) {
            song = r.song;
            resumeMs = 0;
            const { useApp } = await import("./app");
            useApp.getState().applySnapshot(r.snapshot);
            if (token !== loadToken) return;
            const q = get().queue.slice();
            let targetIdx = q.findIndex((s) => s.id === song.id);
            if (targetIdx < 0 && i >= 0 && i < q.length) {
              q[i] = song;
              targetIdx = i;
            } else if (targetIdx >= 0) {
              q[targetIdx] = song;
            }
            set({
              queue: q,
              index: targetIdx >= 0 ? targetIdx : i,
              playingId: song.id,
              playingSong: song,
              duration: song.duration || 0,
              position: 0,
              pendingResumeMs: 0,
            });
            suppressTailUntil = performance.now() + 1500;
            switchWindowUntil = performance.now() + 2500;
            toast.info(`已自动定位到「${song.title}」的新位置并播放`);
          } else if (r.song && song.missing !== r.song.missing) {
            const { useApp } = await import("./app");
            useApp.getState().applySnapshot(r.snapshot);
            if (token !== loadToken) return;
            song = r.song;
            set({ playingSong: song });
          }
        }
      }

      // 在线歌缓存自愈（2026-12-30）：在线索引与本地扫描解耦后长期保留，
      // 万一某条在线歌的缓存文件被外部清理，起播前通过 onlineAdd 幂等确保缓存就绪。
      // 缓存已在时后端只做一次 is_file 检查直接返回 already（不联网）；
      // 若触发重新下载，后端复用原 song.id 原位更新索引，歌单引用不断。
      if (song.online?.sourceId && song.online?.trackId) {
        const onlineStartAt = performance.now();
        const r = await api
          .onlineAdd({
            sourceId: song.online.sourceId,
            trackId: song.online.trackId,
            title: song.title,
            artist: song.artist,
            album: song.album,
            durationSecs: Math.max(0, Math.round((song.duration || 0) / 1000)),
          })
          .catch(() => null);
        if (token !== loadToken) return;
        // 重新下载缓存若耗时较久，旧曲可能仍在引擎里继续播放：重置切歌/残留窗口，
        // 并靠 committedPlaySongId 保证这段时间的听歌时长仍记给引擎实际播放的旧曲。
        if (performance.now() - onlineStartAt > 250) {
          switchWindowUntil = performance.now() + 2500;
          if (resumeMs <= 0) suppressTailUntil = performance.now() + 1500;
        }
        if (r?.song?.filepath && (r.kind === "already" || r.kind === "added" || r.kind === "exists_local")) {
          const nextSong = r.song;
          const prevId = song.id;
          song = nextSong;
          const q = get().queue.slice();
          if (nextSong.id !== prevId) {
            // exists_local：后端复用了已有的本地歌曲目，切换播放上下文位置到本地歌，避免 id 错位
            const existingIdx = q.findIndex((s) => s.id === nextSong.id);
            if (existingIdx >= 0) {
              i = existingIdx;
              set({ index: i, queue: q, playingId: song.id, playingSong: song, duration: song.duration || 0 });
            } else {
              q[i] = song;
              set({ queue: q, index: i, playingId: song.id, playingSong: song, duration: song.duration || 0 });
            }
            // 换了不同的文件，不再沿用在旧缓存上记的半截续播位置
            if (resumeMs > 0) {
              resumeMs = 0;
              set({ pendingResumeMs: 0, position: 0 });
            }
          } else {
            q[i] = song;
            set({ queue: q, playingSong: song });
          }
          prefetchLocalCover(song.filepath, {
            name: song.title,
            artist: song.artist,
            album: song.album,
          });
        }
      }
      const settings = useSettings.getState().values;
      const matchRate = Boolean(settings.matchSourceRate);
      // 开了"跟随"才去查采样率：这决定要不要为这首歌重开设备。
      // 不查的话 sourceRate 恒为 undefined，pick_output_rate 永远返回 48k，
      // "跟随采样率"这个开关就成了摆设。
      let sourceRate: number | undefined;
      if (matchRate) {
        sourceRate =
          (await native.probeRate(song.filepath).catch(() => null)) ?? undefined;
        if (token !== loadToken) return;
      }
      const opts = {
        device: (settings.outputDevice as string) || null,
        matchSourceRate: matchRate,
        sourceRate,
        // 每次 start 都带上开关状态，避免后端内存标志被重置后失效
        exclusive: Boolean(settings.exclusiveOutput),
        // 切歌：重建后不要恢复上一首的末尾位置（真凶：新歌唱一两句就被切）
        resume: false,
      };
      // 顺序很关键：**先 start（按这首歌的采样率开流），再装载**。
      //
      // 后端 `native_play_file` 装载前会读这首歌的真实采样率；若独占已生效
      // 且与当前输出不一致，它会先把独占流重建到新采样率，再装载。
      //
      // 所以这里只需要两步：
      //   1. start —— 冷启动时建立输出流（采样率未知时用 48k 兜底）
      //   2. playFile —— 内部按真实采样率决定是否重建 + 装载起播
      const st = await native.start(opts);
      if (token !== loadToken) return;
      if (!st.running) {
        // 引擎报告没起来：再试一次（常见于上一次 stop_all 之后）
        const st2 = await native.start(opts);
        if (token !== loadToken) return;
        if (!st2.running) {
          throw new Error("音频引擎启动后仍未就绪");
        }
      }
      await native.playFile(song.filepath);
      if (token !== loadToken) return;
      // 起播成功：切歌过渡窗口留 400ms 余量再结束 —— LoadAndPlay 是异步入队，
      // 解码线程处理完前 native_position 可能还返回旧曲残留值，过早恢复绘制会闪一下。
      switchWindowUntil = performance.now() + 400;
      committedPlaySongId = song.id;
      noteSongStart(song.id, song.title, song.artist);
      lastMemoryWrite = performance.now();
      savePlaybackMemory(song.id, resumeMs, true);
      // 续播：playFile 装载并起播后，再 seek 到上次位置（放在起播后，
      // 避免被播放器内部控制重置；native.seek 会同步写 lastKnownPosition，
      // 后续引擎重建也能恢复到这个位置）。
      if (resumeMs > 0 && token === loadToken) {
        void native
          .seek(resumeMs)
          .catch((e) => console.warn("[resume] 续播 seek 失败", e));
        void native.log(`播放记忆：续播到 ${resumeMs}ms`);
      }
    } catch (e) {
      // 已被更新的切歌/暂停覆盖：旧曲失败绝不能污染新曲状态。
      if (token !== loadToken) return;
      // 切歌失败：窗口关闭，下面会显式置 playing=false（这是真实状态）
      switchWindowUntil = 0;
      // 失败必须把 playing 复原，否则界面显示"在播"但引擎没跑，
      // 进度条不动、拖动也没反应（因为分母或状态都不对）。
      // 🔴 引擎重建中的软失败（"请再点一次播放"）不弹 audioError 红条 ——
      //    那是瞬时状态，不是用户操作错误，复原 playing 让用户再点一次即可。
      const msg = String(e);
      const softRetry = msg.includes("请再点一次播放");
      usePlayer.setState({
        audioError: softRetry ? null : `无法打开音频：${e}`,
        playing: false,
      });
      // 🔴 失败必须显式把引擎输出硬暂停：不能只改前端 playing=false 而放任声卡继续输出（防残留缓冲杂音）
      void native.pause().catch(() => {});
      // 极端竞态：预检通过后到引擎投递前文件又被外部移走 → 再核一次并同步标灰列表
      if ((msg.includes("不存在") || msg.includes("已被移动")) && typeof api.resolveSongForPlay === "function") {
        void api
          .resolveSongForPlay(song.id)
          .then((rr) => {
            void import("./app").then(({ useApp }) => useApp.getState().applySnapshot(rr.snapshot));
          })
          .catch(() => {});
      }
      void native.log(`playIndex 失败: ${e}`);
      return;
    }
    if (token !== loadToken) return;

    // 库里存的 duration 可能是 0（导入时没探测到）。补一次真实时长，
    // 否则进度条的分母是 0 —— 拖了就「弹回原位」。
    if (!song.duration) {
      const real = await native.durationOf(song.filepath).catch(() => null);
      if (real && real > 0 && token === loadToken) {
        usePlayer.setState({ duration: real });
      }
    }
    // 在线歌：再次播放时补拉缺失的封面/歌词（只对在线歌；本地歌直接 reloadLyrics）
    if (song.online) {
      void (async () => {
        try {
          const r = await api.onlineRepair(song.id);
          if (token !== loadToken) return;
          if (r?.cover) {
            const { invalidateLocalCover } = await import("@/lib/cover");
            invalidateLocalCover(song.filepath);
          }
          if (r?.lyric) await get().reloadLyrics(song);
          else if (!song.lrcPath) void get().reloadLyrics(song);
        } catch {
          void get().reloadLyrics(song);
        }
      })();
    } else {
      void get().reloadLyrics(song);
    }
  },

  async playFromList(list, songId, sourceId) {
    const idx = list.findIndex((s) => s.id === songId);
    if (idx < 0) return;
    // 🔴 禁止在此按前端缓存的 missing 标记直接拦截返回！文件可能已被用户放回原处或移到其它目录，
    //    必须放行到 playIndex → resolveSongForPlay 按磁盘实况判定（能播直接播 / 自动 relink / 真缺失才标灰）。
    set({ queue: list.slice(), queueSourceId: sourceId ?? get().queueSourceId });
    return get().playIndex(idx);
  },

  async playSong(song) {
    // 同上：不在此按 song.missing 提前拦截，统一走 playIndex 的实时磁盘核查。
    const idx = get().queue.findIndex((s) => s.id === song.id);
    if (idx >= 0) return get().playIndex(idx);
    set({ queue: [...get().queue, song] });
    return get().playIndex(get().queue.length - 1);
  },

  toggle() {
    const { playing, index, queue, playingId, playingSong } = get();
    if (queue.length === 0) {
      // 播放队列已空但引擎里还有已装载的暂停曲目时，点播放恢复它；
      // 若 playingSong 与引擎实际装载路径不一致或带缺失标记，必须走 playSong 重新核查装载，绝不盲恢复旧曲。
      if (!playing && playingSong && native.isRunning()) {
        if (!canResumeEngineFor(playingSong)) {
          void get().playSong(playingSong);
          return;
        }
        void native.play().then(() => set({ playing: true })).catch(() => set({ playing: false }));
      }
      return;
    }
    if (index < 0) {
      const remembered = playingId ? queue.findIndex((s) => s.id === playingId) : -1;
      if (remembered >= 0) {
        void get().playIndex(remembered);
        return;
      }
      // 在播歌不在当前浏览队列中且引擎流仍在（暂停中）：核对引擎装载路径一致才恢复它，绝不突然改播队列第 1 首
      if (!playing && playingSong && native.isRunning()) {
        if (!canResumeEngineFor(playingSong)) {
          void get().playSong(playingSong);
          return;
        }
        void native.play().then(() => set({ playing: true })).catch(() => set({ playing: false }));
        return;
      }
      const firstPlayable = findNextPlayableIndex(queue, -1, 1, true);
      if (firstPlayable >= 0) void get().playIndex(firstPlayable);
      else toast.info("当前列表中的本地文件暂不可用");
      return;
    }
    if (playing) {
      notePause();
      void native.pause().catch((e) => console.warn("[player] 暂停失败", e));
      // 暂停是高频退出点：把当前进度立即落盘
      savePlaybackMemory(get().playingId || get().current()?.id || "", get().position, true);
      set({ playing: false });
      return;
    }
    // 引擎未运行，或引擎里实际装载的文件不是当前选中的这首歌（例如上次缺失拦截只暂停了旧歌），
    // 都必须走 playIndex 完整装载目标曲目（含 resolveSongForPlay 磁盘核查与自动 relink）。
    if (!native.isRunning() || !canResumeEngineFor(queue[index])) {
      void get().playIndex(index);
      return;
    }
    void native.play().catch((e) => {
      console.warn("[player] 恢复播放失败", e);
      set({ playing: false });
    });
    set({ playing: true });
  },

  stop() {
    // 曲目被移除 / 显式停止：在播快照与 id 一起清掉，否则 current() 会继续返回它
    notePause();
    set({ playingId: "", playingSong: null });
    void native.pause();
    set({
      playing: false,
      position: 0,
      index: -1,
      lyrics: [],
      lyricIndex: -1,
      lyricPath: "",
    });
  },

  next(auto = false) {
    const { queue, index, mode } = get();
    if (queue.length === 0) return;

    if (auto && mode === "repeat_one") {
      void native.seek(0).catch((e) => console.warn("[player] 单曲循环 seek 失败", e));
      void native.play().catch((e) => console.warn("[player] 单曲循环 play 失败", e));
      set({ position: 0, lyricIndex: 0, playing: true });
      return;
    }
    const playable = (s: Song) => !(s.missing && !s.online);
    if (mode === "shuffle") {
      const playableIdx: number[] = [];
      queue.forEach((s, i) => { if (playable(s)) playableIdx.push(i); });
      if (playableIdx.length === 0) {
        void native.pause().catch(() => {});
        set({ playing: false });
        return;
      }
      const others = playableIdx.filter((i) => i !== index);
      const pool = others.length > 0 ? others : playableIdx;
      const pick = pool[Math.floor(Math.random() * pool.length)];
      void get().playIndex(pick);
      return;
    }
    // 「下一首」方向：正序 = 下标 +1；列表倒序（listDesc）= 下标 -1（列表里下一行）。
    // 自动跳过 missing 软标记的本地曲目；index=-1 或到边界时按 repeatAll 回绕或停在末尾。
    const dir: 1 | -1 = useSettings.getState().get<boolean>("listDesc", false) ? -1 : 1;
    const nextIdx = findNextPlayableIndex(queue, index, dir, mode === "repeat_all");
    if (nextIdx >= 0) {
      void get().playIndex(nextIdx);
      return;
    }
    void native.pause().catch((e) => console.warn("[player] 列表末尾暂停失败", e));
    // 顺序播完停在当前位置（保留当前曲目高亮与歌词，仅回到 0 位置并停止）
    set({ playing: false, position: 0 });
    savePlaybackMemory(get().playingId, 0, true);
  },

  /**
   * 上一首：直接跳，方向随列表正/倒序：正序 = 下标 -1，倒序 = 下标 +1，跳过缺失曲目。
   */
  prev() {
    const { queue, index, mode } = get();
    if (queue.length === 0) return;
    const dir: 1 | -1 = useSettings.getState().get<boolean>("listDesc", false) ? -1 : 1;
    const prevDir: 1 | -1 = dir === 1 ? -1 : 1;
    const i = findNextPlayableIndex(queue, index, prevDir, mode === "repeat_all" || mode === "shuffle");
    if (i >= 0) {
      void get().playIndex(i);
    }
  },

  seek(ms) {
    // 用户主动拖动 = 他的位置优先，立刻解除切歌窗口的残留屏蔽
    suppressTailUntil = 0;
    // 位置与播放记忆必须同步先写（原先写在 return 后面，永远不会执行）：
    // 进度条立即跳到目标位置，重启也能记住用户这次拖到的位置。
    set({ position: ms, lyricIndex: -1 });
    savePlaybackMemory(get().playingId || get().current()?.id || "", ms, true);
    // 必须把 invoke 的失败暴露出来：以前是 void，错误被吞进虚空，
    // 表现成"拖了没反应"却看不到任何线索。
    return native.seek(ms).then(
      () => void native.log(`store.seek 完成 ${ms}ms`),
      (e) => void native.log(`store.seek 失败 ${ms}ms: ${e}`)
    );
  },

  setVolume(v) {
    const volume = Math.max(0, Math.min(100, Math.round(v)));
    // 界面立刻跟手（本地 state 先更新）
    set({ volume, muted: false });
    useSettings.getState().set("volume", volume);
    // 引擎侧合并发送：拖动一次会产生几十个 input 事件，
    // 每个都发 IPC 虽然已无锁，但仍会堆积。（一帧内只发最后一次）
    if (volumeRaf) cancelAnimationFrame(volumeRaf);
    volumeRaf = requestAnimationFrame(() => {
      volumeRaf = 0;
      const cur = get().volume;
      void native.setVolume(get().muted ? 0 : cur).catch((e) =>
        console.error("[volume] 下发失败", e)
      );
    });
  },

  toggleMute() {
    const muted = !get().muted;
    // 原生路径没有单独静音开关，用音量 0 表示。
    // 静音要立即生效，不走 rAF 合并（延迟一帧没必要）。
    void native.setVolume(muted ? 0 : get().volume).catch((e) =>
      console.error("[volume] 静音下发失败", e)
    );
    set({ muted });
  },

  cycleMode() {
    const order: PlayMode[] = ["sequence", "repeat_all", "repeat_one", "shuffle"];
    const i = order.indexOf(get().mode);
    get().setMode(order[(i + 1) % order.length]);
  },

  setMode(mode) {
    set({ mode });
    useSettings.getState().set("playMode", mode);
  },

  setEffect(key) {
    const spec = EFFECT_MAP[key] ?? EFFECT_MAP.standard;
    const stages = key === "standard" ? {} : ((spec.stages ?? {}) as Record<string, unknown>);
    // 「标准」= 完全旁路（不是增益全 0），这是比特完美判定的第 ④ 条
    void native.setEq(isEqEnabledFor(key, spec.gains), spec.gains).catch((e) => console.warn("[eq] 下发失败", e));
    void native.setDynamics(stages).catch((e) => console.warn("[dynamics] 下发失败", e));
    set({ effect: key, activeCustomPreset: null, gains: spec.gains.slice(), stages });
    const s = useSettings.getState();
    s.set("effect", key);
    s.set("activeCustomPreset", null);
    s.set("eqGains", spec.gains.slice());
    s.set("effectStages", stages);
  },

  setGains(gains) {
    const effect = get().effect;
    const enabled = isEqEnabledFor(effect, gains);
    void native.setEq(enabled, gains).catch((e) => console.warn("[eq] 下发失败", e));
    // 手拖滑块视为脱离当前自定义预设（但仍沿用其动态链 stages）
    const clearPreset = get().activeCustomPreset !== null;
    set({ gains: gains.slice(), activeCustomPreset: null });
    const s = useSettings.getState();
    s.set("eqGains", gains.slice());
    if (clearPreset) s.set("activeCustomPreset", null);
  },

  setStages(stages) {
    const next = { ...stages };
    void native.setDynamics(next).catch((e) => console.warn("[dynamics] 下发失败", e));
    set({ stages: next });
    useSettings.getState().set("effectStages", next);
  },

  saveCustomPreset(name) {
    const trimmed = name.trim();
    if (!trimmed) return;
    const { gains, stages, customPresets } = get();
    const entry: CustomPreset = { name: trimmed, gains: gains.slice(), stages: { ...stages } };
    const rest = customPresets.filter((p) => p.name !== trimmed);
    const next = [...rest, entry];
    set({ customPresets: next });
    useSettings.getState().set("customPresets", next);
    toast.success(`已保存预设「${trimmed}」`);
  },

  applyCustomPreset(name) {
    const p = get().customPresets.find((x) => x.name === name);
    if (!p) return;
    const gains = foldGains10(p.gains.map((g) => Number(g) || 0)).slice(0, BAND_COUNT);
    // 自定义预设以 6 段增益为主：有非零增益就启用 EQ；动态链独立下发，不受 effect 标签影响。
    const enabled = isEqEnabledFor("standard", gains);
    void native.setEq(enabled, gains).catch((e) => console.warn("[eq] 自定义预设下发失败", e));
    void native.setDynamics(p.stages).catch((e) => console.warn("[dynamics] 自定义预设下发失败", e));
    set({ effect: "standard", activeCustomPreset: name, gains: gains.slice(), stages: { ...p.stages } });
    const s = useSettings.getState();
    s.set("effect", "standard");
    s.set("activeCustomPreset", name);
    s.set("eqGains", gains.slice());
    s.set("effectStages", p.stages);
    toast.info(`已套用预设「${name}」`);
  },

  renameCustomPreset(from, to) {
    const trimmed = to.trim();
    if (!trimmed || trimmed === from) return;
    const list = get().customPresets;
    if (list.some((p) => p.name === trimmed)) {
      toast.error(`已存在同名预设「${trimmed}」`);
      return;
    }
    const next = list.map((p) => (p.name === from ? { ...p, name: trimmed } : p));
    set({ customPresets: next });
    const s = useSettings.getState();
    s.set("customPresets", next);
    if (get().activeCustomPreset === from) {
      set({ activeCustomPreset: trimmed });
      s.set("activeCustomPreset", trimmed);
    }
  },

  removeCustomPreset(name) {
    const next = get().customPresets.filter((p) => p.name !== name);
    set({ customPresets: next });
    const s = useSettings.getState();
    s.set("customPresets", next);
    if (get().activeCustomPreset === name) {
      // 删除当前在用的自定义预设：回到「标准」并关闭 EQ/动态链，避免无声残留却显示标准
      set({ effect: "standard", activeCustomPreset: null, gains: EFFECT_MAP.standard.gains.slice(), stages: {} });
      s.set("activeCustomPreset", null);
      s.set("eqGains", EFFECT_MAP.standard.gains.slice());
      s.set("effectStages", {});
      void native.setEq(false, EFFECT_MAP.standard.gains).catch(() => undefined);
      void native.setDynamics({}).catch(() => undefined);
    }
  },

  importCustomPresets(list) {
    const incoming = (Array.isArray(list) ? list : [])
      .filter((p) => p && typeof p.name === "string" && Array.isArray(p.gains))
      .map((p) => ({
        name: p.name.trim(),
        gains: foldGains10(p.gains.map((g) => Number(g) || 0)).slice(0, BAND_COUNT),
        stages: (p.stages && typeof p.stages === "object" ? p.stages : {}) as Record<string, unknown>,
      }))
      .filter((p) => p.name);
    if (!incoming.length) {
      toast.error("导入失败：没有可识别的预设");
      return;
    }
    const map = new Map(get().customPresets.map((p) => [p.name, p]));
    for (const p of incoming) map.set(p.name, p);
    const next = [...map.values()];
    set({ customPresets: next });
    useSettings.getState().set("customPresets", next);
    toast.success(`已导入 ${incoming.length} 个预设`);
  },

  async attachLyrics(songId, path) {
    // 保存到后端
    await api.attachLyric(songId, path);
    // 刷新界面
    await get().reloadLyricsFor(songId, path);
  },

  /**
   * 给指定曲目载入指定歌词文件，只更新界面状态。
   *
   * 🔴 关键：**不依赖 `current()`**。
   *    原来的实现是 `const song = get().current()` 然后判断 `song.id === songId`。
   *    但 `current()` 的优先级是 `playingId` → `playingSong`，
   *    如果队列刚被 `setQueue` 换过、或这首不在当前歌单里，拿到的可能是
   *    另一个对象/返回 null，于是**静默跳过**，界面停在旧歌词上 ——
   *    正是用户看到的"关联了但不生效"。
   *
   *    现在按 id 在 queue 里查；查不到才回退 current()。
   */
  async reloadLyricsFor(songId, path) {
    const token = ++lyricsToken;
    // 清缓存：用户可能换了一个同名文件，缓存会读到旧内容
    lyricCache.delete(path);

    const st = get();
    const song =
      st.queue.find((s) => s.id === songId) ??
      (st.playingSong?.id === songId ? st.playingSong : null) ??
      (st.current()?.id === songId ? st.current() : null);

    if (!song) {
      if (import.meta.env.DEV) console.warn("[lyrics] 找不到曲目", songId);
      return;
    }

    // 只有"这首就是当前显示的那首"才刷新界面，
    // 否则会把正在播的另一首歌的歌词顶掉。await 后仍需复查。
    const stillShowing = () =>
      (get().current()?.id ?? "") === songId || (!get().current() && get().playingId === songId);
    if (!stillShowing()) return;

    // 直接走读取，不做 `if (!path) findLyric` 的兜底 —— 路径是确定给的
    if (!path) {
      if (token === lyricsToken && stillShowing()) {
        set({ lyrics: [], lyricIndex: -1, lyricPath: "", lyricStatic: false });
      }
      return;
    }
    try {
      const parsed = await api.readLyrics(path);
      lyricCache.set(path, { lines: parsed.lines, staticText: Boolean(parsed.staticText) });
      if (token !== lyricsToken || !stillShowing()) return;
      set({ lyrics: parsed.lines, lyricIndex: -1, lyricPath: path, lyricStatic: Boolean(parsed.staticText) });
    } catch (e) {
      if (token !== lyricsToken || !stillShowing()) return;
      if (import.meta.env.DEV) console.error("[lyrics] 读取失败", path, e);
      set({ lyrics: [], lyricIndex: -1, lyricPath: "", lyricStatic: false });
    }
  },

  async reloadLyrics(song) {
    const token = ++lyricsToken;
    const isFresh = () => token === lyricsToken && get().current()?.id === song.id;

    // 自定义音源 local 源 · lyric 动作（优先于本地 .lrc；未启用/未声明/失败静默回落）
    try {
      const fromSrc = await api.sourcesLocalLyric(song.title || "", song.artist || "", song.album || "", song.filepath).catch(() => null);
      if (token !== lyricsToken) return;
      if (fromSrc && fromSrc.lines.length > 0) {
        if (!isFresh()) return;
        set({ lyrics: fromSrc.lines, lyricIndex: -1, lyricPath: `lx:${song.filepath}`, lyricStatic: false });
        return;
      }
    } catch {
      // 日志在 Rust 侧已记；这里不打扰用户
    }
    let path = song.lrcPath;
    if (!path) {
      path = (await api.findLyric(song.filepath).catch(() => null)) ?? "";
    }
    if (token !== lyricsToken || !isFresh()) return;
    if (!path) {
      set({ lyrics: [], lyricIndex: -1, lyricPath: "", lyricStatic: false });
      return;
    }
    const cached = lyricCache.get(path);
    if (cached) {
      set({ lyrics: cached.lines, lyricIndex: -1, lyricPath: path, lyricStatic: cached.staticText });
      return;
    }
    try {
      const parsed = await api.readLyrics(path);
      lyricCache.set(path, { lines: parsed.lines, staticText: Boolean(parsed.staticText) });
      if (!isFresh()) return;
      set({ lyrics: parsed.lines, lyricIndex: -1, lyricPath: path, lyricStatic: Boolean(parsed.staticText) });
    } catch {
      if (!isFresh()) return;
      set({ lyrics: [], lyricIndex: -1, lyricPath: "", lyricStatic: false });
    }
  },

  setLyricsWindowOpen(open) {
    if (get().lyricsWindowOpen === open) return;
    set({ lyricsWindowOpen: open });
    useSettings.getState().set("lyricsWindowOpen", open);
  },

  current() {
    const { queue, index, playingId, playingSong } = get();
    // 在播曲目优先：队列里能查到就用队列里的（元数据更新过），
    // 查不到（切到了不含它的歌单）就用装载时留的快照。
    if (playingId) {
      const hit = queue.find((s) => s.id === playingId);
      if (hit) return hit;
      if (playingSong && playingSong.id === playingId) return playingSong;
      // 两样都没有就只能靠 index 兜底
    }
    return index >= 0 && index < queue.length ? queue[index] : null;
  },
}));

// ---------------------------------------------------------------- 引擎事件

let lastUiTick = 0;
let lastStateSync = 0;
let endedPending = false;
// 切歌后短暂屏蔽「上一首末尾残留 pos」写进进度条。
// 用纯时间戳，不用「等看到 pos≤250 才解锁」的闸门 —— 那个会被自己挡死。
let suppressTailUntil = 0;

/**
 * 切歌过渡窗口：从 playIndex 发出（set playing=true）到 playFile 成功之间，
 * 后端解码线程处于「尚未装载 / 正在重建」的中间态 —— 此时轮询读到的
 * `playing=false` 是 **重建瞬间的瞬时值**，不是用户意图。
 *
 * 若不屏蔽，@200ms 节流一到就会把 store 的 playing 写成 false：
 * 「正在播放」药丸先闪成「已暂停」，等 LoadAndPlay 落地再闪回「正在播放」——
 * 用户实测（12-26）看到的就是切歌时按钮先变停止再变正在播放。
 *
 * 用时间戳兜底（最长 2.5s）：切歌失败走 catch 分支会显式清零并设 playing=false。
 *
 * 同时供 ProgressBar 读取：它在 onTick 里**直接写 DOM**（不走 store），
 * 窗口内若不跳过，会把旧曲末尾的 `pos/dur` 中间态画成「进度条跳结尾」。
 */
let switchWindowUntil = 0;

/** 是否在切歌过渡窗口内（供 ProgressBar 等绕开 store 直接画 DOM 的订阅方判断） */
export function isInSwitchWindow(): boolean {
  return performance.now() < switchWindowUntil;
}

// 原生引擎每 100ms 上报一次真实位置。这里只做「把状态写进 store」，
// 不再有 Web Audio 那套 bypassGraph 兜底 —— 出声路径在 Rust 里。
native.onTick((pos, dur, playing, ended) => {
  const state = usePlayer.getState();
  const now = performance.now();

  // ---- 听歌成就：真实播放时长累计（A 方案）----
  // 只认真实播放：引擎在播、且不在切歌/拖进度条的屏蔽窗口里；
  // 暂停/切歌/拖动期间调 notePause 重置采样时钟，不把停顿算进时长。
  const achievePlaying =
    playing && !ended && !(now < suppressTailUntil && dur > 0 && pos >= dur - 80);
  if (achievePlaying) noteTick(true, committedPlaySongId || state.playingId || state.current()?.id || "", pos, dur);
  else notePause();

  // 播放记忆：播放中节流保存进度（切歌/暂停/seek/退出时另有立即写盘）
  if (achievePlaying && dur > 0 && pos > 0) {
    notePlaybackProgress(state.playingId || state.current()?.id || "", pos);
  }

  // 播放状态以引擎为准，节流 200ms 避免每帧 setState。
  // **但播完那一刻例外**：引擎到 EOF 会瞬时置 playing=false，
  // 若照抄就会把"单曲循环刚要重新起播"的状态覆盖回暂停，
  // 于是循环永远起不来。ended 由后端消费式给出，优先于 playing。
  if (state.playing !== playing && now - lastStateSync > 200 && !ended) {
    // 切歌过渡窗口内，后端可能尚未 LoadAndPlay（playing 瞬时为 false），
    // 此时不能把中间态写回 store —— 否则药丸会先闪成「已暂停」再闪回。
    // 只屏蔽「把在播写成暂停」这一种抖动；窗口结束后恢复正常同步。
    const inSwitchWindow = now < switchWindowUntil && state.playing && !playing;
    if (!inSwitchWindow) {
      lastStateSync = now;
      usePlayer.setState({ playing });
    }
  }

  // 播到结尾 → 自动切歌。唯一权威判据是后端的 `ended`
  // （解码 EOF **且** ring 已播空）。
  //
  // 🔴 不再用「pos >= dur-80」位置兜底：后端位置现在是读时现算（G1），
  // 尾音播完才报 ended（G2）。旧的位置兜底会在切歌窗口被上一首的末尾
  // 位置误触发，表现就是「新歌唱一两句就跳走」。
  if (ended && !endedPending) {
    endedPending = true;
    void native.log(
      `[ended] 切歌 idx=${usePlayer.getState().index} pos=${pos} dur=${dur}`
    );
    window.setTimeout(() => {
      endedPending = false;
      handleEnded();
    }, 120);
  }

  if (now - lastUiTick < 90) return;
  lastUiTick = now;

  // 切歌过渡窗口内不写 position/duration/lyricIndex：
  // 此时 native_position 的 pos/dur 是旧曲残留或重建中间态（旧曲末尾 + 新曲时长等），
  // 写进 store 会让进度条先跳结尾、等 LoadAndPlay 落地再跳回起点。
  // playIndex 已经把 position 置 0、duration 置新歌时长，窗口结束后再按真实值更新。
  if (now < switchWindowUntil) return;

  // 切歌后 1.5s 内，若 pos 贴着 dur（上一首末尾残留），不要写进进度条。
  // 纯时间屏蔽，不依赖任何「等看到 0」的状态机 —— 那个会自我锁死。
  if (now < suppressTailUntil && dur > 0 && pos >= dur - 80) {
    return;
  }

  let lyricIndex = state.lyricIndex;
  const lyrics = state.lyrics;
  if (lyrics.length) {
    let lo = 0;
    let hi = lyrics.length - 1;
    let found = -1;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      if (lyrics[mid].timeMs <= pos + 40) {
        found = mid;
        lo = mid + 1;
      } else {
        hi = mid - 1;
      }
    }
    lyricIndex = found;
  }
  if (
    Math.abs(pos - state.position) > 60 ||
    lyricIndex !== state.lyricIndex ||
    (dur > 0 && Math.abs(dur - state.duration) > 200)
  ) {
    usePlayer.setState({
      position: pos,
      duration: dur > 0 ? dur : state.duration,
      lyricIndex,
    });
  }
});

/** 沿方向 dir 寻找下一个非 missing 的曲目下标（纯函数便于测试）：
 *  - `index < 0`（在播项不在当前队列中）时：正序从队首找、倒序从队尾找；
 *  - 越界时 `repeatAll=true` 回绕一圈，`false` 返回 -1（表示到末尾）；最多扫描一圈绝不死循环。 */
export function findNextPlayableIndex(
  queue: Song[],
  index: number,
  dir: 1 | -1,
  repeatAll: boolean
): number {
  const len = queue.length;
  if (len === 0) return -1;
  const ok = (i: number) => Boolean(queue[i]) && !(queue[i].missing && !queue[i].online);
  if (index < 0 || index >= len) {
    for (let step = 0; step < len; step++) {
      const idx = dir === 1 ? step : len - 1 - step;
      if (ok(idx)) return idx;
    }
    return -1;
  }
  for (let step = 1; step <= len; step++) {
    let idx = index + dir * step;
    if (idx < 0 || idx >= len) {
      if (!repeatAll) return -1;
      idx = ((idx % len) + len) % len;
    }
    if (ok(idx)) return idx;
  }
  return -1;
}

/**
 * 判断「恢复引擎播放（native.play / Resume）」是否安全地对应目标曲目 song。
 * 🔴 防止「列表显示在播 B、声音却在播引擎里残留的 A」：
 *    只有当引擎正在运行、当前歌未被标缺失、且引擎已装载路径与 song.filepath 一致时，才能直接 Resume；
 *    否则必须走 playIndex 完整重新核查并装载目标文件。
 */
function canResumeEngineFor(song: Song | null | undefined): boolean {
  if (!song || !native.isRunning()) return false;
  if (song.missing && !song.online) return false;
  const loaded = native.getLoadedPath ? native.getLoadedPath() : null;
  if (!loaded || !song.filepath) return false;
  const norm = (p: string) => p.replace(/\\/g, "/").toLowerCase();
  return norm(loaded) === norm(song.filepath);
}

function handleEnded() {
  const { index, queue, mode } = usePlayer.getState();
  // 睡眠定时「播完当前歌」：曲终即暂停，不切下一首 / 不重播
  if (useSleepTimer.getState().consumeEndOfTrack()) {
    notePause();
    void native.pause();
    usePlayer.setState({ playing: false, position: 0 });
    toast.info("睡眠定时：已暂停播放");
    return;
  }
  // 自然播完（非手动切歌）：结算本轮会话，保证短曲完整听完也计一次有效播放与「听过」
  noteTrackFinished(usePlayer.getState().playingId || usePlayer.getState().current()?.id || "");
  if (mode === "repeat_one") {
    // 单曲循环：seek(0) 会把后端的 drained/ended 清掉并重新起播，
    // 但前端状态必须同步置回"在播"—— 否则轮询下一拍又把
    // playing 按引擎的瞬时 false 覆盖回来，界面就停在"已暂停"，
    // 用户看到的就是"播完卡住不放了"。
    usePlayer.setState({ playing: true, position: 0 });
    // 单曲循环重播同样经过「引擎瞬时 playing=false」窗口，登记短窗口防药丸闪
    switchWindowUntil = performance.now() + 1200;
    endedPending = true; // 下一拍再解锁，避免同一瞬间重复触发
    window.setTimeout(() => {
      endedPending = false;
    }, 400);
    // 单曲循环重播 = 这首歌又放了一遍 → 单曲次数 +1
    noteSongStart(usePlayer.getState().playingId);
    void native.seek(0);
    void native.play();
    return;
  }
  if (queue.length <= index + 1 && mode !== "repeat_all" && mode !== "shuffle") {
    notePause();
    usePlayer.setState({ playing: false, position: 0 });
    return;
  }
  usePlayer.getState().next(true);
}

// 引擎主动降级只做一次，用 info 提示，不重复轰炸
engine.onNotice((msg) => {
  const last = Number(useSettings.getState().values.lastNoticeAt ?? 0);
  if (Date.now() - last < 120_000) return;
  useSettings.getState().set("lastNoticeAt", Date.now());
  toast.info(msg);
});
