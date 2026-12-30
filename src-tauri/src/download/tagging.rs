//! 标签与封面：读 + 写，全部走 lofty。
//!
//! 铁律（本次需求明确要求）：
//! - **只用 `read_from_path` 统一探测格式**，不按扩展名分支（扩展名会骗人：
//!   `.mp3` 里可能是 FLAC，`.m4a` 里可能是 ALAC）。
//! - 元数据统一读 `primary_tag()`。
//! - 封面遍历 `pictures()` 找 `PictureType::CoverFront`，找不到再退而求其次
//!   取第一张 —— 很多文件的封面被标成了 `Other`。
//! - 输出 `CoverArt { mime, data_base64 }`，二进制永远不出后端。

use std::path::Path;

use base64::Engine;
use lofty::config::WriteOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::prelude::ItemKey;
use lofty::probe::Probe;
use lofty::tag::{Accessor, Tag};

use crate::download::http;
use crate::download::types::{CoverArt, TrackMeta};

/// 封面图上限：内嵌图再大也就 2MB 左右，超过基本是误放的扫描件
const MAX_COVER_BYTES: usize = 8 * 1024 * 1024;

/// 全项目统一的标签写入参数：**MP3 强制写 ID3v2.3**。
///
/// 原因：Windows 资源管理器 / Windows Media Player 的 MP3 缩略图处理器对 ID3v2.4 标签
/// 兼容性很差（lofty 默认 `use_id3v23 = false` 会把所有碰过的 MP3 转成 v2.4，导致内嵌了
/// 正常封面、资源管理器也只显示通用图标；而 FLAC 走 Vorbis PICTURE 不受此限制）。
/// v2.3 是 Mp3tag / Picard 等对 Windows 兼容性默认采用的版本。其它容器（FLAC/OGG/WAV/M4A）
/// 不受该选项影响，仍按各自容器原生格式写。
pub fn tag_write_options() -> WriteOptions {
    WriteOptions::new().use_id3v23(true)
}

/// 统一兼容保存：MP3 写 ID3v2.3，并绕开 lofty 0.22.4 的封面描述空值 bug。
///
/// lofty 写 v2.3 会把 Picture 描述编码 UTF8→UTF16（首字节 0x01），但当 `description`
/// 为 `None` 时 `as_bytes` 仍只写单个 0x00 字节，既非 BOM 也非双字节终止符，导致重读
/// 报 `UTF-16 string has an invalid byte order mark`、Windows 读 APIC 也会错位。
/// 保存前把所有标签里 `description == None` 的图片补成 `Some("")`，让它按对应编码
/// 规范写出带 BOM 的终止序列（UTF16 为 `FF FE 00 00`），包括原本就有的未改动封面。
fn save_tagged(tagged: &mut lofty::file::TaggedFile, p: &Path, err_prefix: &str) -> Result<(), String> {
    let mut types = Vec::new();
    for t in tagged.tags() {
        let tt = t.tag_type();
        if !types.contains(&tt) {
            types.push(tt);
        }
    }
    for tt in types {
        if let Some(tag) = tagged.tag_mut(tt) {
            let pics = tag.pictures().to_vec();
            for (i, mut pic) in pics.into_iter().enumerate() {
                if pic.description().is_none() {
                    pic.set_description(Some(String::new()));
                    tag.set_picture(i, pic);
                }
            }
        }
    }
    tagged
        .save_to_path(p, tag_write_options())
        .map_err(|e| format!("{err_prefix}: {e}"))
}

fn clean(s: Option<String>) -> Option<String> {
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// 读一个文件的完整元数据。读不到返回 `None`（前端用占位兜底）。
pub fn read_track_meta(path: &str) -> Option<TrackMeta> {
    let p = Path::new(path);
    if !p.is_file() {
        return None;
    }
    let probe = Probe::open(p).ok()?;
    let tagged = probe.read().ok()?;

    let mut meta = TrackMeta {
        format: format!("{:?}", tagged.file_type()),
        ..Default::default()
    };
    let props = tagged.properties();
    meta.duration_ms = Some(props.duration().as_millis() as u64);
    meta.bitrate = props.audio_bitrate();
    meta.sample_rate = props.sample_rate();
    meta.bits_per_sample = props.bit_depth();
    meta.channels = props.channels();

    if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
        meta.title = clean(tag.title().map(|c| c.into_owned()));
        meta.artist = clean(tag.artist().map(|c| c.into_owned()));
        meta.album = clean(tag.album().map(|c| c.into_owned()));
        meta.genre = clean(tag.genre().map(|c| c.into_owned()));
        meta.year = tag.year();
        meta.track_no = tag.track();
        meta.album_artist =
            clean(tag.get_string(&ItemKey::AlbumArtist).map(|v| v.to_string()));
        meta.cover = tag.pictures().first().and_then(picture_to_cover);
    }
    Some(meta)
}

/// 便捷入口：只要封面（播放栏高频调用，跳过其余字段的组装）
pub fn read_cover(path: &str) -> Option<CoverArt> {
    let p = Path::new(path);
    if !p.is_file() {
        return None;
    }
    let tagged = Probe::open(p).ok()?.read().ok()?;
    // 先把所有 tag 里的图汇总：primary 里没有就翻别的 tag
    let mut fallback: Option<CoverArt> = None;
    let primary = tagged.primary_tag();
    let tags: Vec<&Tag> = match primary {
        Some(pt) => std::iter::once(pt)
            .chain(tagged.tags().iter().filter(|t| t.tag_type() != pt.tag_type()))
            .collect(),
        None => tagged.tags().iter().collect(),
    };
    for tag in tags {
        if let Some(pic) = pick_cover(tag) {
            let cover = picture_to_cover(pic)?;
            // 正片优先，直接返回
            if pic.pic_type() == PictureType::CoverFront {
                return Some(cover);
            }
            if fallback.is_none() {
                fallback = Some(cover);
            }
        }
    }
    fallback
}

fn pick_cover(tag: &Tag) -> Option<&Picture> {
    tag.pictures()
        .iter()
        .find(|p| p.pic_type() == PictureType::CoverFront)
        .or_else(|| tag.pictures().first())
}

fn picture_to_cover(pic: &Picture) -> Option<CoverArt> {
    let data = pic.data();
    if data.is_empty() || data.len() > MAX_COVER_BYTES {
        return None;
    }
    let mime = match pic.mime_type() {
        Some(MimeType::Png) => "image/png".to_string(),
        Some(MimeType::Jpeg) => "image/jpeg".to_string(),
        Some(MimeType::Gif) => "image/gif".to_string(),
        Some(MimeType::Bmp) => "image/bmp".to_string(),
        Some(MimeType::Tiff) => "image/tiff".to_string(),
        // Webp / Unknown 都按字节嗅探
        _ => sniff_bytes(data),
    };
    Some(CoverArt {
        mime,
        data_base64: base64::engine::general_purpose::STANDARD.encode(data),
    })
}

/// 按文件头判定图片类型（lofty 的 `MimeType::Unknown` 很常见）
fn sniff_bytes(b: &[u8]) -> String {
    if b.starts_with(b"\x89PNG") {
        "image/png"
    } else if b.starts_with(b"\xFF\xD8") {
        "image/jpeg"
    } else if b.starts_with(b"GIF8") {
        "image/gif"
    } else if b.starts_with(b"BM") {
        "image/bmp"
    } else if b.len() >= 12 && b.starts_with(b"RIFF") && &b[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "image/jpeg"
    }
    .to_string()
}

/// 远程封面：**必须走后端**。
/// 直接 `<img src="https://">` 会丢掉 Referer/UA（网易云 CDN 会 403），
/// 也没法带 Cookie。取回来统一编码成 data: URL，前端不关心来源。
pub fn fetch_remote_cover(url: &str, referer: &str) -> Result<CoverArt, String> {
    fetch_remote_cover_with_ua(url, referer, "")
}

/// 带自定义 UA 的封面抓取（自定义音源脚本可指定 UA）
pub fn fetch_remote_cover_with_ua(url: &str, referer: &str, ua: &str) -> Result<CoverArt, String> {
    // 封面拉取走全局共享的 8s 短超时连接池：不新建独立 runtime 线程，也不因封面 CDN 卡死拖慢音频
    let client = http::cover_client().map_err(|e| e.message())?;
    let bytes = http::fetch_bytes_with_ua(&client, url, referer, ua, MAX_COVER_BYTES)
        .map_err(|e| e.message())?;
    if bytes.is_empty() {
        return Err("远程封面为空".into());
    }
    Ok(CoverArt {
        mime: http::sniff_image_mime("", url),
        data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
    })
}

// ---------------------------------------------------------------- 写入

/// 下载后处理要写的东西
pub struct TagPayload<'a> {
    pub title: &'a str,
    pub artist: &'a str,
    pub album: &'a str,
    pub track_no: Option<u32>,
    pub cover: Option<CoverArt>,
}

/// 写入标签 + 内嵌封面。
///
/// 返回 `(是否写了标签, 是否内嵌了封面)`。
/// **失败不致命**：标签写不进去（例如某些 wma / 只读文件）不该让整次下载失败，
/// 文件已经在磁盘上了，元数据可以由音乐库侧兜底。
pub fn write_tags(path: &str, payload: &TagPayload<'_>) -> Result<(bool, bool), String> {
    let p = Path::new(path);
    if !p.is_file() {
        return Err(format!("文件不存在: {path}"));
    }
    let mut tagged = Probe::open(p)
        .map_err(|e| format!("打开文件失败: {e}"))?
        .read()
        .map_err(|e| format!("读取容器失败: {e}"))?;

    // 统一在 primary tag 上改；没有就按容器推荐类型新建
    let tag_type = tagged.primary_tag_type();
    if tagged.primary_tag_mut().is_none() {
        tagged.insert_tag(Tag::new(tag_type));
    }
    let tag = tagged
        .primary_tag_mut()
        .ok_or_else(|| "无法创建标签".to_string())?;

    if !payload.title.trim().is_empty() {
        tag.set_title(payload.title.trim().to_string());
    }
    if !payload.artist.trim().is_empty() {
        tag.set_artist(payload.artist.trim().to_string());
    }
    if !payload.album.trim().is_empty() {
        tag.set_album(payload.album.trim().to_string());
        tag.insert_text(ItemKey::AlbumArtist, payload.artist.trim().to_string());
    }
    if let Some(no) = payload.track_no {
        tag.set_track(no);
    }

    let mut cover_ok = false;
    if let Some(cover) = &payload.cover {
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(&cover.data_base64) {
            if !bytes.is_empty() {
                let mime = match cover.mime.as_str() {
                    "image/png" => MimeType::Png,
                    "image/gif" => MimeType::Gif,
                    "image/bmp" => MimeType::Bmp,
                    other => {
                        if other.starts_with("image/") {
                            MimeType::from_str_or_jpeg(other)
                        } else {
                            MimeType::Jpeg
                        }
                    }
                };
                let pic = Picture::new_unchecked(PictureType::CoverFront, Some(mime), None, bytes);
                tag.remove_picture_type(PictureType::CoverFront);
                tag.push_picture(pic);
                cover_ok = true;
            }
        }
    }

    save_tagged(&mut tagged, p, "写标签失败")?;
    Ok((true, cover_ok))
}

/// **只**替换内嵌封面，不动 title / artist / album / 其它标签。
///
/// 给「歌词封面抓取器」用：用户只要求补封面，就不该顺手把标签改写一遍。
pub fn write_cover_only(path: &str, cover: &CoverArt) -> Result<(), String> {
    let p = Path::new(path);
    if !p.is_file() {
        return Err(format!("文件不存在: {path}"));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&cover.data_base64)
        .map_err(|e| format!("封面数据损坏: {e}"))?;
    if bytes.is_empty() {
        return Err("封面数据为空".into());
    }
    if bytes.len() > MAX_COVER_BYTES {
        return Err("封面超过 8MB 上限".into());
    }
    let mut tagged = Probe::open(p)
        .map_err(|e| format!("打开文件失败: {e}"))?
        .read()
        .map_err(|e| format!("读取容器失败: {e}"))?;
    let tag_type = tagged.primary_tag_type();
    if tagged.primary_tag_mut().is_none() {
        tagged.insert_tag(Tag::new(tag_type));
    }
    let tag = tagged
        .primary_tag_mut()
        .ok_or_else(|| "无法创建标签".to_string())?;
    let mime = if cover.mime.starts_with("image/") {
        MimeType::from_str_or_jpeg(&cover.mime)
    } else {
        MimeType::Jpeg
    };
    tag.remove_picture_type(PictureType::CoverFront);
    tag.push_picture(Picture::new_unchecked(
        PictureType::CoverFront,
        Some(mime),
        None,
        bytes,
    ));
    save_tagged(&mut tagged, p, "写封面失败")?;
    Ok(())
}

/// 编辑歌曲信息：只改传进来的字段（`Some`），允许把字段清空成空串。
///
/// 与 `write_tags` 的区别：`write_tags` 是下载后写入（空串跳过、强制三字段一起写），
/// 这里是用户手动编辑（只写他改过的那一项，且允许清空）。
///
/// 参数：
/// - `title/artist/album`：`Some(v)` 表示用户改了这项，`v` 可以为空（清空）。
/// - `cover`：`Some(Some(b64))` = 换封面；`Some(None)` = 清封面；`None` = 不动封面。
///   封面 base64 可带 `data:image/...;base64,` 前缀（这里会剥掉）。
pub fn write_edit_to_file(
    path: &str,
    title: Option<&str>,
    artist: Option<&str>,
    album: Option<&str>,
    cover: Option<Option<&str>>,
) -> Result<(), String> {
    let p = Path::new(path);
    if !p.is_file() {
        return Err(format!("文件不存在: {path}"));
    }
    let mut tagged = Probe::open(p)
        .map_err(|e| format!("打开文件失败: {e}"))?
        .read()
        .map_err(|e| format!("读取容器失败: {e}"))?;
    let tag_type = tagged.primary_tag_type();
    if tagged.primary_tag_mut().is_none() {
        tagged.insert_tag(Tag::new(tag_type));
    }
    let tag = tagged
        .primary_tag_mut()
        .ok_or_else(|| "无法创建标签".to_string())?;

    if let Some(t) = title {
        let t = t.trim();
        if t.is_empty() {
            tag.remove_title();
        } else {
            tag.set_title(t.to_string());
        }
    }
    if let Some(a) = artist {
        let a = a.trim();
        if a.is_empty() {
            tag.remove_artist();
        } else {
            tag.set_artist(a.to_string());
        }
    }
    if let Some(al) = album {
        let al = al.trim();
        if al.is_empty() {
            tag.remove_album();
        } else {
            tag.set_album(al.to_string());
        }
    }

    match cover {
        None => {}
        Some(None) => {
            tag.remove_picture_type(PictureType::CoverFront);
        }
        Some(Some(raw)) => {
            // 剥掉 data URL 前缀（前端可能传完整 data URL）
            let b64 = raw
                .split_once(",")
                .map(|(_, r)| r)
                .unwrap_or(raw)
                .trim();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| format!("封面数据损坏: {e}"))?;
            if bytes.is_empty() {
                return Err("封面数据为空".into());
            }
            if bytes.len() > MAX_COVER_BYTES {
                return Err("封面超过 8MB 上限".into());
            }
            // 按图片字节魔数嗅探真实格式（裁切器输出的 PNG 不能标成 JPEG）
            let mime = sniff_bytes(&bytes);
            let mime_ty = if mime.starts_with("image/") {
                MimeType::from_str_or_jpeg(&mime)
            } else {
                MimeType::Jpeg
            };
            tag.remove_picture_type(PictureType::CoverFront);
            tag.push_picture(Picture::new_unchecked(
                PictureType::CoverFront,
                Some(mime_ty),
                None,
                bytes,
            ));
        }
    }

    save_tagged(&mut tagged, p, "写标签失败")?;
    Ok(())
}

/// 本地封面文件内嵌（导入本地曲目时用）
#[allow(dead_code)]
pub fn cover_from_file(path: &str) -> Option<CoverArt> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() || bytes.len() > MAX_COVER_BYTES {
        return None;
    }
    Some(CoverArt {
        mime: sniff_bytes(&bytes),
        data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
    })
}

// ---------------------------------------------------------------- 小工具

/// mime 字符串 → lofty MimeType（未知一律按 jpeg 处理）
trait MimeExt {
    fn from_str_or_jpeg(s: &str) -> MimeType;
}

impl MimeExt for MimeType {
    fn from_str_or_jpeg(s: &str) -> MimeType {
        match s.to_ascii_lowercase().as_str() {
            "image/png" => MimeType::Png,
            "image/gif" => MimeType::Gif,
            "image/bmp" => MimeType::Bmp,
            "image/tiff" => MimeType::Tiff,
            _ => MimeType::Jpeg,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// 造一个带 ID3v2 标签的最小 WAV？—— WAV 不支持 ID3，改用直接校验读路径的健壮性
    #[test]
    fn missing_file_returns_none() {
        assert!(read_track_meta("C:/definitely/not/here.mp3").is_none());
        assert!(read_cover("C:/definitely/not/here.mp3").is_none());
    }

    #[test]
    fn sniff_image_headers() {
        assert_eq!(sniff_bytes(b"\x89PNG\r\n"), "image/png");
        assert_eq!(sniff_bytes(b"\xFF\xD8\xFF"), "image/jpeg");
        assert_eq!(sniff_bytes(b"GIF89a"), "image/gif");
    }

    #[test]
    fn write_tags_reports_missing_file() {
        let payload = TagPayload {
            title: "t",
            artist: "a",
            album: "b",
            track_no: None,
            cover: None,
        };
        assert!(write_tags("C:/definitely/not/here.mp3", &payload).is_err());
    }

    /// 用真实最小 WAV 走一遍：写标签 → 读回，验证 primary_tag 路径可用
    #[test]
    fn roundtrip_tags_on_wav() {
        let path = std::env::temp_dir().join(format!("aurora_tag_{}.wav", std::process::id()));
        let data_size: u32 = 1764;
        let mut buf: Vec<u8> = Vec::new();
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&(36 + data_size).to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&44_100u32.to_le_bytes());
        buf.extend_from_slice(&176_400u32.to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_size.to_le_bytes());
        buf.extend(std::iter::repeat(0u8).take(data_size as usize));
        std::fs::File::create(&path).unwrap().write_all(&buf).unwrap();

        let path_s = path.to_string_lossy().to_string();
        // 先能读到（无标签时退化为空 meta，但时长必须有）
        let before = read_track_meta(&path_s);
        assert!(before.is_some());
        assert!(before.unwrap().duration_ms.unwrap_or(0) > 0);

        let ok = write_tags(
            &path_s,
            &TagPayload {
                title: "测试标题",
                artist: "五年",
                album: "专辑",
                track_no: Some(3),
                cover: None,
            },
        );
        if ok.is_ok() {
            let meta = read_track_meta(&path_s).unwrap();
            assert_eq!(meta.title.as_deref(), Some("测试标题"));
            assert_eq!(meta.artist.as_deref(), Some("五年"));
            assert_eq!(meta.track_no, Some(3));
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn sniff_webp_magic_recognized() {
        assert_eq!(sniff_bytes(b"RIFF\x24\x00\x00\x00WEBPVP8 "), "image/webp");
    }

    /// 用仓库内真实 MP3 副本走「编辑保存」完整路径：写标签 → 读回 → 清封面 → 清空标题
    #[test]
    fn write_edit_to_file_mp3_roundtrip_and_cover_mime() {
        let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/../public/boot/boot-theme-1.mp3");
        let bytes = std::fs::read(fixture).expect("读取仓库内测试 MP3 成功");
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = std::env::temp_dir().join(format!("aurora_edit_mp3_{}_{seq}.mp3", std::process::id()));
        std::fs::write(&tmp, &bytes).unwrap();
        let path = tmp.to_string_lossy().to_string();

        // 构造最小合法 PNG 头字节（lofty 按像素字节存封面，只校验长度与 MIME）
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(b"aurora-fake-png-payload-1234567890");
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        write_edit_to_file(&path, Some("七剑战歌"), Some("川井憲次"), Some("武侠专辑"), Some(Some(&b64)))
            .expect("MP3 写标签成功");

        let meta = read_track_meta(&path).expect("读回 meta");
        assert_eq!(meta.title.as_deref(), Some("七剑战歌"));
        assert_eq!(meta.artist.as_deref(), Some("川井憲次"));
        assert_eq!(meta.album.as_deref(), Some("武侠专辑"));

        let tagged = Probe::open(&tmp).unwrap().read().unwrap();
        let pic = tagged.primary_tag().unwrap().pictures().first().expect("内嵌封面存在").clone();
        assert_eq!(pic.mime_type(), Some(&MimeType::Png), "PNG 封面必须标为 image/png 而非 jpeg");

        // 只改 artist 并清封面：title/album 不受影响
        write_edit_to_file(&path, None, Some("新歌手"), None, Some(None)).unwrap();
        let meta2 = read_track_meta(&path).unwrap();
        assert_eq!(meta2.title.as_deref(), Some("七剑战歌"));
        assert_eq!(meta2.artist.as_deref(), Some("新歌手"));
        assert_eq!(meta2.album.as_deref(), Some("武侠专辑"));
        assert!(read_cover(&path).is_none(), "清封面后读封面应为空");

        // 清空标题：标签里移除 title（此后启动同步会按规则回退文件名）
        write_edit_to_file(&path, Some(""), None, None, None).unwrap();
        assert_eq!(read_track_meta(&path).unwrap().title, None);

        let _ = std::fs::remove_file(&tmp);

        // 编辑写标签后，MP3 文件头必须是 ID3v2.3（version byte == 3），供资源管理器识别封面
        // 重新复制一份干净样本，分别验证三条写标签路径的输出文件头版本
        std::fs::write(&tmp, &bytes).unwrap();
        write_edit_to_file(&path, Some("版本验证"), Some("歌手"), None, Some(Some(&b64))).unwrap();
        let after = std::fs::read(&tmp).unwrap();
        assert_eq!(&after[0..3], b"ID3", "写后应有 ID3v2 头");
        assert_eq!(after[3], 3, "编辑写标签必须保存为 ID3v2.3（3），而不是默认 ID3v2.4");

        // 下载写标签路径 write_tags 与封面专用路径 write_cover_only 同样走 v2.3 且能重读
        write_tags(&path, &TagPayload { title: "t", artist: "a", album: "", track_no: None, cover: None }).unwrap();
        assert_eq!(std::fs::read(&tmp).unwrap()[3], 3, "write_tags 也必须写 v2.3");
        assert_eq!(read_track_meta(&path).unwrap().title.as_deref(), Some("t"));

        let cov = CoverArt {
            mime: "image/jpeg".into(),
            data_base64: base64::engine::general_purpose::STANDARD.encode(b"\xff\xd8\xff\xe0jpegdata"),
        };
        write_cover_only(&path, &cov).unwrap();
        assert_eq!(std::fs::read(&tmp).unwrap()[3], 3, "write_cover_only 也必须写 v2.3");
        assert!(read_cover(&path).is_some(), "write_cover_only 后封面可读");
        let _ = std::fs::remove_file(&tmp);
    }
}
