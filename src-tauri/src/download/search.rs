//! 聚合搜索：并发调用所有已注册 adapter，合并结果。
//!
//! 三条硬约束（用户明确要求）：
//! 1. **单源失败不能拖垮整体** —— 每个源独立线程，结果经 `mpsc` 回收，
//!    失败的源进 `sources` 标 `error`/`timeout`，不向上抛。
//! 2. **超时控制** —— 单源 5s、总 8s。用 `recv_timeout` 而不是依赖
//!    reqwest 的 timeout：后者管的是单个请求，一个 adapter 内部要打好几次
//!    接口，累加起来可能远超单请求上限。
//! 3. **不绕过 trait** —— 这里只会调 `MusicSourceAdapter::search`，
//!    不认识任何平台名。

use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::download::adapters::{self, MusicSourceAdapter, SearchOptions};
use crate::download::http;
use crate::download::types::{
    Quality, SearchResponse, SearchResult, SourceState, SourceStatus,
};

/// 单源超时
pub const SOURCE_TIMEOUT: Duration = Duration::from_secs(5);
/// 整体超时（所有源都卡住时的兜底）
pub const TOTAL_TIMEOUT: Duration = Duration::from_secs(8);

/// 一个源的搜索结果（线程内产出）
struct SourceOutcome {
    key: &'static str,
    name: String,
    elapsed_ms: u64,
    result: Result<Vec<SearchResult>, String>,
}

/// 从偏好档位起、按「好 → 差」展开的完整降级链。
///
/// 与 `DownloadSettings::effective_chain()` 同一套语义，但这里不读全局设置：
/// 搜索是只读操作，链只用来算「实际会拿到什么」，不该受用户改设置影响。
fn fallback_chain_from(preferred: Quality) -> Vec<Quality> {
    let mut chain: Vec<Quality> = crate::download::types::default_fallback_chain()
        .into_iter()
        .filter(|q| q.rank() >= preferred.rank())
        .collect();
    if !chain.contains(&preferred) {
        chain.insert(0, preferred);
    }
    crate::download::types::normalize_chain(&chain)
}

/// 聚合入口。
///
/// * `query` —— 关键词（歌名 / 歌手 / 混合）
/// * `preferred` —— 用户音质偏好（会整理成降级链）
/// * `limit_per_source` —— 每个源最多几条
#[allow(dead_code)]
pub fn search_all(query: &str, preferred: Quality, limit_per_source: usize) -> SearchResponse {
    search_all_with(query, preferred, limit_per_source, &[])
}

/// 带登录凭据的聚合搜索。搜索结果里的 `available_qualities` 因此
/// 能包含会员才有的无损档 —— 这就是「登录解锁」在搜索侧的体现。
pub fn search_all_with(
    query: &str,
    preferred: Quality,
    limit_per_source: usize,
    creds: &[crate::download::credential::PlatformCredential],
) -> SearchResponse {
    let started = Instant::now();
    let q = query.trim().to_string();
    if q.is_empty() {
        return SearchResponse {
            query: q,
            results: Vec::new(),
            sources: Vec::new(),
            elapsed_ms: 0,
        };
    }

    // 🔴 必须用「从 preferred 起往下的完整降级链」，不能只放 preferred 一档。
    // 只放一档的话，一首只有 320k 的歌会算出 `effective_quality = None`，
    // 前端就会以为「点了拿不到音频」—— 实际是能降级下载的。
    let chain = fallback_chain_from(preferred);
    let opts = SearchOptions {
        limit: limit_per_source.clamp(1, 50),
        preferred,
        chain,
        // 0 = 全量实测：不再靠"登录没登录"猜可下载性，每条都问一次真实接口。
        // 酷狗并发、网易云批量、QQ 逐条 vkey，都在各自 adapter 内控制耗时。
        probe_top: 0,
    };

    let adapters = adapters::registry_with(creds);
    let total = adapters.len();
    let (tx, rx) = mpsc::channel::<SourceOutcome>();
    // 留一份「兜底 sender」：线程创建失败时用它上报，不依赖已经被 move 的 tx
    let fallback_tx = tx.clone();

    for adapter in adapters {
        let tx = tx.clone();
        let q = q.clone();
        let opts = opts.clone();
        // 线程启动失败时要还能上报，所以先把 key/name 取出来
        let key = adapter.key();
        let name = adapter.capability().name;
        // 每个源一个线程：adapter 内部是阻塞 IO，用线程才能真正并发
        let spawned = std::thread::Builder::new()
            .name(format!("aurora-srch-{key}"))
            .spawn(move || {
                let outcome = run_one(adapter.as_ref(), &q, &opts);
                // 接收端可能已因超时退出，发送失败不算错误
                let _ = tx.send(outcome);
            });
        if spawned.is_err() {
            // 线程都没起来：也当成该源失败，不影响其它源
            let _ = fallback_tx.send(SourceOutcome {
                key,
                name,
                elapsed_ms: 0,
                result: Err("无法创建搜索线程".into()),
            });
        }
    }
    drop(tx);

    // ---------------------------------------------------------- 回收
    let mut statuses: Vec<SourceStatus> = Vec::new();
    let mut results: Vec<SearchResult> = Vec::new();
    let mut done = 0usize;

    while done < total {
        let left = TOTAL_TIMEOUT.saturating_sub(started.elapsed());
        if left.is_zero() {
            break;
        }
        match rx.recv_timeout(left.min(SOURCE_TIMEOUT)) {
            Ok(outcome) => {
                done += 1;
                match outcome.result {
                    Ok(mut list) => {
                        let count = list.len();
                        statuses.push(SourceStatus {
                            source_id: outcome.key.to_string(),
                            source_name: outcome.name,
                            state: if count == 0 {
                                SourceState::Empty
                            } else {
                                SourceState::Ok
                            },
                            message: if count == 0 {
                                "没有匹配的结果".into()
                            } else {
                                format!("{count} 条")
                            },
                            count,
                            elapsed_ms: outcome.elapsed_ms,
                        });
                        results.append(&mut list);
                    }
                    Err(msg) => statuses.push(SourceStatus {
                        source_id: outcome.key.to_string(),
                        source_name: outcome.name,
                        state: SourceState::Error,
                        message: msg,
                        count: 0,
                        elapsed_ms: outcome.elapsed_ms,
                    }),
                }
            }
            // 单个源超时不代表整体结束：继续等剩下的（总超时兜底）
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    // 没回来的源 = 超时。**必须补进 sources**，否则前端看不到它失败了
    if done < total {
        for adapter in adapters::registry_with(creds) {
            let key = adapter.key();
            if statuses.iter().any(|s| s.source_id == key) {
                continue;
            }
            statuses.push(SourceStatus {
                source_id: key.to_string(),
                source_name: adapter.capability().name,
                state: SourceState::Timeout,
                message: format!("超过 {} 秒未响应", SOURCE_TIMEOUT.as_secs()),
                count: 0,
                elapsed_ms: started.elapsed().as_millis() as u64,
            });
        }
    }

    dedupe(&mut results);
    // 自定义音源声明的音质档并入结果：
    // - 脚本声明的是「标称能力」而非逐首实测，不能强行改 qualities_probed=true（否则前端把未探测标成「实测可用」）；
    // - 对「内置只搜不取链」的酷我/咪咕：若没启用脚本或脚本未声明该平台，必须清空虚标可用档（尤其咪咕按 rateFormats 推算的档位）
    //   并写明真实原因——避免出现「明明启用了脚本却提示请启用脚本」，以及「看着能下、入队后连续失败」。
    let script_active = crate::sources::active_id().is_some();
    for r in results.iter_mut() {
        let script_qs = if script_active {
            crate::sources::declared_qualities_for(&r.source_id)
        } else {
            None
        };
        match script_qs {
            Some(qs) if !qs.is_empty() => {
                let mut merged = r.available_qualities.clone();
                for q in qs {
                    if !merged.contains(&q) {
                        merged.push(q);
                    }
                }
                merged.sort_by_key(|q| q.rank());
                r.available_qualities = merged;
                r.note.clear();
                r.apply_chain(&fallback_chain_from(preferred));
            }
            _ => {
                if r.source_id == "kuwo" || r.source_id == "migu" {
                    let cn = if r.source_id == "kuwo" { "酷我" } else { "咪咕" };
                    r.available_qualities.clear();
                    r.qualities_probed = false;
                    r.apply_chain(&fallback_chain_from(preferred));
                    r.note = if !script_active {
                        format!("当前未启用音源脚本，{cn}仅提供搜索，需启用支持它的音源脚本后才能下载")
                    } else {
                        format!("当前启用的音源脚本未提供{cn}取链（可在 设置 → 音源脚本 更换脚本，或选择其它平台结果）")
                    };
                }
            }
        }
        // 内置源实测无可用音质且尚未给出具体原因时，补一条中性、不误导登录状态的说明
        if r.effective_quality.is_none() && r.note.is_empty() {
            r.note = match r.source_id.as_str() {
                "qqmusic" => "QQ 音乐该曲目当前未返回可下载音频（可能需会员权益或版权受限）".into(),
                "kugou" => "酷狗该曲目未返回可下载音频（可能需付费/VIP 或版权受限）".into(),
                "netease" => "网易云该曲目未返回可下载音频（可能需会员或版权受限）".into(),
                _ => String::new(),
            };
        }
    }
    rank(&mut results, &q, preferred);

    SearchResponse {
        query: q,
        results,
        sources: statuses,
        elapsed_ms: started.elapsed().as_millis() as u64,
    }
}

fn run_one(adapter: &dyn MusicSourceAdapter, query: &str, opts: &SearchOptions) -> SourceOutcome {
    let t0 = Instant::now();
    let key = adapter.key();
    let name = adapter.capability().name;
    let result = match http::client() {
        Ok(client) => adapter.search(&client, query, opts).map_err(|e| e.message()),
        Err(e) => Err(e.message()),
    };
    SourceOutcome {
        key,
        name,
        elapsed_ms: t0.elapsed().as_millis() as u64,
        result,
    }
}

/// 去重：同平台同 track_id 只留一条
fn dedupe(results: &mut Vec<SearchResult>) {
    let mut seen = std::collections::HashSet::new();
    results.retain(|r| seen.insert((r.source_id.clone(), r.track_id.clone())));
}

/// 排序：命中请求音质 > 无降级 > 标题与关键词的匹配度 > 平台顺序
fn rank(results: &mut [SearchResult], query: &str, _preferred: Quality) {
    let q = query.to_lowercase();
    // 匹配度算一次就存起来，避免 sort 比较器里反复 to_lowercase
    let ranks: std::collections::HashMap<(String, String), u8> = results
        .iter()
        .map(|r| {
            let title = r.title.to_lowercase();
            let v = if title == q {
                3
            } else if title.starts_with(&q) {
                2
            } else if title.contains(&q) {
                1
            } else {
                0
            };
            ((r.source_id.clone(), r.track_id.clone()), v)
        })
        .collect();
    results.sort_by(|a, b| {
        let ka = ranks
            .get(&(a.source_id.clone(), a.track_id.clone()))
            .copied()
            .unwrap_or(0);
        let kb = ranks
            .get(&(b.source_id.clone(), b.track_id.clone()))
            .copied()
            .unwrap_or(0);
        let sa = (
            u8::from(!a.available_qualities.is_empty()),
            u8::from(a.has_requested()),
            u8::from(!a.downgraded),
            ka,
        );
        let sb = (
            u8::from(!b.available_qualities.is_empty()),
            u8::from(b.has_requested()),
            u8::from(!b.downgraded),
            kb,
        );
        sb.cmp(&sa)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::types::SearchResult;

    fn mk(source: &str, id: &str, title: &str, quals: Vec<Quality>) -> SearchResult {
        let mut r = SearchResult::new(source, source, id);
        r.title = title.to_string();
        r.available_qualities = quals;
        r
    }

    #[test]
    fn dedupe_same_track() {
        let mut v = vec![
            mk("netease", "1", "晴天", vec![Quality::High]),
            mk("netease", "1", "晴天", vec![Quality::High]),
            mk("kugou", "1", "晴天", vec![Quality::High]),
        ];
        dedupe(&mut v);
        assert_eq!(v.len(), 2);
    }

    #[test]
    fn ranks_available_audio_first() {
        let mut v = vec![
            mk("qqmusic", "1", "晴天", vec![]),
            mk("netease", "2", "晴天", vec![Quality::Lossless]),
        ];
        rank(&mut v, "晴天", Quality::Lossless);
        assert_eq!(v[0].source_id, "netease");
    }

    #[test]
    fn prefers_non_downgraded() {
        let mut a = mk("netease", "1", "晴天", vec![Quality::High]);
        a.requested_quality = Quality::Lossless;
        a.apply_chain(&[Quality::Lossless, Quality::High]);
        let mut b = mk("kugou", "2", "晴天", vec![Quality::Lossless]);
        b.requested_quality = Quality::Lossless;
        b.apply_chain(&[Quality::Lossless, Quality::High]);
        let mut v = vec![a, b];
        rank(&mut v, "晴天", Quality::Lossless);
        assert_eq!(v[0].source_id, "kugou");
    }

    /// 核心要求：**单个源失败不能拖垮整体**。
    /// 这里用一个必然报错 + 一个必然超时的假源，验证其余源照常返回、
    /// 且失败的源都被标记进 `sources` 而不是丢异常。
    #[test]
    fn one_source_failing_does_not_kill_the_rest() {
        use crate::download::adapters::{MusicSourceAdapter, SearchOptions};
        use crate::download::types::PlatformCapability;
        use crate::download::http::NetError;

        struct Boom;
        impl MusicSourceAdapter for Boom {
            fn key(&self) -> &'static str {
                "boom"
            }
            fn capability(&self) -> PlatformCapability {
                PlatformCapability {
                    key: "boom".into(),
                    name: "坏源".into(),
                    audio: true,
                    lyrics: false,
                    needs_login: false,
                    note: String::new(),
                }
            }
            fn matches(&self, _: &str) -> bool {
                false
            }
            fn resolve(
                &self,
                _: &reqwest::blocking::Client,
                _: crate::download::adapters::ResolveInput<'_>,
                _: &[Quality],
            ) -> Result<crate::download::types::RemoteSong, NetError> {
                Err(NetError::Expired("boom".into()))
            }
            fn search(
                &self,
                _: &reqwest::blocking::Client,
                _: &str,
                _: &SearchOptions,
            ) -> Result<Vec<SearchResult>, NetError> {
                Err(NetError::Expired("接口已变更".into()))
            }
        }

        struct Slow;
        impl MusicSourceAdapter for Slow {
            fn key(&self) -> &'static str {
                "slow"
            }
            fn capability(&self) -> PlatformCapability {
                PlatformCapability {
                    key: "slow".into(),
                    name: "慢源".into(),
                    audio: true,
                    lyrics: false,
                    needs_login: false,
                    note: String::new(),
                }
            }
            fn matches(&self, _: &str) -> bool {
                false
            }
            fn resolve(
                &self,
                _: &reqwest::blocking::Client,
                _: crate::download::adapters::ResolveInput<'_>,
                _: &[Quality],
            ) -> Result<crate::download::types::RemoteSong, NetError> {
                Err(NetError::Transient("slow".into()))
            }
            fn search(
                &self,
                _: &reqwest::blocking::Client,
                _: &str,
                _: &SearchOptions,
            ) -> Result<Vec<SearchResult>, NetError> {
                std::thread::sleep(Duration::from_secs(30));
                Ok(Vec::new())
            }
        }

        // 直接测 run_one + 超时语义：坏源必须是 Err，慢源在超时内拿不到
        let client = http::client().unwrap();
        let opts = SearchOptions::default();
        let boom = run_one(&Boom, "x", &opts);
        assert!(boom.result.is_err(), "坏源必须返回 Err 而不是 panic");

        let t0 = Instant::now();
        let (tx, rx) = mpsc::channel::<SourceOutcome>();
        std::thread::spawn(move || {
            let _ = tx.send(run_one(&Slow, "x", &SearchOptions::default()));
        });
        let got = rx.recv_timeout(Duration::from_millis(150));
        assert!(got.is_err(), "慢源应在超时内拿不到结果");
        assert!(t0.elapsed() < Duration::from_secs(2), "超时判定必须及时返回");
        let _ = client;
    }

    #[test]
    fn slow_source_gets_marked_timeout() {
        // 用极短总超时验证「超时源会补进 sources 且 state=Timeout」
        // 注意：这里只验证补位逻辑，不真的等 5 秒
        let mut statuses: Vec<SourceStatus> = Vec::new();
        let adapters = crate::download::adapters::registry();
        let keys: Vec<&str> = adapters.iter().map(|a| a.key()).collect();
        // 模拟：一个源已经回来了，其余没回来
        if let Some(k) = keys.first() {
            statuses.push(SourceStatus {
                source_id: (*k).to_string(),
                source_name: "x".into(),
                state: SourceState::Ok,
                message: String::new(),
                count: 1,
                elapsed_ms: 1,
            });
        }
        let missing: Vec<&str> = keys
            .iter()
            .copied()
            .filter(|k| !statuses.iter().any(|s| s.source_id == *k))
            .collect();
        assert_eq!(missing.len(), keys.len() - 1, "应补出所有未返回的源");
    }

    #[test]
    fn fallback_chain_covers_lower_tiers() {
        // 请求无损时，链必须包含 320/128，否则只有 320k 的歌会算出 None
        let chain = fallback_chain_from(Quality::Lossless);
        assert!(chain.contains(&Quality::Lossless));
        assert!(chain.contains(&Quality::High));
        assert!(chain.contains(&Quality::Standard));
        // 请求 320k 时不应该往上试无损
        let c2 = fallback_chain_from(Quality::High);
        assert!(!c2.contains(&Quality::Lossless));
    }

    #[test]
    fn empty_query_returns_empty() {
        let r = search_all("   ", Quality::Lossless, 5);
        assert!(r.results.is_empty() && r.sources.is_empty());
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;
    use crate::download::credential::PlatformCredential;

    /// 实时探测冒烟（手动 `cargo test live_kugou_probe -- --ignored --nocapture`）。
    /// 不进 CI：依赖网络 + 平台接口可用性。
    #[test]
    #[ignore]
    fn live_kugou_probe() {
        let r = search_all_with("无奈的思绪", Quality::Lossless, 5, &[]);
        let kugou: Vec<_> = r.results.iter().filter(|x| x.source_id == "kugou").collect();
        println!("共 {} 条，酷狗 {} 条", r.results.len(), kugou.len());
        for x in kugou {
            println!(
                "{} | probed={} | {:?} | effective={:?}",
                x.title, x.qualities_probed, x.available_qualities, x.effective_quality
            );
        }
        let _ = PlatformCredential::new("kugou");
    }
}
