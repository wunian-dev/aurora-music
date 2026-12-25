/**
 * 开场主题音 · 超长音频裁切弹窗
 * ---------------------------------------------------------------------------
 * 触发条件：选到的音频时长 > 20 秒（后端 `import_boot_sound` 会拒绝）。
 * 用户在此拖选片段 / 输入起止秒数 → 试听 → 确认后把片段编码成 WAV
 * （纯前端 `lib/wav.ts`）→ 调后端 `import_boot_sound_wav_b64` 落盘。
 *
 * 波形用 `<canvas>` 画（每列取峰值），与频谱/歌词窗一致的手绘路线。
 */

import { useEffect, useMemo, useRef, useState } from "react";
import { Play, Square, Scissors } from "lucide-react";
import { api, mediaUrl } from "@/lib/api";
import { playBootSound } from "@/lib/bootSound";
import { sliceToWavDataUrl } from "@/lib/wav";
import { Dialog } from "./ui/Dialog";
import { Button } from "./ui/Button";
import { cn } from "@/lib/utils";

export interface BootSoundCropperProps {
  open: boolean;
  /** 用户选中的原始音频路径（后端绝对路径） */
  path: string;
  /** 原始时长（秒），用于初始化选区与上限 */
  duration: number;
  onClose(): void;
  /** 裁切并导入成功：返回落盘后的路径 */
  onDone(savedPath: string, seconds: number): void;
}

/** 前端与后端同一口径 */
const MIN_SECONDS = 3;
const MAX_SECONDS = 20;

function clamp(v: number, lo: number, hi: number): number {
  return Math.min(hi, Math.max(lo, v));
}

export function BootSoundCropper({ open, path, duration, onClose, onDone }: BootSoundCropperProps) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const wrapRef = useRef<HTMLDivElement>(null);
  /** 解码得到的 AudioBuffer（波形 + 裁切的数据源） */
  const bufferRef = useRef<AudioBuffer | null>(null);
  const [loading, setLoading] = useState(false);
  const [loadErr, setLoadErr] = useState("");
  const [start, setStart] = useState(0);
  const [end, setEnd] = useState(Math.min(duration, MAX_SECONDS));
  const [busy, setBusy] = useState(false);
  const [playing, setPlaying] = useState(false);
  const previewRef = useRef<{ stop: (d?: number) => void; kill: () => void } | null>(null);

  // 每次打开重置选区：默认取开头 20 秒
  useEffect(() => {
    if (!open) return;
    setStart(0);
    setEnd(Math.min(duration, MAX_SECONDS));
    setLoadErr("");
    setPlaying(false);
    previewRef.current?.stop(0.1);
    previewRef.current = null;
  }, [open, duration]);

  // ---- 解码音频 + 画波形 ----
  useEffect(() => {
    if (!open) return;
    let alive = true;
    setLoading(true);
    setLoadErr("");
    void (async () => {
      try {
        const url = await mediaUrl(path);
        const resp = await fetch(url);
        if (!resp.ok) throw new Error(`读取音频失败（HTTP ${resp.status}）`);
        const lenHeader = Number(resp.headers.get("content-length") || 0);
        if (lenHeader > 64 * 1024 * 1024) throw new Error("音频文件过大（>64MB），请先用剪辑工具剪短后再导入");
        const arr = await resp.arrayBuffer();
        if (arr.byteLength > 64 * 1024 * 1024) throw new Error("音频文件过大（>64MB），请先用剪辑工具剪短后再导入");
        const Ctx =
          window.AudioContext || (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
        if (!Ctx) throw new Error("当前环境不支持 AudioContext");
        const ctx = new Ctx();
        let buf: AudioBuffer;
        try {
          buf = await ctx.decodeAudioData(arr);
        } finally {
          await ctx.close().catch(() => {});
        }
        if (!alive) return;
        bufferRef.current = buf;
        setLoading(false);
      } catch (e) {
        if (alive) {
          setLoadErr(String(e));
          setLoading(false);
        }
      }
    })();
    return () => {
      alive = false;
    };
  }, [open, path]);

  const [waveTick, setWaveTick] = useState(0);
  const [startDraft, setStartDraft] = useState<string | null>(null);
  const [endDraft, setEndDraft] = useState<string | null>(null);
  useEffect(() => {
    const wrap = wrapRef.current;
    if (!wrap) return;
    const ro = new ResizeObserver(() => setWaveTick((n) => n + 1));
    ro.observe(wrap);
    return () => ro.disconnect();
  }, [open, loading]);

  // ---- 画波形（选区外的部分淡一些） ----
  useEffect(() => {
    const canvas = canvasRef.current;
    const wrap = wrapRef.current;
    const buf = bufferRef.current;
    if (!canvas || !wrap || !buf) return;
    const dpr = window.devicePixelRatio || 1;
    const rect = wrap.getBoundingClientRect();
    const w = Math.max(1, rect.width);
    const h = Math.max(1, rect.height);
    canvas.width = Math.floor(w * dpr);
    canvas.height = Math.floor(h * dpr);
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, w, h);

    const style = getComputedStyle(document.documentElement);
    const accent = style.getPropertyValue("--accent").trim() || "#6E5BF0";
    const deep = style.getPropertyValue("--accent-deep").trim() || "#4B3BC4";

    const data = buf.getChannelData(0);
    const cols = Math.floor(w / 2);
    const step = Math.max(1, Math.floor(data.length / cols));
    const mid = h / 2;

    // 选区的 x 坐标
    const selX0 = (start / buf.duration) * w;
    const selX1 = (end / buf.duration) * w;

    for (let i = 0; i < cols; i++) {
      const from = i * step;
      let peak = 0;
      for (let j = 0; j < step && from + j < data.length; j++) {
        const v = Math.abs(data[from + j]);
        if (v > peak) peak = v;
      }
      const x = i * 2;
      const half = Math.max(0.5, peak * (h / 2 - 2));
      const inSel = x >= selX0 && x <= selX1;
      ctx.fillStyle = inSel ? accent : "rgba(120,126,180,0.25)";
      ctx.fillRect(x, mid - half, 1.5, half * 2);
    }

    // 选区底色 + 边框
    ctx.fillStyle = accent + "18";
    ctx.fillRect(selX0, 0, Math.max(2, selX1 - selX0), h);
    ctx.fillStyle = deep + "cc";
    ctx.fillRect(selX0, 0, 1.5, h);
    ctx.fillRect(selX1 - 1.5, 0, 1.5, h);
  }, [start, end, loading, loadErr, waveTick]);

  // ---- 拖动把手 / 整体拖动选区 ----
  /**
   * @param which "start" / "end" = 拖某一端；"move" = 整段平移（长度不变）
   */
  const activeDragCleanup = useRef<(() => void) | null>(null);
  useEffect(() => () => activeDragCleanup.current?.(), []);
  const onDrag = (which: "start" | "end" | "move") => (e: React.PointerEvent<HTMLDivElement>) => {
    e.preventDefault();
    const wrap = wrapRef.current;
    if (!wrap) return;
    const pid = e.pointerId;
    const rect = wrap.getBoundingClientRect();
    // move 模式：记住按下时的起点与「鼠标到选区左端的偏移」，避免一拖就跳
    const grabOffset = which === "move" ? e.clientX - rect.left - (start / duration) * rect.width : 0;
    const onMove = (ev: PointerEvent) => {
      if (ev.pointerId !== pid) return;
      const ratio = clamp((ev.clientX - rect.left) / rect.width, 0, 1);
      const t = ratio * duration;
      if (which === "start") setStart(clamp(t, 0, Math.max(0, end - MIN_SECONDS)));
      else if (which === "end") setEnd(clamp(t, Math.min(duration, start + MIN_SECONDS), duration));
      else {
        // 整体平移：保持选区长度，把「鼠标位置 - 抓取偏移」映射回时间
        const lenNow = end - start;
        const leftPx = ev.clientX - rect.left - grabOffset;
        const leftT = clamp((leftPx / rect.width) * duration, 0, Math.max(0, duration - lenNow));
        setStart(leftT);
        setEnd(leftT + lenNow);
      }
    };
    let cleanupFn = () => {};
    const onUp = () => {
      cleanupFn();
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    const cleanupDrag = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      if (activeDragCleanup.current === cleanupDrag) activeDragCleanup.current = null;
    };
    cleanupFn = cleanupDrag;
    activeDragCleanup.current?.();
    activeDragCleanup.current = cleanupDrag;
  };

  /** 一键生成 20 秒的选区（长度取 MAX_SECONDS，当前位置放不下时贴到末尾） */
  const makeMaxRange = () => {
    const len = Math.min(MAX_SECONDS, duration);
    const s = clamp(start, 0, Math.max(0, duration - len));
    setStart(s);
    setEnd(s + len);
  };

  // ---- 输入框改起止秒数 ----
  const applyStart = (v: number) => {
    if (!Number.isFinite(v)) return;
    setStart(clamp(v, 0, Math.max(0, end - MIN_SECONDS)));
  };
  const applyEnd = (v: number) => {
    if (!Number.isFinite(v)) return;
    setEnd(clamp(v, Math.min(duration, start + MIN_SECONDS), duration));
  };

  const len = Math.max(0, end - start);
  const valid = len >= MIN_SECONDS - 1e-6 && len <= MAX_SECONDS + 1e-6;

  // ---- 试听选区 ----
  const stopPreview = () => {
    previewRef.current?.stop(0.15);
    previewRef.current = null;
    setPlaying(false);
  };
  const togglePreview = async () => {
    if (playing) {
      stopPreview();
      return;
    }
    const buf = bufferRef.current;
    if (!buf) return;
    try {
      // 暂存为 wav data URL 直接播（<audio> 解码最省事，避免另建 WebAudio 图）
      const dataUrl = sliceToWavDataUrl(buf, start, end);
      const h = playBootSound(dataUrl, 0.85);
      previewRef.current = h;
      setPlaying(true);
      h.onEnded(() => {
        if (previewRef.current === h) {
          previewRef.current = null;
          setPlaying(false);
        }
      });
    } catch (e) {
      console.warn("[bootCrop] 试听失败", e);
    }
  };

  // 卸载/关闭时停试听
  useEffect(() => {
    return () => {
      previewRef.current?.stop(0.1);
      previewRef.current = null;
    };
  }, []);

  // ---- 确认裁切导入 ----
  const confirm = async () => {
    const buf = bufferRef.current;
    if (!buf || !valid) return;
    setBusy(true);
    try {
      const dataUrl = sliceToWavDataUrl(buf, start, end);
      const saved = await api.importBootSoundWavB64(dataUrl);
      stopPreview();
      onDone(saved, len);
    } catch (e) {
      const msg = typeof e === "string" ? e : String(e);
      setLoadErr(msg);
    } finally {
      setBusy(false);
    }
  };

  const selPct = (v: number) => `${(v / Math.max(1, duration)) * 100}%`;

  const barLeft = useMemo(() => selPct(start), [start, duration]);
  const barWidth = useMemo(() => `${Math.max(0, ((end - start) / Math.max(1, duration)) * 100)}%`, [start, end, duration]);

  return (
    <Dialog
      open={open}
      onClose={() => {
        if (busy) return;
        stopPreview();
        onClose();
      }}
      title="裁切开场主题音片段"
      description={
        <>
          这段音频 {duration.toFixed(1)} 秒，请选取 {MIN_SECONDS}~{MAX_SECONDS} 秒作为开场音效
          <br />
          <span className="text-[11.5px]">提示：最优片段约 10 秒，建议选首尾自然淡入淡出的段落。</span>
        </>
      }
      width={720}
      bodyClassName="flex flex-col"
    >
      <div className="flex flex-col gap-3">
        {loadErr && !loading && (
          <p className="rounded-[10px] bg-[rgba(214,60,60,0.1)] px-2.5 py-1.5 text-[11px] text-[#b23b3b]">
            音频处理失败：{loadErr}
          </p>
        )}

        {loading ? (
          <div className="flex h-[180px] items-center justify-center text-[12px] text-ink-3">
            正在解析音频波形…
          </div>
        ) : (
          <div
            ref={wrapRef}
            className="relative h-[180px] w-full select-none overflow-hidden rounded-[12px] border border-white/60 bg-white/45"
          >
            <canvas ref={canvasRef} className="h-full w-full" />
            {/* 选区主体（整体拖动层）：按下选区中间任何位置都可以整段平移，
                长度不变。放在把手之下（先渲染），把手才覆盖在它上面可单独拖。 */}
            <div
              className="absolute top-0 h-full cursor-grab active:cursor-grabbing"
              style={{ left: barLeft, width: barWidth }}
              onPointerDown={onDrag("move")}
              title="按住拖动整段选区"
            />
            {/* 选区把手（两端） */}
            <div
              className="absolute top-0 h-full w-[7px] cursor-ew-resize bg-transparent"
              style={{ left: `calc(${barLeft} - 3px)` }}
              onPointerDown={onDrag("start")}
            />
            <div
              className="absolute top-0 h-full w-[7px] cursor-ew-resize bg-transparent"
              style={{ left: `calc(${barLeft} + ${barWidth} - 3px)` }}
              onPointerDown={onDrag("end")}
            />
            <div
              className="pointer-events-none absolute bottom-1 right-1.5 rounded-[6px] bg-black/35 px-1.5 py-0.5 text-[9.5px] font-medium text-white"
            >
              {duration.toFixed(1)}s
            </div>
          </div>
        )}

        {/* 起止秒数输入 */}
        <div className="flex flex-wrap items-center gap-2">
          <label className="flex items-center gap-1.5 text-[11px] font-medium text-ink-2">
            开始
            <input
              type="text"
              step={0.1}
              inputMode="decimal"
              value={startDraft ?? start.toFixed(2)}
              onChange={(e) => {
                setStartDraft(e.target.value);
                const n = Number(e.target.value);
                if (e.target.value.trim() !== "" && Number.isFinite(n)) applyStart(n);
              }}
              onBlur={() => setStartDraft(null)}
              onKeyDown={(e) => { if (e.key === "Enter") (e.currentTarget as HTMLInputElement).blur(); }}
              className="w-[72px] rounded-[8px] border border-white/60 bg-white/60 px-2 py-1 text-[11.5px] tabular-nums text-ink outline-none"
            />
            秒
          </label>
          <label className="flex items-center gap-1.5 text-[11px] font-medium text-ink-2">
            结束
            <input
              type="text"
              step={0.1}
              inputMode="decimal"
              value={endDraft ?? end.toFixed(2)}
              onChange={(e) => {
                setEndDraft(e.target.value);
                const n = Number(e.target.value);
                if (e.target.value.trim() !== "" && Number.isFinite(n)) applyEnd(n);
              }}
              onBlur={() => setEndDraft(null)}
              onKeyDown={(e) => { if (e.key === "Enter") (e.currentTarget as HTMLInputElement).blur(); }}
              className="w-[72px] rounded-[8px] border border-white/60 bg-white/60 px-2 py-1 text-[11.5px] tabular-nums text-ink outline-none"
            />
            秒
          </label>
          <Button
            variant="glass"
            size="sm"
            onClick={makeMaxRange}
            disabled={loading || duration <= MAX_SECONDS}
            title={`把选区设为 ${MAX_SECONDS} 秒（之后可以拖动整段选区找位置）`}
            className="ml-auto"
          >
            <Scissors size={12} strokeWidth={2.2} />
            生成 {MAX_SECONDS} 秒
          </Button>
          <span
            className={cn(
              "rounded-full px-2 py-0.5 text-[10.5px] font-semibold tabular-nums",
              valid ? "bg-accent-soft text-accent-deep" : "bg-[rgba(214,60,60,0.12)] text-[#b23b3b]"
            )}
          >
            片段 {len.toFixed(2)} 秒 {valid ? "" : `（需 ${MIN_SECONDS}~${MAX_SECONDS} 秒）`}
          </span>
        </div>

        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <Button variant="glass" size="sm" onClick={togglePreview} disabled={loading || !bufferRef.current}>
              {playing ? <Square size={12} strokeWidth={2.6} /> : <Play size={12} strokeWidth={2.6} />}
              {playing ? "停止试听" : "试听片段"}
            </Button>
          </div>
          <div className="flex items-center gap-2">
            <Button
              variant="ghost"
              size="sm"
              disabled={busy}
              onClick={() => {
                stopPreview();
                onClose();
              }}
            >
              取消
            </Button>
            <Button
              variant="accent"
              size="sm"
              disabled={!valid || busy || loading}
              onClick={() => void confirm()}
            >
              <Scissors size={12} strokeWidth={2.2} />
              {busy ? "正在保存…" : "使用此片段"}
            </Button>
          </div>
        </div>
      </div>
    </Dialog>
  );
}
