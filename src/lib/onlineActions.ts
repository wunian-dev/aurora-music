/**
 * 网络搜索结果 → 「在线听 / 加入下载」的共享动作实现。
 *
 * 由完整搜索弹窗（DownloadDialog）与右侧队列栏混合搜索（QueuePanel）共用，
 * 保证两处预检、入列、起播、降级提示与失败提示行为完全一致，不维护两套分叉代码。
 */
import { api } from "@/lib/api";
import type { DownloadTask, SearchResult } from "@/lib/types";
import { useApp } from "@/store/app";
import { usePlayer } from "@/store/player";
import { toast } from "@/store/toast";

/** 全局共享在线听代次：无论从哪个入口连点，旧请求完成后都不能覆盖后点的歌 */
let onlineListenSeq = 0;

/**
 * 加入下载队列（不切换界面 tab —— 是否跳「下载队列」页由调用方决定）。
 * 返回是否入队成功。走既有 `resolve_track` → `download_enqueue` 链路。
 */
const NON_TERMINAL_STATES = new Set([
  "queued",
  "preprocess",
  "downloading",
  "postprocess",
  "retrying",
  "paused",
]);

/** 查询某平台曲目是否已有「仍在途（非终态）」的下载任务；已完成/失败/取消/已跳过不算在途（可重新下载补全）。 */
export async function findInFlightDownload(
  platform: string,
  songId: string
): Promise<DownloadTask | undefined> {
  const res = await api.downloadList().catch(() => null);
  const list: DownloadTask[] = res ? res[0] : [];
  return list.find(
    (t) => t.song.platform === platform && t.song.songId === songId && NON_TERMINAL_STATES.has(t.state)
  );
}

const TASK_STATE_LABEL: Record<string, string> = {
  queued: "排队中",
  preprocess: "解析中",
  downloading: "下载中",
  postprocess: "写入标签",
  retrying: "等待重试",
  paused: "已暂停",
};

export function inFlightLabel(t: import("./types").DownloadTask): string {
  return TASK_STATE_LABEL[t.state] ?? t.message ?? "队列中";
}

export async function enqueueOnlineResult(r: SearchResult): Promise<boolean> {
  try {
    // 已在途任务直接告知当前状态，省去一次联网 resolveTrack，也不弹误导性的「已加入队列」
    const inflight = await findInFlightDownload(r.sourceId, r.trackId);
    if (inflight) {
      toast.info(`该曲目已在下载队列中（${inFlightLabel(inflight)}）：${r.title}`);
      return true;
    }
    // 懒解析入队：不预先联网取限时直链，毫秒级进入队列，由后端 Worker 轮到时现场取最新直链并下载。
    // 若发生音质降级，完成入库 toast 会显示最终实际音质（第一批已写回 actualQuality）。
    await api.downloadEnqueueByRef({
      sourceId: r.sourceId,
      trackId: r.trackId,
      title: r.title,
      artist: r.artist,
      album: r.album,
      durationSecs: r.durationSecs,
      coverUrl: r.coverUrl,
      preferred: r.requestedQuality,
    });
    toast.info(`已加入下载队列：${r.title}`);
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
