//! WASAPI 独占输出
//!
//! 独占模式绕开 Windows
//! 系统混音器，直接把样本送给设备 —— 这是能听到「比特完美」的唯一方式
//! （共享模式必然经过一次重采样/混音）。
//!
//! 三个关键点：
//!
//! 1. **格式回退链** `F32 → S24_3LE → S24_4LE → S16_LE`。大量消费级
//!    声卡（Realtek ALC、很多 USB 小尾巴）在独占模式下**直接拒绝
//!    IEEE_FLOAT**（`AUDCLNT_E_UNSUPPORTED_FORMAT`），只接受 PCM。
//!    没有这条链，用户打开独占也永远走不到比特完美。
//! 2. **每次尝试都拿新的 `IAudioClient`**。一个 client 一旦 initialize
//!    过就不能重来，而某些驱动在 `is_supported` 拒绝之后会把它留在
//!    不可用状态。
//! 3. **probe 接受之后还要按「实际形状」再 init**。wasapi 自己的文档说
//!    有些驱动校验的是简化表示、init 时要的是原始表示。
//!
//! 线程模型：独占流的生命周期绑在一个专属线程上（COM 的 MTA 是按线程
//! 初始化的）。停止靠 shutdown channel，不 join 一个卡在 `wait_for_event`
//! 的线程。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rtrb::Consumer;
use wasapi::{
    AudioClient, AudioRenderClient, Device, DeviceEnumerator, Direction, Handle, StreamMode,
    WaveFormat,
};

use crate::logger;


/// 独占模式下的样本格式。顺序即回退顺序：质量高 → 低。
///
/// 为什么 Float32 排第一：我们内部就是 f32，独占直接用它可以**零转换**。
/// 但 Realtek 这类集成声卡在独占下只认 PCM，所以后面必须跟着 24/16 位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExclusiveFormat {
    /// 32 位浮点，`IEEE_FLOAT`
    F32,
    /// 24 位打包（3 字节/样本，无填充），USB DAC 常见
    S24Packed,
    /// 24 位装在 32 位容器里（左对齐，低 8 位是填充），集成声卡常见
    S24Padded,
    /// 16 位，最后兜底
    S16,
}

/// 回退链。顺序就是「先试谁」。
pub const FORMAT_CHAIN: [ExclusiveFormat; 4] = [
    ExclusiveFormat::F32,
    ExclusiveFormat::S24Packed,
    ExclusiveFormat::S24Padded,
    ExclusiveFormat::S16,
];

impl ExclusiveFormat {
    pub fn bytes_per_sample(self) -> usize {
        match self {
            Self::F32 | Self::S24Padded => 4,
            Self::S24Packed => 3,
            Self::S16 => 2,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::F32 => "F32",
            Self::S24Packed => "S24_3LE",
            Self::S24Padded => "S24_4LE",
            Self::S16 => "S16_LE",
        }
    }

    /// 构造交给 WASAPI 的 `WaveFormat`。
    /// `valid_bits` 是有效精度，`bits` 是容器大小 —— Pcm24Padded 两者不同。
    fn to_wave_format(self, sample_rate: usize, channels: usize) -> WaveFormat {
        let (bits, valid, ty) = match self {
            Self::F32 => (32, 32, wasapi::SampleType::Float),
            Self::S24Packed => (24, 24, wasapi::SampleType::Int),
            Self::S24Padded => (32, 24, wasapi::SampleType::Int),
            Self::S16 => (16, 16, wasapi::SampleType::Int),
        };
        // 立体声用标准掩码；不传掩码有些驱动会把声道摆错位置
        let mask = if channels == 2 { Some(0x3) } else { None };
        WaveFormat::new(bits, valid, ty, sample_rate, channels, mask)
    }

    /// 把 f32 写成这个格式的一个样本。用 `pcm_scale` 的 2^n 缩放，
    /// 保证整数格式上也是位级正确。
    #[inline]
    #[allow(clippy::cast_possible_truncation)]
    fn write_sample(self, src: f32, dst: &mut [u8], dither: &mut crate::pcm_scale::Dither16) {
        match self {
            Self::F32 => {
                dst[..4].copy_from_slice(&src.to_le_bytes());
            }
            Self::S24Packed => {
                let v = crate::pcm_scale::to_i24(src);
                dst[0] = (v & 0xFF) as u8;
                dst[1] = ((v >> 8) & 0xFF) as u8;
                dst[2] = ((v >> 16) & 0xFF) as u8;
            }
            Self::S24Padded => {
                // 24 位有效值左对齐：低 8 位留 0
                let v = crate::pcm_scale::to_i24(src);
                let padded = v << 8;
                dst[..4].copy_from_slice(&padded.to_le_bytes());
            }
            Self::S16 => {
                // 🔴 16 位输出必须抖动（TPDF）。
                //    链路改过的样本（音量、EQ、动态链、淡入淡出）会落在两个
                //    16 位格点之间，只做四舍五入会让误差跟着信号走 ——
                //    小音量、淡出时听成失真而不是噪声。
                //    `quantize` 对「已经落在格点上」的样本原样直通，
                //    所以纯 16 位源不被改动时依然比特完美。
                //    24 位 / F32 不需要：步长已在转换器自身噪声之下。
                let v = dither.quantize(src);
                dst[..2].copy_from_slice(&v.to_le_bytes());
            }
        }
    }
}

/// 独占输出句柄
pub struct ExclusiveHandle {
    pub device_name: String,
    pub opened_device: Option<String>,
    pub sample_rate: u32,
    pub channels: u16,
    pub format: ExclusiveFormat,
    pub alive: Arc<AtomicBool>,
    shutdown: Option<std::sync::mpsc::Sender<()>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl ExclusiveHandle {
    pub fn stop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        self.alive.store(false, Ordering::Release);
    }
}

impl Drop for ExclusiveHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 尝试以独占模式打开设备。
///
/// **同步**：设备打不开时错误在返回前就暴露，调用方据此回退到共享模式。
/// 这是刻意的 —— 用户点了独占却静默回退到共享，比直接报错更糟。
pub fn open_exclusive(
    consumer: Consumer<f32>,
    flags: Arc<crate::audio::output::CallbackFlags>,
    device_name: Option<String>,
    wanted_rate: Option<u32>,
) -> Result<ExclusiveHandle, String> {
    let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<()>();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<ReadyInfo, String>>();
    let frames_served = Arc::new(AtomicU64::new(0));
    let alive = Arc::new(AtomicBool::new(true));

    let served_thread = frames_served.clone();
    let alive_thread = alive.clone();
    let name_for_log = device_name.clone();

    let join = std::thread::Builder::new()
        .name("aurora-wasapi-exclusive".into())
        .spawn(move || {
            // 注意：这里**不发 ack**。`run_exclusive` 是常驻循环，
            // 它的返回值只代表"流结束了"，不代表"打开成功"。
            // 初始化结果一律通过 `ready_tx` 上报（在 run_exclusive 内部、
            // 会话真正打开之后立刻发）。
            // 曾经错把"函数返回"当成"打开成功"来发 ack —— 而那个函数
            // 要播完才返回，于是主线程等 4 秒超时，把刚建好的独占流关掉。
            let result = run_exclusive(
                consumer,
                flags,
                name_for_log,
                wanted_rate,
                shutdown_rx,
                ready_tx,
                served_thread,
                alive_thread,
            );
            if let Err(e) = result {
                logger::log(&format!("独占线程结束: {e}"));
            }
        })
        .map_err(|e| format!("spawn wasapi thread: {e}"))?;

    // 等它真的打开（或失败）。**唯一的初始化信号是 ready_tx** ——
    // 它在 `open_session` 返回、流已 start 之后立刻发。
    //
    // 必须带超时：某些驱动在 `initialize_client` / `start_stream` 里会挂住
    // （设备被别的程序占着时尤其如此），主线程卡住而主线程持有
    // `Mutex<Engine>`，全部命令跟着堵死、窗口未响应。
    const INIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

    let info = match ready_rx.recv_timeout(INIT_TIMEOUT) {
        Ok(Ok(info)) => info,
        Ok(Err(e)) => {
            let _ = shutdown_tx.send(());
            return Err(e);
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            // 线程卡在 COM 调用里，可能永不返回。通知它停，但**不 join**
            // （join 会把调用方一起卡死）。线程随进程退出一起结束。
            let _ = shutdown_tx.send(());
            return Err(format!(
                "独占协商超时（{} 秒）：该设备可能不支持独占，或被其他程序独占",
                INIT_TIMEOUT.as_secs()
            ));
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            return Err("独占线程未上报结果就退出了".into());
        }
    };

    Ok(ExclusiveHandle {
        device_name: info.device_name,
        opened_device: info.opened_device,
        sample_rate: info.sample_rate,
        channels: info.channels,
        format: info.format,
        alive,
        shutdown: Some(shutdown_tx),
        join: Some(join),
    })
}

struct ReadyInfo {
    device_name: String,
    opened_device: Option<String>,
    sample_rate: u32,
    channels: u16,
    format: ExclusiveFormat,
}

/// 独占渲染线程失败时的统一上报。
///
/// 🔴 先看 shutdown：切歌 / 关独占 / 退出时引擎会主动发 shutdown 并拆流，
/// 这时的设备写失败是「拆流的副作用」而不是掉线。以前一律上报，
/// 用户切歌会莫名弹「设备掉线」。
fn report_exclusive_device_loss(
    alive: &AtomicBool,
    shutdown_rx: &std::sync::mpsc::Receiver<()>,
    reason: &str,
) {
    if shutdown_rx.try_recv().is_ok() {
        logger::log(&format!("独占流按计划停止（{reason}）"));
        return;
    }
    alive.store(false, Ordering::Release);
    logger::log(&format!("独占设备掉线: {reason}"));
    if let Some(app) = crate::native_playback::app_handle_pub() {
        use tauri::Emitter;
        let _ = app.emit("player:device-lost", reason);
    }
}

#[allow(clippy::too_many_arguments)]
fn run_exclusive(
    mut consumer: Consumer<f32>,
    flags: Arc<crate::audio::output::CallbackFlags>,
    device_name: Option<String>,
    wanted_rate: Option<u32>,
    shutdown_rx: std::sync::mpsc::Receiver<()>,
    ready_tx: std::sync::mpsc::Sender<Result<ReadyInfo, String>>,
    frames_served: Arc<AtomicU64>,
    alive: Arc<AtomicBool>,) -> Result<(), String> {
    // COM 按线程初始化，MTA 适合不碰 UI 的音频工作线程。
    // 成功后立刻用 guard 接住：所有提前 return / panic 都会配对 deinitialize。
    wasapi::initialize_mta()
        .ok()
        .map_err(|e| format!("CoInitializeEx(MTA): {e:?}"))?;
    // 必须声明在 session 之前 —— 它最后 drop，保证 COM 接口先释放。
    let _com = ComApartment;

    // 提升到 MMCSS 的 Pro Audio 优先级：独占模式下这是避免爆音的关键，
    // 否则系统随便一个后台任务抢占，就是一次欠载。
    let _priority = ProAudioThread::register();

    let session = match open_session(&device_name, wanted_rate) {
        Ok(s) => s,
        Err(e) => {
            // 把具体原因送回主线程，否则调用方只能看到"线程未能打开设备"
            let _ = ready_tx.send(Err(e.clone()));
            return Err(e);
        }
    };

    logger::log(&format!(
        "独占已开启: {} · {}Hz {}ch {} · 缓冲 {} 帧",
        session.opened_device.as_deref().unwrap_or("默认设备"),
        session.sample_rate,
        session.channels,
        session.format.label(),
        session.buffer_frames
    ));

    let _ = ready_tx.send(Ok(ReadyInfo {
        device_name: device_name.unwrap_or_default(),
        opened_device: session.opened_device.clone(),
        sample_rate: session.sample_rate,
        channels: session.channels,
        format: session.format,
    }));

    let ch = session.channels as usize;
    let bytes_per_sample = session.format.bytes_per_sample();
    let bytes_per_frame = bytes_per_sample * ch;
    let mut scratch = vec![0u8; session.buffer_frames as usize * bytes_per_frame * 2];
    // 抖动器挂在渲染循环上：xorshift 有状态，必须在输出线程内独占持有。
    // 热路径既不分配也不加锁，只多两次异或位移。
    let mut dither = crate::pcm_scale::Dither16::new();

    let mut iters: u32 = 0;
    loop {
        iters = iters.wrapping_add(1);
        if iters <= 3 || iters % 500 == 0 {
            let avail = consumer.slots();
            let space = session.client.get_available_space_in_frames().unwrap_or(999);
            crate::logger::log(&format!(
                "独占 #{iters}: ring可读={avail} 设备可写={space} 已送={} 帧",
                frames_served.load(Ordering::Relaxed)
            ));
        }
        if shutdown_rx.try_recv().is_ok() {
            break;
        }
        if !alive.load(Ordering::Relaxed) {
            break;
        }

        // 等设备要数据（事件驱动，不忙等）
        if let Err(e) = session.event.wait_for_event(30) {
            // 超时是正常的：设备没准备好就继续等，不要当成致命错误。
            // 其他错误说明流已经废了 —— 以前只 break，alive 仍是 true，
            // 界面一直显示"在播"却没声音。
            if !matches!(e, wasapi::WasapiError::EventTimeout) {
                report_exclusive_device_loss(
                    &alive,
                    &shutdown_rx,
                    &format!("事件等待失败: {e:?}"),
                );
                break;
            }
        }

        let space = match session.client.get_available_space_in_frames() {
            Ok(n) if n > 0 => n as usize,
            _ => continue,
        };
        // 硬暂停必须排在最前：和共享路径的 `paused_output` 一个语义 ——
        // 写静音、**不消费 ring**，恢复时从原处继续。
        //
        // 这里漏判过一次，后果非常典型：解码线程停了（不再产数据），
        // 但设备还在按自己的节奏把 WASAPI 缓冲区里**最后一块音频**反复播放，
        // 用户听到的就是"空格暂停后一直嘟嘟嘟嘟"。
        // 独占缓冲区必须用静音把它填掉，否则设备永远在回放那块残留。
        if flags.paused.load(Ordering::Acquire) {
            // 🔴 必须写满全部可写空间 space（不能只写 min(480)）：未覆盖区域会保留旧 PCM 被设备循环播放
            let pad = space.max(1);
            let need = pad * bytes_per_frame;
            if scratch.len() < need {
                scratch.resize(need, 0);
            }
            scratch[..need].fill(0);
            let _ = session.render.write_to_device(&scratch[..need], None);
            continue;
        }

        // 排空模式必须**最先判断**，且在"没数据"之前 ——
        // 否则 ring 空时先 continue，永远倒不干净，解码侧一直自旋等，
        // 用户听到的就是"2-3 秒一段循环"。
        if flags.drain.load(Ordering::Acquire) {
            while consumer.pop().is_ok() {}
            let pad = space.max(1);
            let need = pad * bytes_per_frame;
            if scratch.len() < need {
                scratch.resize(need, 0);
            }
            scratch[..need].fill(0);
            let _ = session.render.write_to_device(&scratch[..need], None);
            continue;
        }

        // 有多大可读数据就写多少，不要为了"填满设备缓冲"硬补静音。
        //
        // 之前是"设备能写多少就写多少，ring 空了补 0"：解码只按需产出，
        // 于是每块都是前半真数据 + 后半静音，听感一顿一顿像在循环。
        let avail_frames = consumer.slots() / ch;
        let frames = space.min(avail_frames);
        if frames == 0 {
            // 🔴 欠载（ring 无数据且非暂停）：必须写满全部可写空间 space 静音！
            //    旧代码只写 min(64) 帧——WASAPI 独占环形缓冲区里未被覆盖的区域会保留
            //    上一首音频的 PCM 残片并被设备循环回放，形成「连续电流/嘟嘟杂音」。
            //    这里把 space 帧全部填 0 提交，同时不推进位置时钟。
            let pad = space.max(1);
            let need = pad * bytes_per_frame;
            if scratch.len() < need {
                scratch.resize(need, 0);
            }
            scratch[..need].fill(0);
            let _ = session.render.write_to_device(&scratch[..need], None);
            continue;
        }
        let need = frames * bytes_per_frame;
        if scratch.len() < need {
            scratch.resize(need, 0);
        }
        let buf = &mut scratch[..need];

        // 从 ring 取样本，写进设备格式；不够就补静音。
        // 🔴 音量必须在这里乘：独占路径绕开了共享路径的 fill_f32/fill_i16，
        // 之前漏了这一步，独占模式下音量条完全失效。
        let vol = flags.volume.load(Ordering::Relaxed) as f32 / 10_000.0;
        let mut written_frames = 0usize;
        for frame in 0..frames {
            let base = frame * bytes_per_frame;
            for c in 0..ch {
                let s = consumer.pop().unwrap_or(0.0);
                let s = if vol <= 0.0 { 0.0 } else { s * vol };
                session
                    .format
                    .write_sample(s, &mut buf[base + c * bytes_per_sample..], &mut dither);
            }
            written_frames += 1;
        }
        // 两个计数器都要加：
        // - `frames_served` 是独占句柄自己的诊断用
        // - `flags.frames_out` 是**位置计算和看门狗**读的那个
        // 之前只加了前者，导致位置不动、看门狗误报"回调未推进"。
        frames_served.fetch_add(written_frames as u64, Ordering::Relaxed);
        flags
            .frames_out
            .fetch_add(written_frames as u64, Ordering::Release);

        if let Err(e) = session.render.write_to_device(buf, None) {
            // AUDCLNT_E_DEVICE_INVALIDATED(0x88890016)：设备被系统撤销
            // （切走默认设备、驱动重置、休眠唤醒…）。
            // 统一走上报：先区分是不是引擎主动拆流，是则不误报掉线。
            report_exclusive_device_loss(&alive, &shutdown_rx, &format!("{e:?}"));
            break;
        }
    }

    let _ = session.client.stop_stream();
    Ok(())
}

struct Session {
    client: AudioClient,
    render: AudioRenderClient,
    event: Handle,
    buffer_frames: u32,
    sample_rate: u32,
    channels: u16,
    format: ExclusiveFormat,
    opened_device: Option<String>,
}

/// 按「设备 → 采样率 → 格式」的顺序找一组能开的组合。
///
/// 这是独占模式能不能用起来的全部难点：同一块声卡在不同采样率下接受的
/// 格式可能不同，所以必须逐组探测，而不是拍一个最理想的格式硬试。
fn open_session(device_name: &Option<String>, wanted_rate: Option<u32>) -> Result<Session, String> {
    let (device, opened_device) = pick_device(device_name)?;
    let name = opened_device.clone().unwrap_or_else(|| "默认设备".into());

    // 先做一次「拿 client」的探测。这一步如果就卡住/失败，说明设备
    // 本身不可访问（被占用、驱动异常），而不是格式不被接受 ——
    // 两种情况给用户的建议完全不同，必须区分开。
    match device.get_iaudioclient() {
        Ok(_) => logger::log(&format!("独占探测: {name} 可访问")),
        Err(e) => {
            logger::log(&format!("独占探测: {name} 无法获取 IAudioClient: {e:?}"));
            return Err(format!("{name} 无法访问（{e:?}）"));
        }
    }

    // 候选采样率：用户请求的优先，然后是设备自己的默认值
    let mut rates: Vec<u32> = Vec::new();
    if let Some(r) = wanted_rate.filter(|&r| r > 0) {
        rates.push(r);
    }
    if let Ok(client) = device.get_iaudioclient() {
        if let Ok(w) = client.get_mixformat() {
            let r = w.get_samplespersec();
            if !rates.contains(&r) {
                rates.push(r);
            }
        }
    }
    if rates.is_empty() {
        rates.push(48_000);
    }

    // 先用 `is_supported` 把格式链筛一遍：这一步很便宜且不会阻塞。
    //
    // 实测（Realtek ALC / NVIDIA HDMI）都拒绝 F32、只接受 S24_4LE 与 S16。
    // 如果不预筛，会先拿 F32 去 initialize，某些驱动在那一步卡死而不是
    // 立刻返回错误 —— 用户看到的就是"协商超时"。
    let mut probes: Vec<(&'static str, bool)> = Vec::new();
    for &format in FORMAT_CHAIN.iter() {
        let wf = format.to_wave_format(rates[0] as usize, 2);
        let ok = device
            .get_iaudioclient()
            .and_then(|c| c.is_supported_exclusive_with_quirks(&wf).map(|_| ()))
            .is_ok();
        probes.push((format.label(), ok));
    }
    logger::log(&format!(
        "独占格式探测 @{}Hz: {}",
        rates[0],
        probes
            .iter()
            .map(|(l, ok)| format!("{l}={}", if *ok { "是" } else { "否" }))
            .collect::<Vec<_>>()
            .join(" ")
    ));

    let mut failures: Vec<String> = Vec::new();
    for &rate in &rates {
        for &format in FORMAT_CHAIN.iter() {
            let attempt = try_open(&device, format, rate as usize, 2);
            match attempt {
                Ok((client, render, event, buffer_frames, actual_rate)) => {
                    // 用**实际协商到的**采样率，解码侧必须按它送数据
                    if actual_rate != rate {
                        logger::log(&format!(
                            "独占: 请求 {rate}Hz 但设备实际给 {actual_rate}Hz，按实际值送数据"
                        ));
                    }
                    return Ok(Session {
                        client,
                        render,
                        event,
                        buffer_frames,
                        sample_rate: actual_rate,
                        channels: 2,
                        format,
                        opened_device,
                    });
                }
                Err(e) => {
                    // 把每个组合都记下来：只记最后一个诊断价值极低
                    failures.push(format!("{}@{}Hz: {e}", format.label(), rate));
                }
            }
        }
    }

    Err(format!(
        "独占模式所有组合均被拒绝（共 {} 次尝试）: {}",
        failures.len(),
        failures.join(" | ")
    ))
}

/// 返回 `(client, render, event, buffer_frames, 实际采样率)`。
/// 最后一个值是设备真正 initialize 成功的采样率 —— 它可能不等于 `sample_rate`，
/// 解码侧必须按它来，否则播出来速度会错。
fn try_open(
    device: &Device,
    format: ExclusiveFormat,
    sample_rate: usize,
    channels: usize,
) -> Result<(AudioClient, AudioRenderClient, Handle, u32, u32), String> {
    let requested = format.to_wave_format(sample_rate, channels);

    // 先用一个临时 client 探测，探测完立刻扔掉 ——
    // 一个 client 一旦 initialize 过就不能重来
    let probe = device
        .get_iaudioclient()
        .map_err(|e| format!("get_iaudioclient: {e:?}"))?;
    let accepted = probe
        .is_supported_exclusive_with_quirks(&requested)
        .map_err(|e| format!("is_supported({}): {e:?}", format.label()))?;
    drop(probe);

    // 🔴 关键：`accepted` 是**设备自己给的形状**，采样率可能不等于我们请求的
    // `sample_rate`。以前这里把「请求值」当成实际值上报，导致
    // 解码侧按 48k 送数据、声卡按 192k 播放 → 播放速度变快、吐词不清。
    // 现在把真正 init 成功的那个采样率一起返回。
    let actual_rate = accepted.get_samplespersec();
    match init_stream(device, format, channels, &accepted) {
        Ok((c, r, e, b)) => Ok((c, r, e, b, actual_rate)),
        Err(first) if accepted != requested => {
            logger::log(&format!(
                "独占: {}@{}Hz 按 probe 形状失败，改按请求形状重试",
                format.label(),
                sample_rate
            ));
            init_stream(device, format, channels, &requested)
                .map(|(c, r, e, b)| (c, r, e, b, requested.get_samplespersec()))
                .map_err(|second| format!("probe 形状失败: {first}；请求形状失败: {second}"))
        }
        Err(e) => Err(e),
    }
}

fn init_stream(
    device: &Device,
    format: ExclusiveFormat,
    channels: usize,
    wave: &WaveFormat,
) -> Result<(AudioClient, AudioRenderClient, Handle, u32), String> {
    let mut client = device
        .get_iaudioclient()
        .map_err(|e| format!("get_iaudioclient: {e:?}"))?;

    let (default_period, min_period) = client
        .get_device_period()
        .map_err(|e| format!("get_device_period: {e:?}"))?;
    // 用「默认周期」而不是最小周期：最小周期在小缓冲下更容易欠载，
    // 而独占模式已经没有系统缓冲兜底了
    let period_hns = min_period.max(default_period);

    client
        .initialize_client(
            wave,
            Direction::Render,
            StreamMode::EventsExclusive { period_hns },
            None,
        )
        .map_err(|e| format!("initialize_client({}): {e:?}", format.label()))?;

    let event = client
        .set_get_eventhandle()
        .map_err(|e| format!("set_get_eventhandle: {e:?}"))?;
    let buffer_frames = client
        .get_buffer_size()
        .map_err(|e| format!("get_buffer_size: {e:?}"))?;
    let render = client
        .get_audiorenderclient()
        .map_err(|e| format!("get_audiorenderclient: {e:?}"))?;

    // 先用静音填满整个缓冲：否则第一次事件可能带着未初始化的内存上设备
    let silent = vec![0u8; buffer_frames as usize * channels * format.bytes_per_sample()];
    render
        .write_to_device(&silent, None)
        .map_err(|e| format!("预填静音: {e:?}"))?;

    client
        .start_stream()
        .map_err(|e| format!("start_stream: {e:?}"))?;

    Ok((client, render, event, buffer_frames))
}

fn pick_device(name: &Option<String>) -> Result<(Device, Option<String>), String> {
    let enumerator = DeviceEnumerator::new().map_err(|e| format!("DeviceEnumerator::new: {e:?}"))?;
    if let Some(want) = name.as_deref().filter(|n| !n.is_empty()) {
        let coll = enumerator
            .get_device_collection(Direction::Render)
            .map_err(|e| format!("枚举输出设备: {e:?}"))?;
        if let Ok(dev) = coll.get_device_with_name(want) {
            let opened = dev.get_friendlyname().ok();
            return Ok((dev, opened));
        }
        logger::log(&format!("独占: 找不到设备 {want}，回退到默认设备"));
    }
    let dev = enumerator
        .get_default_device(Direction::Render)
        .map_err(|e| format!("默认输出设备: {e:?}"))?;
    let opened = dev.get_friendlyname().ok();
    Ok((dev, opened))
}

/// 平衡一次 `initialize_mta()` 的 COM 生命周期。
///
/// 🔴 原来 `initialize_mta()` 之后从不 `deinitialize()`：每次重建独占流都把
/// COM 引用计数加一。专用线程退出时 OS 会兜底一次，但线程里任何提前 return
/// （设备被占用、格式全拒、协商超时）都没配对，长期运行会累加。
///
/// guard 必须声明在 session 里的 COM 接口（client / render / event）**之前** ——
/// Rust 局部变量按声明逆序 drop，这样才能保证接口先释放、COM 后退出。
/// 反过来是未定义行为。
struct ComApartment;

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { wasapi::deinitialize() };
    }
}

/// MMCSS「Pro Audio」线程优先级。
///
/// 独占模式下这是避免爆音的关键：没有它，系统随便一个后台任务抢占 CPU，
/// 就是一次可听见的欠载。这是通行做法。
///
/// 解码线程（`aurora-decoder`）也走这套注册（`register_decoder`）：
/// 开其他软件瞬间 CPU 被抢时解码不能断供，否则 ring 被要空、补静音（卡顿）。
pub(crate) struct ProAudioThread(windows::Win32::Foundation::HANDLE);

impl ProAudioThread {
    fn register() -> Self {
        use windows::core::HSTRING;
        use windows::Win32::System::Threading::{
            AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority, GetCurrentThread,
            SetThreadPriority, AVRT_PRIORITY_CRITICAL, THREAD_PRIORITY_TIME_CRITICAL,
        };
        unsafe {
            let mut task_index = 0u32;
            let name = HSTRING::from("Pro Audio");
            match AvSetMmThreadCharacteristicsW(&name, &mut task_index) {
                Ok(handle) => {
                    let _ = AvSetMmThreadPriority(handle, AVRT_PRIORITY_CRITICAL);
                    logger::log("MMCSS Pro Audio 优先级已注册");
                    Self(handle)
                }
                Err(e) => {
                    // MMCSS 服务可能被禁用。回退到 cpal 共享模式用的
                    // time-critical：否则独占渲染线程留在普通优先级，
                    // 后台任务一抢占就是一次可听见的爆音。
                    // GetCurrentThread() 是伪句柄，不需要 CloseHandle。
                    let raised =
                        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
                    logger::log(&format!(
                        "MMCSS 注册失败，已回退 time-critical={}: {e:?}",
                        raised.is_ok()
                    ));
                    Self(windows::Win32::Foundation::HANDLE::default())
                }
            }
        }
    }

    /// 解码线程用：MMCSS「Pro Audio」普通优先级（AVRT_PRIORITY_NORMAL），
    /// 失败回退 THREAD_PRIORITY_ABOVE_NORMAL。
    ///
    /// 为什么不复用 `register()` 的 CRITICAL/TIME_CRITICAL：解码在渲染之**前**，
    /// 把它抬得比渲染线程还高会反压渲染回调（独占渲染已注册 CRITICAL）。
    pub(crate) fn register_decoder() -> Self {
        use windows::core::HSTRING;
        use windows::Win32::System::Threading::{
            AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority, GetCurrentThread,
            SetThreadPriority, AVRT_PRIORITY_NORMAL, THREAD_PRIORITY_ABOVE_NORMAL,
        };
        unsafe {
            let mut task_index = 0u32;
            let name = HSTRING::from("Pro Audio");
            match AvSetMmThreadCharacteristicsW(&name, &mut task_index) {
                Ok(handle) => {
                    let _ = AvSetMmThreadPriority(handle, AVRT_PRIORITY_NORMAL);
                    logger::log("解码线程：MMCSS Pro Audio(normal) 优先级已注册");
                    Self(handle)
                }
                Err(e) => {
                    let raised =
                        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
                    logger::log(&format!(
                        "解码线程 MMCSS 注册失败，已回退 above-normal={}: {e:?}",
                        raised.is_ok()
                    ));
                    Self(windows::Win32::Foundation::HANDLE::default())
                }
            }
        }
    }
}

impl Drop for ProAudioThread {
    fn drop(&mut self) {
        use windows::Win32::System::Threading::AvRevertMmThreadCharacteristics;
        if !self.0.is_invalid() {
            unsafe {
                let _ = AvRevertMmThreadCharacteristics(self.0);
            }
        }
    }
}

/// 「名义上可独占」的进程级缓存。
///
/// 🔴 只缓存 `true`。本项目返回的是裸 bool，无法区分「设备不支持」与
/// 「此刻被别的程序占用 / COM 探测失败」；缓存后者会让设备在本次运行里
/// 永久被标成不可用，用户插上 DAC 也恢复不了。
/// memo 策略上：只保留真实答案，忙时失败下次再问。
struct CapabilityMemo(OnceLock<Mutex<HashMap<String, bool>>>);

impl CapabilityMemo {
    const fn new() -> Self {
        Self(OnceLock::new())
    }

    fn get_or_probe(&self, key: &str, probe: impl FnOnce() -> bool) -> bool {
        // 只在锁内查/写，探测（含 COM 往返）必须在锁外。
        {
            let memo = self.0.get_or_init(|| Mutex::new(HashMap::new()));
            let guard = memo.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(&hit) = guard.get(key) {
                return hit;
            }
        }
        let capable = probe();
        if capable {
            let memo = self.0.get_or_init(|| Mutex::new(HashMap::new()));
            let mut guard = memo.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(key.to_string(), true);
        }
        capable
    }
}

static EXCLUSIVE_CAPABLE_MEMO: CapabilityMemo = CapabilityMemo::new();

/// 快速判断一个 cpal 设备名义上是否支持 WASAPI 独占。
///
/// 🔴 采样率必须用**设备自己的默认值**，不能写死 48k。
/// 实测有的设备（Realtek 模拟口配在 192kHz 时）**只接受 192k 独占**，
/// 拿 48k 去问会被拒绝，于是界面错误地标成「无独占」，
/// 而实际上独占完全可用。
///
/// 格式仍只探 S16 一种：所有消费级设备都支持它，
/// 而枚举设备列表时要快，不能把整条格式链都跑一遍。
pub fn supports_exclusive(dev: &cpal::Device, name: &str) -> bool {
    EXCLUSIVE_CAPABLE_MEMO.get_or_probe(name, || {
        let capable = probe_supports_exclusive(dev, name);
        // 只在真实探测时打；缓存命中不出现这行，运行时据此确认缓存生效。
        logger::log(&format!("独占能力探测: {name} → {capable}"));
        capable
    })
}

fn probe_supports_exclusive(dev: &cpal::Device, name: &str) -> bool {
    let Ok(en) = DeviceEnumerator::new() else {
        return false;
    };
    let Ok(coll) = en.get_device_collection(Direction::Render) else {
        return false;
    };
    let Ok(wd) = coll.get_device_with_name(name) else {
        return false;
    };
    // 🔴 每个 (格式, 采样率) 都取**新** IAudioClient。
    // 一个被 `is_supported` 拒绝过的 client 不能可靠复用 —— 某些驱动会把它
    // 留在「之后一律回答不支持」的状态，导致后面的率被误判。
    let supported_at = |rate: u32| -> bool {
        let Ok(client) = wd.get_iaudioclient() else {
            return false;
        };
        let wf = ExclusiveFormat::S16.to_wave_format(rate as usize, 2);
        client.is_supported_exclusive_with_quirks(&wf).is_ok()
    };
    // 优先用设备默认采样率；拿不到再退回 48k
    let rate = {
        use cpal::traits::DeviceTrait;
        dev.default_output_config()
            .map(|c| c.sample_rate().0)
            .unwrap_or(48_000)
    };
    if supported_at(rate) {
        return true;
    }
    // 默认率不行就把常见率都试一遍（只做 is_supported，不 initialize，很快）
    for fallback in [48_000u32, 44_100, 96_000, 192_000] {
        if fallback == rate {
            continue;
        }
        if supported_at(fallback) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_chain_goes_high_quality_to_low() {
        assert_eq!(FORMAT_CHAIN[0], ExclusiveFormat::F32);
        assert_eq!(FORMAT_CHAIN[3], ExclusiveFormat::S16);
        // 字节数必须是 4/3/4/2
        assert_eq!(ExclusiveFormat::F32.bytes_per_sample(), 4);
        assert_eq!(ExclusiveFormat::S24Packed.bytes_per_sample(), 3);
        assert_eq!(ExclusiveFormat::S24Padded.bytes_per_sample(), 4);
        assert_eq!(ExclusiveFormat::S16.bytes_per_sample(), 2);
    }

    #[test]
    fn f32_samples_are_written_bit_exact() {
        let mut buf = [0u8; 4];
        let mut d = crate::pcm_scale::Dither16::new();
        ExclusiveFormat::F32.write_sample(0.5, &mut buf, &mut d);
        assert_eq!(f32::from_le_bytes(buf), 0.5);
    }

    #[test]
    fn s16_uses_the_2_pow_n_scaling() {
        let mut buf = [0u8; 2];
        let mut d = crate::pcm_scale::Dither16::new();
        ExclusiveFormat::S16.write_sample(1000.0 / 32768.0, &mut buf, &mut d);
        assert_eq!(i16::from_le_bytes([buf[0], buf[1]]), 1000);
    }

    #[test]
    fn s24_packed_is_three_bytes_little_endian() {
        let mut buf = [0u8; 3];
        let mut d = crate::pcm_scale::Dither16::new();
        ExclusiveFormat::S24Packed.write_sample(1.0, &mut buf, &mut d);
        // +1.0 饱和到 8388607 = 0x7FFFFF
        assert_eq!(buf, [0xFF, 0xFF, 0x7F]);
    }

    #[test]
    fn s24_padded_is_left_aligned_in_32_bits() {
        let mut buf = [0u8; 4];
        let mut d = crate::pcm_scale::Dither16::new();
        ExclusiveFormat::S24Padded.write_sample(1.0, &mut buf, &mut d);
        // 0x7FFFFF << 8 = 0x7FFFFF00
        let v = i32::from_le_bytes(buf);
        assert_eq!(v, 0x7FFF_FF00);
        // 低 8 位必须是 0（填充）
        assert_eq!(v & 0xFF, 0);
    }

    #[test]
    fn capability_memo_only_caches_true() {
        let memo = CapabilityMemo::new();
        let calls = std::cell::Cell::new(0);
        let probe = || {
            calls.set(calls.get() + 1);
            false
        };
        assert!(!memo.get_or_probe("busy", probe));
        // 失败不缓存：下一次必须重新探测（设备可能已空闲）
        assert!(!memo.get_or_probe("busy", probe));
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn capability_memo_reuses_true_answer_without_probing() {
        let memo = CapabilityMemo::new();
        let calls = std::cell::Cell::new(0);
        assert!(memo.get_or_probe("dac", || {
            calls.set(calls.get() + 1);
            true
        }));
        // 命中缓存：即使 probe 这次会给 false，也不该再调用
        assert!(memo.get_or_probe("dac", || {
            calls.set(calls.get() + 1);
            false
        }));
        assert_eq!(calls.get(), 1);
    }
}
