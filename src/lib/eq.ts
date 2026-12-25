/**
 * 6 段均衡器的响度平衡增益系数计算（与 Rust `audio/eq.rs` 保持一致）
 *
 * 旧版按级联响应的「最大单音增益峰值」做预衰减（低音增强 -12.1dB、人声 -10.2dB），
 * 把未提升的频段一并压低，切音效后音量明显变小。
 * 现改为按粉红噪声谱（每倍频程等能量）下整条 EQ 的 RMS 增益做响度补偿，
 * 钳制在 `[0.35, 2.0]`（-9.1dB ~ +6dB）；偶发瞬态尖峰由链路末端软限幅器兜底。
 */

/** 各频段中心频率：常见的 6 段消费级布局 */
export const EQ_BANDS_HZ = [60, 150, 400, 1000, 2400, 15000];

/** 每段统一 Q。约 1/√2 —— 在中心频率处约一个倍频程带宽 */
const BAND_Q = 0.707;

/** 单段最大增益（绝对值，dB） */
export const MAX_GAIN_DB = 12;

/** 峰值滤波器的 5 个归一化系数：b0, b1, b2, a1, a2 */
export type BiquadCoeffs = readonly [number, number, number, number, number];

/** 按 RBJ cookbook 算一段峰值滤波器，已除以 a0，逐样本循环里不用再除 */
export function peakingBiquad(
  freqHz: number,
  sampleRate: number,
  gainDb: number,
  q = BAND_Q
): BiquadCoeffs {
  const a = 10 ** (gainDb / 40);
  const omega = (2 * Math.PI * freqHz) / sampleRate;
  const sinW = Math.sin(omega);
  const cosW = Math.cos(omega);
  const alpha = sinW / (2 * q);

  const b0 = 1 + alpha * a;
  const b1 = -2 * cosW;
  const b2 = 1 - alpha * a;
  const a0 = 1 + alpha / a;
  const a1 = -2 * cosW;
  const a2 = 1 - alpha / a;
  return [b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0];
}

/** 一组增益（dB）对应的 6 段系数 */
export function eqCoefficients(gainsDb: readonly number[], sampleRate: number): BiquadCoeffs[] {
  return EQ_BANDS_HZ.map((f, i) =>
    peakingBiquad(f, sampleRate, clampBand(gainsDb[i] ?? 0))
  );
}

export function clampBand(db: number): number {
  if (!Number.isFinite(db)) return 0;
  return Math.max(-MAX_GAIN_DB, Math.min(MAX_GAIN_DB, db));
}

/**
 * 整条级联在可听频段上的线性峰值增益。
 *
 * 扫频点：20 Hz 到 min(20 kHz, 0.49×采样率) 之间 1024 个对数等距点，
 * 外加每个频段的中心频率（单独提升的峰正落在那里）。
 * 用 f64 计算 —— 只在一组设置或采样率变化时跑一次。
 */
export function cascadePeak(
  coeffs: readonly BiquadCoeffs[],
  sampleRate: number
): number {
  const rate = sampleRate;
  if (!Number.isFinite(rate) || rate <= 0) return 1;

  const top = Math.min(20_000, rate * 0.49);
  const low = Math.min(20, top);
  const POINTS = 1024;

  const freqs: number[] = [];
  for (let i = 0; i < POINTS; i++) {
    freqs.push(low * Math.pow(top / low, i / (POINTS - 1)));
  }
  for (const f of EQ_BANDS_HZ) {
    if (f < rate * 0.5) freqs.push(f);
  }

  let peak = 0;
  for (const freq of freqs) {
    const w = (2 * Math.PI * freq) / rate;
    const c1 = Math.cos(w);
    const s1 = Math.sin(w);
    const c2 = Math.cos(2 * w);
    const s2 = Math.sin(2 * w);
    let gain = 1;
    for (const [b0, b1, b2, a1, a2] of coeffs) {
      const numRe = b0 + b1 * c1 + b2 * c2;
      const numIm = -(b1 * s1 + b2 * s2);
      const denRe = 1 + a1 * c1 + a2 * c2;
      const denIm = -(a1 * s1 + a2 * s2);
      gain *= Math.sqrt(
        (numRe * numRe + numIm * numIm) / (denRe * denRe + denIm * denIm)
      );
    }
    if (gain > peak) peak = gain;
  }
  return peak;
}

/**
 * 瞬态余量：额外 −1 dB。
 *
 * 响应峰值约束的是稳态信号，不是瞬态 —— 滤波器在陡峭的满刻度方波上会过冲。
 * 实测最坏情况（15 kHz +12 dB，输入 `[1,-1,-1,1,…]`）比响应峰值再高 0.9 dB。
 * 用严格上界（冲激响应之和）会让每个提升设置多花 2–4 dB，而音乐里没有那种波形，
 * 所以这里按实测最坏情况留余量，链路末尾的 clamp 作为兜底。
 */
/** 粉红噪声（每倍频程等能量）下整条级联的 RMS 增益：`sqrt(mean(|H(f)|²))` */
export function pinkRmsGain(coeffs: readonly BiquadCoeffs[], sampleRate: number): number {
  const rate = sampleRate;
  if (!Number.isFinite(rate) || rate <= 0) return 1;
  const top = Math.min(20_000, rate * 0.49);
  const low = Math.min(20, top);
  const POINTS = 1024;
  let sumP = 0;
  for (let i = 0; i < POINTS; i++) {
    const freq = low * Math.pow(top / low, i / (POINTS - 1));
    const w = (2 * Math.PI * freq) / rate;
    const c1 = Math.cos(w);
    const s1 = Math.sin(w);
    const c2 = Math.cos(2 * w);
    const s2 = Math.sin(2 * w);
    let p = 1;
    for (const [b0, b1, b2, a1, a2] of coeffs) {
      const numRe = b0 + b1 * c1 + b2 * c2;
      const numIm = -(b1 * s1 + b2 * s2);
      const denRe = 1 + a1 * c1 + a2 * c2;
      const denIm = -(a1 * s1 + a2 * s2);
      p *= (numRe * numRe + numIm * numIm) / (denRe * denRe + denIm * denIm);
    }
    sumP += p;
  }
  return Math.sqrt(sumP / POINTS);
}

/**
 * EQ 整体线性增益因子：使 EQ 前后平均响度（RMS）大致一致。
 * 钳制在 `[0.35, 2.0]`；全平（0.2% 容差内）精确返回 `1.0`。
 */
export function headroomPreamp(coeffs: readonly BiquadCoeffs[], sampleRate: number): number {
  const rmsGain = pinkRmsGain(coeffs, sampleRate);
  if (Math.abs(rmsGain - 1) < 0.002) return 1;
  return Math.max(0.35, Math.min(2.0, 1 / Math.max(rmsGain, 1e-3)));
}

/** 便捷入口：一组增益 → EQ 整体线性增益因子 */
export function preampForGains(gainsDb: readonly number[], sampleRate: number): number {
  const coeffs = eqCoefficients(gainsDb, sampleRate);
  return headroomPreamp(coeffs, sampleRate);
}

/** 增益因子对应的 dB（负数 = 净缩放降低，正数 = 响度补偿提升），给界面显示用 */
export function preampDbForGains(gainsDb: readonly number[], sampleRate: number): number {
  const g = preampForGains(gainsDb, sampleRate);
  return 20 * Math.log10(g);
}
