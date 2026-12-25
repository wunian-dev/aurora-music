//! 动态处理链：次声滤波 / 动态低频 / 谐波激励 / 动态压缩 / 立体声加宽 / 混响
//!
//! 全部跑在解码线程里（和 EQ 同一位置），音频回调仍然只做搬运。
//!
//! ## 这一组和 EQ 的区别
//!
//! EQ 是**线性**的：它只改频率响应，不改信号动态。这一组都是**非线性或时变**的，
//! 所以每一块都得自己维护状态（包络、延迟线），并且必须在 `reset()` 里清干净 ——
//! 否则 seek 之后残留的包络会让前几十毫秒的声音忽大忽小。
//!
//! ## 顺序
//!
//! ```
//! 次声滤波 → 动态低频 → 谐波激励 → 动态压缩 → 立体声加宽 → 混响
//! ```
//!
//! 这个顺序有讲究：次声必须最先（否则低频提升会把 20Hz 以下的能量放大到
//! 让后面所有级都过载），压缩在混响之前（否则混响尾巴也会被压，变成呼吸感），
//! 加宽在混响之前（混响本身就会产生宽度，先加宽再混响会让空间更散）。
//!
//! ## 参数全部走 `DynamicsParams`
//!
//! 界面写原子、解码线程读一次快照，和 EQ 的脏标记做法一致。

use std::f32::consts::PI;
use std::sync::atomic::{AtomicBool, AtomicI16, Ordering};

/// 6 个效果的开关与强度。
///
/// 强度统一用 0..1（或 0..100 的整数存进原子），解码线程自己换算成
/// 具体的物理量（截止频率、比率、湿声比例…）。
pub struct DynamicsParams {
    /// 次声滤波：切掉 20Hz 以下，避免低频提升后过载
    subsonic: AtomicBool,
    /// 动态低频：0..100，按低频包络动态提升低频
    dynamic_bass: AtomicI16,
    /// 谐波激励：0..100，给高频加轻微谐波
    exciter: AtomicI16,
    /// 动态压缩：0..100，向下压缩
    compress: AtomicI16,
    /// 立体声加宽：100 = 原样，>100 加宽，100 以下收窄
    width: AtomicI16,
    /// 混响：0..100，湿声比例
    reverb: AtomicI16,
    /// 单声道下混：开则把左右折成一个信号，两只音箱放同一个
    mono: AtomicBool,
    /// 左右平衡：0 = 全左，50 = 居中，100 = 全右（存 0..100）
    balance: AtomicI16,
    /// 任一参数变化就置脏，解码线程重算系数
    dirty: AtomicBool,
}

impl DynamicsParams {
    pub fn new() -> Self {
        Self {
            subsonic: AtomicBool::new(false),
            dynamic_bass: AtomicI16::new(0),
            exciter: AtomicI16::new(0),
            compress: AtomicI16::new(0),
            width: AtomicI16::new(100),
            reverb: AtomicI16::new(0),
            mono: AtomicBool::new(false),
            balance: AtomicI16::new(50),
            dirty: AtomicBool::new(true),
        }
    }

    pub fn set_subsonic(&self, on: bool) {
        self.subsonic.store(on, Ordering::Release);
        self.dirty.store(true, Ordering::Release);
    }

    pub fn set_dynamic_bass(&self, v: f32) {
        self.dynamic_bass
            .store((v.clamp(0.0, 1.0) * 100.0).round() as i16, Ordering::Release);
        self.dirty.store(true, Ordering::Release);
    }

    pub fn set_exciter(&self, v: f32) {
        self.exciter
            .store((v.clamp(0.0, 1.0) * 100.0).round() as i16, Ordering::Release);
        self.dirty.store(true, Ordering::Release);
    }

    pub fn set_compress(&self, v: f32) {
        self.compress
            .store((v.clamp(0.0, 1.0) * 100.0).round() as i16, Ordering::Release);
        self.dirty.store(true, Ordering::Release);
    }

    pub fn set_width(&self, factor: f32) {
        self.width
            .store((factor.clamp(0.0, 2.0) * 100.0).round() as i16, Ordering::Release);
        self.dirty.store(true, Ordering::Release);
    }

    pub fn set_reverb(&self, v: f32) {
        self.reverb
            .store((v.clamp(0.0, 1.0) * 100.0).round() as i16, Ordering::Release);
        self.dirty.store(true, Ordering::Release);
    }

    pub fn set_mono(&self, on: bool) {
        self.mono.store(on, Ordering::Release);
        self.dirty.store(true, Ordering::Release);
    }

    /// `v`：0..1，0.5 = 居中
    pub fn set_balance(&self, v: f32) {
        self.balance
            .store((v.clamp(0.0, 1.0) * 100.0).round() as i16, Ordering::Release);
        self.dirty.store(true, Ordering::Release);
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            subsonic: self.subsonic.load(Ordering::Relaxed),
            dynamic_bass: self.dynamic_bass.load(Ordering::Relaxed) as f32 / 100.0,
            exciter: self.exciter.load(Ordering::Relaxed) as f32 / 100.0,
            compress: self.compress.load(Ordering::Relaxed) as f32 / 100.0,
            width: self.width.load(Ordering::Relaxed) as f32 / 100.0,
            reverb: self.reverb.load(Ordering::Relaxed) as f32 / 100.0,
            mono: self.mono.load(Ordering::Relaxed),
            balance: self.balance.load(Ordering::Relaxed) as f32 / 100.0,
        }
    }

    /// 是否有任何一档在处理音频（对外用：比特完美判定要它）。
    /// 全关时 `process()` 直接返回，零开销。
    pub fn any_active(&self) -> bool {
        Self::stage_active(&self.snapshot())
    }

    fn stage_active(s: &Snapshot) -> bool {
        s.subsonic
            || s.dynamic_bass > 0.001
            || s.exciter > 0.001
            || s.compress > 0.001
            || (s.width - 1.0).abs() > 0.001
            || s.reverb > 0.001
            || s.mono
            || (s.balance - 0.5).abs() > 0.001
    }
}

impl Default for DynamicsParams {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy)]
struct Snapshot {
    subsonic: bool,
    dynamic_bass: f32,
    exciter: f32,
    compress: f32,
    width: f32,
    reverb: f32,
    mono: bool,
    /// 0 = 全左，0.5 = 居中，1 = 全右
    balance: f32,
}

/// 一阶高通（次声滤波）。20Hz 以下没有音乐内容，只有唱盘隆隆声和
/// 直流偏移；低频提升之后这些会被放大到让整条链过载。
#[derive(Clone, Default)]
struct OnePoleHigh {
    prev_in: Vec<f32>,
    prev_out: Vec<f32>,
}

impl OnePoleHigh {
    fn ensure_channels(&mut self, channels: usize) {
        if self.prev_in.len() < channels {
            self.prev_in.resize(channels, 0.0);
            self.prev_out.resize(channels, 0.0);
        }
    }

    /// `r` 越接近 1，截止频率越低
    #[inline]
    fn process(&mut self, ch: usize, x: f32, r: f32) -> f32 {
        let y = r * (self.prev_out[ch] + x - self.prev_in[ch]);
        self.prev_in[ch] = x;
        self.prev_out[ch] = y;
        y
    }

    fn reset(&mut self) {
        self.prev_in.fill(0.0);
        self.prev_out.fill(0.0);
    }
}

/// 动态低频：按低频包络**只在该有低频时**提升低频。
///
/// 和静态 EQ 低频提升的区别：静态提升会让整首歌一直闷厚，而动态提升只在
/// 底鼓/贝斯出现时加冲击力，人声段落保持干净。这是"听感更冲但不糊"的关键。
#[derive(Clone, Copy, Default)]
struct DynamicBass {
    /// 低频包络（跟随 120Hz 以下的能量）
    env: f32,
    /// 低频声道的低通状态
    lp: [f32; 2],
}

impl DynamicBass {
    /// 把缓冲拆成「低频」和「其余」，低频按包络动态增益后加回。
    #[inline]
    fn process(
        &mut self,
        buf: &mut [f32],
        channels: usize,
        amount: f32,
        sample_rate: f32,
    ) {
        if amount <= 0.001 {
            return;
        }
        // 120Hz 一阶低通系数
        let rc = 1.0 / (2.0 * PI * 120.0);
        let dt = 1.0 / sample_rate;
        let alpha = dt / (rc + dt);
        // 包络跟随：攻击快（10ms）、释放慢（120ms），底鼓一响就跟上
        let attack = 1.0 - (-dt / 0.010).exp();
        let release = 1.0 - (-dt / 0.120).exp();
        // 最大提升 +9dB（amount=1 时）
        let max_boost = 10f32.powf(9.0 * amount / 20.0) - 1.0;

        let frames = buf.len() / channels;
        for f in 0..frames {
            let base = f * channels;
            for ch in 0..channels.min(2) {
                let x = buf[base + ch];
                // 一阶低通拿到低频分量
                self.lp[ch] += alpha * (x - self.lp[ch]);
                let low = self.lp[ch];
                // 包络只看绝对值
                let rect = low.abs();
                let coef = if rect > self.env { attack } else { release };
                self.env += coef * (rect - self.env);

                // 提升量随包络走：安静段落不提升
                let drive = (self.env * 8.0).min(1.0);
                buf[base + ch] = x + low * max_boost * drive;
            }
        }
    }

    fn reset(&mut self) {
        self.env = 0.0;
        self.lp = [0.0; 2];
    }
}

/// 谐波激励：给高频加少量偶次/奇次谐波，让细节"更亮"。
///
/// 做法是经典的「高通 → 软饱和 → 按量混回」。不做全带饱和，因为那会把
/// 中低频一起弄脏；只激励 3kHz 以上，正好是齿音和镲片的区域。
#[derive(Clone, Copy, Default)]
struct Exciter {
    hp_prev_in: [f32; 2],
    hp_prev_out: [f32; 2],
}

impl Exciter {
    #[inline]
    fn process(&mut self, buf: &mut [f32], channels: usize, amount: f32) {
        if amount <= 0.001 {
            return;
        }
        // 3kHz 一阶高通（固定 48k 近似，足够听感）
        let r = 0.98;
        let frames = buf.len() / channels;
        // 混合比例：最多 30% 谐波，再多就变成失真了
        let mix = amount * 0.30;
        for f in 0..frames {
            let base = f * channels;
            for ch in 0..channels.min(2) {
                let x = buf[base + ch];
                let hp = r * (self.hp_prev_out[ch] + x - self.hp_prev_in[ch]);
                self.hp_prev_in[ch] = x;
                self.hp_prev_out[ch] = hp;
                // 软饱和（tanh 近似），只在超过阈值时产生谐波
                let driven = (hp * 3.0).tanh() / 3.0;
                buf[base + ch] = x + (driven - hp * 0.2) * mix;
            }
        }
    }

    fn reset(&mut self) {
        self.hp_prev_in = [0.0; 2];
        self.hp_prev_out = [0.0; 2];
    }
}

/// 动态压缩：向下压缩，让响的地方收一点、整体更"稳"。
///
/// 用软拐点（soft knee）+ 立体声联动（两声道用同一个增益），
/// 否则大音量时声像会向响的那边偏。
/// 附带**自动补偿增益（auto makeup）**：旧实现只往下压不补电平（amount=0.55 时阈值 -12.6dB、
/// 压缩比 3.1:1，叠加 EQ 预衰减让整体响度掉近 10dB）。按 `amount × 6.5 dB` 补偿后，
/// 压缩主要收敛动态峰值、不再把整首歌平均音量拉低。
#[derive(Clone, Copy)]
struct Compressor {
    /// 包络跟随器（线性幅度）
    env: f32,
}

impl Default for Compressor {
    fn default() -> Self {
        Self { env: 0.0 }
    }
}

impl Compressor {
    #[inline]
    fn process(&mut self, buf: &mut [f32], channels: usize, amount: f32, sample_rate: f32) {
        if amount <= 0.001 {
            return;
        }
        // 阈值：amount 越大压得越低（-6dB → -18dB）
        let threshold_db = -6.0 - amount * 12.0;
        let makeup = 10f32.powf((amount * 6.5) / 20.0);
        // 比率：2:1 → 4:1
        let ratio = 2.0 + amount * 2.0;
        // 拐点宽度**必须用 dB**（上面的 over 就是 dB）。
        // 之前写 0.15 当成"线性域宽度"，实际只有 0.15 dB ——
        // 等于硬拐点，听感上是突兀的"一超阈值立刻闷下来"。
        // 6 dB 是压缩器的常见取值，过渡自然。
        let knee_db = 6.0;
        let attack = 1.0 - (-1.0 / (0.008 * sample_rate)).exp();
        let release = 1.0 - (-1.0 / (0.150 * sample_rate)).exp();

        let frames = buf.len() / channels;
        for f in 0..frames {
            let base = f * channels;
            // 峰值检波（跨声道取最大，保证声像不偏移）
            let mut peak = 0.0f32;
            for ch in 0..channels {
                peak = peak.max(buf[base + ch].abs());
            }
            let coef = if peak > self.env { attack } else { release };
            self.env += coef * (peak - self.env);

            // 软拐点增益计算（dB 域，拐点上下平滑过渡）
            let env_db = 20.0 * self.env.max(1e-6).log10();
            let over = env_db - threshold_db;
            let slope = 1.0 / ratio - 1.0;
            let gain_db = if over <= -knee_db {
                0.0
            } else if over >= knee_db {
                over * slope
            } else {
                // 二次插值，保证拐点处连续且一阶导连续
                let t = over + knee_db;
                slope * t * t / (4.0 * knee_db)
            };
            let gain = 10f32.powf(gain_db / 20.0) * makeup;
            for ch in 0..channels {
                buf[base + ch] *= gain;
            }
        }
    }

    fn reset(&mut self) {
        self.env = 0.0;
    }
}

/// 立体声加宽：mid/side 处理，side 乘一个系数。
///
/// 只对立体声有意义；单声道源会被跳过（side 恒为 0，加宽只会变小声）。
/// 加宽时 side 增益上去但**mid 也要略降**，否则整体响度会冲上去。
#[derive(Clone, Copy, Default)]
struct StereoWidth;

impl StereoWidth {
    #[inline]
    fn process(buf: &mut [f32], channels: usize, factor: f32) {
        if channels < 2 || (factor - 1.0).abs() < 0.001 {
            return;
        }
        // side 最多放大到 2 倍；同时 mid 按比例补偿，保持感知响度
        let side_gain = factor;
        let mid_gain = 1.0 / (1.0 + (factor - 1.0) * 0.35);
        let frames = buf.len() / channels;
        for f in 0..frames {
            let base = f * channels;
            let l = buf[base];
            let r = buf[base + 1];
            let mid = (l + r) * 0.5;
            let side = (l - r) * 0.5;
            let m = mid * mid_gain;
            let s = side * side_gain;
            buf[base] = m + s;
            buf[base + 1] = m - s;
        }
    }
}

/// 单声道下混 + 左右平衡。
///
/// 🔴 **顺序不能颠倒：mono 必须先于 balance。**
///    反过来（先平衡再下混）会把已偏到一侧的信号平均回两侧，
///    等于把平衡旋钮的作用完全抹掉 —— 用户听到「拧了没反应」。
///
/// 下混为什么不是简单平均：
///   简单 `(L+R)/2` 对立体声素材会掉 6dB，而且遇到反相内容会互相抵消（直接消音）。
///   这里按这种做法，先折叠再让平衡作用在折叠后的信号上：
///   折叠用 `L+R` 后乘 0.5 保持电平，反相内容归零是物理事实、不是 bug。
///
/// 平衡为什么用「衰减对侧」而不是「放大本侧」：
///   放大本侧会让已经接近满刻度的素材削波。衰减对侧永远安全，
///   居中时增益恒为 1.0 → 不开关时完全旁路、比特完美不受影响。
struct MonoBalance;

impl MonoBalance {
    #[inline]
    fn process(buf: &mut [f32], channels: usize, mono: bool, balance: f32) {
        if channels < 2 {
            // 单声道输出：mono 无事可做，平衡也无从谈起（只有一个物理声道）
            return;
        }
        let centered = (balance - 0.5).abs() < 0.001;
        if !mono && centered {
            return; // 完全旁路，一个样本都不碰
        }
        // 等功率平衡：balance=0.5 → 两侧都是 1.0；推到边缘 → 对侧衰减到 0
        // 用 cos/sin 而不是线性，中段听感更均匀（和 crossfade 同一套曲线思路）
        let (lg, rg) = if centered {
            (1.0, 1.0)
        } else {
            let theta = balance.clamp(0.0, 1.0) * std::f32::consts::FRAC_PI_2;
            (theta.cos(), theta.sin())
        };
        let frames = buf.len() / channels;
        for f in 0..frames {
            let base = f * channels;
            let mut l = buf[base];
            let mut r = buf[base + 1];
            if mono {
                // 折叠：L+R 的一半。反相素材会归零，这是下混的固有性质。
                let m = (l + r) * 0.5;
                l = m;
                r = m;
            }
            buf[base] = l * lg;
            buf[base + 1] = r * rg;
        }
    }
}

/// Schroeder 混响：4 个并联梳状 + 2 个串联全通。
///
/// 经典配置，够用且便宜。延时长度按 44.1kHz 的经典值（单位：样本），
/// 其它采样率按比例缩放 —— 否则采样率一变，混响的"房间大小"就变了。
struct Reverb {
    combs: [Comb; 4],
    allpasses: [AllPass; 2],
    sample_rate: f32,
}

#[derive(Clone)]
struct Comb {
    buf: Vec<f32>,
    idx: usize,
    store: f32,
}

impl Comb {
    fn new(len: usize) -> Self {
        Self {
            buf: vec![0.0; len.max(1)],
            idx: 0,
            store: 0.0,
        }
    }

    /// 反馈梳状：输出 = 缓冲值，缓冲写入 = 输入 + 输出 × 反馈
    #[inline]
    fn process(&mut self, x: f32, feedback: f32, damp: f32) -> f32 {
        let y = self.buf[self.idx];
        // 一阶低通做高频阻尼（真实房间高频衰减更快）
        self.store = y * (1.0 - damp) + self.store * damp;
        self.buf[self.idx] = x + self.store * feedback;
        self.idx = (self.idx + 1) % self.buf.len();
        y
    }

    fn reset(&mut self) {
        self.buf.fill(0.0);
        self.idx = 0;
        self.store = 0.0;
    }
}

#[derive(Clone)]
struct AllPass {
    buf: Vec<f32>,
    idx: usize,
}

impl AllPass {
    fn new(len: usize) -> Self {
        Self {
            buf: vec![0.0; len.max(1)],
            idx: 0,
        }
    }

    #[inline]
    fn process(&mut self, x: f32, g: f32) -> f32 {
        let delayed = self.buf[self.idx];
        let out = -x + delayed;
        self.buf[self.idx] = x + delayed * g;
        self.idx = (self.idx + 1) % self.buf.len();
        out
    }

    fn reset(&mut self) {
        self.buf.fill(0.0);
        self.idx = 0;
    }
}

impl Reverb {
    fn new(sample_rate: f32) -> Self {
        let scale = sample_rate / 44_100.0;
        let s = |n: usize| ((n as f32 * scale) as usize).max(1);
        Self {
            // 经典 Freeverb 的梳状延时（单位样本 @44.1k）
            combs: [
                Comb::new(s(1116)),
                Comb::new(s(1188)),
                Comb::new(s(1277)),
                Comb::new(s(1356)),
            ],
            allpasses: [AllPass::new(s(556)), AllPass::new(s(441))],
            sample_rate,
        }
    }

    #[inline]
    fn process(&mut self, buf: &mut [f32], channels: usize, amount: f32) {
        if amount <= 0.001 {
            return;
        }
        // 衰减越大尾越长；反馈限制在 0.9 以下保证稳定
        let feedback = 0.70 + amount * 0.19;
        let damp = 0.25;
        let wet = amount * 0.55;
        let dry = 1.0 - amount * 0.25;

        let frames = buf.len() / channels;
        for f in 0..frames {
            let base = f * channels;
            // 用左右声道平均作为混响输入（单声道混响，避免相位差过大）
            let x = if channels >= 2 {
                (buf[base] + buf[base + 1]) * 0.5
            } else {
                buf[base]
            };
            let mut acc = 0.0f32;
            for comb in self.combs.iter_mut() {
                acc += comb.process(x, feedback, damp);
            }
            acc *= 0.25;
            for ap in self.allpasses.iter_mut() {
                acc = ap.process(acc, 0.5);
            }
            if channels >= 2 {
                buf[base] = buf[base] * dry + acc * wet;
                buf[base + 1] = buf[base + 1] * dry + acc * wet;
            } else {
                buf[base] = buf[base] * dry + acc * wet;
            }
        }
        let _ = self.sample_rate;
    }

    fn reset(&mut self) {
        for c in self.combs.iter_mut() {
            c.reset();
        }
        for a in self.allpasses.iter_mut() {
            a.reset();
        }
    }
}

/// 整条动态处理链
pub struct DynamicsProcessor {
    high: OnePoleHigh,
    bass: DynamicBass,
    exciter: Exciter,
    comp: Compressor,
    reverb: Reverb,
    cached_rate: f32,
    /// 次声滤波的高通系数（随采样率变）
    subsonic_r: f32,
}

impl DynamicsProcessor {
    pub fn new(sample_rate: f32) -> Self {
        Self {
            high: OnePoleHigh::default(),
            bass: DynamicBass::default(),
            exciter: Exciter::default(),
            comp: Compressor::default(),
            reverb: Reverb::new(sample_rate),
            cached_rate: sample_rate,
            subsonic_r: 0.0,
        }
    }

    /// seek/换歌后清状态。包络和延迟线必须清，否则新位置会被旧包络拖累。
    pub fn reset(&mut self) {
        self.high.reset();
        self.bass.reset();
        self.exciter.reset();
        self.comp.reset();
        self.reverb.reset();
    }

    /// 就地处理交错缓冲。全关时是一次原子读就返回。
    pub fn process(
        &mut self,
        buf: &mut [f32],
        channels: usize,
        sample_rate: f32,
        params: &DynamicsParams,
    ) {
        if channels == 0 || buf.is_empty() {
            return;
        }
        let snap = params.snapshot();
        if !DynamicsParams::stage_active(&snap) {
            return;
        }
        // 采样率变了要重建混响延时（否则房间大小会变）
        if self.cached_rate != sample_rate {
            self.cached_rate = sample_rate;
            self.reverb = Reverb::new(sample_rate);
            self.subsonic_r = 0.0;
        }
        // 20Hz 一阶高通系数
        if self.subsonic_r == 0.0 && sample_rate > 0.0 {
            let rc = 1.0 / (2.0 * PI * 20.0);
            let dt = 1.0 / sample_rate;
            self.subsonic_r = rc / (rc + dt);
        }

        if snap.subsonic {
            let r = self.subsonic_r;
            self.high.ensure_channels(channels);
            let frames = buf.len() / channels;
            for f in 0..frames {
                let base = f * channels;
                for ch in 0..channels {
                    let x = buf[base + ch];
                    buf[base + ch] = self.high.process(ch, x, r);
                }
            }
        }

        self.bass
            .process(buf, channels, snap.dynamic_bass, sample_rate);
        self.exciter.process(buf, channels, snap.exciter);
        self.comp.process(buf, channels, snap.compress, sample_rate);
        // 🔴 顺序：宽度 → (mono + 平衡) → 混响。
        //    宽度必须在前：它靠 mid/side 运算，mono 折叠后就只剩 mid，
        //    再算宽度等于无效（用户会觉得「宽度旋钮和单声道打架」）。
        //    混响在最后：让湿声也跟随单声道/平衡，符合"整条链的输出"直觉。
        StereoWidth::process(buf, channels, snap.width);
        MonoBalance::process(buf, channels, snap.mono, snap.balance);
        self.reverb.process(buf, channels, snap.reverb);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_off_is_a_passthrough() {
        let mut p = DynamicsProcessor::new(48_000.0);
        let params = DynamicsParams::new();
        let mut buf = vec![0.5f32, -0.25, 0.125, -0.0625];
        let orig = buf.clone();
        p.process(&mut buf, 2, 48_000.0, &params);
        assert_eq!(buf, orig);
    }

    #[test]
    fn subsonic_removes_dc() {
        let mut p = DynamicsProcessor::new(48_000.0);
        let params = DynamicsParams::new();
        params.set_subsonic(true);
        // 纯直流：20Hz 高通应该把它衰减到接近 0
        let mut buf = vec![1.0f32; 48_000 * 2];
        p.process(&mut buf, 2, 48_000.0, &params);
        // 取后半段（滤器已稳定）
        let late = &buf[40_000..];
        let peak = late.iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(peak < 0.05, "直流未被滤掉: {peak}");
    }

    #[test]
    fn width_at_100_percent_is_neutral() {
        let mut buf = vec![0.4f32, -0.2, 0.1, -0.05];
        let orig = buf.clone();
        StereoWidth::process(&mut buf, 2, 1.0);
        assert_eq!(buf, orig);
    }

    #[test]
    fn width_widens_the_side_channel() {
        let mut buf = vec![0.5f32, 0.1];
        StereoWidth::process(&mut buf, 2, 1.5);
        // side 变大 → 左右差变大
        let before = 0.5 - 0.1;
        let after = buf[0] - buf[1];
        assert!(after > before, "没变宽: {before} → {after}");
    }

    #[test]
    fn compressor_reduces_loud_signal() {
        let mut c = Compressor::default();
        let mut buf = vec![0.9f32; 48_000 * 2];
        c.process(&mut buf, 2, 1.0, 48_000.0);
        let late = &buf[40_000..];
        let peak = late.iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(peak < 0.9, "没压下来: {peak}");
        assert!(peak > 0.2, "压太狠了: {peak}");
    }

    #[test]
    fn compressor_makeup_keeps_sine_loudness_close_to_input() {
        let mut c = Compressor::default();
        let n = 48_000;
        let mut buf: Vec<f32> = (0..n)
            .flat_map(|i| {
                let s = (2.0 * PI * 1000.0 * i as f32 / 48_000.0).sin() * 0.45;
                [s, s]
            })
            .collect();
        let raw_rms = (buf.iter().map(|x| x * x).sum::<f32>() / buf.len() as f32).sqrt();
        c.process(&mut buf, 2, 0.55, 48_000.0);
        let late = &buf[48_000..];
        let out_rms = (late.iter().map(|x| x * x).sum::<f32>() / late.len() as f32).sqrt();
        let ratio_db = 20.0 * (out_rms / raw_rms).log10();
        assert!(ratio_db.abs() < 2.5, "压缩补偿后平均响度不应明显掉/冲，实际 {ratio_db:.2} dB");
    }

    #[test]
    fn dynamic_bass_boosts_low_energy_only() {
        let mut bass = DynamicBass::default();
        // 100Hz 正弦（低频），应该被提升
        let n = 4800;
        let mut buf = Vec::with_capacity(n * 2);
        for i in 0..n {
            let v = (2.0 * PI * 100.0 * i as f32 / 48_000.0).sin() * 0.3;
            buf.push(v);
            buf.push(v);
        }
        let before = buf.iter().fold(0.0f32, |a, b| a.max(b.abs()));
        bass.process(&mut buf, 2, 1.0, 48_000.0);
        let after = buf.iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(after > before, "低频没被提升: {before} → {after}");
    }

    #[test]
    fn reverb_adds_tail_after_input_stops() {
        let mut p = DynamicsProcessor::new(48_000.0);
        let params = DynamicsParams::new();
        params.set_reverb(0.8);
        // 一段短脉冲后接静音
        let mut buf = vec![0.0f32; 48_000 * 2];
        for i in 0..2000 {
            buf[i * 2] = 0.5;
            buf[i * 2 + 1] = 0.5;
        }
        p.process(&mut buf, 2, 48_000.0, &params);
        // 脉冲结束之后应该还有残余混响能量
        let tail = &buf[20_000..40_000];
        let energy = tail.iter().map(|v| v * v).sum::<f32>();
        assert!(energy > 1e-6, "没有混响尾巴: {energy}");
    }

    #[test]
    fn reset_clears_reverb_tail() {
        let mut p = DynamicsProcessor::new(48_000.0);
        let params = DynamicsParams::new();
        params.set_reverb(0.9);
        let mut buf = vec![0.3f32; 4000];
        p.process(&mut buf, 2, 48_000.0, &params);
        p.reset();
        let mut silent = vec![0.0f32; 4000];
        p.process(&mut silent, 2, 48_000.0, &params);
        assert!(silent.iter().all(|v| v.abs() < 1e-4), "reset 后仍有残留");
    }

    // ---- 可听度测试 ----
    //
    // 这一组的目的不是"功能存在"，而是"**听得出变化**"。
    // 每块都量化成 dB 或相关系数差异，太弱的就算调校失败。

    /// 生成一段测试信号：低频 + 中频 + 高频的混合（接近真实音乐）
    fn musical_block(n: usize, sample_rate: f32) -> Vec<f32> {
        let mut out = Vec::with_capacity(n * 2);
        for i in 0..n {
            let t = i as f32 / sample_rate;
            let v = 0.28 * (2.0 * PI * 80.0 * t).sin()      // 低频
                + 0.18 * (2.0 * PI * 900.0 * t).sin()       // 中频
                + 0.10 * (2.0 * PI * 6000.0 * t).sin();     // 高频
            out.push(v);
            out.push(v * 0.9);
        }
        out
    }

    fn rms(buf: &[f32]) -> f32 {
        if buf.is_empty() {
            return 0.0;
        }
        (buf.iter().map(|v| v * v).sum::<f32>() / buf.len() as f32).sqrt()
    }

    fn db(x: f32) -> f32 {
        20.0 * x.max(1e-9).log10()
    }

    #[test]
    fn dynamic_bass_is_audible() {
        let mut buf = musical_block(48_000, 48_000.0);
        let before = rms(&buf);
        let mut p = DynamicsProcessor::new(48_000.0);
        let params = DynamicsParams::new();
        params.set_dynamic_bass(1.0);
        p.process(&mut buf, 2, 48_000.0, &params);
        let delta = db(rms(&buf)) - db(before);
        println!("动态低频提升: {delta:.2} dB");
        // 拉满时应该有明显的低频冲击感（整体 RMS 提升 1dB 以上）
        assert!(delta > 1.0, "动态低频太弱，只提升 {delta:.2} dB");
        assert!(delta < 12.0, "动态低频过载，提升 {delta:.2} dB");
    }

    #[test]
    fn exciter_is_audible() {
        let mut buf = musical_block(48_000, 48_000.0);
        let mut p = DynamicsProcessor::new(48_000.0);
        let params = DynamicsParams::new();
        params.set_exciter(1.0);
        p.process(&mut buf, 2, 48_000.0, &params);
        let orig = musical_block(48_000, 48_000.0);
        // 逐样本差异：谐波激励应该让波形有可见变化（不只是缩放）
        let diff = orig
            .iter()
            .zip(buf.iter())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        println!("谐波激励最大改动: {diff:.4}（信号峰值约 0.56）");
        assert!(diff > 0.02, "谐波激励太弱，最大改动只有 {diff:.4}");
    }

    #[test]
    fn compressor_is_audible_on_loud_material() {
        let mut buf = musical_block(48_000, 48_000.0);
        // 拉大到接近满刻度，压缩才该起作用
        for v in buf.iter_mut() {
            *v *= 2.0;
        }
        // 只测**稳态**：包络跟随有 8ms 攻击时间，起始段还没压下来。
        // 取后 80% 的段落计算峰值。
        let steady = (48_000 / 5) * 2; // 跳过前 200ms
        let before_peak = buf[steady..].iter().fold(0.0f32, |a, b| a.max(b.abs()));
        let mut p = DynamicsProcessor::new(48_000.0);
        let params = DynamicsParams::new();
        params.set_compress(1.0);
        p.process(&mut buf, 2, 48_000.0, &params);
        let after_peak = buf[steady..].iter().fold(0.0f32, |a, b| a.max(b.abs()));
        let reduce = db(before_peak) - db(after_peak);
        println!("压缩量: {reduce:.2} dB（输入峰值 {:.2} dBFS）", db(before_peak));
        assert!(reduce > 2.0, "压缩太弱，只压了 {reduce:.2} dB");
        assert!(reduce < 24.0, "压缩过狠，压了 {reduce:.2} dB");
    }

    #[test]
    fn width_is_audible() {
        let mut buf = musical_block(48_000, 48_000.0);
        // 计算原始 side 能量
        let side_energy = |b: &[f32]| {
            b.chunks(2)
                .map(|c| {
                    let s = (c[0] - c[1]) * 0.5;
                    s * s
                })
                .sum::<f32>()
        };
        let before = side_energy(&buf);
        let mut p = DynamicsProcessor::new(48_000.0);
        let params = DynamicsParams::new();
        params.set_width(1.8);
        p.process(&mut buf, 2, 48_000.0, &params);
        let after = side_energy(&buf);
        let ratio = (after / before.max(1e-9)).sqrt();
        // 1.8 倍加宽应该让 side 明显变大（mid_gain 会略微补偿）
        println!("立体声加宽: side 放大 {ratio:.2} 倍");
        assert!(ratio > 1.3, "加宽太弱，side 只放大 {ratio:.2} 倍");
    }

    #[test]
    fn reverb_is_audible_after_the_note_stops() {
        let sr = 48_000.0;
        let mut p = DynamicsProcessor::new(sr);
        let params = DynamicsParams::new();
        params.set_reverb(1.0);
        // 0.2 秒音符 + 0.8 秒静音
        let n = (sr * 1.0) as usize;
        let mut buf = vec![0.0f32; n * 2];
        for i in 0..(sr * 0.2) as usize {
            let v = 0.5 * (2.0 * PI * 440.0 * i as f32 / sr).sin();
            buf[i * 2] = v;
            buf[i * 2 + 1] = v;
        }
        p.process(&mut buf, 2, sr, &params);
        // 音符停止后的尾巴（0.3s ~ 0.8s）应该有可观能量
        let tail = &buf[(sr * 0.3) as usize * 2..(sr * 0.8) as usize * 2];
        let tail_rms = rms(tail);
        let tail_db = db(tail_rms);
        println!("混响尾巴: {tail_db:.1} dBFS");
        assert!(
            tail_db > -50.0,
            "混响尾巴太弱（听不出来），只有 {tail_db:.1} dBFS"
        );
    }

    // ---------------------------------------------------------- P3 mono / 平衡

    /// 居中 + 不开 mono → 一个样本都不许改（比特完美）。
    #[test]
    fn mono_balance_center_is_bit_exact() {
        let mut p = DynamicsProcessor::new(48_000.0);
        let params = DynamicsParams::new();
        let orig = vec![0.3f32, -0.7, 0.11, -0.02, 0.9, -0.9];
        let mut buf = orig.clone();
        p.process(&mut buf, 2, 48_000.0, &params);
        assert_eq!(buf, orig, "默认参数必须完全旁路");
    }

    /// mono：左右折成同一个值。
    #[test]
    fn mono_folds_left_and_right() {
        let mut p = DynamicsProcessor::new(48_000.0);
        let params = DynamicsParams::new();
        params.set_mono(true);
        let mut buf = vec![0.8f32, 0.2, -0.4, 0.6];
        p.process(&mut buf, 2, 48_000.0, &params);
        // (0.8+0.2)/2 = 0.5；( -0.4+0.6)/2 = 0.1
        assert!((buf[0] - 0.5).abs() < 1e-6);
        assert!((buf[1] - 0.5).abs() < 1e-6);
        assert!((buf[2] - 0.1).abs() < 1e-6);
        assert!((buf[3] - 0.1).abs() < 1e-6);
    }

    /// 反相素材在 mono 下会归零 —— 这是下混的物理事实，不是 bug。
    #[test]
    fn mono_cancels_out_of_phase_content() {
        let mut p = DynamicsProcessor::new(48_000.0);
        let params = DynamicsParams::new();
        params.set_mono(true);
        let mut buf = vec![0.5f32, -0.5];
        p.process(&mut buf, 2, 48_000.0, &params);
        assert!(buf[0].abs() < 1e-6 && buf[1].abs() < 1e-6);
    }

    /// 全右：左声道衰减到 0，右声道保持原值（等功率曲线在端点给 0 / 1）。
    #[test]
    fn balance_full_right_mutes_left() {
        let mut p = DynamicsProcessor::new(48_000.0);
        let params = DynamicsParams::new();
        params.set_balance(1.0);
        let mut buf = vec![0.5f32, 0.5];
        p.process(&mut buf, 2, 48_000.0, &params);
        assert!(buf[0].abs() < 1e-5, "左应被静音，实际 {}", buf[0]);
        assert!((buf[1] - 0.5).abs() < 1e-5, "右应保持，实际 {}", buf[1]);
    }

    /// 全左：右声道衰减到 0。
    #[test]
    fn balance_full_left_mutes_right() {
        let mut p = DynamicsProcessor::new(48_000.0);
        let params = DynamicsParams::new();
        params.set_balance(0.0);
        let mut buf = vec![0.5f32, 0.5];
        p.process(&mut buf, 2, 48_000.0, &params);
        assert!((buf[0] - 0.5).abs() < 1e-5);
        assert!(buf[1].abs() < 1e-5);
    }

    /// 🔴 顺序约束：mono 必须先于 balance。
    /// 若反过来（先平衡再折叠），输出会是折叠后的居中值，
    /// 平衡旋钮等于白拧。这里锁死「mono + 全右 → 右保留、左静音」。
    #[test]
    fn mono_then_balance_keeps_balance_effective() {
        let mut p = DynamicsProcessor::new(48_000.0);
        let params = DynamicsParams::new();
        params.set_mono(true);
        params.set_balance(1.0);
        let mut buf = vec![0.8f32, 0.2];
        p.process(&mut buf, 2, 48_000.0, &params);
        assert!(buf[0].abs() < 1e-5, "左应静音（说明 balance 在 mono 之后生效）");
        assert!((buf[1] - 0.5).abs() < 1e-5, "右应是折叠值 0.5");
    }

    /// 单声道输出（channels=1）时 mono/平衡都该安全跳过，不 panic、不改数据。
    #[test]
    fn mono_balance_safe_on_mono_output() {
        let mut p = DynamicsProcessor::new(48_000.0);
        let params = DynamicsParams::new();
        params.set_mono(true);
        params.set_balance(0.0);
        let orig = vec![0.3f32, 0.4, 0.5];
        let mut buf = orig.clone();
        p.process(&mut buf, 1, 48_000.0, &params);
        assert_eq!(buf, orig);
    }
}
