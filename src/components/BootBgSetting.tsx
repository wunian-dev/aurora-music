/**
 * 设置 → 外观 → 开场背景图卡片
 * ---------------------------------------------------------------------------
 * 定案（2026-12-30 更新：内置两张插画，默认内置 1）：
 *   - 内置两张：public/boot/boot-bg-1.jpg（默认款「你在听吗」，已替换旧日期版）、
 *     public/boot/boot-bg-2.jpg（晴空泡泡）。随包分发，16:9 不裁切。
 *   - 「显示背景」默认开启；默认显示内置 1。点「内置 1 / 内置 2」立即切换对应内置图；
 *     「更换背景」导入自定义图后切为自定义；「恢复默认」清自定义回到内置 1；关掉开关回纯浅紫原版。
 *   - 显示背景 Switch：settings.json `bootBgEnabled` + localStorage `auroraBootBgMeta` 双写。
 *   - 内置编号同步存 localStorage `bootBuiltinBgPick`（首屏同步读）与 settings.json `bootBuiltinBgPick`。
 *   - 「预览开场」按钮：全屏重播开场动画画面（静音，不碰主播放器），按当前开关与背景实时生效。
 *   - 背景图片透明度滑块（0~100%，默认 30%）：正式保留，默认常量见 lib/bootBg.ts。
 */

import { Play, Ratio, RotateCcw, Upload } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { api } from "@/lib/api";
import {
  BUILTIN_BG_COUNT,
  BUILTIN_BOOT_BG_SRCS,
  applyBootBgToElement,
  builtinBootBgSrc,
  getBuiltinBgPick,
  normalizeBootBgOpacity,
  prepareBootBgFromDataUrl,
  readBootBgMeta,
  readBootBgSrc,
  setBuiltinBgPick,
  writeBootBgMeta,
  writeBootBgSrc,
} from "@/lib/bootBg";
import { startBootPreview, stopBootPreview } from "@/lib/bootPreview";
import { cn } from "@/lib/utils";
import { useSettings } from "@/store/settings";
import { toast } from "@/store/toast";
import { Button } from "./ui/Button";
import { Switch } from "./ui/Switch";

export function BootBgSetting() {
  const settings = useSettings();
  const initialMeta = useMemo(() => readBootBgMeta(), []);
  /** 当前选用的背景图（自定义 data URL 或内置路径，空串 = 按内置编号回落） */
  const [src, setSrc] = useState<string>(() => readBootBgSrc());
  const [builtinPick, setBuiltinPick] = useState<number>(() => getBuiltinBgPick());
  const [busy, setBusy] = useState(false);
  const thumbRef = useRef<HTMLDivElement>(null);

  const hasImage = src.startsWith("data:image/"); // 当前是否为自定义导入图
  // 当前生效的内置编号（自定义图时不高亮内置块）
  const activeBuiltin = hasImage
    ? null
    : src === BUILTIN_BOOT_BG_SRCS[1]
      ? 2
      : src === BUILTIN_BOOT_BG_SRCS[0]
        ? 1
        : builtinPick;
  const enabled = settings.get<boolean>("bootBgEnabled", initialMeta.enabled);
  const opacity = normalizeBootBgOpacity(settings.get<number>("bootBgOpacity", initialMeta.opacity));

  // 缩略预览与真实 #boot 共用同一个图层应用函数，拖滑块即时联动
  useEffect(() => {
    if (thumbRef.current) {
      applyBootBgToElement(thumbRef.current, { enabled, opacity, src });
    }
  }, [enabled, opacity, src]);

  // 关闭设置弹窗时，若预览幕布还开着必须一并移除
  useEffect(() => {
    return () => stopBootPreview();
  }, []);

  const onToggleEnabled = (next: boolean) => {
    settings.set("bootBgEnabled", next);
    writeBootBgMeta({ enabled: next, opacity });
  };

  const onOpacityChange = (value: number) => {
    const next = normalizeBootBgOpacity(value);
    settings.set("bootBgOpacity", next);
    writeBootBgMeta({ enabled, opacity: next });
  };

  const pickImage = async () => {
    let picked: unknown = null;
    try {
      picked = await openDialog({
        multiple: false,
        directory: false,
        title: "选择开场背景图片",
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
      const compressed = await prepareBootBgFromDataUrl(raw);
      // 先落 localStorage 成功后再改界面状态，避免配额写失败却显示「已设置」的假成功
      writeBootBgSrc(compressed);
      setSrc(compressed);
      settings.set("bootBgEnabled", true);
      writeBootBgMeta({ enabled: true, opacity });
      toast.success("开场背景已更新，可点「预览开场」查看全屏效果");
    } catch (e) {
      console.warn("[bootBg] 导入背景图失败", e);
      if (e instanceof DOMException && (e.name === "QuotaExceededError" || e.code === 22)) {
        toast.error("背景图缓存写入失败（超出本地存储上限），请换一张图片重试");
      } else {
        const msg = e instanceof Error ? e.message : String(e);
        toast.error(`设置开场背景失败：${msg}`);
      }
    } finally {
      setBusy(false);
    }
  };

  /** 点选内置 1 / 内置 2：立即切到该内置图并确保「显示背景」开启 */
  const pickBuiltin = (n: number) => {
    const target = builtinBootBgSrc(n);
    const pick = n === 2 ? 2 : 1;
    setBuiltinBgPick(pick);
    setBuiltinPick(pick);
    settings.set("bootBuiltinBgPick", pick);
    writeBootBgSrc(target);
    setSrc(target);
    settings.set("bootBgEnabled", true);
    writeBootBgMeta({ enabled: true, opacity });
    toast.success(`已切换到内置背景 ${pick}`);
  };

  const resetDefault = () => {
    try {
      writeBootBgSrc("");
    } catch (e) {
      console.warn("[bootBg] 清除自定义背景缓存失败", e);
    }
    setSrc("");
    setBuiltinBgPick(1);
    setBuiltinPick(1);
    settings.set("bootBuiltinBgPick", 1);
    settings.set("bootBgEnabled", true);
    writeBootBgMeta({ enabled: true, opacity });
    toast.success("已恢复默认（内置背景 1）");
  };

  const preview = async () => {
    try {
      await startBootPreview({ enabled, opacity, src });
    } catch (e) {
      console.warn("[bootBg] 预览开场失败", e);
      toast.error(`预览失败：${e instanceof Error ? e.message : String(e)}`);
    }
  };

  const statusText = !enabled
    ? "显示背景已关闭（当前为原版浅紫背景）"
    : hasImage
      ? "自定义背景生效中"
      : activeBuiltin === 2
        ? "内置背景 2 生效中"
        : "内置背景 1 生效中";

  return (
    <div className="rounded-inner border border-white/60 bg-white/40 p-3">
      <div className="flex items-start gap-3">
        <div className="min-w-0 flex-1">
          <p className="text-[11.5px] font-semibold text-ink-2">开场背景图</p>

          <div className="mt-2.5 rounded-[10px] border border-white/60 bg-white/35 p-2.5">
            {/* 缩略预览：原 #boot 浅紫底 + 图片 + 浅紫柔光罩 + 模拟文字层 */}
            <div className="flex items-center gap-3">
              <div
                ref={thumbRef}
                className="relative h-[68px] w-[112px] shrink-0 overflow-hidden rounded-[8px] border border-white/70"
                style={{
                  background:
                    "radial-gradient(120% 90% at 50% 8%, rgba(150, 132, 255, 0.16) 0%, transparent 55%), radial-gradient(120% 100% at 20% 0%, #f2f3fb 0%, #e9ebf5 45%, #dde1ef 100%)",
                }}
              >
                <img
                  className="boot-bg"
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
                  className="boot-bg-veil"
                  style={{
                    position: "absolute",
                    inset: 0,
                    pointerEvents: "none",
                    display: "none",
                    background:
                      "radial-gradient(120% 115% at 50% 44%, #f2f3fb 0%, rgba(233, 235, 245, 0.98) 65%, rgba(221, 225, 239, 0.95) 100%)",
                  }}
                />
                <div
                  className="boot-bg-halo"
                  style={{
                    position: "absolute",
                    inset: 0,
                    pointerEvents: "none",
                    display: "none",
                    background:
                      "radial-gradient(230px 42px at 50% calc(100% - 52px), rgba(238, 240, 250, 0.9) 0%, rgba(235, 237, 249, 0.62) 50%, rgba(233, 235, 245, 0) 100%)",
                  }}
                />
                <span
                  className="pointer-events-none absolute inset-0 flex items-center justify-center text-[11px] font-extrabold text-[#2f3346]"
                  style={{ letterSpacing: "0.24em", paddingLeft: "0.24em" }}
                >
                  AURORA
                </span>
              </div>

              <div className="min-w-0 flex-1">
                <p className="text-[11px] font-semibold text-ink">{statusText}</p>
                <p className="mt-1 text-[10.5px] leading-relaxed text-ink-3">
                  内置两款插画任选；导入新图不裁切，按窗口比例居中裁边、不拉伸。
                </p>
              </div>
            </div>

            {/* 操作按钮 */}
            <div className="mt-2 flex flex-wrap items-center gap-1.5">
              <Button size="xs" variant="soft" onClick={() => void pickImage()} disabled={busy}>
                <Upload size={11} strokeWidth={2.4} />
                更换背景
              </Button>

              <Button
                size="xs"
                variant="glass"
                onClick={() => void preview()}
                disabled={busy}
                title="按当前开关与透明度全屏预览开场画面（静音，不影响正在播放的音乐）"
              >
                <Play size={11} strokeWidth={2.5} />
                预览开场
              </Button>

              {/* 「恢复默认」只在有自定义图时出现：清掉自定义、回到内置默认背景（与「恢复内置」同交互） */}
              {hasImage && (
                <Button size="xs" variant="ghost" onClick={resetDefault} disabled={busy}>
                  <RotateCcw size={11} strokeWidth={2.4} />
                  恢复默认
                </Button>
              )}
            </div>

            {/* 导入尺寸比例引导说明（2026-12-30 用户要求：开场动画建议 16:9） */}
            <p className="mt-2 flex items-start gap-1 text-[10px] leading-relaxed text-ink-3">
              <Ratio size={11} className="mt-[2px] shrink-0 opacity-75" strokeWidth={2.2} />
              <span>
                <span className="font-semibold text-ink-2">导入建议：</span>
                推荐 <span className="font-semibold text-ink-2">16:9 横图</span>（如 1920×1080）。其他比例也能导，原图不裁切，显示时按窗口居中裁边、不拉伸。
              </span>
            </p>

            {/* 内置背景二选一（带缩略图，点击立即切换） */}
            <div className="mt-2 flex items-center gap-2.5">
              <span className="w-[48px] shrink-0 text-[10.5px] font-medium text-ink-2">内置背景</span>
              <div className="grid min-w-0 flex-1 grid-cols-2 gap-2">
                {Array.from({ length: BUILTIN_BG_COUNT }, (_, i) => i + 1).map((n) => {
                  const selected = activeBuiltin === n;
                  return (
                    <button
                      key={n}
                      type="button"
                      onClick={() => pickBuiltin(n)}
                      disabled={busy}
                      title={`使用内置背景 ${n}`}
                      className={cn(
                        "flex min-w-0 items-center gap-2 rounded-[9px] border px-2 py-1.5 text-left transition-all duration-200",
                        selected
                          ? "border-transparent bg-white shadow-[0_8px_18px_-12px_rgba(30,32,80,0.55)]"
                          : "border-white/50 bg-white/40 hover:bg-white/70"
                      )}
                    >
                      <img
                        src={builtinBootBgSrc(n)}
                        alt=""
                        draggable={false}
                        className="h-8 w-12 shrink-0 rounded-[5px] object-cover object-center"
                      />
                      <div className="min-w-0">
                        <p className={cn("text-[11px] font-semibold", selected ? "text-accent-deep" : "text-ink-2")}>
                          内置 {n}
                        </p>
                        <p className="truncate text-[9.5px] text-ink-3">{n === 1 ? "默认款" : "晴空泡泡"}</p>
                      </div>
                    </button>
                  );
                })}
              </div>
            </div>

            {/* 背景图片透明度滑块（正式保留：用户 2026-12-30 拍板保留，默认 30%） */}
            <div className="mt-2 rounded-[8px] bg-white/50 px-2.5 py-2">
              <div className="flex items-center justify-between gap-2">
                <span className="text-[11px] font-semibold text-ink-2">背景图片透明度</span>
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
                aria-label="背景图片透明度"
              />
              <p className="text-[10px] text-ink-3">
                数值为图片视觉占比（其余透浅紫柔光），0% 即原版底色。
              </p>
            </div>
          </div>
        </div>

        <div className="flex shrink-0 flex-col items-center gap-1 pt-0.5">
          <Switch checked={enabled} onCheckedChange={onToggleEnabled} label="显示背景" />
          <span className="text-[10px] font-medium text-ink-3">显示背景</span>
        </div>
      </div>
    </div>
  );
}
