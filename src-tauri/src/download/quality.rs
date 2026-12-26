//! 落盘后的「真假无损」判定。
//!
//! ## 要解决的问题
//!
//! 平台会在请求无损时返回 320k mp3，也会把 128k 源转码成 flac 卖。
//! 前一种 `probe` 能靠魔数抓住（容器是 mp3），后一种**魔数抓不住** ——
//! 容器确实是货真价实的 FLAC，只是内容来自有损源。
//!
//! ## 三道判据（从便宜到贵）
//!
//! | 判据 | 成本 | 能抓什么 | 抓不到什么 |
//! |---|---|---|---|
//! | ① 平均码率 | O(1)，只读文件大小 | CD 级无损 < 700kbps 的、320k mp3 冒充 | 320k 转的 FLAC（码率够高） |
//! | ② STREAMINFO | 读文件头 42 字节 | 真实采样率 / 位深 / 时长 / 码率 | 同上 |
//! | ③ 频谱分析 | O(n)，要解码整首 | 320k→FLAC、升采样假 Hi-Res | 需要额外依赖 |
//!
//! **本项目只做 ①②。** ③ 需要 FFT 解码整首（一首歌 30MB），
//! 下载完再多花几秒解码，用户会以为卡死；而且判据本身有假阳性
//! （老录音母带自带低通）。等有明确的「体检」独立入口再做。
//!
//! ①② 合起来能覆盖绝大多数真实场景：假无损里最常见的
//! 「128k/192k 转 FLAC」码率一算就露，而「320k 转 FLAC」本来就极难
//! 与真无损区分 —— 连 Spek 都需要人眼看频谱。
//!
//! ## 关键设计：**只判定，不改行为**
//!
//! 判出「假无损」时**不删文件、不重下、不报错**。原因：
//!
//! 1. 平台可能已经给了它能给的最高档，删了用户就什么都没有
//! 2. 判定有假阳性（母带低通、老录音），一刀切删文件是不可接受的
//! 3. 用户要的是「下载成功」，不是「下载到真无损」—— 后者是期望，
//!    前者是能力。混为一谈会让下载失败率高得离谱
//!
//! 所以这里只产出 `Verdict`，由调用方决定怎么写日志 / 怎么在 UI 上标注。

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

// ---------------------------------------------------------------- 阈值

/// CD 级无损（44.1kHz/16bit）的平均码率约 900–1100 kbps。
/// 压得最狠的古典乐也能到 700 以上。低于这个值基本可以断定
/// 内容来自有损源 —— **这个数字是整个判定的核心常数**。
pub const LOSSLESS_MIN_KBPS: u32 = 700;

/// 320k 有损的标称码率。低于它一定不是无损（连判都不用判）。
pub const HIGH_LOSSY_KBPS: u32 = 320;

/// 判「可疑」的容忍度：880 kbps 是 700 和 ~1050 之间的折中。
/// 落到这个区间说明可能是高压缩无损，也可能是 320k 转的 —— 只提示不判假。
pub const SUSPICIOUS_KBPS: u32 = 880;

// ---------------------------------------------------------------- 结论

/// 一次真实性判定的结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// 真无损：容器无损 + 码率达标
    Lossless,
    /// 容器无损但码率偏低，高度怀疑是有损转码
    FakeLossless { kbps: u32 },
    /// 容器无损但码率落在灰色区间，无法确定
    Suspicious { kbps: u32 },
    /// 本来就是有损容器（mp3/m4a），不算「假无损」，如实标注即可
    Lossy,
    /// 时长未知（0），无法算码率 —— 不判定
    Unknown,
}

impl Verdict {
    /// 是否需要提示用户
    pub fn is_noteworthy(self) -> bool {
        matches!(self, Verdict::FakeLossless { .. } | Verdict::Suspicious { .. })
    }

    /// 一行说明，直接进日志 / 任务 message
    pub fn describe(self) -> String {
        match self {
            Verdict::Lossless => "真无损".into(),
            Verdict::FakeLossless { kbps } => {
                format!("疑似有损转码（实测 {kbps} kbps < {LOSSLESS_MIN_KBPS} kbps）")
            }
            Verdict::Suspicious { kbps } => {
                format!("码率偏低（{kbps} kbps），可能高压缩无损或有损转码")
            }
            Verdict::Lossy => "有损格式（非无损容器）".into(),
            Verdict::Unknown => "无法判定（缺少时长信息）".into(),
        }
    }
}

// ---------------------------------------------------------------- 判据

/// 平均码率（kbps）。`size_bytes` 和 `duration_ms` 任一为 0 返回 `None`。
///
/// 这是 musicdl 那条判据的等价形式：
/// `size * 8 / duration_s / 1000 = kbps`
pub fn average_kbps(size_bytes: u64, duration_ms: u64) -> Option<u32> {
    if size_bytes == 0 || duration_ms == 0 {
        return None;
    }
    // size * 8 bit / (duration_ms/1000) s / 1000 => kbps
    // 合并常数，避免浮点：(size * 8) / duration_ms 就是 kbps 的量级
    let kbps = (size_bytes as u128 * 8) / duration_ms as u128;
    if kbps == 0 {
        None
    } else {
        Some(kbps.min(u32::MAX as u128) as u32)
    }
}

/// 主判定：给定实际文件大小、时长、扩展名，给出结论。
///
/// `ext` 必须是 `probe` 魔数定出来的真实容器，**不能是请求时猜的**。
pub fn judge(ext: &str, size_bytes: u64, duration_ms: u64) -> Verdict {
    if !crate::download::probe::is_lossless_ext(ext) {
        return Verdict::Lossy;
    }
    let Some(kbps) = average_kbps(size_bytes, duration_ms) else {
        return Verdict::Unknown;
    };
    if kbps < HIGH_LOSSY_KBPS {
        // 无损容器里装着 320k 以下的内容 —— 铁证
        return Verdict::FakeLossless { kbps };
    }
    if kbps < LOSSLESS_MIN_KBPS {
        return Verdict::FakeLossless { kbps };
    }
    if kbps < SUSPICIOUS_KBPS {
        return Verdict::Suspicious { kbps };
    }
    Verdict::Lossless
}

// ---------------------------------------------------------------- FLAC 头

/// FLAC `STREAMINFO` 里读出来的真实参数。
///
/// 为什么值得解析：平台接口给的 `size`/`br` 字段可能和服务端实际发的内容
/// 不一致（缓存过期、灰度、降级）。STREAMINFO 是**文件自己说的**，
/// 且位于固定偏移，读 42 字节就能拿到，成本几乎为零。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlacInfo {
    pub min_block: u16,
    pub max_block: u16,
    pub min_frame: u32,
    pub max_frame: u32,
    pub sample_rate: u32,
    pub channels: u8,
    pub bits_per_sample: u8,
    /// 总采样数（样本/声道）。0 = 未知
    pub total_samples: u64,
}

impl FlacInfo {
#[cfg(test)]
    /// 是不是 Hi-Res（> 48kHz 或 > 16bit）
    pub fn is_hires(&self) -> bool {
        self.sample_rate > 48_000 || self.bits_per_sample > 16
    }

    /// 时长（毫秒）。采样率或总样本为 0 时返回 `None`。
    pub fn duration_ms(&self) -> Option<u64> {
        if self.sample_rate == 0 || self.total_samples == 0 {
            return None;
        }
        let ms = self.total_samples.saturating_mul(1000) / self.sample_rate as u64;
        Some(ms)
    }

}

/// 解析 FLAC `STREAMINFO`。
///
/// 布局（RFC 9639 §8.2）：
/// ```text
/// 字节 0-3    "fLaC"
/// 字节 4      元数据块头：bit7=1(最后一块) bit1-6=type(0=STREAMINFO) bit0-6=长度
/// 字节 4-7    [last:1][type:7][length:24]
/// 字节 8 起   STREAMINFO 34 字节：
///   0-1  min_block_size       (u16 BE)
///   2-3  max_block_size       (u16 BE)
///   4-6  min_frame_size       (u24 BE)
///   7-9  max_frame_size       (u24 BE)
///   10-12 sample_rate(20bit) | channels-1(3bit) | bps-1(5bit)  — 挤在 3 字节里
///   13-15 (bps 低 4bit 续) ... 实际是：
///        10-12: [sr:20][ch-1:3][bps-1:5 的高 1 位]
///        13:    [bps-1 的低 4 位][total_samples 高 4 位]
///        14-17: total_samples 剩余 32 位
///   18-33  MD5 (16 字节)
/// ```
///
/// 说明：sample_rate / channels / bps / total_samples 共占
/// 字节 10–17 的 64 位，直接按位取最短路径。
pub fn parse_flac_streaminfo(path: &Path) -> Option<FlacInfo> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = [0u8; 42];
    f.read_exact(&mut head).ok()?;
    if &head[0..4] != b"fLaC" {
        return None;
    }
    // 第一个元数据块必须是 STREAMINFO（type 0）
    let block_type = head[4] & 0x7F;
    if block_type != 0 {
        return None;
    }
    let d = &head[8..42];
    let min_block = u16::from_be_bytes([d[0], d[1]]);
    let max_block = u16::from_be_bytes([d[2], d[3]]);
    let min_frame = u32::from_be_bytes([0, d[4], d[5], d[6]]);
    let max_frame = u32::from_be_bytes([0, d[7], d[8], d[9]]);

    // 字节 10-17 共 64 位（按 RFC 9639 §8.2 从高位到低位）：
    //   [sr:20][ch-1:3][bps-1:5][total:36] = 20+3+5+36 = 64
    let mut acc: u64 = 0;
    for &b in &d[10..18] {
        acc = (acc << 8) | b as u64;
    }
    let sample_rate = (acc >> 44) as u32; // 高 20 位
    let channels = (((acc >> 41) & 0x7) as u8) + 1; // 接下来 3 位
    let bits_per_sample = (((acc >> 36) & 0x1F) as u8) + 1; // 接下来 5 位
    let total_samples = acc & 0x0F_FFFF_FFFF; // 低 36 位

    if sample_rate == 0 || sample_rate > 1_000_000 {
        return None;
    }
    Some(FlacInfo {
        min_block,
        max_block,
        min_frame,
        max_frame,
        sample_rate,
        channels,
        bits_per_sample,
        total_samples,
    })
}

/// 取文件时长（毫秒）。优先 STREAMINFO（零成本），
/// 拿不到时返回 `None` 交给调用方用平台给的时长兜底。
pub fn flac_duration_ms(path: &Path) -> Option<u64> {
    parse_flac_streaminfo(path).and_then(|i| i.duration_ms())
}

/// 读文件大小（`io::Error` 吞成 `None`，失败不影响主流程）
pub fn file_size(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|m| m.len())
}

/// 读任意音频文件的真实时长（毫秒）。
///
/// 用 lofty 解析容器头（mp3/m4a/ogg/wav/flac 都支持，开销极小）；
/// flac 解析失败时回退到 STREAMINFO。拿不到返回 `None`。
pub fn audio_duration_ms(path: &Path) -> Option<u64> {
    use lofty::file::AudioFile;
    if !path.is_file() {
        return None;
    }
    if let Ok(probed) = lofty::probe::Probe::open(path) {
        if let Ok(tagged) = probed.read() {
            let ms = tagged.properties().duration().as_millis() as u64;
            if ms > 0 {
                return Some(ms);
            }
        }
    }
    if path
        .extension()
        .map(|e| e.eq_ignore_ascii_case("flac"))
        .unwrap_or(false)
    {
        return flac_duration_ms(path).filter(|d| *d > 0);
    }
    None
}

// ---------------------------------------------------------------- 错误提示音哨兵
//
// 2026-12-26 实测：酷我等平台在**未登录/登录过期**时返回的不是错误页，
// 而是一段**合法的 mp3 提示音**（约 6 秒、~100KB，内容为「酷我音乐登录
// 已过期，请登录后再试」）。它魔数合法、解码器能解，于是 verify_audio
// 的魔数校验与 size>=1024 都拦不住，被当作正常下载/在线收听成功入库。
//
// 判据：把「实际文件时长」与「搜索结果的预期时长」对比。错误提示音
// 永远只有几秒，而歌曲普遍远超它。两条都满足才判可疑：
// 1. 预期时长 ≥ 30s（不知道预期时长就不判，避免误伤短歌）；
// 2. 实际时长 ≤ 预期时长的 25% 且实际时长 ≤ 20s（足够宽松，避免假阳性）。

/// 预期时长低于此值时不判（搜索结果时长不可靠或本来就是短音频）。
pub const PROMPT_MIN_EXPECTED_MS: u64 = 30_000;
/// 实际时长上限：错误提示音通常几秒，给到 20s 足够宽松。
pub const PROMPT_MAX_ACTUAL_MS: u64 = 20_000;

/// 是否像「平台的错误提示音」：实际播放时长远小于声明的歌曲时长。
///
/// 任一参数为 0（未知）→ `false`（不判，宁可放过也不误伤）。
pub fn is_error_prompt_audio(actual_ms: u64, expected_ms: u64) -> bool {
    if actual_ms == 0 || expected_ms == 0 {
        return false;
    }
    if expected_ms < PROMPT_MIN_EXPECTED_MS {
        return false;
    }
    actual_ms <= PROMPT_MAX_ACTUAL_MS && actual_ms.saturating_mul(4) <= expected_ms
}

/// 对已落盘文件做「错误提示音」检查，返回 `Some(实际时长ms)` 表示**命中**（应删文件拒绝）。
pub fn detect_error_prompt_file(path: &Path, expected_ms: u64) -> Option<u64> {
    let actual = audio_duration_ms(path)?;
    if is_error_prompt_audio(actual, expected_ms) {
        Some(actual)
    } else {
        None
    }
}

// ---------------------------------------------------------------- 便利封装

/// 对**已落盘的文件**做完整判定，返回结论 + 说明。
///
/// `fallback_duration_ms` 是平台给的时长（adapter 解析时拿到的）。
/// STREAMINFO 能给出时长时**优先用 STREAMINFO** —— 平台时长经常是
/// 十几秒的试听片段长度，或者干脆是 0。
pub fn judge_file(path: &Path, ext: &str, fallback_duration_ms: u64) -> Verdict {
    let Some(size) = file_size(path) else {
        return Verdict::Unknown;
    };
    if !crate::download::probe::is_lossless_ext(ext) {
        return Verdict::Lossy;
    }
    // flac 优先从 STREAMINFO 拿时长；其他无损容器（wav/aiff）用平台时长
    let duration = if ext.eq_ignore_ascii_case("flac") {
        flac_duration_ms(path).filter(|d| *d > 0).unwrap_or(fallback_duration_ms)
    } else {
        fallback_duration_ms
    };
    judge(ext, size, duration)
}

// 保留 Seek 导入的用途说明（读取头部用的 Read 已在上面使用）
#[allow(dead_code)]
fn _seek_stub(path: &Path) -> std::io::Result<u64> {
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(0))
}

// ---------------------------------------------------------------- 单测

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn average_kbps_basic() {
        // 30MB / 4 分钟 = 30*1024*1024*8 / 240000 ≈ 1048 kbps
        let size = 30 * 1024 * 1024u64;
        let dur = 240_000u64;
        let kbps = average_kbps(size, dur).unwrap();
        assert!((1000..1100).contains(&kbps), "got {kbps}");
    }

    #[test]
    fn average_kbps_guards_zero() {
        assert_eq!(average_kbps(0, 1000), None);
        assert_eq!(average_kbps(1000, 0), None);
        assert_eq!(average_kbps(0, 0), None);
    }

    #[test]
    fn detects_128k_flac() {
        // 128k → 4 分钟约 3.84 MB
        let size = 3_840_000u64;
        let dur = 240_000u64;
        assert!(matches!(
            judge("flac", size, dur),
            Verdict::FakeLossless { .. }
        ));
    }

    #[test]
    fn detects_320k_flac() {
        // 320k → 4 分钟约 9.6 MB。这是 musicdl 判据能抓的上限
        let size = 9_600_000u64;
        let dur = 240_000u64;
        assert!(matches!(
            judge("flac", size, dur),
            Verdict::FakeLossless { .. }
        ));
    }

    #[test]
    fn accepts_real_cd_flac() {
        // 4 分钟 CD 级无损约 30 MB
        assert_eq!(judge("flac", 30_000_000, 240_000), Verdict::Lossless);
    }

    #[test]
    fn gray_zone_is_suspicious_not_fake() {
        // 约 800 kbps → 落在 700~880 之间
        let kbps_target = 800u64;
        let dur = 240_000u64;
        let size = kbps_target * dur / 8;
        assert!(matches!(
            judge("flac", size, dur),
            Verdict::Suspicious { .. }
        ));
    }

    #[test]
    fn mp3_is_lossy_not_fake() {
        assert_eq!(judge("mp3", 9_600_000, 240_000), Verdict::Lossy);
    }

    #[test]
    fn zero_duration_is_unknown() {
        assert_eq!(judge("flac", 30_000_000, 0), Verdict::Unknown);
    }

    /// 构造一个最小 FLAC 头：44.1kHz / 2ch / 16bit / 240 秒
    fn write_fake_flac(path: &Path, sample_rate: u32, bps: u8, channels: u8, total: u64) {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"fLaC");
        // 最后一个块、type=0、长度=34
        buf.extend_from_slice(&[0x80, 0x00, 0x00, 0x22]);
        buf.extend_from_slice(&4096u16.to_be_bytes()); // min_block
        buf.extend_from_slice(&4096u16.to_be_bytes()); // max_block
        buf.extend_from_slice(&[0, 0, 0]); // min_frame
        buf.extend_from_slice(&[0, 0, 0]); // max_frame
        // 打包 64 位：sr(20) ch-1(3) bps-1(5) total(36)
        let acc: u64 = ((sample_rate as u64) << 44)
            | (((channels as u64) - 1) << 41)
            | (((bps as u64) - 1) << 36)
            | (total & 0x0F_FFFF_FFFF);
        buf.extend_from_slice(&acc.to_be_bytes());
        buf.extend_from_slice(&[0u8; 16]); // md5
        let mut f = std::fs::File::create(path).unwrap();
        f.write_all(&buf).unwrap();
    }

    #[test]
    fn parses_streaminfo_fields() {
        let dir = std::env::temp_dir().join(format!("aurora_q_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.flac");
        // 44.1kHz / 2ch / 16bit / 240 秒 = 10_584_000 样本
        write_fake_flac(&p, 44_100, 16, 2, 10_584_000);
        let i = parse_flac_streaminfo(&p).unwrap();
        assert_eq!(i.sample_rate, 44_100);
        assert_eq!(i.channels, 2);
        assert_eq!(i.bits_per_sample, 16);
        assert_eq!(i.total_samples, 10_584_000);
        assert_eq!(i.duration_ms(), Some(240_000));
        assert!(!i.is_hires());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_hires_streaminfo() {
        let dir = std::env::temp_dir().join(format!("aurora_qh_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("h.flac");
        write_fake_flac(&p, 96_000, 24, 2, 240_000);
        let i = parse_flac_streaminfo(&p).unwrap();
        assert_eq!(i.sample_rate, 96_000);
        assert_eq!(i.bits_per_sample, 24);
        assert!(i.is_hires());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_non_flac() {
        let dir = std::env::temp_dir().join(format!("aurora_qn_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("x.mp3");
        std::fs::write(&p, b"ID3\x03\x00\x00\x00\x00\x00\x00").unwrap();
        assert!(parse_flac_streaminfo(&p).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 端到端：假 flac（STREAMINFO 说 240 秒，但文件只有 9.6MB）
    #[test]
    fn judge_file_uses_streaminfo_duration() {
        let dir = std::env::temp_dir().join(format!("aurora_qe_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("e.flac");
        write_fake_flac(&p, 44_100, 16, 2, 10_584_000); // 240 秒
        // 追加填充到 9.6MB（≈320k）
        let pad = vec![0u8; 9_600_000 - 42];
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(&pad).unwrap();
        drop(f);
        // 平台说时长 0，但 STREAMINFO 有 —— 必须用 STREAMINFO
        let v = judge_file(&p, "flac", 0);
        assert!(matches!(v, Verdict::FakeLossless { .. }), "got {v:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---------- 平台错误提示音哨兵（2026-12-26） ----------

    #[test]
    fn error_prompt_detects_short_prompt_audio() {
        // 酷我提示音约 6 秒，声明歌曲 3-4 分钟 → 命中
        assert!(is_error_prompt_audio(6_260, 239_152));
        assert!(is_error_prompt_audio(6_000, 180_000));
        // 边界：恰好 20s / 50% 仍算命中
        assert!(is_error_prompt_audio(20_000, 80_000));
        // 正常歌曲：实际与声明接近 → 不命中
        assert!(!is_error_prompt_audio(239_000, 239_152));
        assert!(!is_error_prompt_audio(180_000, 190_000));
        // 声明时长未知（0）→ 不判，避免误伤
        assert!(!is_error_prompt_audio(6_000, 0));
        assert!(!is_error_prompt_audio(0, 200_000));
        // 声明时长很短（<30s，可能是短音频/音效）→ 不判
        assert!(!is_error_prompt_audio(5_000, 20_000));
        // 实际时长 > 20s 的「缩水」不算提示音（可能是切了片段，仍不判）
        assert!(!is_error_prompt_audio(25_000, 200_000));
    }

    /// 造一个可被 lofty 识别时长的最小 WAV（PCM 16bit 单声道）。
    fn write_test_wav(path: &Path, rate: u32, secs: u32) {
        let frames = rate * secs;
        let data_len = frames * 2;
        let mut b = Vec::with_capacity(44 + data_len as usize);
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data_len).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes()); // mono
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&(rate * 2).to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data_len.to_le_bytes());
        b.extend_from_slice(&vec![0u8; data_len as usize]);
        std::fs::write(path, b).unwrap();
    }

    #[test]
    fn audio_duration_ms_reads_container_duration() {
        let dir = std::env::temp_dir().join(format!("aurora_dur_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("d.wav");
        write_test_wav(&p, 8_000, 6);
        let ms = audio_duration_ms(&p).expect("应读出 WAV 时长");
        assert!((5_800..=6_200).contains(&ms), "got {ms}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detect_error_prompt_file_flags_short_audio_vs_long_expected() {
        let dir = std::env::temp_dir().join(format!("aurora_ep_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 6 秒的「提示音」，声明的歌曲 240 秒 → 命中
        let short = dir.join("prompt.wav");
        write_test_wav(&short, 8_000, 6);
        assert!(detect_error_prompt_file(&short, 240_000).is_some());
        // 同一文件但声明时长很短（<30s）→ 不判（短音频不是提示音）
        assert!(detect_error_prompt_file(&short, 10_000).is_none());
        // 正常长度的歌（>20s）→ 不命中
        let long = dir.join("song.wav");
        write_test_wav(&long, 8_000, 30);
        assert!(detect_error_prompt_file(&long, 240_000).is_none());
        // 文件不存在 → None，不 panic
        assert!(detect_error_prompt_file(&dir.join("nope.wav"), 240_000).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verdict_describe_nonempty() {
        for v in [
            Verdict::Lossless,
            Verdict::FakeLossless { kbps: 128 },
            Verdict::Suspicious { kbps: 800 },
            Verdict::Lossy,
            Verdict::Unknown,
        ] {
            assert!(!v.describe().is_empty());
        }
        assert!(Verdict::FakeLossless { kbps: 128 }.is_noteworthy());
        assert!(!Verdict::Lossless.is_noteworthy());
    }
}
