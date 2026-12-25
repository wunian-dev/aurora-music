/**
 * Web Audio 播放引擎
 * ---------------------------------------------------------------------------
 * 信号链：source → 预放大 → 10 段参数均衡 → 动态压缩 → 立体声加宽
 *        → 混响(干湿) → 软限幅 → 音量 → 分析器 → 输出
 *
 * 说明：
 * - 用 Web Audio 而不是把解码搬到 Rust：Chromium 自带解码器（mp3/flac/ogg/m4a/wav），
 *   拖动进度由内核处理，频谱用 AnalyserNode 拿的是**真实 PCM**，比原 Python 版
 *   的 QAudioBufferOutput 方案更稳；Rust 侧只负责按需分段喂字节。
 * - 所有参数变化都用 setTargetAtTime 平滑，避免出现「拉滑块爆音」。
 */

import { preampForGains } from "./eq";

export const ISO_BANDS = [31, 62, 125, 250, 500, 1000, 2000, 4000, 8000, 16000];
/**
 * 6 段 EQ 的频段标签，与 Rust 侧 `BAND_FREQS` 完全一致。
 *
 * 从 10 段降到 6 段是移植 Rust DSP 的结果：Rust 侧是 6 个双二阶滤波器，
 * 界面再显示 10 个滑块会有两个问题 ——
 * ① 31/62 都落到同一个 60Hz 段，滑块互不同步；
 * ② 8K/16K 落到同一个 15K 段，拖任意一个都改同一个滤波器。
 * 所以界面就显示 6 段，所见即所得。
 */
export const BAND_LABELS = ["60", "150", "400", "1K", "2.4K", "15K"];

/** 界面段数（= Rust 侧 BAND_COUNT） */
export const BAND_COUNT = 6;

/**
 * 把旧版 10 段配置折叠成 6 段。
 * 用于迁移用户已保存的 `eqGains`（10 个值），以及把预设的 10 段曲线转过来。
 */
export function foldGains10(gains10: number[]): number[] {
  if (gains10.length === BAND_COUNT) return gains10.slice();
  const iso = [31, 62, 125, 250, 500, 1000, 2000, 4000, 8000, 16000];
  const target = [60, 150, 400, 1000, 2400, 15000];
  return target.map((t) => {
    let best = 0;
    let bestDist = Infinity;
    iso.forEach((f, i) => {
      const d = Math.abs(Math.log2(f / t));
      if (d < bestDist) {
        bestDist = d;
        best = i;
      }
    });
    return gains10[best] ?? 0;
  });
}

export type EffectKey =
  | "standard"
  | "bass_boost"
  | "vocal"
  | "bright"
  | "soft"
  | "live"
  | "pop"
  | "rock"
  | "jazz"
  | "classical";

/**
 * 动态处理链的实现状态。
 *
 * 六块全部在 Rust 侧实现（`audio/dynamics.rs`）：
 * 次声一阶高通、动态低频（包络驱动）、谐波激励（3kHz 以上软饱和）、
 * 软拐点压缩、mid/side 加宽、Schroeder 混响（4 梳状 + 2 全通）。
 */
export const STAGE_STATUS: Record<string, { label: string; migrated: boolean }> = {
  subsonic: { label: "次声滤波", migrated: true },
  dynamic_bass: { label: "动态低频", migrated: true },
  exciter: { label: "谐波激励", migrated: true },
  compress: { label: "动态压缩", migrated: true },
  width: { label: "立体声加宽", migrated: true },
  reverb: { label: "混响", migrated: true },
  mono: { label: "单声道", migrated: true },
  balance: { label: "左右平衡", migrated: true },
};

/** 与 Rust `DynamicsParams::stage_active` 完全一致的激活口径 */
export function isStageActive(key: string, value: unknown): boolean {
  if (typeof value === "boolean") return value;
  const v = Number(value ?? 0);
  if (key === "width") return Math.abs(v - 1) > 0.001;
  if (key === "balance") return Math.abs(v - 0.5) > 0.001;
  return v > 0.001;
}

export interface EffectStages {
  subsonic?: boolean;
  dynamic_bass?: number;
  exciter?: number;
  compress?: number;
  width?: number;
  reverb?: number;
  /** 单声道下混：左右折成一个信号。缺省 false（旁路） */
  mono?: boolean;
  /** 左右平衡：0 = 全左，0.5 = 居中，1 = 全右。缺省 0.5（旁路） */
  balance?: number;
}

export interface EffectSpec {
  key: EffectKey;
  name: string;
  desc: string;
  gains: number[];
  stages: EffectStages;
}

export const EFFECTS: EffectSpec[] = [
  { key: "standard", name: "标准", desc: "原始音质，不做任何处理", gains: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0], stages: {} },
  {
    key: "bass_boost",
    name: "低音增强",
    desc: "低频大幅抬升 + 动态低频：鼓点更厚更冲",
    gains: [11, 9, 6, 3, 1, 0, 0, 1, 2, 3],
    stages: { subsonic: true, dynamic_bass: 0.3, exciter: 0.32 },
  },
  {
    key: "vocal",
    name: "人声突出",
    desc: "中频抬升 + 动态压缩：人声更靠前",
    gains: [-4, -3, -1, 2, 5, 6, 5, 3, 2, 0],
    stages: { compress: 0.55 },
  },
  {
    key: "bright",
    name: "高音通透",
    desc: "高频提亮：齿音和细节更亮",
    gains: [-3, -2, -1, 0, 1, 2, 4, 7, 8, 7],
    stages: { exciter: 0.18 },
  },
  {
    key: "soft",
    name: "柔和舒适",
    desc: "削掉刺耳高频 + 轻度压缩：久听不累",
    gains: [-5, -4, -2, 0, 2, 2, 0, -3, -5, -7],
    stages: { compress: 0.4 },
  },
  {
    key: "live",
    name: "现场氛围",
    desc: "混响 + 立体声加宽：像在现场听",
    gains: [6, 5, 3, 1, 0, 0, 1, 3, 4, 4],
    stages: { dynamic_bass: 0.5, width: 1.45, reverb: 0.3, compress: 0.25 },
  },
  {
    key: "pop",
    name: "流行",
    desc: "经典流行曲线 + 轻度压缩",
    gains: [5, 4, 2, 0, -1, 1, 3, 5, 4, 3],
    stages: { compress: 0.4, width: 1.15 },
  },
  {
    key: "rock",
    name: "摇滚",
    desc: "低频冲击 + 饱和激励",
    gains: [7, 6, 3, -1, -2, 1, 4, 6, 6, 5],
    stages: { dynamic_bass: 0.6, exciter: 0.28, compress: 0.35, width: 1.2 },
  },
  {
    key: "jazz",
    name: "爵士",
    desc: "中频饱满 + 轻微加宽",
    gains: [4, 3, 0, 1, 3, 3, 1, 2, 3, 3],
    stages: { width: 1.3, compress: 0.2 },
  },
  {
    key: "classical",
    name: "古典",
    desc: "温和均衡 + 适度混响：厅堂感",
    gains: [3, 2, 0, 0, 0, 0, 1, 2, 3, 3],
    stages: { width: 1.25, reverb: 0.22 },
  },
];

/**
 * 预设的增益从 10 段折叠到 6 段。
 *
 * 预设曲线仍按 10 段 ISO 写（那是调音时的常用刻度），但界面和 DSP 都是
 * 6 段，所以在这里一次性折叠 —— 免得两处各写一套、慢慢跑偏。
 */
export const EFFECT_MAP: Record<string, EffectSpec> = Object.fromEntries(
  EFFECTS.map((e) => [e.key, { ...e, gains: foldGains10(e.gains) }])
);

/** 取预设的 6 段增益 */
/**
 * 6 段 EQ 的整体线性增益因子（响度平衡）
 *
 * 按粉红噪声谱 RMS 增益取 `1/rmsGain`（限幅在 0.35~2.0），使切音效前后平均响度稳定；
 * 全平曲线精确等于 1.0。末端瞬态尖峰由 Rust 软限幅器兜底，不再用 -12dB 的重度预衰减。
 */
export function preampLinear(gains: number[], sampleRate: number): number {
  return preampForGains(gains, sampleRate);
}

/** 兼容旧接口：预衰减对应的 dB */
export function preampDb(gains: number[], sampleRate = 48000) {
  return 20 * Math.log10(preampForGains(gains, sampleRate));
}

type TickListener = (
  positionMs: number,
  durationMs: number,
  playing: boolean,
  ended?: boolean
) => void;
type SimpleListener = () => void;

export class AudioEngine {
  readonly el: HTMLAudioElement;
  private ctx: AudioContext | null = null;
  private source: MediaElementAudioSourceNode | null = null;
  private preamp: GainNode | null = null;
  private bands: BiquadFilterNode[] = [];
  private subsonic: BiquadFilterNode | null = null;
  private comp: DynamicsCompressorNode | null = null;
  private width: {
    splitter: ChannelSplitterNode;
    merger: ChannelMergerNode;
    gk: GainNode;
    gw1: GainNode;
    gw2: GainNode;
  } | null = null;
  private reverb: { conv: ConvolverNode; wet: GainNode; dry: GainNode } | null = null;
  private volume: GainNode | null = null;
  private analyser: AnalyserNode | null = null;


  private tickListeners = new Set<TickListener>();
  private endedListeners = new Set<SimpleListener>();
  private errorListeners = new Set<(msg: string) => void>();
  private rafId = 0;
  private graphBypassed = false;
  private noticeListeners = new Set<(msg: string) => void>();
  private targetVolume = 0.72;
  private currentEffect: EffectKey = "standard";
  private currentGains: number[] = new Array(BAND_COUNT).fill(0);
  private knownDuration = 0;

  constructor() {
    const el = new Audio();
    el.crossOrigin = "anonymous";
    el.preload = "auto";
    el.volume = 1;
    (el as HTMLAudioElement & { preservesPitch?: boolean }).preservesPitch = true;
    this.el = el;

    el.addEventListener("ended", () => this.endedListeners.forEach((cb) => cb()));
    el.addEventListener("error", () => {
      const code = el.error?.code ?? 0;
      const msg =
        code === 4
          ? "无法解码该文件（格式不受支持或文件损坏）"
          : "音频加载失败，文件可能已移动或被占用";
      this.errorListeners.forEach((cb) => cb(msg));
    });
    el.addEventListener("loadedmetadata", () => {
      if (Number.isFinite(el.duration) && el.duration > 0) {
        this.knownDuration = el.duration * 1000;
      }
    });
    this.el.addEventListener("playing", () => this.restoreVolume());

    // 进度时钟只在真正播放时跑 rAF：本实例在原生输出模式下不加载媒体源，
    // 以前构造即永久 rAF 会空转一辈子（每帧遍历监听器）。
    this.el.addEventListener("timeupdate", () => this.emitTick());
    const startLoop = () => {
      if (this.rafId) return;
      const loop = () => {
        if (this.el.paused || this.el.ended) {
          this.rafId = 0;
          this.emitTick();
          return;
        }
        this.emitTick();
        this.rafId = requestAnimationFrame(loop);
      };
      this.rafId = requestAnimationFrame(loop);
    };
    const stopLoop = () => {
      if (this.rafId) cancelAnimationFrame(this.rafId);
      this.rafId = 0;
      this.emitTick();
    };
    this.el.addEventListener("play", startLoop);
    this.el.addEventListener("pause", stopLoop);
    this.el.addEventListener("ended", stopLoop);
  }

  private emitTick() {
    if (this.tickListeners.size === 0) return;
    const pos = this.el.currentTime * 1000;
    const dur = this.durationMs;
    const playing = !this.el.paused && !this.el.ended;
    this.tickListeners.forEach((cb) => cb(pos, dur, playing));
  }

  // ------------------------------------------------------------ 图搭建
  private ensureGraph() {
    if (this.ctx) return;
    const Ctor: typeof AudioContext =
      window.AudioContext ?? (window as unknown as { webkitAudioContext: typeof AudioContext }).webkitAudioContext;
    // 用 "interactive" 而不是 "playback"：Windows 上部分声卡/驱动在 playback 延迟档会
    // 建出「能跑时间轴但不出声」的输出流，interactive 更保守、兼容性更好
    const ctx = new Ctor({ latencyHint: "interactive", sampleRate: 48000 });
    this.ctx = ctx;

    let source: MediaElementAudioSourceNode;
    try {
      source = ctx.createMediaElementSource(this.el);
    } catch {
      this.source = null;
      return;
    }
    this.source = source;

    try {
      const preamp = ctx.createGain();
      this.preamp = preamp;

    // 10 段参数均衡
    let node: AudioNode = preamp;
    const bands: BiquadFilterNode[] = [];
    for (let i = 0; i < ISO_BANDS.length; i++) {
      const f = ctx.createBiquadFilter();
      f.type = "peaking";
      f.frequency.value = ISO_BANDS[i];
      f.Q.value = 0.707;
      f.gain.value = 0;
      node.connect(f);
      node = f;
      bands.push(f);
    }
    this.bands = bands;

    // 超低频高通：不用「断开重连」做旁路，而是把截止频率压到 15Hz（听感等同旁路）
    const subsonic = ctx.createBiquadFilter();
    subsonic.type = "highpass";
    subsonic.frequency.value = 15;
    subsonic.Q.value = 0.2;
    node.connect(subsonic);
    node = subsonic;
    this.subsonic = subsonic;

    // 动态压缩
    const comp = ctx.createDynamicsCompressor();
    comp.threshold.value = 0;
    comp.knee.value = 0;
    comp.ratio.value = 1;
    comp.attack.value = 0.006;
    comp.release.value = 0.18;
    node.connect(comp);
    node = comp;
    this.comp = comp;

    // 立体声加宽（M/S 编解码）
    const splitter = ctx.createChannelSplitter(2);
    const merger = ctx.createChannelMerger(2);
    const mL = ctx.createGain();
    mL.gain.value = 0.5;
    const mR = ctx.createGain();
    mR.gain.value = 0.5;
    const sL = ctx.createGain();
    sL.gain.value = 0.5;
    const sR = ctx.createGain();
    sR.gain.value = -0.5;

    const mid = ctx.createGain();
    const side = ctx.createGain();
    const gk = ctx.createGain();
    gk.gain.value = 1;
    const gw1 = ctx.createGain();
    gw1.gain.value = 1;
    const gw2 = ctx.createGain();
    gw2.gain.value = -1;

    const outL = ctx.createGain();
    const outR = ctx.createGain();

    node.connect(splitter);
    splitter.connect(mL, 0);
    splitter.connect(mR, 1);
    splitter.connect(sL, 0);
    splitter.connect(sR, 1);
    mL.connect(mid);
    mR.connect(mid);
    sL.connect(side);
    sR.connect(side);
    mid.connect(gk);
    gk.connect(outL);
    gk.connect(outR);
    side.connect(gw1);
    gw1.connect(outL);
    side.connect(gw2);
    gw2.connect(outR);
    outL.connect(merger, 0, 0);
    outR.connect(merger, 0, 1);
    this.width = { splitter, merger, gk, gw1, gw2 };

    // 混响（干/湿并联）
    const wetIn = ctx.createGain();
    merger.connect(wetIn);
    const dry = ctx.createGain();
    dry.gain.value = 1;
    const conv = ctx.createConvolver();
    conv.buffer = this.makeImpulse(ctx, 1.6);
    const wet = ctx.createGain();
    wet.gain.value = 0;
    wetIn.connect(dry);
    wetIn.connect(conv);
    conv.connect(wet);
    this.reverb = { conv, wet, dry };

    // 软限幅
    const limiter = ctx.createWaveShaper();
    limiter.curve = this.makeLimiterCurve(0.94);
    limiter.oversample = "2x";
    const limNode = ctx.createGain();
    dry.connect(limNode);
    wet.connect(limNode);
    limNode.connect(limiter);

    // 音量 + 分析器
    const vol = ctx.createGain();
    vol.gain.value = this.targetVolume;
    limiter.connect(vol);
    this.volume = vol;

    const analyser = ctx.createAnalyser();
    analyser.fftSize = 2048;
    analyser.smoothingTimeConstant = 0.78;
    vol.connect(analyser);
    analyser.connect(ctx.destination);
    this.analyser = analyser;
    } catch (err) {
      // 兜底：音频图任何一环失败，都把源直接接到输出 —— 宁可没有 EQ/频谱也要能出声
      try {
        source.connect(ctx.destination);
      } catch {
        /* 忽略 */
      }
      this.preamp = null;
      this.bands = [];
      this.subsonic = null;
      this.comp = null;
      this.width = null;
      this.reverb = null;
      this.volume = null;
      this.analyser = null;
      console.warn("[audio] 音频图构建失败，已降级为直出", err);
    }
  }

  private makeImpulse(ctx: AudioContext, seconds: number): AudioBuffer {
    const rate = ctx.sampleRate;
    const len = Math.floor(rate * seconds);
    const buf = ctx.createBuffer(2, len, rate);
    for (let ch = 0; ch < 2; ch++) {
      const data = buf.getChannelData(ch);
      for (let i = 0; i < len; i++) {
        const t = i / len;
        data[i] = (Math.random() * 2 - 1) * Math.pow(1 - t, 2.6) * (ch === 0 ? 1 : 0.94);
      }
    }
    return buf;
  }

  private makeLimiterCurve(threshold: number) {
    const n = 2048;
    const curve = new Float32Array(n);
    for (let i = 0; i < n; i++) {
      const x = (i / (n - 1)) * 2 - 1;
      const ax = Math.abs(x);
      if (ax <= threshold) {
        curve[i] = x;
      } else {
        const over = (ax - threshold) / (1 - threshold);
        const y = threshold + (1 - threshold) * Math.tanh(over);
        curve[i] = x < 0 ? -y : y;
      }
    }
    return curve;
  }

  // ------------------------------------------------------------ 播放控制
  setSource(url: string) {
    this.ensureGraph();
    this.fadeOut();
    this.knownDuration = 0;
    this.el.src = url;
    this.el.load();
  }

  async play() {
    this.ensureGraph();
    const ctx = this.ctx;
    if (ctx && ctx.state !== "running") {
      try {
        await ctx.resume();
      } catch {
        /* 用户手势尚未到达，忽略 */
      }
    }
    try {
      await this.el.play();
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      // 第一次被自动播放策略拦下：稍后重试一次（此时已算用户手势）
      if (msg.includes("not allowed") || msg.includes("user gesture")) {
        window.setTimeout(() => {
          void this.el.play().catch(() => {});
        }, 120);
      }
      this.errorListeners.forEach((cb) => cb(`播放失败：${msg}`));
    }
  }

  pause() {
    this.el.pause();
  }

  stop() {
    this.el.pause();
    this.el.currentTime = 0;
  }

  seek(ms: number) {
    const dur = this.durationMs;
    const target = Math.max(0, Math.min(ms, dur > 0 ? dur : ms));
    try {
      this.el.currentTime = target / 1000;
    } catch {
      /* 元数据未就绪时忽略 */
    }
  }

  setVolume(percent: number) {
    const v = Math.max(0, Math.min(100, percent)) / 100;
    this.targetVolume = Math.pow(v, 1.5);
    if (this.graphBypassed) {
      this.el.volume = Math.min(1, this.targetVolume);
      return;
    }
    if (this.volume && this.ctx) {
      this.volume.gain.setTargetAtTime(this.targetVolume, this.ctx.currentTime, 0.02);
    }
  }

  setMuted(muted: boolean) {
    if (this.graphBypassed) {
      this.el.muted = muted;
      return;
    }
    if (this.volume && this.ctx) {
      this.volume.gain.setTargetAtTime(muted ? 0 : this.targetVolume, this.ctx.currentTime, 0.02);
    }
  }

  private fadeOut() {
    if (!this.volume || !this.ctx) return;
    this.volume.gain.setTargetAtTime(0, this.ctx.currentTime, 0.02);
  }

  private restoreVolume() {
    if (this.graphBypassed) {
      this.el.volume = Math.min(1, this.targetVolume);
      return;
    }
    if (this.volume && this.ctx) {
      this.volume.gain.setTargetAtTime(this.targetVolume, this.ctx.currentTime, 0.06);
    }
  }

  get positionMs() {
    const t = this.el.currentTime;
    return Number.isFinite(t) && t > 0 ? t * 1000 : 0;
  }

  get durationMs() {
    if (Number.isFinite(this.el.duration) && this.el.duration > 0) {
      return this.el.duration * 1000;
    }
    return this.knownDuration;
  }

  setKnownDuration(ms: number) {
    if (ms > 0) this.knownDuration = ms;
  }

  get playing() {
    return !this.el.paused && !this.el.ended;
  }

  /** 元素已经能给出可用时间轴（用于区分「刚切源」和「真的卡住」） */
  get timelineReady() {
    return this.el.readyState >= 2 && Number.isFinite(this.el.duration);
  }

  // ------------------------------------------------------------ 音效
  applyEffect(key: EffectKey, customGains?: number[]) {
    this.currentEffect = key;
    const spec = EFFECT_MAP[key] ?? EFFECT_MAP.standard;
    const gains = customGains ?? spec.gains;
    this.setGains(gains);
    const st = spec.stages;
    const now = this.ctx?.currentTime ?? 0;

    if (this.subsonic) {
      const target = st.subsonic ? 28 : 15;
      this.subsonic.frequency.setTargetAtTime(target, now, 0.05);
      this.subsonic.Q.setTargetAtTime(st.subsonic ? 0.707 : 0.2, now, 0.05);
    }
    if (this.comp) {
      const amount = st.compress ?? 0;
      this.comp.ratio.setTargetAtTime(amount > 0 ? 1 + 2 * amount : 1, now, 0.05);
      this.comp.threshold.setTargetAtTime(amount > 0 ? -8 - 12 * amount : 0, now, 0.05);
      this.comp.knee.setTargetAtTime(amount > 0 ? 8 : 0, now, 0.05);
    }
    if (this.width) {
      const w = st.width ?? 1;
      const k = 2 - w;
      this.width.gk.gain.setTargetAtTime(k, now, 0.05);
      this.width.gw1.gain.setTargetAtTime(w, now, 0.05);
      this.width.gw2.gain.setTargetAtTime(-w, now, 0.05);
    }
    if (this.reverb) {
      const mix = st.reverb ?? 0;
      this.reverb.wet.gain.setTargetAtTime(mix * 0.7, now, 0.08);
      this.reverb.dry.gain.setTargetAtTime(1 - mix * 0.25, now, 0.08);
    }
  }

  setGains(gains: number[]) {
    this.currentGains = gains.slice();
    const now = this.ctx?.currentTime ?? 0;
    // 预衰减的下降（更响的提升）要立刻生效，回升（撤销提升）可以慢一点：
    // 立刻加衰减而缓慢还给增益，任何一刻的峰值都不会超过 1，也不会爆音。
    if (this.preamp) {
      const target = preampLinear(gains, this.ctx?.sampleRate ?? 48000);
      const current = this.preamp.gain.value;
      if (target < current) {
        this.preamp.gain.cancelScheduledValues(now);
        this.preamp.gain.setTargetAtTime(target, now, 0.004);
      } else {
        this.preamp.gain.setTargetAtTime(target, now, 0.05);
      }
    }
    this.bands.forEach((band, i) => {
      const g = Math.max(-12, Math.min(12, gains[i] ?? 0));
      band.gain.setTargetAtTime(g, now, 0.03);
    });
  }

  get gains() {
    return this.currentGains.slice();
  }

  get effectKey() {
    return this.currentEffect;
  }

  get analyserNode() {
    return this.analyser;
  }

  /** 当前输出采样率（频谱算频段边界要用） */
  get sampleRate() {
    return this.ctx?.sampleRate ?? 48000;
  }

  /** 音效链当前是否绕过（true = 直连输出，EQ/频谱全部停用） */
  get bypassed() {
    return this.graphBypassed;
  }

  /**
   * 临时绕过整条音效链，把媒体元素直接接到 destination。
   *
   * 用途：某些机器上自定义 AudioContext 音频图会「静默播放」——元素显示在播、
   * 时间也在走，但没有声音。这时宁可牺牲 EQ 和频谱也要先保证能听到。
   */
  bypassGraph(reason: string) {
    if (this.graphBypassed) return;
    this.graphBypassed = true;
    try {
      if (this.source) this.source.disconnect();
    } catch {
      /* 已断开 */
    }
    try {
      if (this.ctx) {
        this.source?.connect(this.ctx.destination);
      }
    } catch {
      /* 忽略 */
    }
    // 元素自带的音量当作兜底（图和元素二选一，不会叠加）
    this.el.volume = Math.min(1, this.targetVolume);
    this.noticeListeners.forEach((cb) => cb(reason));
  }

  onNotice(cb: (msg: string) => void) {
    this.noticeListeners.add(cb);
    return () => {
      this.noticeListeners.delete(cb);
    };
  }

  get hasSpectrum() {
    return this.analyser !== null;
  }

  /** 当前生效的效果阶段（用于界面展示） */
  activeStages(key: EffectKey): string[] {
    const st = (EFFECT_MAP[key] ?? EFFECT_MAP.standard).stages;
    const out: string[] = [];
    if (st.subsonic) out.push("超低频滤波");
    if ((st.dynamic_bass ?? 0) > 0.01) out.push("动态低频");
    if ((st.exciter ?? 0) > 0.01) out.push("谐波激励");
    if ((st.compress ?? 0) > 0.01) out.push("动态压缩");
    if (Math.abs((st.width ?? 1) - 1) > 0.01) out.push("立体声加宽");
    if ((st.reverb ?? 0) > 0.01) out.push("混响");
    return out;
  }

  // ------------------------------------------------------------ 订阅
  onTick(cb: TickListener) {
    this.tickListeners.add(cb);
    return () => {
      this.tickListeners.delete(cb);
    };
  }

  onEnded(cb: SimpleListener) {
    this.endedListeners.add(cb);
    return () => {
      this.endedListeners.delete(cb);
    };
  }

  onError(cb: (msg: string) => void) {
    this.errorListeners.add(cb);
    return () => {
      this.errorListeners.delete(cb);
    };
  }

  dispose() {
    cancelAnimationFrame(this.rafId);
    this.el.pause();
    this.el.src = "";
    this.ctx?.close().catch(() => {});
  }
}

export const engine = new AudioEngine();
