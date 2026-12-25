/**
 * 网络搜索结果 → 「在线听 / 加入下载」的共享动作实现。
 *
 * 由完整搜索弹窗（DownloadDialog）与右侧队列栏混合搜索（QueuePanel）共用，
 * 保证两处预检、入列、起播、降级提示与失败提示行为完全一致，不维护两套分叉代码。
 */
import { api } from "@/lib/api";
import type { SearchResult } from "@/lib/types";
import { useApp } from "@/store/app";
import { usePlayer } from "@/store/player";
import { toast } from "@/store/toast";

const QUALITY_LABEL: Record<string, string> = {
  master: "超清母带",
  lossless: "无损",
  high: "高品质",
  standard: "标准",
};

/** 全局共享在线听代次：无论从哪个入口连点，旧请求完成后都不能覆盖后点的歌 */
let onlineListenSeq = 0;

/**
 * 加入下载队列（不切换界面 tab —— 是否跳「下载队列」页由调用方决定）。
 * 返回是否入队成功。走既有 `resolve_track` → `download_enqueue` 链路。
 */
export async function enqueueOnlineResult(r: SearchResult): Promise<boolean> {
  try {
    const song = await api.resolveTrack(r.sourceId, r.trackId, r.requestedQuality, {
      name: r.title,
      artist: r.artist,
      album: r.album,
      durationSecs: r.durationSecs,
      coverUrl: r.coverUrl,
    });
    await api.downloadEnqueue(song);
    const actual = song.availableQuality;
    toast.info(
      actual && actual !== r.requestedQuality
        ? `已加入队列：${song.name}（${QUALITY_LABEL[r.requestedQuality] ?? r.requestedQuality}不可用，将下载${QUALITY_LABEL[actual] ?? actual}）`
        : `已加入队列：${song.name}`
    );
    return true;
  } catch (e) {
    toast.error(`加入队列失败：${e}`);
    return false;
  }
}

/**
 * 在线收听：后端预检（Range 拉首块确认是音频）+ 缓存本地，成功后才入曲库并真正起播。
 * 失败时 toast 原因、不入列。全局代次保护连点竞态。
 */
export async function listenToOnlineResult(r: SearchResult): Promise<void> {
  const seq = ++onlineListenSeq;
  try {
    const res = await api.onlineAdd({
      sourceId: r.sourceId,
      trackId: r.trackId,
      title: r.title,
      artist: r.artist,
      album: r.album,
      coverUrl: r.coverUrl,
      durationSecs: r.durationSecs,
    });
    if (seq !== onlineListenSeq) return;
    if (res.kind === "failed") {
      toast.center.error(res.message || "该音源暂时不可用，未加入列表");
      return;
    }
    const snap = await api.snapshot();
    if (seq !== onlineListenSeq) return;
    useApp.getState().applySnapshot(snap);
    if (!res.song) {
      toast.center.info(res.message || "已处理");
      return;
    }

    try {
      await usePlayer.getState().playSong(res.song);
    } catch (e) {
      toast.center.error(`已加入歌曲列表，但起播失败：${e}`);
      return;
    }
    if (seq !== onlineListenSeq) return;
    const ps = usePlayer.getState();
    const title = res.song.title || r.title;
    const playingThis = ps.playing && (ps.playingSong?.id === res.song.id || ps.playingId === res.song.id);
    if (playingThis) {
      if (res.kind === "exists_local") {
        toast.center.success(`正在播放本地版：${title}`);
      } else if (res.kind === "already") {
        toast.center.success(`正在播放缓存歌曲：${title}`);
      } else {
        toast.center.success(`已开始播放：${title}`);
      }
    } else {
      toast.center.info(
        `已加入歌曲列表，但暂未起播：${title}${ps.audioError ? `（${ps.audioError}）` : "（请点播放键重试）"}`
      );
    }
  } catch (e) {
    if (seq === onlineListenSeq) {
      toast.center.error(`在线收听失败：${e}`);
    }
  }
}
