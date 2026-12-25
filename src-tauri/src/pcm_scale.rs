//! 浮点样本 → 整数 PCM 的位级精确转换。
//!
//! 解码器交给输出的是 `整数 / 2^(n-1)` 得到的浮点（`i16 / 32_768`、
//! `i24 / 8_388_608`）。乘以**同一个** 2 的幂再四舍五入，就能把每个
//! 原始样本原样还原 —— 这才是「比特完美」的定义。
//!
//! 注意是 `2^n`，不是 `2^n - 1`。后者会让每个非零样本都掉一个最小单位：
//! `1000 / 32768 * 32767 = 999.97 → 999`。旧实现正是这么写的，所以
//! 打着「比特完美」标志的输出在**任何一首歌上**都不比特完美。
//!
//! `+1.0` 没有对应的正整数（正区间比负区间少一格），所以饱和到最大值；
//! 任何越过满刻度的样本同理。NaN 变成静音（浮点转整数在 Rust 里映射为 0）。

/// 16 位 PCM。
///
/// 缩放因子必须是 32_768（2^15）。用 32_767 会让每个样本差一个 LSB。
#[inline]
pub fn to_i16(sample: f32) -> i16 {
    (sample * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16
}

/// 24 位 PCM，放在 `i32` 的低 24 位。
#[inline]
pub fn to_i24(sample: f32) -> i32 {
    (sample * 8_388_608.0)
        .round()
        .clamp(-8_388_608.0, 8_388_607.0) as i32
}

/// 16 位输出的 TPDF 抖动。
///
/// 经过链路改动的样本（音量、EQ、淡入淡出）会落在两个 16 位格点之间，
/// 只做四舍五入会让误差跟着信号走：小音量、淡出时听成失真而不是噪声。
/// 在四舍五入前加一个 LSB 峰值的三角分布噪声，把这个误差摊成与信号无关
/// 的、约 −96 dBFS 的稳定嘶声。
///
/// **已经落在格点上的样本原样直通**：16 位源在没有被改动时每个样本都满足，
/// 所以比特完美通路依然比特完美。24/32 位输出不需要抖动（步长已在转换器
/// 自身噪声之下）。
///
/// 噪声来自挂在渲染循环上的 xorshift，热路径既不分配也不加锁。
pub struct Dither16 {
    state: u32,
}

impl Dither16 {
    pub const fn new() -> Self {
        Self { state: 0x9E37_79B9 }
    }

    /// [0, 1) 上的均匀分布，取 xorshift32 单步结果的高 24 位。
    #[inline]
    fn unit(&mut self) -> f32 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.state = x;
        (x >> 8) as f32 / 16_777_216.0
    }

    /// 16 位量化；样本本来就在格点上时不加抖动。
    #[inline]
    pub fn quantize(&mut self, sample: f32) -> i16 {
        let scaled = sample * 32_768.0;
        if scaled == scaled.round() {
            return to_i16(sample);
        }
        // 两个均匀分布相减 → 一个 LSB 峰值的三角分布。
        let noise = self.unit() - self.unit();
        (scaled + noise).round().clamp(-32_768.0, 32_767.0) as i16
    }
}

impl Default for Dither16 {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
pub fn to_i32(sample: f32) -> i32 {
    (f64::from(sample) * 2_147_483_648.0)
        .round()
        .clamp(-2_147_483_648.0, 2_147_483_647.0) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 把 int 转回解码器会给出的浮点，和 symphonia 的做法一致。
    fn decode_i16(v: i16) -> f32 {
        f32::from(v) / 32_768.0
    }
    fn decode_i24(v: i32) -> f32 {
        v as f32 / 8_388_608.0
    }

    /// 全部 65536 个 16 位值往返一次必须完全不变，且升到 24/32 位时是精确左移。
    #[test]
    fn every_16_bit_sample_comes_back_unchanged() {
        for v in i16::MIN..=i16::MAX {
            let decoded = decode_i16(v);
            assert_eq!(to_i16(decoded), v, "i16 {v}");
            assert_eq!(to_i24(decoded), i32::from(v) << 8, "i16 {v} as 24-bit");
            assert_eq!(to_i32(decoded), i32::from(v) << 16, "i16 {v} as 32-bit");
        }
    }

    /// 24 位按 24 位与 32 位两种容器往返也不变。
    #[test]
    fn every_24_bit_sample_comes_back_unchanged() {
        for v in -8_388_608..=8_388_607 {
            let decoded = decode_i24(v);
            assert_eq!(to_i24(decoded), v, "i24 {v}");
            assert_eq!(to_i32(decoded), v << 8, "i24 {v} as 32-bit");
        }
    }

    #[test]
    fn full_scale_and_beyond_saturate() {
        assert_eq!(to_i16(1.0), i16::MAX);
        assert_eq!(to_i16(-1.0), i16::MIN);
        assert_eq!(to_i16(3.0), i16::MAX);
        assert_eq!(to_i16(-3.0), i16::MIN);
        assert_eq!(to_i24(1.0), 8_388_607);
        assert_eq!(to_i24(-1.0), -8_388_608);
        assert_eq!(to_i32(1.0), i32::MAX);
        assert_eq!(to_i32(-1.0), i32::MIN);
        assert_eq!(to_i16(f32::NAN), 0);
        assert_eq!(to_i24(f32::NAN), 0);
        assert_eq!(to_i32(f32::NAN), 0);
    }

    /// 抖动不碰本来就在格点上的样本，未改动的 16 位流依然逐位还原。
    #[test]
    fn dither_leaves_every_16_bit_sample_unchanged() {
        let mut dither = Dither16::new();
        for v in i16::MIN..=i16::MAX {
            assert_eq!(dither.quantize(decode_i16(v)), v, "i16 {v}");
        }
        assert_eq!(dither.quantize(0.0), 0);
        assert_eq!(dither.quantize(3.0), i16::MAX);
        assert_eq!(dither.quantize(f32::NAN), 0);
    }

    /// 同一 seed 给出同一段噪声：两个同时启动的输出对同一流抖出一样的结果。
    #[test]
    fn two_dithers_from_new_agree() {
        let mut a = Dither16::new();
        let mut b = Dither16::new();
        for n in 0..10_000 {
            let sample = (n as f32 * 0.37).sin() * 0.3 + 1e-5;
            assert_eq!(a.quantize(sample), b.quantize(sample));
        }
    }

    /// xorshift32 从非零 seed 出发永不为零（零是它的不动点）。
    #[test]
    fn the_noise_state_never_reaches_zero() {
        let mut dither = Dither16::new();
        for _ in 0..1_000_000 {
            dither.unit();
            assert_ne!(dither.state, 0);
        }
    }

    /// 抖动有界且无偏：落在两个邻居之一，均值指向真实位置。
    #[test]
    fn dither_is_bounded_and_unbiased() {
        let mut dither = Dither16::new();
        let target = 1000.3_f32;
        let sample = target / 32_768.0;
        let runs = 200_000;
        let mut sum = 0.0_f64;
        for _ in 0..runs {
            let v = dither.quantize(sample);
            assert!((999..=1002).contains(&v), "{v}");
            sum += f64::from(v);
        }
        let mean = sum / f64::from(runs);
        assert!((mean - f64::from(target)).abs() < 0.01, "mean {mean}");
    }

    /// 把旧写法留作证人：`× 32767` 会把一个普通的中间样本推到下面一格。
    #[test]
    fn a_sample_the_old_scaling_altered() {
        let decoded = decode_i16(1000);
        assert_eq!((decoded * 32_767.0) as i16, 999);
        assert_eq!(to_i16(decoded), 1000);
    }
}
