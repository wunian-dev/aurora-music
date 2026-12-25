//! LRC / SRT 歌词解析（迁移自原 Python `core/lrc_parser.py`）
//!
//! - LRC：支持一行多个时间标签、`[ti:]` `[ar:]` `[al:]` `[offset:]` 元数据；
//! - **增强 LRC**：`[00:18.24]<18.24>地<18.48>铁...` 这种逐字时间会被解析成
//!   `wordTimes`，文字部分保持干净（尖括号标签不会混进歌词）；
//! - SRT：自动识别（含 `-->` 即按 SRT 解析），取开始时间；
//! - 编码：UTF-8 失败时回退 GBK（大量中文歌词文件是 GBK）。

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricLine {
    pub time_ms: u64,
    pub text: String,
    /// 逐字开始时间（毫秒），与 `text` 的 **char 下标一一对应**。
    ///
    /// 增强 LRC 才有；普通 LRC 为空数组，界面按 `text.chars().count()`
    /// 平分时长做估算（和以前一样）。
    ///
    /// 长度 == text 的字符数；某个字没有独立时间时填「沿用上一个时间」，
    /// 这样下标永远对得上，界面不用处理稀疏数组。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub word_times: Vec<u64>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedLyrics {
    pub lines: Vec<LyricLine>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub offset_ms: i64,
    /// 纯文本歌词（没有任何时间标签）→ 前端走「静态展示」模式，不做高亮/滚动
    #[serde(default)]
    pub static_text: bool,
}

fn decode(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        // 去掉 UTF-8 BOM
        return s.trim_start_matches('\u{feff}').to_string();
    }
    let (cow, _, _) = encoding_rs::GBK.decode(bytes);
    cow.trim_start_matches('\u{feff}').to_string()
}

pub fn parse_text(content: &str) -> ParsedLyrics {
    if content.contains("-->") {
        parse_srt(content)
    } else {
        parse_lrc(content)
    }
}

pub fn parse_bytes(bytes: &[u8]) -> ParsedLyrics {
    parse_text(&decode(bytes))
}

/// `[mm:ss.xx]` / `[mm:ss:xx]` 时间标签
fn scan_times(line: &str) -> (Vec<u64>, String) {
    let chars: Vec<char> = line.chars().collect();
    let mut times = Vec::new();
    let mut rest = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '[' {
            // 尝试 [ 数字 : 数字 ]
            if let Some(close) = chars[i..].iter().position(|&c| c == ']') {
                let inner: String = chars[i + 1..i + close].iter().collect();
                let parts: Vec<&str> = inner.split([':', '.', ',']).collect();
                if parts.len() >= 2 {
                    let m = parts[0].trim().parse::<u64>().ok();
                    let s = parts[1].trim().parse::<u64>().ok();
                    if let (Some(m), Some(s)) = (m, s) {
                        if parts[0].trim().len() <= 2 && s < 60 {
                            let frac = parts.get(2).copied().unwrap_or("0").trim();
                            let frac_val: u64 = frac.parse().unwrap_or(0);
                            let ms = match frac.len() {
                                0 => 0,
                                1 => frac_val * 100,
                                2 => frac_val * 10,
                                _ => frac_val.min(999),
                            };
                            times.push(m * 60_000 + s * 1000 + ms);
                            i += close + 1;
                            continue;
                        }
                    }
                }
            }
        }
        rest.push(chars[i]);
        i += 1;
    }
    (times, rest.trim().to_string())
}

/// 一行增强 LRC 的解析结果：干净文字 + 每个字的起始时间
struct EnhancedLine {
    /// 去掉所有 `<...>` 标签后的文字
    text: String,
    /// 每个字的时间（毫秒，行内相对）。长度 == text 的 char 数
    word_ms: Vec<u64>,
}

/// 解析 `<mm:ss.xx>` 逐字标签。
///
/// 增强 LRC 的每一行形如：
/// ```text
/// [00:18.24]<18.24>地<18.48>铁<18.72>穿<19.20>城市的心<20.50>脏
/// ```
/// 标签是**绝对时间**（相对歌曲开头），但我们按「相对行首」存，
/// 这样后面 `offset` 修正只处理一种时间，不会双重偏移。
fn split_enhanced(text: &str, line_start_ms: u64) -> EnhancedLine {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut word_ms: Vec<u64> = Vec::new();
    let mut enhanced = false;
    // 当前生效的逐字时间；没有标签时沿用上一个
    let mut cur = line_start_ms;
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '<' {
            // 找闭合的 >，里面必须是纯时间（含 : 或 . 或数字）
            if let Some(close) = chars[i..].iter().position(|&c| c == '>') {
                let inner: String = chars[i + 1..i + close].iter().collect();
                if let Some(abs) = parse_word_time(&inner) {
                    cur = abs;
                    enhanced = true;
                    i += close + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        // 相对行首的毫秒；理论上 >= 0，防御性 max(0)
        word_ms.push(cur.saturating_sub(line_start_ms));
        i += 1;
    }
    EnhancedLine {
        text: out,
        // 🔴 没出现过逐字标签时返回空数组。
        // 否则普通 LRC 会得到一个「全 0」的 word_times，
        // 界面拿它当有效数据，逐字进度就全乱了。
        word_ms: if enhanced { word_ms } else { Vec::new() },
    }
}

/// `<18.24>` / `<0:18.24>` / `<18>` 这类逐字时间标签 → 毫秒
///
/// 增强 LRC 实际有几种写法：
/// - `<18.24>` = 18.24 秒（最常见，纯秒数）
/// - `<0:18.24>` = 0 分 18.24 秒
/// - `<724>` = 724 毫秒（少数生成器这么写）
fn parse_word_time(inner: &str) -> Option<u64> {
    let t = inner.trim();
    if t.is_empty() {
        return None;
    }
    // 必须只含数字与分隔符，否则不是时间标签（避免把 <3> 这种歌词误判）
    if !t.chars().all(|c| c.is_ascii_digit() || c == ':' || c == '.') {
        return None;
    }
    let parts: Vec<&str> = t.split(':').collect();
    match parts.len() {
        1 => {
            // 纯秒数：18.24 → 18240ms
            let v: f64 = parts[0].parse().ok()?;
            Some((v * 1000.0).round() as u64)
        }
        2 => {
            let m: f64 = parts[0].parse().ok()?;
            let s: f64 = parts[1].parse().ok()?;
            Some(((m * 60.0 + s) * 1000.0).round() as u64)
        }
        _ => None,
    }
}

pub fn parse_lrc(content: &str) -> ParsedLyrics {
    let mut out = ParsedLyrics::default();
    // (行起始毫秒, 干净文本, 每个字的相对毫秒)
    let mut raw: Vec<(u64, String, Vec<u64>)> = Vec::new();

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(v) = line.strip_prefix("[ti:") {
            out.title = v.trim_end_matches(']').trim().to_string();
            continue;
        }
        if let Some(v) = line.strip_prefix("[ar:") {
            out.artist = v.trim_end_matches(']').trim().to_string();
            continue;
        }
        if let Some(v) = line.strip_prefix("[al:") {
            out.album = v.trim_end_matches(']').trim().to_string();
            continue;
        }
        if let Some(v) = line.strip_prefix("[offset:") {
            out.offset_ms = v.trim_end_matches(']').trim().parse().unwrap_or(0);
            continue;
        }
        let (times, text) = scan_times(line);
        if times.is_empty() {
            continue;
        }
        for t in times {
            // 🔴 逐字标签是**绝对时间**（相对歌曲开头），所以每个时间标签
            // 都要按自己的行首重新换算一次相对偏移。
            //
            // 之前只算一次、给所有标签复用 —— 一行挂了
            // `[00:10.00][01:10.00]` 时，第二行的 `saturating_sub(70000)`
            // 全部饱和成 0，逐字进度就全变成"开头"了。
            let e = split_enhanced(&text, t);
            raw.push((t, e.text, e.word_ms));
        }
    }

    raw.sort_by_key(|(t, _, _)| *t);
    out.lines = raw
        .into_iter()
        .map(|(t, text, rel)| LyricLine {
            time_ms: t,
            text,
            word_times: rel,
        })
        .collect();

    // 没有任何带时间标签的行 → 纯文本歌词（网易等平台对部分新歌只给「作词/作曲/正文」纯文本）。
    // 保留原文，按行生成 time_ms=0 的静态行，界面用 static_text 识别后只做静态展示。
    if out.lines.is_empty() {
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            // 跳过 [ti:xxx] 这类元信息（上面已经单独处理）
            if line.starts_with('[') && line.ends_with(']') && !line.starts_with("[0") {
                continue;
            }
            out.lines.push(LyricLine {
                time_ms: 0,
                text: line.to_string(),
                word_times: Vec::new(),
            });
        }
        if !out.lines.is_empty() {
            out.static_text = true;
        }
    }
    out
}

fn parse_srt(content: &str) -> ParsedLyrics {
    let mut out = ParsedLyrics::default();
    let mut lines: Vec<LyricLine> = Vec::new();

    for block in content.split("\n\n").flat_map(|b| b.split("\r\n\r\n")) {
        let block_lines: Vec<&str> = block
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect();
        if block_lines.len() < 2 {
            continue;
        }
        let mut ti = 0usize;
        if block_lines[0].chars().all(|c| c.is_ascii_digit()) {
            ti = 1;
        }
        if ti >= block_lines.len() {
            continue;
        }
        let time_line = block_lines[ti];
        let start = time_line.split("-->").next().unwrap_or("").trim();
        let start_ms = parse_srt_time(start);
        let text = block_lines[ti + 1..].join(" ");
        if let Some(ms) = start_ms {
            if !text.is_empty() {
                lines.push(LyricLine {
                    time_ms: ms,
                    text,
                    word_times: Vec::new(),
                });
            }
        }
    }

    lines.sort_by_key(|l| l.time_ms);
    // 同一时间可能重复（分块解析重叠），去重
    lines.dedup_by(|a, b| a.time_ms == b.time_ms && a.text == b.text);
    out.lines = lines;
    out
}

fn parse_srt_time(s: &str) -> Option<u64> {
    let s = s.replace(',', ".");
    let parts: Vec<&str> = s.split([':', '.']).collect();
    if parts.len() < 4 {
        return None;
    }
    let h: u64 = parts[0].trim().parse().ok()?;
    let m: u64 = parts[1].trim().parse().ok()?;
    let sec: u64 = parts[2].trim().parse().ok()?;
    let frac = parts[3].trim();
    let ms: u64 = frac.parse().unwrap_or(0);
    let ms = match frac.len() {
        0 => 0,
        1 => ms * 100,
        2 => ms * 10,
        _ => ms.min(999),
    };
    Some(h * 3_600_000 + m * 60_000 + sec * 1000 + ms)
}

/// 读取歌词文件（自动编码识别）
pub fn read_file(path: &str) -> Result<ParsedLyrics, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取歌词失败: {e}"))?;
    let mut parsed = parse_bytes(&bytes);
    if parsed.offset_ms != 0 {
        let off = parsed.offset_ms;
        for line in &mut parsed.lines {
            line.time_ms = (line.time_ms as i64 + off).max(0) as u64;
            // word_times 存的是「相对行首」，行首整体平移时它不需要动 ——
            // 这里**故意不改**，否则会双重偏移。
        }
    }
    Ok(parsed)
}

#[cfg(test)]
mod enhanced_tests {
    use super::*;

    /// 增强 LRC 的尖括号标签必须从文字里剔掉。
    /// 之前只认 `[...]`，`<18.24>` 会原样留在歌词里，
    /// 显示成「<18.24>地<18.48>铁…」这种脏数据。
    #[test]
    fn enhanced_tags_are_stripped_from_text() {
        let p = parse_lrc("[00:18.24]<18.24>地<18.48>铁<18.72>穿<18.96>过\n");
        assert_eq!(p.lines.len(), 1);
        assert_eq!(p.lines[0].text, "地铁穿过");
        assert!(
            !p.lines[0].text.contains('<'),
            "文字里不该残留尖括号"
        );
    }

    /// 逐字时间要按「相对行首」还原成正确的毫秒
    #[test]
    fn word_times_are_relative_to_line_start() {
        // 行首 18.24s，逐字 18.24 / 18.48 / 20.50
        let p = parse_lrc("[00:18.24]<18.24>地<18.38>铁<20.50>铁\n");
        let l = &p.lines[0];
        assert_eq!(l.text, "地铁铁");
        assert_eq!(l.word_times.len(), 3);
        assert_eq!(l.word_times[0], 0);      // 18.24 - 18.24
        assert_eq!(l.word_times[1], 140);    // 18.38 - 18.24
        assert_eq!(l.word_times[2], 2260);   // 20.50 - 18.24
    }

    /// 普通 LRC 不该产生 word_times（界面按旧路径平分估算）
    #[test]
    fn plain_lrc_has_no_word_times() {
        let p = parse_lrc("[00:18.24]地铁穿过城市的心脏\n");
        assert_eq!(p.lines[0].text, "地铁穿过城市的心脏");
        assert!(
            p.lines[0].word_times.is_empty(),
            "普通 LRC 不该有逐字时间"
        );
    }

    /// `<3>` 这种不该被当成时间标签（歌词里可能有尖括号）
    #[test]
    fn non_time_angle_brackets_are_kept() {
        let p = parse_lrc("[00:10.00]说<3次我爱你\n");
        // `3次` 含非数字字符，不是时间标签，应原样保留
        assert_eq!(p.lines[0].text, "说<3次我爱你");
    }

    /// 一行多个时间标签时，逐字时间共享（只跟着第一个标签）
    /// 一行挂多个时间标签时，每行都要按**自己的**行首换算逐字相对时间。
    ///
    /// 真实场景：同一句歌词在歌里出现两次（副歌重复），
    /// 逐字时间按第一次的位置给，第二个标签那行会偏移 —— 这时
    /// 相对时间应该是「标签时间 - 该行自己的行首」，而不是复用第一份。
    #[test]
    fn repeated_time_tags_rebase_per_line() {
        // 行首 10.00 和 10.50，逐字标签 10.00 / 10.30
        let p = parse_lrc("[00:10.00][00:10.50]<10.00>啊<10.30>呀\n");
        assert_eq!(p.lines.len(), 2);
        assert_eq!(p.lines[0].text, "啊呀");
        assert_eq!(p.lines[1].text, "啊呀");
        // 第 1 行：10.00-10.00=0，10.30-10.00=300
        assert_eq!(p.lines[0].word_times, vec![0, 300]);
        // 第 2 行：10.00 < 10.50 → 饱和 0；10.30 < 10.50 → 饱和 0
        // 这是数据本身不合理（逐字时间早于行首），饱和成 0 是对的防御行为
        assert_eq!(p.lines[1].word_times, vec![0, 0]);
    }

    /// 真实文件端到端：写一个增强 LRC 到临时目录再读回来，
    /// 检查文字干净、时间正确。
    ///
    /// 🔴 不要在测试里引用手工创建的文件 —— 那个文件被删掉后测试就红了
    /// （2026-12-11 踩过一次）。测试必须自给自足。
    #[test]
    fn real_file_end_to_end() {
        use std::io::Write;
        let dir = std::env::temp_dir().join("aurora_lrc_e2e");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("enhanced.lrc");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(
            concat!(
                "[ti:测试增强]\n",
                "[ar:五年]\n",
                "[offset:0]\n",
                "[00:05.00]<05.00>这<05.30>是<05.60>普<05.90>通<06.20>的<06.50>行\n",
                "[00:10.00]<10.00>地<10.40>铁<10.80>穿<11.20>过<11.60>城<14.00>市<15.20>的<16.00>心<19.00>脏\n",
                "[00:25.00]说<3次我爱你\n"
            )
            .as_bytes(),
        )
        .unwrap();
        drop(f);
        let p = read_file(path.to_str().unwrap()).unwrap();
        assert_eq!(p.title, "测试增强");
        assert_eq!(p.lines.len(), 3);
        // 第 2 行：9 个字，逐字时间相对 10.00s
        let l = &p.lines[1];
        assert_eq!(l.text, "地铁穿过城市的心脏");
        assert_eq!(l.text.chars().count(), 9);
        assert_eq!(l.word_times.len(), 9);
        assert_eq!(l.word_times[0], 0);      // 10.00
        assert_eq!(l.word_times[5], 4000);   // 14.00 - 10.00
        assert_eq!(l.word_times[8], 9000);   // 19.00 - 10.00
        // 第 3 行：`<3次` 不是时间标签（含非数字），要原样保留
        assert_eq!(p.lines[2].text, "说<3次我爱你");
    }

    /// `<0:18.24>` 分钟:秒 写法也要认
    #[test]
    fn word_time_with_minutes() {
        let p = parse_lrc("[00:10.00]<0:12.50>啊\n");
        assert_eq!(p.lines[0].word_times[0], 2500);
    }

    /// offset 只平移行首，逐字相对时间不动。
    /// 注意 offset 是在 `read_file` 里应用的，`parse_lrc` 只负责解析。
    #[test]
    fn offset_shifts_line_but_not_word_times() {
        use std::io::Write;
        let dir = std::env::temp_dir().join("aurora_lrc_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("offset.lrc");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all("[offset:500]\n[00:18.24]<18.24>地<18.74>铁\n".as_bytes())
            .unwrap();
        drop(f);
        let p = read_file(path.to_str().unwrap()).unwrap();
        assert_eq!(p.lines[0].time_ms, 18_740);
        // 相对时间不受 offset 影响
        assert_eq!(p.lines[0].word_times, vec![0, 500]);
    }
}
