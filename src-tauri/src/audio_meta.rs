//! 音频元数据：直接解析文件头读取时长（毫秒）
//!
//! 迁移自原 Python `utils/media_duration.py`，不引入重依赖：只读文件头，
//! 单文件耗时在微秒级，可安全地放在后台线程里扫描整个音乐库。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

// ---------------------------------------------------------------- MP3

const BITRATES_V1_L1: [u32; 16] = [
    0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
];
const BITRATES_V1_L2: [u32; 16] = [
    0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 0,
];
const BITRATES_V1_L3: [u32; 16] = [
    0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
];
const BITRATES_V2_L1: [u32; 16] = [
    0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256, 0,
];
const BITRATES_V2_L23: [u32; 16] = [
    0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
];

const SAMPLE_RATES: [[u32; 3]; 4] = [
    [11025, 12000, 8000],  // MPEG 2.5
    [0, 0, 0],             // 保留
    [22050, 24000, 16000], // MPEG 2
    [44100, 48000, 32000], // MPEG 1
];

fn parse_mp3_header(b: &[u8]) -> Option<(u32, u32, u32)> {
    if b.len() < 4 || b[0] != 0xFF || (b[1] & 0xE0) != 0xE0 {
        return None;
    }
    let version_bits = (b[1] >> 3) & 0x03;
    let layer_bits = (b[1] >> 1) & 0x03;
    if version_bits == 1 || layer_bits == 0 {
        return None;
    }
    let bitrate_idx = (b[2] >> 4) as usize & 0x0F;
    let rate_idx = (b[2] >> 2) as usize & 0x03;
    if bitrate_idx == 0 || bitrate_idx == 15 || rate_idx == 3 {
        return None;
    }
    let is_v1 = version_bits == 3;
    let table = match (is_v1, layer_bits) {
        (true, 1) => &BITRATES_V1_L1,
        (true, 2) => &BITRATES_V1_L2,
        (true, _) => &BITRATES_V1_L3,
        (false, 1) => &BITRATES_V2_L1,
        (false, _) => &BITRATES_V2_L23,
    };
    let bitrate = table[bitrate_idx];
    if bitrate == 0 {
        return None;
    }
    let sample_rate = SAMPLE_RATES[version_bits as usize][rate_idx];
    if sample_rate == 0 {
        return None;
    }
    let samples = match layer_bits {
        1 => 384,
        2 => 1152,
        _ => {
            if is_v1 {
                1152
            } else {
                576
            }
        }
    };
    Some((bitrate, sample_rate, samples))
}

fn mp3_duration(path: &Path, size: u64) -> u64 {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(_) => return 0,
    };
    // 跳过 ID3v2
    let mut head = [0u8; 10];
    if f.read(&mut head).unwrap_or(0) == 10 && &head[0..3] == b"ID3" {
        let sz = ((head[6] as u64 & 0x7F) << 21)
            | ((head[7] as u64 & 0x7F) << 14)
            | ((head[8] as u64 & 0x7F) << 7)
            | (head[9] as u64 & 0x7F);
        let _ = f.seek(SeekFrom::Start(10 + sz));
    } else {
        let _ = f.seek(SeekFrom::Start(0));
    }
    let offset = f.stream_position().unwrap_or(0);

    let mut buf = vec![0u8; 64 * 1024];
    let n = f.read(&mut buf).unwrap_or(0);
    buf.truncate(n);
    let mut frame: Option<(u32, u32, u32)> = None;
    let mut frame_at = 0u64;
    for i in 0..buf.len().saturating_sub(4) {
        if let Some(h) = parse_mp3_header(&buf[i..i + 4]) {
            frame = Some(h);
            frame_at = offset + i as u64;
            break;
        }
    }
    let (bitrate, sample_rate, samples) = match frame {
        Some(v) => v,
        None => return 0,
    };

    // VBR：Xing / Info 头里有总帧数
    let window = &buf[..buf.len().min(4096)];
    for tag in [b"Xing", b"Info"] {
        if let Some(pos) = find(window, tag) {
            if pos + 12 <= window.len() {
                let flags = u32::from_be_bytes([
                    window[pos + 4],
                    window[pos + 5],
                    window[pos + 6],
                    window[pos + 7],
                ]);
                if flags & 0x01 != 0 {
                    let frames = u32::from_be_bytes([
                        window[pos + 8],
                        window[pos + 9],
                        window[pos + 10],
                        window[pos + 11],
                    ]);
                    if frames > 0 {
                        return (frames as u64 * samples as u64 * 1000) / sample_rate as u64;
                    }
                }
            }
        }
    }

    // CBR：按字节数估算
    let audio_bytes = size.saturating_sub(frame_at);
    (audio_bytes * 8 * 1000) / (bitrate as u64 * 1000)
}

// ---------------------------------------------------------------- WAV

fn wav_duration(path: &Path) -> u64 {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(_) => return 0,
    };
    let mut riff = [0u8; 12];
    if f.read(&mut riff).unwrap_or(0) < 12 || &riff[0..4] != b"RIFF" {
        return 0;
    }
    let mut byte_rate = 0u64;
    loop {
        let mut hdr = [0u8; 8];
        if f.read(&mut hdr).unwrap_or(0) < 8 {
            break;
        }
        let cid = &hdr[0..4];
        let csize = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;
        if cid == b"fmt " {
            let mut body = vec![0u8; csize.min(64) as usize];
            let got = f.read(&mut body).unwrap_or(0);
            if got >= 12 {
                byte_rate = u32::from_le_bytes([body[8], body[9], body[10], body[11]]) as u64;
            }
            let _ = f.seek(SeekFrom::Current((csize as i64 - got as i64).max(0)));
        } else if cid == b"data" {
            if byte_rate == 0 {
                return 0;
            }
            return (csize * 1000) / byte_rate;
        } else {
            let _ = f.seek(SeekFrom::Current((csize + (csize & 1)) as i64));
        }
    }
    0
}

// ---------------------------------------------------------------- FLAC

fn flac_duration(path: &Path) -> u64 {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(_) => return 0,
    };
    let mut magic = [0u8; 4];
    if f.read(&mut magic).unwrap_or(0) < 4 || &magic != b"fLaC" {
        return 0;
    }
    loop {
        let mut hdr = [0u8; 4];
        if f.read(&mut hdr).unwrap_or(0) < 4 {
            return 0;
        }
        let last = hdr[0] & 0x80 != 0;
        let btype = hdr[0] & 0x7F;
        let blen = ((hdr[1] as usize) << 16) | ((hdr[2] as usize) << 8) | hdr[3] as usize;
        if btype == 0 {
            // STREAMINFO
            let mut data = vec![0u8; blen.min(64)];
            let got = f.read(&mut data).unwrap_or(0);
            if got < 18 {
                return 0;
            }
            let bits = u64::from_be_bytes([
                data[10], data[11], data[12], data[13], data[14], data[15], data[16], data[17],
            ]);
            let sample_rate = (bits >> 44) & 0xF_FFFF;
            let total_samples = bits & ((1u64 << 36) - 1);
            if sample_rate == 0 {
                return 0;
            }
            return (total_samples * 1000) / sample_rate;
        }
        let _ = f.seek(SeekFrom::Current(blen as i64));
        if last {
            return 0;
        }
    }
}

// ---------------------------------------------------------------- OGG / Opus

fn ogg_duration(path: &Path, size: u64) -> u64 {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(_) => return 0,
    };
    let mut head = vec![0u8; 65536];
    let n = f.read(&mut head).unwrap_or(0);
    head.truncate(n);

    let mut sample_rate = 48000u64;
    let mut pre_skip = 0u64;
    if let Some(pos) = find(&head, b"OpusHead") {
        if head.len() > pos + 12 {
            pre_skip = u16::from_le_bytes([head[pos + 10], head[pos + 11]]) as u64;
        }
    } else if let Some(pos) = find(&head, b"\x01vorbis") {
        if head.len() > pos + 16 {
            let sr = u32::from_le_bytes([
                head[pos + 12],
                head[pos + 13],
                head[pos + 14],
                head[pos + 15],
            ]) as u64;
            if sr > 0 {
                sample_rate = sr;
            }
        }
    }

    let tail_len = size.min(128 * 1024);
    if f.seek(SeekFrom::Start(size - tail_len)).is_err() {
        return 0;
    }
    let mut tail = vec![0u8; tail_len as usize];
    let got = f.read(&mut tail).unwrap_or(0);
    tail.truncate(got);

    let mut granule: i64 = -1;
    let mut search_end = tail.len();
    while let Some(pos) = rfind(&tail[..search_end], b"OggS") {
        if pos + 14 <= tail.len() {
            let g = i64::from_le_bytes([
                tail[pos + 6],
                tail[pos + 7],
                tail[pos + 8],
                tail[pos + 9],
                tail[pos + 10],
                tail[pos + 11],
                tail[pos + 12],
                tail[pos + 13],
            ]);
            if g >= 0 {
                granule = g;
                break;
            }
        }
        if pos == 0 {
            break;
        }
        search_end = pos;
    }
    if granule <= 0 || sample_rate == 0 {
        return 0;
    }
    let total = (granule as u64).saturating_sub(pre_skip);
    (total * 1000) / sample_rate
}

// ---------------------------------------------------------------- MP4 / M4A

fn mp4_find_box(f: &mut File, start: u64, end: u64, wanted: &[&[u8; 4]]) -> Option<(u64, u64)> {
    let mut pos = start;
    while pos + 8 <= end {
        if f.seek(SeekFrom::Start(pos)).is_err() {
            return None;
        }
        let mut hdr = [0u8; 8];
        if f.read_exact(&mut hdr).is_err() {
            return None;
        }
        let mut size = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let btype = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let mut header = 8u64;
        if size == 1 {
            let mut ext = [0u8; 8];
            if f.read_exact(&mut ext).is_err() {
                return None;
            }
            size = u64::from_be_bytes(ext);
            header = 16;
        } else if size == 0 {
            size = end - pos;
        }
        if size < header {
            return None;
        }
        let body = pos + header;
        let bend = (pos + size).min(end);
        if btype == *wanted[0] {
            if wanted.len() == 1 {
                return Some((body, bend));
            }
            if let Some(found) = mp4_find_box(f, body, bend, &wanted[1..]) {
                return Some(found);
            }
        }
        pos += size;
    }
    None
}

fn mp4_duration(path: &Path) -> u64 {
    let size = match std::fs::metadata(path) {
        Ok(m) => m.len(),
        Err(_) => return 0,
    };
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(_) => return 0,
    };
    let (body, bend) = match mp4_find_box(&mut f, 0, size, &[b"moov", b"mvhd"]) {
        Some(v) => v,
        None => return 0,
    };
    let mut data = vec![0u8; (bend - body).min(64) as usize];
    if f.seek(SeekFrom::Start(body)).is_err() {
        return 0;
    }
    let got = f.read(&mut data).unwrap_or(0);
    if got < 20 {
        return 0;
    }
    let version = data[0];
    let (timescale, duration) = if version == 1 {
        if got < 32 {
            return 0;
        }
        (
            u32::from_be_bytes([data[20], data[21], data[22], data[23]]) as u64,
            u64::from_be_bytes([
                data[24], data[25], data[26], data[27], data[28], data[29], data[30], data[31],
            ]),
        )
    } else {
        (
            u32::from_be_bytes([data[12], data[13], data[14], data[15]]) as u64,
            u32::from_be_bytes([data[16], data[17], data[18], data[19]]) as u64,
        )
    };
    if timescale == 0 {
        return 0;
    }
    (duration * 1000) / timescale
}

// ---------------------------------------------------------------- 公共入口

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

fn rfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).rposition(|w| w == needle)
}

pub fn is_audio_file(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    // 🔴 只列**解码器真正支持**的格式（与 Cargo.toml 里 symphonia 的 feature 一致）。
    //
    //    曾经把 wma / ape 也列进来，但它们没有对应的解码器：
    //    文件能导入、能进列表，一点播放就失败 —— 用户看到的是"文件损坏"，
    //    而实际上是"我们根本没打算支持它"。宁可导入时明确拒绝。
    matches!(
        ext.as_str(),
        "mp3" | "wav" | "flac" | "ogg" | "oga" | "opus" | "m4a" | "aac" | "m4r" | "mp4"
    )
}

/// 是否是各音乐平台的**加密专有格式**。
///
/// 这些不是标准音频：平台客户端下载时在 mp3/flac 外面套了一层密钥加密。
/// 我们不做解密（合规 + 维护成本 + QQ 的密钥绑账号），
/// 但必须能认出来 —— 否则用户拖一堆 .ncm 进来，程序静默忽略，
/// 他会以为文件坏了或软件坏了。
///
/// ⚠️ 这份列表要和前端 `src/lib/utils.ts` 的 `LOCKED_FORMATS` 保持一致。
pub fn is_locked_audio(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    matches!(
        ext.as_str(),
        "ncm"                                   // 网易云
            | "kgm" | "kgma"                    // 酷狗
            | "kwm"                             // 酷我
            | "qmc0" | "qmc2" | "qmc3" | "qmcflac" | "qmcogg" | "qmcra"  // QQ
            | "mflac" | "mgg" | "mgg1" | "mgg2" // QQ（密钥绑账号）
    )
}

/// 读取时长；解析失败返回 0
pub fn read_duration_ms(path: &str) -> u64 {
    let p = Path::new(path);
    if !p.is_file() {
        return 0;
    }
    let size = match std::fs::metadata(p) {
        Ok(m) => m.len(),
        Err(_) => return 0,
    };
    let mut head = [0u8; 16];
    let n = File::open(p).and_then(|mut f| f.read(&mut head)).unwrap_or_default();
    if n < 4 {
        return 0;
    }
    if &head[0..4] == b"fLaC" {
        return flac_duration(p);
    }
    if &head[0..4] == b"RIFF" {
        return wav_duration(p);
    }
    if &head[0..4] == b"OggS" {
        return ogg_duration(p, size);
    }
    if n >= 8 && &head[4..8] == b"ftyp" {
        return mp4_duration(p);
    }
    if &head[0..3] == b"ID3" || head[0] == 0xFF {
        return mp3_duration(p, size);
    }
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    match ext.as_str() {
        "mp3" => mp3_duration(p, size),
        "m4a" | "m4r" | "mp4" | "aac" | "mov" => mp4_duration(p),
        "wav" => wav_duration(p),
        "flac" => flac_duration(p),
        "ogg" | "opus" | "oga" => ogg_duration(p, size),
        _ => 0,
    }
}

/// 从文件名推断「歌手 / 歌名」。
///
/// 支持两种命名习惯，**后缀规则优先**：
/// 1. `歌名-署名`（如 `晴天-五年`）—— 署名在**尾部**，前面全是歌名。
///    这是本项目用户的主用习惯，且署名可能没有分隔符
///    （`晴天五年` 也算），所以必须靠「已知署名」来判，不能靠位置猜。
/// 2. `歌手 - 歌名`（通用习惯）—— 分隔符两侧有空格时按前半段是歌手。
///
/// 🔴 不能用位置猜测处理第 1 种：`不觉得黑夜有多长-五年` 按 `-` 切开后
/// 前半段会被误判成歌手，界面上就会显示「标题=五年 / 艺术家=不觉得黑夜有多长」。
///
/// `known_artists` 是用户在设置里配置的自己的署名列表（默认含 `五年`）。
pub fn split_artist_title(stem: &str) -> (String, String) {
    split_artist_title_with(stem, &default_artist_aliases())
}

/// 默认署名：本项目作者的艺名。用户在设置里可覆盖。
pub fn default_artist_aliases() -> Vec<String> {
    vec!["五年".to_string()]
}

/// 带署名列表的解析。署名命中尾部时优先，否则退回通用规则。
pub fn split_artist_title_with(stem: &str, aliases: &[String]) -> (String, String) {
    let text = stem.trim();

    // ---- 1. 尾部署名优先（`歌名-五年` / `歌名 - 五年` / `歌名五年`）
    // 长的先匹配，避免「五年」抢了「小五年」这种更长的署名
    let mut sorted: Vec<&String> = aliases.iter().filter(|a| !a.trim().is_empty()).collect();
    sorted.sort_by_key(|a| std::cmp::Reverse(a.chars().count()));
    for alias in sorted {
        let alias = alias.trim();
        if let Some(prefix) = text.strip_suffix(alias) {
            // 去掉署名和紧挨着的分隔符
            let title = prefix
                .trim_end_matches(['-', '–', '—', '_', '·', ' '])
                .trim();
            if !title.is_empty() && title != alias {
                return (alias.to_string(), title.to_string());
            }
        }
    }

    // ---- 2. 通用规则：`A - B` 形式，判断哪一边是歌手
    //
    // 这里有真实的歧义：`歌手 - 歌名` 和 `歌名 - 歌手` 都是常见写法。
    // 单看位置会判错（`月亮代表我的心 - 邓丽君` 的前半段是歌名）。
    // 采取两个启发式，任一命中就认后者为歌手：
    //   a) 一边明显更短（歌手名通常比歌名短）
    //   b) 一边本身就是一个已知署名
    for sep in [" - ", " – ", " — "] {
        if let Some((a, b)) = text.split_once(sep) {
            let left = a.trim();
            let right = b.trim();
            if left.is_empty() || right.is_empty() {
                continue;
            }
            // b) 右侧是已知署名 → 右侧是歌手
            if aliases.iter().any(|x| x.trim() == right) {
                return (right.to_string(), left.to_string());
            }
            // b') 左侧是已知署名 → 左侧是歌手
            if aliases.iter().any(|x| x.trim() == left) {
                return (left.to_string(), right.to_string());
            }
            let (l, r) = (left.chars().count(), right.chars().count());
            // a) 右侧显著更短（且短到像人名）→ 右侧是歌手
            if r <= 12 && r * 2 < l {
                return (right.to_string(), left.to_string());
            }
            // 否则按通用约定：左侧是歌手
            if l <= 24 {
                return (left.to_string(), right.to_string());
            }
            return (right.to_string(), left.to_string());
        }
    }
    // ---- 3. 最后才用裸 `-`，且要求两侧都像人名/歌名（长度都不超过 24）
    if let Some((a, b)) = text.split_once('-') {
        let artist = a.trim();
        let title = b.trim();
        if !artist.is_empty()
            && !title.is_empty()
            && artist.chars().count() <= 24
            && title.chars().count() <= 60
        {
            return (artist.to_string(), title.to_string());
        }
    }
    (String::new(), text.to_string())
}

fn norm_side(s: &str) -> String {
    s.trim()
        .trim_end_matches(['.', '·', ' '])
        .to_lowercase()
}

/// 按「内嵌标签优先，没有标签项再按文件名解析兜底」合并出 `(artist, title)`。
///
/// 规则（2026-12-25 用户拍板）：
/// - `tag_title` / `tag_artist` 非空时优先用对应标签值；
/// - 标签缺一项时，若 `A - B` 分隔符两侧中的某一侧能与标签已给的 title 或 artist 对上，
///   先用这个已知项定方向（`A - 已知歌手` → 歌名取 A，`已知歌名 - B` → 歌手取 B），
///   对不上或没有分隔符再退回 `split_artist_title` 的通用解析。
pub fn resolve_names_with_tags(
    stem: &str,
    tag_title: Option<&str>,
    tag_artist: Option<&str>,
) -> (String, String) {
    let tag_t = tag_title.map(str::trim).filter(|s| !s.is_empty());
    let tag_a = tag_artist.map(str::trim).filter(|s| !s.is_empty());
    let (fallback_artist, fallback_title) = split_artist_title(stem);

    let pair = [" - ", " – ", " — "]
        .iter()
        .find_map(|sep| stem.split_once(sep))
        .map(|(a, b)| (a.trim(), b.trim()))
        .filter(|(l, r)| !l.is_empty() && !r.is_empty());

    let title = if let Some(t) = tag_t {
        t.to_string()
    } else if let Some((l, r)) = pair {
        if let Some(ta) = tag_a {
            let nta = norm_side(ta);
            if norm_side(r) == nta {
                l.to_string()
            } else if norm_side(l) == nta {
                r.to_string()
            } else if fallback_title.trim().is_empty() {
                stem.trim().to_string()
            } else {
                fallback_title
            }
        } else if fallback_title.trim().is_empty() {
            stem.trim().to_string()
        } else {
            fallback_title
        }
    } else if fallback_title.trim().is_empty() {
        stem.trim().to_string()
    } else {
        fallback_title
    };

    let artist = if let Some(a) = tag_a {
        a.to_string()
    } else if let Some((l, r)) = pair {
        if let Some(tt) = tag_t {
            let ntt = norm_side(tt);
            if norm_side(l) == ntt {
                r.to_string()
            } else if norm_side(r) == ntt {
                l.to_string()
            } else {
                fallback_artist
            }
        } else {
            fallback_artist
        }
    } else {
        fallback_artist
    };

    (artist, title)
}

/// 与音频同名/同目录的歌词文件
pub fn find_matching_lrc(audio_path: &str) -> Option<String> {
    let p = Path::new(audio_path);
    let parent = p.parent()?;
    let stem = p.file_stem()?.to_string_lossy().to_string();
    for ext in ["lrc", "LRC", "srt", "SRT"] {
        let cand = parent.join(format!("{}.{}", stem, ext));
        if cand.exists() {
            return Some(cand.to_string_lossy().to_string());
        }
    }
    None
}

#[cfg(test)]
pub fn is_lyric_file(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    ext == "lrc" || ext == "srt"
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn splits_artist_and_title() {
        // 通用格式：歌手 - 歌名
        assert_eq!(
            split_artist_title("五年 - 冈仁波齐"),
            ("五年".to_string(), "冈仁波齐".to_string())
        );
        assert_eq!(
            split_artist_title("Just A Song"),
            (String::new(), "Just A Song".to_string())
        );
    }

    /// 🔴 回归：`歌名-署名` 格式曾把 title/artist 弄反
    /// （界面显示「标题=五年 / 艺术家=不觉得黑夜有多长」）
    #[test]
    fn suffix_alias_wins_over_position_guess() {
        assert_eq!(
            split_artist_title("不觉得黑夜有多长-五年"),
            ("五年".to_string(), "不觉得黑夜有多长".to_string())
        );
        // 带空格的分隔符
        assert_eq!(
            split_artist_title("东琯的羽裳 - 五年"),
            ("五年".to_string(), "东琯的羽裳".to_string())
        );
        // 完全没有分隔符
        assert_eq!(
            split_artist_title("云上孤吟五年"),
            ("五年".to_string(), "云上孤吟".to_string())
        );
        // 文件名里本身带括号
        assert_eq!(
            split_artist_title("从未爱过（对唱版）-五年"),
            ("五年".to_string(), "从未爱过（对唱版）".to_string())
        );
    }

    #[test]
    fn alias_does_not_hijack_other_artists() {
        // 别人的歌不该被认成自己的署名
        assert_eq!(
            split_artist_title("月亮代表我的心 - 邓丽君"),
            ("邓丽君".to_string(), "月亮代表我的心".to_string())
        );
        assert_eq!(
            split_artist_title("被遗忘的时光 - 蔡琴"),
            ("蔡琴".to_string(), "被遗忘的时光".to_string())
        );
    }

    #[test]
    fn tags_first_then_filename_fallback_per_field() {
        // 1) 标签齐全 → 标签赢（即使用户文件名是 `歌名 - 歌手` 且长度启发式会判反）
        assert_eq!(
            resolve_names_with_tags("七剑战歌 - 川井憲次", Some("七剑战歌"), Some("川井憲次")),
            ("川井憲次".to_string(), "七剑战歌".to_string())
        );
        assert_eq!(
            resolve_names_with_tags("Last Reunion - Peter Roe", Some("Last Reunion"), Some("Peter Roe")),
            ("Peter Roe".to_string(), "Last Reunion".to_string())
        );
        // 2) 标签与文件名歌名不同 → 用户拍板「标签优先」，标签赢
        assert_eq!(
            resolve_names_with_tags("云上孤吟-五年", Some("弦上征途"), Some("五年")),
            ("五年".to_string(), "弦上征途".to_string())
        );
        // 3) 标签缺 artist（含空白字符串）→ 歌名取标签、歌手按文件名解析兜底
        assert_eq!(
            resolve_names_with_tags("借漫天的雪 - 瓦特", Some("借漫天的雪(翻唱)"), Some("   ")),
            ("瓦特".to_string(), "借漫天的雪(翻唱)".to_string())
        );
        assert_eq!(
            resolve_names_with_tags("Last Reunion - Peter Roe", None, Some("Peter Roe")),
            ("Peter Roe".to_string(), "Last Reunion".to_string())
        );
        // 反向：标签只有歌名时，按「已知歌名 - 另一側」定歌手，不被长度规则误导
        assert_eq!(
            resolve_names_with_tags("七剑战歌 - 川井憲次", Some("七剑战歌"), None),
            ("川井憲次".to_string(), "七剑战歌".to_string())
        );
        assert_eq!(
            resolve_names_with_tags("Children of the Dark - Mono Inc", None, Some("Mono Inc.")),
            ("Mono Inc.".to_string(), "Children of the Dark".to_string())
        );
        // 4) 标签全空/读取失败 → 完整退回文件名解析
        assert_eq!(
            resolve_names_with_tags("Moon River - Frank Sinatra", None, None),
            split_artist_title("Moon River - Frank Sinatra")
        );
        // 5) 哈希文件名无分隔符：有标签用标签；无标签歌名兜底为 stem 且歌手为空
        assert_eq!(
            resolve_names_with_tags("90dc1c64001", Some("海屿你"), Some("林希泽")),
            ("林希泽".to_string(), "海屿你".to_string())
        );
        assert_eq!(
            resolve_names_with_tags("90dc1c64001", None, None),
            (String::new(), "90dc1c64001".to_string())
        );
    }

    #[test]
    fn handles_multiple_aliases_longest_first() {
        let aliases = vec!["五年".to_string(), "五年乐队".to_string()];
        // 长的优先，不会被「五年」截断成「五年乐队」标题
        assert_eq!(
            split_artist_title_with("归途-五年乐队", &aliases),
            ("五年乐队".to_string(), "归途".to_string())
        );
    }

    #[test]
    fn detects_audio_extensions() {
        assert!(is_audio_file("C:/a/b.mp3"));
        assert!(is_audio_file("C:/a/b.FLAC"));
        assert!(!is_audio_file("C:/a/b.txt"));

        // 🔴 白名单必须只含**解码器真正支持**的格式。
        //    wma / ape 没有对应解码器，导进来也放不了，已明确排除。
        //    如果将来给 symphonia 加了新 feature，这里要同步更新。
        assert!(!is_audio_file("C:/a/b.wma"), "wma 没有解码器，不该被接受");
        assert!(!is_audio_file("C:/a/b.ape"), "ape 没有解码器，不该被接受");
        assert!(!is_audio_file("C:/a/b.dsf"), "dsd 不支持");

        // 平台加密格式：不是标准音频，但要能认出来（用于提示，不是播放）
        assert!(is_locked_audio("C:/a/b.ncm"), "网易云加密");
        assert!(is_locked_audio("C:/a/b.KGM"), "酷狗加密，大小写不敏感");
        assert!(is_locked_audio("C:/a/b.qmcflac"), "QQ 加密");
        assert!(is_locked_audio("C:/a/b.mflac"), "QQ 加密（密钥绑账号）");
        assert!(is_locked_audio("C:/a/b.kwm"), "酷我加密");
        assert!(!is_locked_audio("C:/a/b.mp3"), "普通 mp3 不是加密格式");
        // 加密格式不能同时被判为可播放
        assert!(!is_audio_file("C:/a/b.ncm"));
        assert!(is_lyric_file("C:/a/b.lrc"));
    }

    /// 合成一个 1 秒 44.1kHz 立体声 16bit 的 WAV，验证时长解析
    #[test]
    fn reads_wav_duration() {
        let path = std::env::temp_dir().join("aurora_wav_test.wav");
        let data_size: u32 = 176_400; // 44100 * 2ch * 2byte
        let mut buf: Vec<u8> = Vec::new();
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&(36 + data_size).to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
        buf.extend_from_slice(&2u16.to_le_bytes()); // 立体声
        buf.extend_from_slice(&44_100u32.to_le_bytes());
        buf.extend_from_slice(&176_400u32.to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_size.to_le_bytes());
        buf.extend(std::iter::repeat(0u8).take(data_size as usize));

        {
            let mut f = File::create(&path).unwrap();
            f.write_all(&buf).unwrap();
        }
        let ms = read_duration_ms(&path.to_string_lossy());
        let _ = std::fs::remove_file(&path);
        assert!((990..=1010).contains(&ms), "duration = {ms}");
    }
}
