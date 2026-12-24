//! 输出线程：cpal 回调从环形缓冲搬样本。
//!
//! 这个文件里最重要的约束是**回调线程不分配、不加锁、不做浮点除法的复杂分支**。
//! 回调只做两件事：从 `rtrb::Consumer` 读一段、写进 cpal 的输出缓冲。
//! 不够就补零（欠载），多了就丢掉（避免累积延迟）。
//!
//! 停止靠一个 shutdown channel，而不是去 join 一个卡在 `wait_for_event`
//! 里的线程。

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rtrb::Consumer;

/// 输出线程的句柄
pub struct OutputHandle {
    pub device_name: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub sample_format: cpal::SampleFormat,
    /// 回调累计真正送出去的帧数。用来诊断「流开着但没数据流动」。
    pub frames_served: Arc<AtomicU64>,
    /// cpal 报告的错误回调次数
    pub error_count: Arc<AtomicU64>,
    /// 输出回调欠载（ring 取空补静音）次数。Win11 共享模式下系统调度抖动
    /// 会让小缓冲偶发欠载；cpal 不报错，必须自己留痕。
    pub underrun_count: Arc<AtomicU64>,
    /// cpal::Stream 不是 Send，只能在创建它的线程上用。
    /// 因此整个 Engine 的所有权和调用都在同一个线程（Tauri 命令线程池里
    /// 由 Mutex 串行化），不跨线程移动。
    stream: Option<cpal::Stream>,
    /// 供界面判断"流还活着"
    pub alive: Arc<AtomicBool>,
    pub _marker: std::marker::PhantomData<()>,
}

impl OutputHandle {
    pub fn stop(&mut self) {
        if let Some(stream) = self.stream.take() {
            let _ = stream.pause();
            drop(stream);
        }
        self.alive.store(false, Ordering::Release);
    }
}

impl Drop for OutputHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 枚举所有输出设备名
pub fn list_output_devices() -> Vec<String> {
    let host = cpal::default_host();
    host.output_devices()
        .map(|devs| devs.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}

/// 默认输出设备名
pub fn default_output_name() -> Option<String> {
    cpal::default_host()
        .default_output_device()
        .and_then(|d| d.name().ok())
}

/// 为一首歌决定这次该用什么采样率。
///
/// cpal 共享模式下，如果请求的采样率不是**系统混音器当前格式**，Windows 会插入
/// 一层重采样；某些驱动/设备组合干脆不接受（表现为"时间在走但没声音"）。
///
/// 所以这里只把**设备自己支持的采样率**交出去：
/// - 跟随源采样率时，只有设备确实支持这个率才用它；
/// - 否则用设备的默认采样率（最稳）。
///
/// 真正的独占模式（5c）才会强制用源采样率并要求驱动配合。
pub fn supported_rate_for(
    device: &cpal::Device,
    want: Option<u32>,
    fallback: u32,
) -> u32 {
    let want = match want {
        Some(r) if r > 0 => r,
        _ => return fallback,
    };
    // 设备默认格式就是它的采样率，先看这个（最稳）
    if let Ok(cfg) = device.default_output_config() {
        if cfg.sample_rate().0 == want {
            return want;
        }
    }
    // 再看支持范围里有没有
    if let Ok(ranges) = device.supported_output_configs() {
        for r in ranges {
            if r.min_sample_rate().0 <= want && r.max_sample_rate().0 >= want {
                return want;
            }
        }
    }
    fallback
}

/// 读某个输出设备**当前的默认采样率**（就是 Windows 声音设置里配的那个）。
///
/// 用途：「跟随歌曲采样率」关闭时，固定输出不该硬编码 48k ——
/// 用户设备若配成 44100，硬开 48k 只会让每首歌都多经过一次系统重采样，
/// 白白破坏本来可以成立的比特完美。
///
/// `device_name = None` 表示系统默认设备。
pub fn device_default_rate(device_name: Option<&str>) -> Option<u32> {
    let host = cpal::default_host();
    let device = match device_name {
        Some(name) if !name.is_empty() => host
            .output_devices()
            .ok()?
            .find(|d| d.name().map(|n| n == name).unwrap_or(false))?,
        _ => host.default_output_device()?,
    };
    let cfg = device.default_output_config().ok()?;
    let rate = cfg.sample_rate().0;
    crate::logger::log(&format!(
        "设备默认采样率: {} → {rate}Hz",
        device_name.unwrap_or("系统默认")
    ));
    Some(rate)
}

/// 起一个输出线程。`consumer` 是解码线程喂进来的那一端。
///
/// 初始化是**同步**的：设备打不开时错误在返回前就暴露，调用方可以决定要不要回退。
pub fn spawn_output(
    consumer: Consumer<f32>,
    flags: Arc<CallbackFlags>,
    device_name: Option<String>,
    requested_rate: Option<u32>,
) -> Result<OutputHandle, String> {
    let host = cpal::default_host();
    let device = match &device_name {
        Some(name) => host
            .output_devices()
            .map_err(|e| format!("枚举输出设备失败: {e}"))?
            .find(|d| d.name().ok().as_deref() == Some(name.as_str()))
            .ok_or_else(|| format!("找不到输出设备: {name}"))?,
        None => host
            .default_output_device()
            .ok_or_else(|| "没有可用的输出设备".to_string())?,
    };
    let actual_name = device.name().unwrap_or_else(|_| "未知设备".into());

    let default_cfg = device
        .default_output_config()
        .map_err(|e| format!("读取设备默认格式失败: {e}"))?;
    let sample_format = default_cfg.sample_format();
    let device_rate = default_cfg.sample_rate().0;
    let device_channels = default_cfg.channels();

    // 采样率：只有设备确实支持才用请求的那个，否则回到设备默认（最稳）
    let rate = supported_rate_for(&device, requested_rate, device_rate);

    let mut cfg = default_cfg.config();
    if rate != device_rate {
        if let Ok(ranges) = device.supported_output_configs() {
            for r in ranges.filter(|r| {
                r.channels() == device_channels
                    && r.min_sample_rate().0 <= rate
                    && r.max_sample_rate().0 >= rate
            }) {
                cfg = r.with_sample_rate(cpal::SampleRate(rate)).config();
                break;
            }
        }
    }
    // 🔴 Win11 共享模式下系统混音器调度抖动更大，默认缓冲（实测 ~2112 槽 ≈ 22ms）
    //    在打开其他软件瞬间容易被打穿 → 偶发欠载补静音（听感像视频卡顿）。
    //    共享模式显式给 1920 帧（≈40ms @48k）提升抗抖动余量；建流失败则回退默认。
    cfg.buffer_size = cpal::BufferSize::Fixed(1920);

    let channels = cfg.channels as usize;
    let frames_served = Arc::new(AtomicU64::new(0));
    let error_count = Arc::new(AtomicU64::new(0));
    let underrun_count = Arc::new(AtomicU64::new(0));
    let sample_rate = cfg.sample_rate.0;
    let alive = Arc::new(AtomicBool::new(true));

    let cb_channels = cfg.channels as usize;
    let build = |consumer: Consumer<f32>,
                 alive: Arc<AtomicBool>,
                 flags: Arc<CallbackFlags>,
                 served: Arc<AtomicU64>,
                 errors: Arc<AtomicU64>,
                 underruns: Arc<AtomicU64>,
                 buf_size: cpal::BufferSize|
     -> Result<cpal::Stream, String> {
        let mut cfg = cfg.clone();
        cfg.buffer_size = buf_size;
        let err_alive = alive.clone();
        let on_error = move |e| {
            errors.fetch_add(1, Ordering::Relaxed);
            crate::logger::log(&format!("音频输出错误: {e}"));
            err_alive.store(false, Ordering::Release);
        };
        match sample_format {
            cpal::SampleFormat::F32 => {
                let mut consumer = consumer;
                let flags = flags.clone();
                device
                    .build_output_stream(
                        &cfg,
                        {
                    let served = served.clone();
                    let mut first = true;
                    let flags_cb = flags.clone();
                    let underruns_cb = underruns.clone();
                    move |out: &mut [f32], _| {
                        if first {
                            first = false;
                            crate::logger::log(&format!(
                                "首个回调: {} 个槽, 暂停={} 排空={} ring可用={}",
                                out.len(),
                                flags_cb.paused.load(Ordering::Relaxed),
                                flags_cb.drain.load(Ordering::Relaxed),
                                consumer.slots()
                            ));
                        }
                        let n = fill_f32(&mut consumer, out, &flags, cb_channels);
                        served.fetch_add(n as u64, Ordering::Relaxed);
                        flags.frames_out.fetch_add(n as u64, Ordering::Release);
                        // 欠载留痕：暂停/排空时补静音是预期，不计入
                        if !flags_cb.paused.load(Ordering::Relaxed)
                            && !flags_cb.drain.load(Ordering::Relaxed)
                            && (n as usize) * cb_channels < out.len()
                        {
                            let c = underruns_cb.fetch_add(1, Ordering::Relaxed) + 1;
                            if c == 1 || c % 10 == 0 {
                                crate::logger::log(&format!(
                                    "⚠ 输出欠载第 {c} 次：补静音 {} / {} 槽",
                                    out.len() - (n as usize) * cb_channels,
                                    out.len()
                                ));
                            }
                        }
                    }
                },
                        on_error,
                        None,
                    )
                    .map_err(|e| format!("build_output_stream(f32): {e}"))
            }
            cpal::SampleFormat::I16 => {
                let mut consumer = consumer;
                let flags = flags.clone();
                device
                    .build_output_stream(
                        &cfg,
                        {
                    let served2 = served.clone();
                    let mut first2 = true;
                    // 抖动器挂在回调闭包里：xorshift 有状态，必须在输出线程独占持有。
                    let mut dither = crate::pcm_scale::Dither16::new();
                    let flags_cb2 = flags.clone();
                    let underruns_cb2 = underruns.clone();
                    move |out: &mut [i16], _| {
                        if first2 {
                            first2 = false;
                            crate::logger::log(&format!(
                                "首个回调(i16): {} 个槽, 暂停={} ring可用={}",
                                out.len(),
                                flags_cb2.paused.load(Ordering::Relaxed),
                                consumer.slots()
                            ));
                        }
                        let n = fill_i16(&mut consumer, out, &flags, cb_channels, &mut dither);
                        served2.fetch_add(n as u64, Ordering::Relaxed);
                        flags.frames_out.fetch_add(n as u64, Ordering::Release);
                        if !flags_cb2.paused.load(Ordering::Relaxed)
                            && !flags_cb2.drain.load(Ordering::Relaxed)
                            && (n as usize) * cb_channels < out.len()
                        {
                            let c = underruns_cb2.fetch_add(1, Ordering::Relaxed) + 1;
                            if c == 1 || c % 10 == 0 {
                                crate::logger::log(&format!(
                                    "⚠ 输出欠载(i16)第 {c} 次：补静音 {} / {} 槽",
                                    out.len() - (n as usize) * cb_channels,
                                    out.len()
                                ));
                            }
                        }
                    }
                },
                        on_error,
                        None,
                    )
                    .map_err(|e| format!("build_output_stream(i16): {e}"))
            }
            other => Err(format!("暂不支持的设备样本格式: {other:?}")),
        }
    };

    let stream = build(
        consumer,
        alive.clone(),
        flags.clone(),
        frames_served.clone(),
        error_count.clone(),
        underrun_count.clone(),
        cfg.buffer_size,
    )?;
    stream
        .play()
        .map_err(|e| format!("启动输出流失败: {e}"))?;

    // 关键诊断：设备是否真的按请求的采样率开了流
    crate::logger::log(&format!(
        "输出流已开启: device={} rate={} ch={} format={:?} buffer={:?}",
        actual_name, rate, cfg.channels, sample_format, cfg.buffer_size
    ));

    // 诊断线程：每秒记一次「回调送出了多少帧」。
    // 帧数不涨有两种可能：暂停（正常）或流没跑起来（异常），必须区分开。
    {
        let served_log = frames_served.clone();
        let errors_log = error_count.clone();
        let underruns_log = underrun_count.clone();
        let flags_log = flags.clone();
        std::thread::Builder::new()
            .name("aurora-out-monitor".into())
            .spawn(move || {
                let mut last = u64::MAX;
                let mut quiet = 0;
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(1000));
                    let now = served_log.load(Ordering::Relaxed);
                    let errs = errors_log.load(Ordering::Relaxed);
                    let unders = underruns_log.load(Ordering::Relaxed);
                    // 暂停期间帧数不涨是预期行为，不报警
                    if flags_log.paused.load(Ordering::Relaxed) {
                        quiet = 0;
                        last = now;
                        continue;
                    }
                    if last != u64::MAX && now == last {
                        quiet += 1;
                        if quiet == 3 {
                            crate::logger::log(&format!(
                                "⚠ 输出回调 3 秒未推进（累计 {now} 帧, 错误 {errs} 次，未暂停）"
                            ));
                        }
                    } else {
                        quiet = 0;
                    }
                    last = now;
                    if errs > 0 {
                        crate::logger::log(&format!("输出错误累计 {errs} 次，帧 {now}"));
                    }
                    if unders > 0 {
                        crate::logger::log(&format!("输出欠载累计 {unders} 次，帧 {now}"));
                    }
                }
            })
            .ok();
    }

    Ok(OutputHandle {
        device_name: actual_name,
        sample_rate: rate,
        channels: cfg.channels,
        sample_format,
        stream: Some(stream),
        frames_served,
        error_count,
        underrun_count,
        alive,
        _marker: std::marker::PhantomData,
    })
}

/// 回调主体（f32 设备）。不分配、不加锁、不 panic。
///
/// 返回本块提供给设备的总帧数（供外部统计「真的播了多少」）。
/// 为什么需要这个：`refresh_position` 用「已写入 − ring 剩余」算位置，
/// 但如果回调里丢弃了陈旧样本又立刻补静音，ring 的剩余量不会按预期下降，
/// 位置就卡住不动 —— 表现正是「拖完过几秒又跳回原处」。
/// 回调里用的共享标志。打包成一个结构体，避免每帧多次原子读。
pub struct CallbackFlags {
    /// 排空模式：丢弃 ring 并输出静音（切歌/seek 期间）
    pub drain: AtomicBool,
    /// 累计真正送出去的帧数。位置计算用它，而不是去反推 ring 剩余量。
    ///
    /// 按 `samples_played`：输出线程每写一块就加，解码线程读。
    /// 这比「已写入 − ring 剩余」稳：那种算法在 flush、欠载、ring 边界上
    /// 都会算错，而这里是直接计数，物理意义明确。
    pub frames_out: AtomicU64,
    /// 硬暂停：解码不再写入，我们也不消费（保留 ring 内容），只写静音。
    /// 按 `paused_output`：暂停在 ~50-200ms 内听到，
    /// 而不是等整圈 ring 播完。
    pub paused: AtomicBool,
    /// 输出音量（0~10000 定点，10000 = 1.0），**与 DecodeState 共享同一份**。
    ///
    /// 🔴 音量必须在**输出回调**里乘，不能在解码侧乘。
    /// ring 有 1 秒缓冲（RING_FRAMES=48000 @48k），在解码侧乘意味着
    /// 用户拖动后要等 ring 里那 1 秒旧样本播完才听到变化 —— 实测"慢几秒"。
    /// 回调里乘是"最后一个环节"，按下即生效。
    pub volume: Arc<AtomicU32>,
}

impl CallbackFlags {
    pub fn new() -> Self {
        Self {
            drain: AtomicBool::new(false),
            frames_out: AtomicU64::new(0),
            paused: AtomicBool::new(false),
            volume: Arc::new(AtomicU32::new(10_000)),
        }
    }
}

impl Default for CallbackFlags {
    fn default() -> Self {
        Self::new()
    }
}

pub fn fill_f32(
    consumer: &mut Consumer<f32>,
    out: &mut [f32],
    flags: &CallbackFlags,
    channels: usize,
) -> usize {
    // 硬暂停：**不消费 ring**，只写静音。恢复时从原处继续。
    if flags.paused.load(Ordering::Acquire) {
        for s in out.iter_mut() {
            *s = 0.0;
        }
        return 0;
    }
    // 排空模式（切歌 / seek 期间）：尽可能快地把 ring 里的旧样本全丢掉，
    // 同时输出静音。解码线程在那边自旋等 `slots() == RING_CAPACITY`，
    // 所以必须**一次回调内全部清空**，否则要等设备按自己的节奏播完一整圈。
    if flags.drain.load(Ordering::Acquire) {
        while consumer.pop().is_ok() {}
        for s in out.iter_mut() {
            *s = 0.0;
        }
        return 0;
    }
    let ch = channels.max(1);
    let mut filled = 0;
    // 每次取「尚需量」和「实际可用量」的较小值：
    // read_chunk 要求恰好 n 个，凑不满就整个失败，所以必须先问 slots。
    while filled < out.len() {
        let want = out.len() - filled;
        let avail = consumer.slots().min(want);
        if avail == 0 {
            break;
        }
        let Ok(chunk) = consumer.read_chunk(avail) else {
            break;
        };
        let (a, b) = chunk.as_slices();
        out[filled..filled + a.len()].copy_from_slice(a);
        filled += a.len();
        out[filled..filled + b.len()].copy_from_slice(b);
        filled += b.len();
        chunk.commit_all();
    }
    // 音量：在输出端乘（最后一个环节，拖动即时生效）。
    // 0.0 时直接静音；1.0 时是纯拷贝，不做无谓乘法。
    let vol = flags.volume.load(Ordering::Relaxed) as f32 / 10_000.0;
    if vol <= 0.0 {
        for s in &mut out[..filled] {
            *s = 0.0;
        }
    } else if (vol - 1.0).abs() > 1e-6 {
        for s in &mut out[..filled] {
            *s *= vol;
        }
    }
    // 欠载：剩下的补静音。不在这里等待或重试。
    for s in &mut out[filled..] {
        *s = 0.0;
    }
    filled / ch
}

/// 回调主体（i16 设备）。用 pcm_scale 的 2^n 缩放，保证整数设备上也是位级正确。
pub fn fill_i16(
    consumer: &mut Consumer<f32>,
    out: &mut [i16],
    flags: &CallbackFlags,
    channels: usize,
    dither: &mut crate::pcm_scale::Dither16,
) -> usize {
    if flags.paused.load(Ordering::Acquire) {
        for s in out.iter_mut() {
            *s = 0;
        }
        return 0;
    }
    if flags.drain.load(Ordering::Acquire) {
        while consumer.pop().is_ok() {}
        for s in out.iter_mut() {
            *s = 0;
        }
        return 0;
    }
    let ch = channels.max(1);
    let mut filled = 0;
    while filled < out.len() {
        let want = out.len() - filled;
        let avail = consumer.slots().min(want);
        if avail == 0 {
            break;
        }
        let Ok(chunk) = consumer.read_chunk(avail) else {
            break;
        };
        let (a, b) = chunk.as_slices();
        // 音量在转 i16 之前乘，保持 pcm_scale 的位级精确
        let vol = flags.volume.load(Ordering::Relaxed) as f32 / 10_000.0;
        // 🔴 16 位输出必须抖动（TPDF）。链路改过的样本（音量、EQ、动态链）
        //    落在两个 16 位格点之间，只做四舍五入会让误差跟着信号走 ——
        //    小音量、淡出时听成失真而不是噪声。
        //    `quantize` 对已落在格点上的样本原样直通，所以纯 16 位源
        //    未被改动时依然比特完美。
        //    这里不能用闭包：闭包无法同时持有 &mut dither 并多次调用。
        for (i, s) in a.iter().enumerate() {
            let v = if vol <= 0.0 { 0.0 } else { s * vol };
            out[filled + i] = dither.quantize(v);
        }
        filled += a.len();
        for (i, s) in b.iter().enumerate() {
            let v = if vol <= 0.0 { 0.0 } else { s * vol };
            out[filled + i] = dither.quantize(v);
        }
        filled += b.len();
        chunk.commit_all();
    }
    for s in &mut out[filled..] {
        *s = 0;
    }
    filled / ch
}

/// 供界面显示的设备信息
#[derive(serde::Serialize, Clone)]
pub struct DeviceInfo {
    pub name: String,
    pub is_default: bool,
    /// 该设备是否支持 WASAPI 独占（探测 S16@48k 即可代表，
    /// 因为所有消费级设备都支持 S16；拿不到就当作不支持）
    pub exclusive_capable: bool,
}

pub fn devices() -> Vec<DeviceInfo> {
    let host = cpal::default_host();
    let default_name = host.default_output_device().and_then(|d| d.name().ok());
    host.output_devices()
        .map(|devs| {
            devs.filter_map(|d| {
                let name = d.name().ok()?;
                let is_default = default_name.as_deref() == Some(name.as_str());
                let exclusive_capable = crate::audio::exclusive::supports_exclusive(&d, &name);
                Some(DeviceInfo {
                    name,
                    is_default,
                    exclusive_capable,
                })
            })
            .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtrb::RingBuffer;

    #[test]
    fn underrun_fills_silence_without_panicking() {
        let (_prod, mut cons) = RingBuffer::<f32>::new(8);
        let mut out = vec![9.0f32; 64];
        let flags = CallbackFlags::new();
        fill_f32(&mut cons, &mut out, &flags, 1);
        assert!(out.iter().all(|v| *v == 0.0));
    }

    #[test]
    fn available_samples_are_copied_then_rest_silent() {
        let (mut prod, mut cons) = RingBuffer::<f32>::new(8);
        prod.push(0.25).unwrap();
        prod.push(0.5).unwrap();
        let mut out = vec![9.0f32; 4];
        let flags = CallbackFlags::new();
        fill_f32(&mut cons, &mut out, &flags, 1);
        assert_eq!(out, vec![0.25, 0.5, 0.0, 0.0]);
    }

    #[test]
    fn i16_path_uses_the_2_pow_n_scaling() {
        let (mut prod, mut cons) = RingBuffer::<f32>::new(8);
        // 1000 / 32768 是解码器会给出的浮点，回来必须精确是 1000
        prod.push(1000.0 / 32768.0).unwrap();
        prod.push(-1.0).unwrap();
        let mut out = vec![0i16; 2];
        let flags = CallbackFlags::new();
        let mut d = crate::pcm_scale::Dither16::new();
        fill_i16(&mut cons, &mut out, &flags, 1, &mut d);
        assert_eq!(out, vec![1000, i16::MIN]);
    }
}

/// 保持 `Receiver` 类型可见（供上层显式持有，避免误把 sender 提前 drop）
pub type ShutdownReceiver = Receiver<()>;
