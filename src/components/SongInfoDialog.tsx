import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { Disc3, FileMusic, ImagePlus, Music2, Trash2, User } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { api } from "@/lib/api";
import type { Song } from "@/lib/types";
import { useApp } from "@/store/app";
import { usePlayer } from "@/store/player";
import { invalidateLocalCover, useLocalCover } from "@/lib/cover";
import { readImageAsDataUrl } from "@/lib/localImage";
import { toast } from "@/store/toast";
import { Button } from "./ui/Button";
import { Dialog } from "./ui/Dialog";
import { CoverCropper } from "./CoverCropper";
import { cn } from "@/lib/utils";

interface Props {
  open: boolean;
  /** 要编辑的歌曲队列（逐首编辑）；空 = 关闭 */
  queue: Song[];
  onClose(): void;
  /** 全部编辑完 / 跳过后的回调（一般用于刷新体检） */
  onDone?(): void;
}

/**
 * 歌曲信息编辑弹窗（逐首队列式）。
 *
 * 五个可改字段：歌名 / 歌手 / 专辑 / 封面（本地选图 + 裁切） / 歌词文件。
 * 🔴 只写用户改过的字段：未改动的字段传 `undefined`，后端不会动它。
 */
export function SongInfoDialog({ open, queue, onClose, onDone }: Props) {
  /** 队列里的进度（当前第几首） */
  const [index, setIndex] = useState(0);
  const [title, setTitle] = useState("");
  const [artist, setArtist] = useState("");
  const [album, setAlbum] = useState("");
  /** 新的封面 base64（裸）；null = 没改 */
  const [newCover, setNewCover] = useState<string | null>(null);
  /** 是否清除封面 */
  const [clearCover, setClearCover] = useState(false);
  /** 新的歌词文件路径；空 = 没改 */
  const [newLyric, setNewLyric] = useState("");
  /** 选图后的原图（裁切器用）；null = 未进入裁切态 */
  const [cropSrc, setCropSrc] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [savedCount, setSavedCount] = useState(0);

  const song = open ? queue[index] : undefined;
  /** 该曲目当前内嵌封面（data URL），用于预览 */
  const coverEntry = useLocalCover(song?.filepath, song ? { name: song.title, artist: song.artist, album: song.album } : undefined);

  const initial = useRef<{ title: string; artist: string; album: string }>({
    title: "",
    artist: "",
    album: "",
  });

  // 切到一首新歌时，用它的当前值预填表单，并清掉上一首的临时改动
  useEffect(() => {
    if (!song) return;
    setTitle(song.title || "");
    setArtist(song.artist || "");
    setAlbum(song.album || "");
    setNewCover(null);
    setClearCover(false);
    setNewLyric("");
    setCropSrc(null);
    initial.current = { title: song.title || "", artist: song.artist || "", album: song.album || "" };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [song?.id, index]);

  // 只在弹窗打开动作时回到第 0 首（保存后 queue 引用变化绝不能把进度拽回第 1 首）
  useEffect(() => {
    if (open) {
      setIndex(0);
      setSavedCount(0);
    }
  }, [open]);

  const dirty =
    title !== initial.current.title ||
    artist !== initial.current.artist ||
    album !== initial.current.album ||
    newCover !== null ||
    clearCover ||
    newLyric !== "";

  /** 选择本地图片 → 进入裁切器 */
  const pickCover = async () => {
    try {
      const picked = await openDialog({
        multiple: false,
        directory: false,
        title: "选择封面图片",
        filters: [{ name: "图片", extensions: ["jpg", "jpeg", "png", "webp", "bmp", "gif"] }],
      });
      if (typeof picked !== "string") return;
      const dataUrl = await readImageAsDataUrl(picked);
      setCropSrc(dataUrl);
    } catch (e) {
      toast.error(`读取图片失败：${e}`);
    }
  };

  /** 选择歌词文件 */
  const pickLyric = async () => {
    try {
      const picked = await openDialog({
        multiple: false,
        directory: false,
        title: "选择歌词文件",
        filters: [{ name: "歌词文件", extensions: ["lrc", "srt", "txt"] }],
      });
      if (typeof picked !== "string") return;
      setNewLyric(picked);
      toast.info("已选择歌词文件，保存后生效");
    } catch (e) {
      toast.error(`选择歌词失败：${e}`);
    }
  };

  /** 保存当前这首：只传改了字段 */
  const saveCurrent = async (): Promise<boolean> => {
    if (!song) return true;
    const edits: {
      title?: string;
      artist?: string;
      album?: string;
      coverBase64?: string;
      clearCover?: boolean;
      lyricPath?: string;
    } = {};
    if (title !== initial.current.title) edits.title = title;
    if (artist !== initial.current.artist) edits.artist = artist;
    if (album !== initial.current.album) edits.album = album;
    if (newCover !== null) edits.coverBase64 = newCover;
    else if (clearCover) edits.clearCover = true;
    if (newLyric) edits.lyricPath = newLyric;

    if (Object.keys(edits).length === 0) return true; // 没改，直接过

    setSaving(true);
    try {
      const snap = await api.updateSongMeta(song.id, edits);
      if (newCover !== null || clearCover) invalidateLocalCover(song.filepath);
      useApp.getState().applySnapshot(snap);
      if (edits.lyricPath) {
        const ps = usePlayer.getState();
        const curId = ps.playingSong?.id || ps.current()?.id;
        if (curId === song.id) await ps.reloadLyricsFor(song.id, edits.lyricPath);
      }
      setSavedCount((n) => n + 1);
      return true;
    } catch (e) {
      toast.error(`保存失败：${e}`);
      return false;
    } finally {
      setSaving(false);
    }
  };

  /** 保存并下一首（或结束） */
  const saveAndNext = async () => {
    const ok = await saveCurrent();
    if (!ok) return;
    if (index + 1 < queue.length) {
      setIndex((i) => i + 1);
    } else {
      toast.success(`已保存 ${savedCount + 1} 首`);
      onClose();
      onDone?.();
    }
  };

  /** 跳过这首（不改） */
  const skip = () => {
    setNewCover(null);
    setClearCover(false);
    setNewLyric("");
    if (index + 1 < queue.length) {
      setIndex((i) => i + 1);
    } else {
      toast.info(savedCount > 0 ? `已保存 ${savedCount} 首` : "没有保存任何改动");
      onClose();
      onDone?.();
    }
  };

  const finish = () => {
    toast.info(savedCount > 0 ? `已保存 ${savedCount} 首` : "没有保存任何改动");
    onClose();
    onDone?.();
  };

  const total = queue.length;
  const pos = total > 0 ? index + 1 : 0;

  return (
    <Dialog
      open={open}
      onClose={() => {
        if (saving) return;
        onClose();
      }}
      anchor={undefined}
      title="编辑歌曲信息"
      description={total > 1 ? `第 ${pos} / ${total} 首（逐首编辑）` : undefined}
      width={520}
      bodyClassName="flex flex-col"
      footer={
        <>
          <span className="mr-auto text-[11px] text-ink-3">
            {total > 0 ? `第 ${pos} / ${total} 首` : ""}
          </span>
          <Button variant="ghost" size="sm" disabled={saving} onClick={finish}>
            关闭
          </Button>
          {total > 1 && (
            <Button variant="ghost" size="sm" disabled={saving} onClick={skip}>
              跳过
            </Button>
          )}
          <Button
            variant="accent"
            size="sm"
            disabled={saving || !song || !dirty}
            onClick={() => void saveAndNext()}
          >
            {saving ? "正在保存…" : total > 1 && index + 1 < total ? "保存并下一首" : "保存"}
          </Button>
        </>
      }
    >
      {cropSrc ? (
        <CoverCropper
          src={cropSrc}
          onConfirm={(b64) => {
            setNewCover(b64);
            setClearCover(false);
            setCropSrc(null);
          }}
          onCancel={() => setCropSrc(null)}
        />
      ) : (
        <div className="flex flex-col gap-3">
          {/* 封面 */}
          <div className="flex items-start gap-3">
            <div className="relative h-[92px] w-[92px] shrink-0 overflow-hidden rounded-[10px] bg-white/60">
              {newCover ? (
                <img src={`data:image/jpeg;base64,${newCover}`} alt="" className="h-full w-full object-cover" />
              ) : clearCover ? (
                <div className="flex h-full w-full items-center justify-center text-ink-3">
                  <ImagePlus size={20} strokeWidth={1.6} />
                </div>
              ) : coverEntry.url ? (
                <img src={coverEntry.url} alt="" className="h-full w-full object-cover" />
              ) : (
                <div className="flex h-full w-full items-center justify-center text-ink-3">
                  <ImagePlus size={20} strokeWidth={1.6} />
                </div>
              )}
            </div>
            <div className="flex min-w-0 flex-1 flex-col gap-1.5">
              <p className="text-[11.5px] font-semibold text-ink-2">封面</p>
              <p className="text-[10.5px] leading-relaxed text-ink-3">
                从本地选一张图片，可拖动裁切为方形封面（512×512）。
              </p>
              <div className="flex items-center gap-2">
                <Button variant="glass" size="sm" onClick={() => void pickCover()}>
                  <ImagePlus size={12} /> 更换封面
                </Button>
                {(newCover !== null || (!clearCover && coverEntry.url)) && (
                  <Button
                    variant="ghost"
                    size="sm"
                    onClick={() => {
                      setNewCover(null);
                      setClearCover(true);
                    }}
                  >
                    <Trash2 size={12} /> 清除封面
                  </Button>
                )}
              </div>
              {newCover !== null && (
                <p className="text-[10px] text-accent-deep">已选择新封面（保存后生效）</p>
              )}
              {clearCover && <p className="text-[10px] text-[#B71F35]">保存后将清除封面</p>}
            </div>
          </div>

          {/* 歌名 */}
          <FieldRow label="歌名" icon={<Music2 size={13} />}>
            <input
              value={title}
              onChange={(e) => setTitle(e.target.value)}
              placeholder="歌曲名称"
              className="w-full rounded-[8px] border border-white/70 bg-white/70 px-2.5 py-1.5 text-[12px] font-medium text-ink outline-none placeholder:text-ink-3 focus:border-[var(--accent)]"
            />
          </FieldRow>
          {/* 歌手 */}
          <FieldRow label="歌手" icon={<User size={13} />}>
            <input
              value={artist}
              onChange={(e) => setArtist(e.target.value)}
              placeholder="歌手"
              className="w-full rounded-[8px] border border-white/70 bg-white/70 px-2.5 py-1.5 text-[12px] font-medium text-ink outline-none placeholder:text-ink-3 focus:border-[var(--accent)]"
            />
          </FieldRow>
          {/* 专辑 */}
          <FieldRow label="专辑" icon={<Disc3 size={13} />}>
            <input
              value={album}
              onChange={(e) => setAlbum(e.target.value)}
              placeholder="专辑名"
              className="w-full rounded-[8px] border border-white/70 bg-white/70 px-2.5 py-1.5 text-[12px] font-medium text-ink outline-none placeholder:text-ink-3 focus:border-[var(--accent)]"
            />
          </FieldRow>
          {/* 歌词 */}
          <FieldRow label="歌词" icon={<FileMusic size={13} />}>
            <div className="flex items-center gap-2">
              <input
                value={newLyric || song?.lrcPath || ""}
                readOnly
                placeholder="未关联歌词文件"
                className="min-w-0 flex-1 truncate rounded-[8px] border border-white/70 bg-white/50 px-2.5 py-1.5 text-[11px] text-ink-2 outline-none placeholder:text-ink-3"
                title={newLyric || song?.lrcPath || ""}
              />
              <Button variant="glass" size="sm" onClick={() => void pickLyric()}>
                选择…
              </Button>
            </div>
          </FieldRow>

          <p className="text-[10px] leading-relaxed text-ink-3">
            只保存你改动过的字段；歌名 / 歌手 / 专辑 / 封面会同时写回音频文件的内嵌标签。
          </p>
        </div>
      )}
    </Dialog>
  );
}

function FieldRow({
  label,
  icon,
  children,
}: {
  label: string;
  icon: React.ReactNode;
  children: React.ReactNode;
}) {
  return (
    <div className="flex items-center gap-2">
      <span className={cn("flex w-[52px] shrink-0 items-center gap-1 text-[11.5px] font-semibold text-ink-2")}>
        {icon}
        {label}
      </span>
      <div className="min-w-0 flex-1">{children}</div>
    </div>
  );
}
