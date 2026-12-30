/**
 * 设置 → 外观 → 频谱背景图卡片
 * ---------------------------------------------------------------------------
 * 逻辑与开场背景图、歌词栏背景图一致（2026-12-30 用户定案）：
 *   - 内置两张 3:4 插画（内置 1「云海晨光」、内置 2「月亮纸飞机」默认款），显示背景开关默认开启（内置 2）。
 *   - 点内置 1/2 立即切到对应内置插画；「更换背景」导入自定义图（不裁切，等比压到 ≤1200px）后切为自定义；
 *     「恢复默认」（仅自定义时显示）清自定义回到内置 2；关掉开关恢复原版玻璃与光晕背景。
 *   - 透明度滑块 0~100%（默认 20%，因频谱柱底部自身 40% 不透明度，低默认让柱脚最清晰），
 *     滑块值 = 图片视觉占比（其余透柔光，浅色白雾、night 暗夜深色雾）。主界面实时生效。
 */

import { Ratio, RotateCcw, Upload } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { api } from "@/lib/api";
import { prepareBootBgFromDataUrl } from "@/lib/bootBg";
import {
  BUILTIN_SPECTRUM_BG_COUNT,
  DEFAULT_SPECTRUM_BG_OPACITY,
  DEFAULT_SPECTRUM_BG_PICK,
  SPECTRUM_BG_MAX_EDGE,
  applySpectrumBgThumb,
  builtinSpectrumBgSrc,
  normalizeSpectrumBgOpacity,
  normalizeSpectrumBgPick,
  resolveSpectrumBgSrc,
  useSpectrumBgCustom,
} from "@/lib/spectrumBg";
import { useSettings } from "@/store/settings";
import { toast } from "@/store/toast";
import { Button } from "./ui/Button";
import { Switch } from "./ui/Switch";
import { cn } from "@/lib/utils";

/** 缩略预览里的静态模拟频谱柱高度（%），模拟半透明柱脚 */
const THUMB_BARS = [22, 34, 48, 30, 62, 76, 52, 88, 68, 46, 58, 38, 66, 42, 30, 24];

export function SpectrumBgSetting() {
  const settings = useSettings();
  const customSrc = useSpectrumBgCustom((s) => s.customSrc);
  const setCustomSrcStore = useSpectrumBgCustom((s) => s.setCustomSrc);
  const [busy, setBusy] = useState(false);
  const thumbRef = useRef<HTMLDivElement>(null);

  const hasImage = customSrc.startsWith("data:image/");
  const enabled = settings.get<boolean>("spectrumBgEnabled", true);
  const opacity = normalizeSpectrumBgOpacity(settings.get("spectrumBgOpacity", DEFAULT_SPECTRUM_BG_OPACITY));
  const builtinPick = normalizeSpectrumBgPick(settings.get("spectrumBuiltinBgPick", DEFAULT_SPECTRUM_BG_PICK));
  const activeSrc = resolveSpectrumBgSrc(customSrc, builtinPick);
  const activeBuiltin = hasImage ? null : builtinPick;

  useEffect(() => {
    if (thumbRef.current) {
      applySpectrumBgThumb(thumbRef.current, { enabled, opacity, src: activeSrc });
    }
  }, [enabled, opacity, activeSrc]);

  const onToggleEnabled = (next: boolean) => {
    settings.set("spectrumBgEnabled", next);
  };

  const onOpacityChange = (value: number) => {
    settings.set("spectrumBgOpacity", normalizeSpectrumBgOpacity(value));
  };

  const pickBuiltin = (n: number) => {
    const pick = normalizeSpectrumBgPick(n);
    try {
      if (hasImage) setCustomSrcStore("");
    } catch (e) {
      console.warn("[spectrumBg] 清理自定义缓存失败", e);
    }
    settings.set("spectrumBuiltinBgPick", pick);
    settings.set("spectrumBgEnabled", true);
    toast.success(`频谱已切换为内置背景 ${pick}`);
  };

  const pickImage = async () => {
    let picked: unknown = null;
    try {
      picked = await openDialog({
        multiple: false,
        directory: false,
        title: "选择频谱背景图片",
        filters: [{ name: "图片", extensions: ["jpg", "jpeg", "png", "webp", "bmp"] }],
      });
    } catch (e) {
      toast.error(`打开文件选择框失败：${e}`);
      return;
    }
    if (typeof picked !== "string" || !picked) return;

    setBusy(true);
    try {
      const raw = await api.readImageDataUrl(picked);
      const compressed = await prepareBootBgFromDataUrl(raw, SPECTRUM_BG_MAX_EDGE);
      setCustomSrcStore(compressed);
      settings.set("spectrumBgEnabled", true);
      toast.success("频谱背景已更新，主界面已实时生效");
    } catch (e) {
      console.warn("[spectrumBg] 导入背景图失败", e);
      if (e instanceof DOMException && (e.name === "QuotaExceededError" || e.code === 22)) {
        toast.error("背景图缓存写入失败（超出本地存储上限），请换一张图片重试");
      } else {
        const msg = e instanceof Error ? e.message : String(e);
        toast.error(`设置频谱背景失败：${msg}`);
      }
    } finally {
      setBusy(false);
    }
  };

  const resetDefault = () => {
    try {
      setCustomSrcStore("");
    } catch (e) {
      console.warn("[spectrumBg] 清除自定义背景失败", e);
    }
    settings.set("spectrumBuiltinBgPick", DEFAULT_SPECTRUM_BG_PICK);
    settings.set("spectrumBgEnabled", true);
    toast.success(`频谱已恢复默认（内置背景 ${DEFAULT_SPECTRUM_BG_PICK}）`);
  };

  const statusText = !enabled
    ? "显示背景已关闭（原版玻璃与光晕）"
    : hasImage
      ? "自定义背景生效中"
      : `内置背景 ${builtinPick} 生效中`;

  return (
    <div className="rounded-inner border border-white/60 bg-white/40 p-3">
      <div className="flex items-start gap-3">
        <div className="min-w-0 flex-1">
          <p className="text-[11.5px] font-semibold text-ink-2">频谱背景图</p>

          <div className="mt-2.5 rounded-[10px] border border-white/60 bg-white/35 p-2.5">
            {/* 缩略预览：插画 + 柔光罩 + 模拟频谱柱 */}
            <div className="flex items-center gap-3">
              <div
                ref={thumbRef}
                className="relative h-[72px] w-[76px] shrink-0 overflow-hidden rounded-[8px] border border-white/70 bg-white/70"
              >
                <img
                  className="spectrum-bg-thumb-img"
                  alt=""
                  draggable={false}
                  style={{
                    position: "absolute",
                    inset: 0,
                    width: "100%",
                    height: "100%",
                    objectFit: "cover",
                    objectPosition: "center center",
                    pointerEvents: "none",
                    display: "none",
                  }}
                />
                <div
                  className="spectrum-bg-veil"
                  style={{
                    position: "absolute",
                    inset: 0,
                    pointerEvents: "none",
                    display: "none",
                    opacity: 1 - opacity / 100,
                  }}
                />
                <div className="pointer-events-none absolute inset-x-1.5 bottom-0 z-[1] flex h-[52px] items-end gap-[2px]">
                  {THUMB_BARS.map((h, i) => (
                    <span
                      key={i}
                      className="flex-1 rounded-t-[2px]"
                      style={{
                        height: `${h}%`,
                        background:
                          "linear-gradient(to top, color-mix(in srgb, var(--accent-deep) 45%, transparent), var(--accent))",
                      }}
                    />
                  ))}
                </div>
              </div>

              <div className="min-w-0 flex-1">
                <p className="text-[11px] font-semibold text-ink">{statusText}</p>
                <p className="mt-1 text-[10.5px] leading-relaxed text-ink-3">
                  改动实时生效；默认 20% 让半透明柱脚更清晰，喜欢浓一点可往上拖。
                </p>
              </div>
            </div>

            {/* 操作按钮 */}
            <div className="mt-2 flex flex-wrap items-center gap-1.5">
              <Button size="xs" variant="soft" onClick={() => void pickImage()} disabled={busy}>
                <Upload size={11} strokeWidth={2.4} />
                更换背景
              </Button>

              {hasImage && (
                <Button size="xs" variant="ghost" onClick={resetDefault} disabled={busy}>
                  <RotateCcw size={11} strokeWidth={2.4} />
                  恢复默认
                </Button>
              )}
            </div>

            {/* 导入尺寸比例引导说明（2026-12-30 用户要求：频谱条建议 3:4） */}
            <p className="mt-2 flex items-start gap-1 text-[10px] leading-relaxed text-ink-3">
              <Ratio size={11} className="mt-[2px] shrink-0 opacity-75" strokeWidth={2.2} />
              <span>
                <span className="font-semibold text-ink-2">导入建议：</span>
                推荐 <span className="font-semibold text-ink-2">3:4 竖图</span>（如 1080×1440）。其他比例也能导，原图不裁切，显示时按面板居中裁边、不拉伸。
              </span>
            </p>

            {/* 内置 1 / 内置 2 二选一 */}
            <div className="mt-2 flex items-center gap-2.5">
              <span className="w-[48px] shrink-0 text-[10.5px] font-medium text-ink-2">内置背景</span>
              <div className="grid min-w-0 flex-1 grid-cols-2 gap-2">
                {Array.from({ length: BUILTIN_SPECTRUM_BG_COUNT }, (_, i) => i + 1).map((n) => {
                  const selected = activeBuiltin === n;
                  return (
                    <button
                      key={n}
                      type="button"
                      onClick={() => pickBuiltin(n)}
                      disabled={busy}
                      title={`使用频谱内置背景 ${n}`}
                      className={cn(
                        "flex min-w-0 items-center gap-2 rounded-[9px] border px-2 py-1.5 text-left transition-all duration-200",
                        selected
                          ? "border-transparent bg-white shadow-[0_8px_18px_-12px_rgba(30,32,80,0.55)]"
                          : "border-white/50 bg-white/40 hover:bg-white/70"
                      )}
                    >
                      <img
                        src={builtinSpectrumBgSrc(n)}
                        alt=""
                        draggable={false}
                        className="h-8 w-8 shrink-0 rounded-[5px] object-cover object-center"
                      />
                      <div className="min-w-0">
                        <p className={cn("text-[11px] font-semibold", selected ? "text-accent-deep" : "text-ink-2")}>
                          内置 {n}
                        </p>
                        <p className="truncate text-[9.5px] text-ink-3">{n === 1 ? "云海晨光" : "月亮纸飞机"}</p>
                      </div>
                    </button>
                  );
                })}
              </div>
            </div>

            {/* 透明度滑块（默认 20%） */}
            <div className="mt-2 rounded-[8px] bg-white/50 px-2.5 py-2">
              <div className="flex items-center justify-between gap-2">
                <span className="text-[11px] font-semibold text-ink-2">频谱背景透明度</span>
                <span className="text-[11px] font-semibold tabular-nums text-accent-deep">{opacity}%</span>
              </div>
              <input
                type="range"
                min={0}
                max={100}
                step={1}
                value={opacity}
                onChange={(e) => onOpacityChange(Number(e.target.value))}
                className="slider mt-1"
                aria-label="频谱背景透明度"
              />
              <p className="text-[10px] text-ink-3">
                数值为图片视觉占比（其余透柔光突出频谱柱），0% 或关闭开关即原版背景。
              </p>
            </div>
          </div>
        </div>

        <div className="flex shrink-0 flex-col items-center gap-1 pt-0.5">
          <Switch checked={enabled} onCheckedChange={onToggleEnabled} label="频谱显示背景" />
          <span className="text-[10px] font-medium text-ink-3">显示背景</span>
        </div>
      </div>
    </div>
  );
}
