import { useState } from "react";
import { api } from "@/lib/api";
import type { Song } from "@/lib/types";
import { useApp } from "@/store/app";
import { usePlayer } from "@/store/player";
import { toast } from "@/store/toast";
import { Button } from "./ui/Button";
import { Dialog } from "./ui/Dialog";

interface Props {
  /** 待删除的歌曲；空数组 = 关闭 */
  targets: Song[];
  onClose(): void;
}

/**
 * 删除本地文件的确认弹窗。
 *
 * 🔴 与「从音乐库删除」是两个动作：
 *    - 从音乐库删除 → 只是不再显示，文件还在
 *    - 删除本地文件 → 文件进回收站
 *
 * 放行判定在后端（`local_delete::precheck`），这里只负责确认。
 *
 * 结果**不再弹第二个面板**：删完直接关窗，结果走 toast。
 * 软提示（时长不符 / 不在导入目录 / 危险目录）拼进同一条 toast 的说明里。
 */
export function DeleteLocalDialog({ targets, onClose }: Props) {
  const open = targets.length > 0;
  const [busy, setBusy] = useState(false);

  const confirm = async () => {
    if (!targets.length) return;
    setBusy(true);
    try {
      const ids = targets.map((t) => t.id);
      // 先记住删除前的当前播放曲目 id，避免 applySnapshot 刷新队列后 current() 因 index 重定位而取错对象
      const pBefore = usePlayer.getState();
      const curIdBefore = pBefore.playingId || pBefore.current()?.id || "";
      const res = await api.deleteLocalFiles(ids);
      // 刷新音乐库；后端也会 emit library-changed，这里主动拉一次让列表立刻更新
      const snap = await api.snapshot();
      useApp.getState().applySnapshot(snap);
      // 删掉的是当前在播曲目的话，播放器要停（后端对确已删除的文件执行了移除）
      const removedIds = new Set(res.items.filter((i) => i.ok).map((i) => i.id));
      if (curIdBefore && ids.includes(curIdBefore) && removedIds.has(curIdBefore)) {
        usePlayer.getState().stop();
      }

      // 软提示合并成一句，附在成功提示后面（去重，避免同一句刷几遍）
      const notes = [
        ...new Set(
          res.items.flatMap((i) => i.warnings).filter((w) => !w.includes("已自动暂停"))
        ),
      ];
      const tail = notes.length > 0 ? `（${notes.join("；")}）` : "";

      const parts: string[] = [];
      if (res.trashed > 0) {
        const onlineCount = targets.filter((t) => t.online).length;
        const label = onlineCount === targets.length ? "首在线缓存已清除" : "个音频文件已移入回收站";
        parts.push(`${res.trashed} ${label}`);
      }
      if (res.trashedLyrics > 0) {
        parts.push(`${res.trashedLyrics} 个歌词文件一并移入回收站`);
      }
      if (res.missing > 0) parts.push(`${res.missing} 首文件已不存在（仅清理记录）`);
      if (res.skipped > 0) {
        const reason = res.items.find((i) => !i.ok && i.reason)?.reason ?? "";
        parts.push(`${res.skipped} 个未删除${reason ? `（${reason}）` : ""}`);
      }
      const summary = parts.join("，") + tail || "没有可处理的项目";
      if (res.trashed > 0 && res.skipped === 0) toast.success(summary);
      else if (res.trashed > 0 || res.missing > 0) toast.info(summary);
      else toast.error(summary);
      onClose();
    } catch (e) {
      toast.error(`删除失败：${e}`);
    } finally {
      setBusy(false);
    }
  };

  const single = targets.length === 1;
  const onlineCount = targets.filter((t) => t.online).length;
  const allOnline = onlineCount === targets.length;

  const title = allOnline ? "清除本地缓存" : "删除本地文件";
  const description = allOnline
    ? `这些是在线收听缓存的音频文件，会被直接清除（不进回收站），同时从音乐库移除；下次在线收听会重新缓存。${
        single ? "" : ` 共 ${targets.length} 首。`
      }`
    : onlineCount > 0
      ? `本地音频及其配套歌词（.lrc/.srt）会一起移入回收站（可还原）；在线歌曲（${onlineCount} 首）的本地缓存与歌词会被直接清除（不进回收站）。同时从音乐库移除。`
      : `音频文件及其配套歌词（.lrc/.srt）会一起移入回收站（可还原），同时从音乐库移除。${
          single ? "" : ` 共 ${targets.length} 首。`
        }`;

  return (
    <Dialog
      open={open}
      onClose={() => {
        if (busy) return;
        onClose();
      }}
      title={title}
      description={description}
      width={520}
      footer={
        <>
          <Button variant="ghost" size="sm" disabled={busy} onClick={onClose}>
            取消
          </Button>
          <Button variant="danger" size="sm" disabled={busy} onClick={() => void confirm()}>
            {busy
              ? "正在处理…"
              : allOnline
                ? single
                  ? "清除缓存"
                  : `全部清除缓存（${targets.length}）`
                : single
                  ? "移入回收站"
                  : `全部移入回收站（${targets.length}）`}
          </Button>
        </>
      }
    >
      <div className="scroll-thin max-h-[300px] space-y-1 overflow-y-auto">
        {targets.map((s) => (
          <div key={s.id} className="rounded-[10px] bg-white/55 px-2.5 py-1.5">
            <p className="truncate text-[12px] font-semibold text-ink">
              {s.title}
              {s.artist && <span className="text-ink-3"> · {s.artist}</span>}
              {s.online && (
                <span className="ml-1.5 rounded-[6px] bg-accent/12 px-1.5 py-[1px] text-[9.5px] font-semibold text-accent-deep">
                  在线缓存
                </span>
              )}
            </p>
            <p className="mt-0.5 truncate text-[10px] text-ink-3" title={s.filepath}>
              {s.filepath}
            </p>
          </div>
        ))}
      </div>
    </Dialog>
  );
}
