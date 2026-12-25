//! 链路末端软限幅器（防止 EQ / 动态链把样本推过满刻度后被整数 PCM 硬截断）
//!
//! 为什么不再靠「把整个信号按最坏单音峰值衰减 10~12dB」防削波：
//! 那种预衰减会把没有被提升的中高频一并压低，用户听感就是「切了音效音量掉一半」。
//! 正确分工是：**EQ 按 RMS 响度做温和补偿保持响度稳定**，偶尔冒出来的鼓点/瞬态尖峰
//! 交给本软限幅器在接近满刻度处平滑收住。
//!
//! 特性：
//! - `|x| <= KNEE`（0.80，即 -1.94 dBFS）时**原样直通，一个比特都不改**；
//! - `|x| > KNEE` 时用 `tanh` 软饱和，输出渐近但**永远严格小于 1.0**，数学上不可能削波；
//! - 无状态、无延迟、不引入群延迟偏移，开销一次 tanh/样本；
//! - 调用方仅在 EQ 启用或动态链非全关时调用 —— 标准旁路通路完全不经过这里（比特完美）。

/// 线性直通区上限（线性幅度，0.80 ≈ -1.94 dBFS）。普通音乐峰值低于此值完全不受影响。
pub const KNEE: f32 = 0.80;

/// 软饱和渐近上限（0.99 ≈ -0.09 dBFS）。严格低于 1.0，任何过载都不会碰到满刻度。
pub const CEILING: f32 = 0.99;

#[inline(always)]
pub fn soft_limit_sample(x: f32) -> f32 {
    let ax = x.abs();
    if ax <= KNEE {
        return x;
    }
    let lim = KNEE + (CEILING - KNEE) * ((ax - KNEE) / (CEILING - KNEE)).tanh();
    x.signum() * lim
}

/// 就地软限幅整个缓冲
pub fn apply_soft_limiter(buf: &mut [f32]) {
    for s in buf.iter_mut() {
        *s = soft_limit_sample(*s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn below_knee_is_bit_exact() {
        let mut buf = vec![0.0f32, 0.25, -0.5, 0.79, -0.8];
        let orig = buf.clone();
        apply_soft_limiter(&mut buf);
        assert_eq!(buf, orig, "膝点以下必须逐位不变");
    }

    #[test]
    fn huge_overdrive_never_reaches_full_scale() {
        for v in [0.95, 1.0, 2.0, 10.0, 1000.0] {
            let out = soft_limit_sample(v);
            assert!(out > KNEE && out < 1.0, "输入 {v} 输出 {out} 必须落在 (0.8, 1.0) 内");
            assert!(out.abs() >= v.min(0.99) * 0.5, "过度压扁");
        }
    }

    #[test]
    fn limiter_is_symmetric_and_monotonic() {
        let pos = soft_limit_sample(1.5);
        assert!((soft_limit_sample(-1.5) + pos).abs() < 1e-6);
        assert!(soft_limit_sample(1.2) > soft_limit_sample(0.9));
    }
}
