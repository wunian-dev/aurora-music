/**
 * 开场主题音 · 自定义音频导入区
 * ---------------------------------------------------------------------------
 * 放在「设置 → 外观 → 开场主题音」卡片内部。
 *
 * ## 交互流程
 *
 *   选择文件 → 后端读时长校验 → 通过则落盘，失败则弹出**具体原因**
 *
 * ## 为什么校验在后端
 *
 * 前端 `audio.duration` 可以被绕过（改文件头、扩展名伪装），
 * 而且如果只在前端拦，用户手动把 5 分钟的歌丢进 AppData 也能生效。
 * 所以后端 `import_boot_sound` 用 lofty 再读一次真实时长，超限直接拒绝。
 *
 * 但**前端仍做一次即时预检** —— 用户选完文件立刻看到"太长了，18.4 秒"，
 * 不用等 IPC 往返才发现。
 *
 * ## 试听
 *
 * 🔴 试听播放的是**当前生效的那份**（自定义优先，否则内置）。
 *    导入成功后立即改为播新导入的，用户不用重启就能验收效果。
 */

import { Play, RotateCcw, Square, Upload } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { api, mediaUrl } from "@/lib/api";
import {
  playBootSound,
  builtinBootSrc,
  getBuiltinPick,
  setBuiltinPick,
  BUILTIN_COUNT,
  type BootSoundHandle,
} from "@/lib/bootSound";
import { toast } from "@/store/toast";
import { Button } from "./ui/Button";
import { BootSoundCropper } from "./BootSoundCropper";

/** 与后端 `boot_sound.rs` 的常量保持一致。改一处必须改两处。 */
const MIN_SECONDS = 3;
const MAX_SECONDS = 20;

/** 试听时长上限（毫秒）。最长的自定义音频也只有 20 秒，留半秒余量。 */
const PREVIEW_MAX_MS = MAX_SECONDS * 1000 + 500;

/** 内置三段的名字（与 public/boot/boot-theme-N.mp3 对应） */
const BUILTIN_NAMES = ["质感女·中文", "质感女·英文", "中国奥罗拉"] as const;

export function BootSoundImport() {
  /** 当前自定义音频路径（null = 用内置） */
  const [customPath, setCustomPath] = useState<string | null>(null);
  /** 选中的内置段 1~3（localStorage，启动早于 settings hydrate） */
  const [builtinPick, setBuiltinPickState] = useState<number>(() => getBuiltinPick());
  const [busy, setBusy] = useState(false);
  const [playing, setPlaying] = useState(false);
  /** 超长音频 → 裁切弹窗目标（path + 时长） */
  const [cropTarget, setCropTarget] = useState<{ path: string; duration: number } | null>(null);

  /** 试听句柄。切换/卸载时必须 stop，否则声音一直挂着 */
  const previewRef = useRef<BootSoundHandle | null>(null);

  const refresh = useCallback(() => {
    void api
      .bootSoundPath()
      .then(setCustomPath)
      .catch((e) => console.warn("[bootSoundImport] 读取自定义音频失败", e));
  }, []);

  useEffect(() => {
    refresh();
    // 卸载时务必停掉试听，否则关掉设置窗后声音还在放
    return () => {
      previewRef.current?.stop(0.2);
      previewRef.current = null;
    };
  }, [refresh]);

  const stopPreview = useCallback(() => {
    previewRef.current?.stop(0.2);
    previewRef.current = null;
    setPlaying(false);
  }, []);

  /**
   * 试听。
   *
   * 播「当前生效的那份」：有自定义就播自定义，否则播内置。
   * 第二次点同一按钮 = 停止（比再放一遍更符合直觉）。
   */
  const togglePreview = async () => {
    if (playing) {
      stopPreview();
      return;
    }
    try {
      const src = customPath ? await mediaUrl(customPath) : builtinBootSrc(builtinPick);
      const h = playBootSound(src, 0.85);
      previewRef.current = h;
      setPlaying(true);

      // 音频**真的**播完就复位成「试听」。
      //
      // 🔴 早期实现用固定定时器（PREVIEW_MAX_MS = 20.5s）复位，理由是
      //    "句柄没暴露 ended"。后果：试听一首 3 秒的音频，音频早就播完了，
      //    按钮却还挂着「停止」17 秒 —— 用户以为还在放，得再点一次才停，
      //    这是明确的体验缺陷（用户反馈原话）。
      //    现在句柄提供了 onEnded，按真实结束时间复位。
      h.onEnded(() => {
        // 只复位**当前这一次**试听：用户可能已经点了别的音频/停止，
        // 那个句柄赋的 previewRef 已经变了，不能误清新状态。
        if (previewRef.current === h) {
          previewRef.current = null;
          setPlaying(false);
        }
      });

      // 兜底：万一 ended 没来（解码异常、音频被截断、浏览器不触发），
      // 仍然在时长上限后复位，避免按钮永久卡在「停止」。
      window.setTimeout(() => {
        if (previewRef.current === h) {
          previewRef.current = null;
          setPlaying(false);
        }
      }, PREVIEW_MAX_MS);
    } catch (e) {
      toast.error(`试听失败：${e}`);
    }
  };

  /**
   * 选择并导入。
   *
   * 顺序：选文件 → 前端预检时长 → 后端正式校验并落盘。
   * 前端预检只是"快速反馈"，**真正说了算的是后端**。
   */
  const pickAndImport = async () => {
    const picked = await openDialog({
      multiple: false,
      directory: false,
      title: "选择开场主题音",
      filters: [{ name: "音频", extensions: ["mp3", "m4a", "m4r", "aac", "wav"] }],
    });
    if (typeof picked !== "string") return;

    setBusy(true);
    try {
      // ---- 前端预检：立刻给出反馈，省掉一次 IPC 往返 ----
      const secs = await api.bootSoundDuration(picked).catch(() => null);
      if (secs === null) {
        toast.error("读不出这段音频的时长，文件可能已损坏或格式不受支持");
        return;
      }
      if (secs < MIN_SECONDS) {
        toast.error(`太短了：这段音频只有 ${secs.toFixed(1)} 秒，最短需要 ${MIN_SECONDS} 秒`);
        return;
      }
      if (secs > MAX_SECONDS) {
        // 超长 → 进裁切弹窗（用户选片段 → WAV → 后端落盘）。不再直接拒绝。
        setCropTarget({ path: picked, duration: secs });
        return;
      }

      // ---- 后端正式校验 + 落盘。失败时 message 就是可显示的中文原因 ----
      const saved = await api.importBootSound(picked);
      setCustomPath(saved);
      stopPreview();
      toast.success(`开场主题音已更新（${secs.toFixed(1)} 秒），下次启动生效`);
    } catch (e) {
      // 后端返回的是带具体秒数的中文提示，直接展示，不要再包一层
      const msg = typeof e === "string" ? e : String(e);
      toast.error(msg);
    } finally {
      setBusy(false);
    }
  };

  /** 选择内置第 n 段（1~3）：只改偏好，不删自定义；真正恢复见 resetToBuiltin */
  const pickBuiltin = (n: number) => {
    stopPreview();
    setBuiltinPick(n);
    setBuiltinPickState(n);
    toast.success(`已选择内置主题音 ${n}（${BUILTIN_NAMES[n - 1]}），下次启动生效`);
  };

  /** 恢复内置（并恢复选中的内置段） */
  const resetToBuiltin = async () => {
    setBusy(true);
    try {
      stopPreview();
      await api.clearBootSound();
      setCustomPath(null);
      // 保持当前选中的内置段；用户在「恢复内置」旁选 1/2/3 决定用哪段
      toast.success(`已恢复为内置主题音 ${builtinPick}（${BUILTIN_NAMES[builtinPick - 1]}）`);
    } catch (e) {
      toast.error(`恢复失败：${e}`);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="mt-2.5 rounded-[10px] border border-white/55 bg-white/35 p-2.5">
      {/* 操作按钮 */}
      <div className="flex flex-wrap items-center gap-1.5">
        <Button size="xs" variant="soft" onClick={pickAndImport} disabled={busy}>
          <Upload size={11} strokeWidth={2.4} />
          {customPath ? "更换音频" : "导入音频"}
        </Button>

        <Button size="xs" variant="glass" onClick={togglePreview} disabled={busy}>
          {playing ? <Square size={11} strokeWidth={2.6} /> : <Play size={11} strokeWidth={2.6} />}
          {playing ? "停止" : "试听"}
        </Button>

        {customPath && (
          <Button size="xs" variant="ghost" onClick={resetToBuiltin} disabled={busy}>
            <RotateCcw size={11} strokeWidth={2.4} />
            恢复内置
          </Button>
        )}
      </div>

      {/* 内置主题音三选一（自定义存在时也保留，方便先选好再恢复内置） */}
      <div className="mt-2 flex flex-wrap items-center gap-1.5">
        <span className="text-[10.5px] font-medium text-ink-2">
          内置音效{!customPath ? "" : "（当前为自定义）"}
        </span>
        {Array.from({ length: BUILTIN_COUNT }, (_, i) => i + 1).map((n) => {
          const active = builtinPick === n;
          return (
            <button
              key={n}
              type="button"
              onClick={() => pickBuiltin(n)}
              disabled={busy}
              title={`内置 ${n}：${BUILTIN_NAMES[n - 1]}`}
              className={
                "rounded-full px-2.5 py-1 text-[11px] font-medium transition-colors disabled:opacity-50 " +
                (active
                  ? "bg-accent text-white shadow-[0_2px_8px_rgba(122,100,242,0.35)]"
                  : "bg-white/55 text-ink-2 hover:bg-white/80")
              }
            >
              {n} · {BUILTIN_NAMES[n - 1]}
            </button>
          );
        })}
      </div>

      {/* 裁切弹窗：超过 20 秒的音频在这里选片段（WAV → 后端落盘） */}
      <BootSoundCropper
        open={!!cropTarget}
        path={cropTarget?.path ?? ""}
        duration={cropTarget?.duration ?? 0}
        onClose={() => setCropTarget(null)}
        onDone={(saved, secs) => {
          setCropTarget(null);
          setCustomPath(saved);
          stopPreview();
          toast.success(`开场主题音已更新（${secs.toFixed(1)} 秒），下次启动生效`);
        }}
      />
    </div>
  );
}
