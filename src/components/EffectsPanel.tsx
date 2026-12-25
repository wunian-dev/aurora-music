import { Download, RotateCcw, Save, SlidersHorizontal, Trash2, Upload, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { open as openDialog, save as saveDialog } from "@tauri-apps/plugin-dialog";
import { api } from "@/lib/api";
import { BAND_LABELS, EFFECTS, STAGE_STATUS, isStageActive } from "@/lib/audio";
import { preampForGains } from "@/lib/eq";
import { usePlayer } from "@/store/player";
import { toast } from "@/store/toast";
import { AnchorPopover } from "./ui/AnchorPopover";
import { ScrollBody } from "./ui/ScrollBody";
import { Button } from "./ui/Button";
import { cn } from "@/lib/utils";

interface Props {
  open: boolean;
  onClose(): void;
  /** 触发按钮；面板从这里「长出来」 */
  anchor: HTMLElement | null;
}

/**
 * 音效与均衡器 —— 锚点浮层形态（从触发按钮「长出来」）。
 * 尺寸与排版沿用原来的模态面板（宽 660、原字号与间距），
 * 只把外壳换成了 AnchorPopover；放不下时由 AnchorPopover 限高 + 正文滚动兜底。
 */
export function EffectsPanel({ open, onClose, anchor }: Props) {
  /** 动态参数下发的 rAF 句柄：拖动滑块时一帧只发一次 IPC */
  const dynRaf = useRef<number>(0);
  const effect = usePlayer((s) => s.effect);
  const activeCustomPreset = usePlayer((s) => s.activeCustomPreset);
  const gains = usePlayer((s) => s.gains);
  const preamp = preampForGains(gains, 48000);
  const preampDb = 20 * Math.log10(preamp);
  const setEffect = usePlayer((s) => s.setEffect);
  const setGains = usePlayer((s) => s.setGains);
  const setStages = usePlayer((s) => s.setStages);
  const customPresets = usePlayer((s) => s.customPresets);
  const saveCustomPreset = usePlayer((s) => s.saveCustomPreset);
  const applyCustomPreset = usePlayer((s) => s.applyCustomPreset);
  const renameCustomPreset = usePlayer((s) => s.renameCustomPreset);
  const removeCustomPreset = usePlayer((s) => s.removeCustomPreset);
  const importCustomPresets = usePlayer((s) => s.importCustomPresets);

  // 动态链的本地强度（0..1）。切换预设 / 套用自定义预设时从 stages 重置。
  const globalStages = usePlayer((s) => s.stages);
  const effectStages = useMemo(() => {
    const raw = (globalStages ?? {}) as Record<string, unknown>;
    return {
      subsonic: Boolean(raw.subsonic),
      dynamic_bass: Number(raw.dynamic_bass ?? 0),
      exciter: Number(raw.exciter ?? 0),
      compress: Number(raw.compress ?? 0),
      width: Number(raw.width ?? 1),
      reverb: Number(raw.reverb ?? 0),
      mono: Boolean(raw.mono),
      balance: Number(raw.balance ?? 0.5),
    };
  }, [globalStages]);

  const [localStages, setLocalStages] = useState(effectStages);
  useEffect(() => {
    setLocalStages(effectStages);
  }, [effectStages]);

  const [presetName, setPresetName] = useState("");
  const [renamingPreset, setRenamingPreset] = useState<string | null>(null);
  const [renameDraft, setRenameDraft] = useState("");

  useEffect(() => {
    return () => {
      if (dynRaf.current) cancelAnimationFrame(dynRaf.current);
    };
  }, []);

  const stageLabels = useMemo(() => {
    return Object.entries(effectStages)
      .filter(([k, v]) => isStageActive(k, v))
      .map(([k]) => STAGE_STATUS[k]?.label ?? k);
  }, [effectStages]);

  /** 导出全部自定义预设为 JSON 文件 */
  const exportPresets = async () => {
    if (customPresets.length === 0) {
      toast.info("还没有自定义预设，先保存一个再导出");
      return;
    }
    try {
      const path = await saveDialog({
        defaultPath: "aurora-eq-presets.json",
        filters: [{ name: "JSON", extensions: ["json"] }],
      });
      if (!path) return;
      await api.writeTextFile(path, JSON.stringify(customPresets, null, 2));
      toast.success(`已导出 ${customPresets.length} 个预设`);
    } catch (e) {
      toast.error(`导出失败：${e}`);
    }
  };

  /** 从 JSON 文件导入预设（同名覆盖） */
  const importPresets = async () => {
    try {
      const picked = await openDialog({
        multiple: false,
        directory: false,
        title: "选择 EQ 预设文件（.json）",
        filters: [{ name: "JSON", extensions: ["json"] }],
      });
      if (typeof picked !== "string") return;
      const text = await api.readTextFile(picked);
      const parsed = JSON.parse(text) as unknown;
      importCustomPresets(Array.isArray(parsed) ? parsed : []);
    } catch (e) {
      toast.error(`导入失败：${e}`);
    }
  };

  // 音效浮层打开时同样通知队列面板：暂停歌曲悬停详情
  useEffect(() => {
    if (open) {
      document.documentElement.dataset.overlayOpen = "1";
      document.dispatchEvent(new Event("overlay-open"));
    } else {
      delete document.documentElement.dataset.overlayOpen;
    }
    return () => {
      delete document.documentElement.dataset.overlayOpen;
    };
  }, [open]);

  const curve = useMemo(() => {
    const pts: string[] = [];
    const w = 100;
    const h = 34;
    const n = gains.length;
    for (let i = 0; i < n; i++) {
      const x = (i / (n - 1)) * w;
      const y = h / 2 - (gains[i] / 12) * (h / 2);
      pts.push(`${x.toFixed(2)},${y.toFixed(2)}`);
    }
    return pts.join(" ");
  }, [gains]);

  return (
    <AnchorPopover open={open} onClose={onClose} anchor={anchor} width={660} label="音效与均衡器">
      <div className="flex shrink-0 items-start justify-between gap-6 px-6 pt-5">
        <div className="min-w-0">
          <h2 className="flex items-center gap-2 text-[17px] font-semibold tracking-tight text-ink">
            <SlidersHorizontal size={16} strokeWidth={2.2} className="text-accent-deep" />
            音效与均衡器
          </h2>
          <p className="mt-1 text-[12.5px] leading-relaxed text-ink-2">
            6 段参数均衡（60/150/400/1k/2.4k/15k）+ 级联峰值预衰减，全部在 Rust 侧实时生效。
          </p>
        </div>
        <button onClick={onClose} className="icon-btn h-8 w-8 shrink-0" aria-label="关闭">
          <X size={15} strokeWidth={2.2} />
        </button>
      </div>

      <ScrollBody className="px-6 pb-5 pt-4">
        <div className="grid grid-cols-2 gap-2 sm:grid-cols-3">
          {EFFECTS.map((p) => (
            <button
              key={p.key}
              onClick={() => setEffect(p.key)}
              className={cn(
                "rounded-inner border px-3 py-2.5 text-left transition-all duration-200 ease-soft",
                !activeCustomPreset && effect === p.key
                  ? "border-transparent bg-[linear-gradient(180deg,#2b2d3a,#191a22)] text-white shadow-[0_14px_26px_-16px_rgba(20,21,28,0.8)]"
                  : "border-white/60 bg-white/45 text-ink hover:bg-white/70"
              )}
            >
              <p className="text-[12.5px] font-semibold">{p.name}</p>
              <p
                className={cn(
                  "mt-0.5 line-clamp-2 text-[10.5px] leading-snug",
                  !activeCustomPreset && effect === p.key ? "text-white/60" : "text-ink-3"
                )}
              >
                {p.desc}
              </p>
            </button>
          ))}
        </div>

        <div className="mt-3 rounded-inner border border-white/60 bg-white/45 px-4 py-3">
          <div className="flex items-center justify-between gap-2">
            <p className="shrink-0 text-[11.5px] font-semibold text-ink-2">频响曲线</p>
            <span className="truncate text-[10.5px] font-medium text-ink-3">
              {stageLabels.length ? stageLabels.join(" · ") : "直通，无额外处理"}
            </span>
            {(preamp < 0.995 || preamp > 1.005) && (
              <span
                className="shrink-0 rounded-[6px] bg-white/60 px-1.5 py-0.5 text-[9.5px] font-semibold tabular-nums text-ink-2"
                title="EQ 按平均响度自动平衡：轻度收束强提升频段防止音量漂移，偶发尖峰由末端软限幅兜底"
              >
                {preamp < 1
                  ? `响度平衡 ${preampDb.toFixed(1)} dB`
                  : `响度补偿 +${preampDb.toFixed(1)} dB`}
              </span>
            )}
          </div>
          <svg
            viewBox="0 0 100 34"
            preserveAspectRatio="none"
            className="mt-1 h-[46px] w-full overflow-visible"
          >
            <line x1="0" y1="17" x2="100" y2="17" stroke="rgba(120,126,180,0.22)" strokeWidth="0.4" />
            {gains.some((g) => g !== 0) ? (
              <polyline
                points={curve}
                fill="none"
                stroke="var(--accent)"
                strokeWidth="0.9"
                strokeLinejoin="round"
                strokeLinecap="round"
              />
            ) : (
              <line x1="0" y1="17" x2="100" y2="17" stroke="var(--accent)" strokeWidth="0.9" />
            )}
          </svg>
        </div>

        <div className="mt-3 flex items-end justify-between gap-1 rounded-inner border border-white/60 bg-white/45 px-4 pb-2 pt-3">
          {gains.map((g, i) => (
            <div key={BAND_LABELS[i]} className="flex flex-1 flex-col items-center gap-1">
              <span className="text-[9.5px] font-semibold tabular-nums text-ink-3">
                {g > 0 ? `+${g.toFixed(0)}` : g.toFixed(0)}
              </span>
              <div className="flex h-[108px] w-[34px] items-center justify-center">
                <input
                  type="range"
                  min={-12}
                  max={12}
                  step={1}
                  value={g}
                  onChange={(e) => {
                    const next = gains.slice();
                    next[i] = Number(e.target.value);
                    setGains(next);
                  }}
                  className="slider"
                  style={{ width: 108, transform: "rotate(-90deg)" }}
                  aria-label={`${BAND_LABELS[i]} Hz 增益`}
                />
              </div>
              <span className="text-[9.5px] font-medium text-ink-3">{BAND_LABELS[i]}</span>
            </div>
          ))}
        </div>

        <div className="mt-3 rounded-inner border border-white/60 bg-white/45 px-4 py-3">
          <p className="text-[11.5px] font-semibold text-ink-2">动态处理链</p>
          <div className="mt-2 flex items-center gap-2 text-[10.5px] text-ink-2">
            {(
              [
                ["subsonic", "次声滤波"],
                ["mono", "单声道"],
              ] as const
            ).map(([key, label]) => (
              <button
                key={key}
                type="button"
                className={`rounded-full border px-2.5 py-1 font-medium transition ${localStages[key] ? "border-accent/40 bg-accent/12 text-ink" : "border-white/60 bg-white/45 text-ink-3"}`}
                onClick={() => {
                  const nextStages = { ...localStages, [key]: !localStages[key] };
                  setLocalStages(nextStages);
                  setStages(nextStages);
                }}
              >
                {label}
              </button>
            ))}
          </div>
          <div className="mt-2.5 space-y-2">
            {(
              [
                ["dynamic_bass", "动态低频", "只在底鼓/贝斯出现时提升低频"],
                ["exciter", "谐波激励", "3kHz 以上软饱和，细节更亮"],
                ["compress", "动态压缩", "软拐点，响的地方收一点"],
                ["reverb", "混响", "Schroeder 四梳状 + 两全通"],
              ] as [keyof typeof localStages, string, string][]
            ).map(([key, label, hint]) => {
              const v = Number((localStages as unknown as Record<string, number>)[key]) || 0;
              return (
                <div key={key} className="flex items-center gap-2.5">
                  <div className="w-[68px] shrink-0">
                    <p className="text-[10.5px] font-semibold text-ink-2">{label}</p>
                  </div>
                  <input
                    type="range"
                    min={0}
                    max={100}
                    value={Math.round(v * 100)}
                    onChange={(e) => {
                      const next = Number(e.target.value) / 100;
                      const nextStages = { ...localStages, [key]: next };
                      const cur = { ...(nextStages as unknown as Record<string, unknown>) };
                      // 拖动时每秒几十个事件，用 rAF 合并：一帧只发一次 IPC
                      setLocalStages(nextStages);
                      if (dynRaf.current) cancelAnimationFrame(dynRaf.current);
                      dynRaf.current = requestAnimationFrame(() => {
                        dynRaf.current = 0;
                        // setStages 先本地更新再下发，并把值写进 settings.effectStages
                        // （此前只发 native、不落盘，重开软件滑块会回到预设值）
                        setStages(cur);
                      });
                    }}
                    className="h-[3px] flex-1 cursor-pointer appearance-none rounded-full bg-[rgba(120,126,180,0.25)] accent-[var(--accent)]"
                    aria-label={label}
                    title={hint}
                  />
                  <span className="w-[30px] shrink-0 text-right text-[9.5px] tabular-nums text-ink-3">
                    {Math.round(v * 100)}
                  </span>
                </div>
              );
            })}
            {(
              [
                ["width", "声场宽度", "100 = 原样，>100 加宽，<100 收窄"],
                ["balance", "左右平衡", "50 = 居中，0 = 全左，100 = 全右"],
              ] as const
            ).map(([key, label, hint]) => {
              const raw = Number(localStages[key] ?? (key === "width" ? 1 : 0.5));
              const shown = Math.round(raw * 100);
              return (
                <div key={key} className="flex items-center gap-2.5">
                  <div className="w-[68px] shrink-0">
                    <p className="text-[10.5px] font-semibold text-ink-2">{label}</p>
                  </div>
                  <input
                    type="range"
                    min={0}
                    max={key === "width" ? 200 : 100}
                    value={shown}
                    onChange={(e) => {
                      const v = Number(e.target.value) / 100;
                      const nextStages = { ...localStages, [key]: v };
                      setLocalStages(nextStages);
                      if (dynRaf.current) cancelAnimationFrame(dynRaf.current);
                      dynRaf.current = requestAnimationFrame(() => {
                        dynRaf.current = 0;
                        setStages(nextStages);
                      });
                    }}
                    className="h-[3px] flex-1 cursor-pointer appearance-none rounded-full bg-[rgba(120,126,180,0.25)] accent-[var(--accent)]"
                    aria-label={label}
                    title={hint}
                  />
                  <span className="w-[30px] shrink-0 text-right text-[9.5px] tabular-nums text-ink-3">
                    {shown}
                  </span>
                </div>
              );
            })}
          </div>
        </div>

        {/* 我的预设：保存当前 6 段增益 + 动态链，支持套用 / 重命名 / 删除 / 导出导入 */}
        <div className="mt-3 rounded-inner border border-white/60 bg-white/45 px-4 py-3">
          <div className="flex items-center justify-between gap-2">
            <p className="text-[11.5px] font-semibold text-ink-2">我的预设</p>
            <div className="flex items-center gap-1.5">
              <button
                className="rounded-[7px] px-2 py-1 text-[10.5px] font-medium text-ink-2 transition-colors hover:bg-white/70"
                onClick={() => void exportPresets()}
                title="把全部自定义预设导出为 JSON 文件"
              >
                <Upload size={11} strokeWidth={2.2} className="mr-0.5 inline" />
                导出
              </button>
              <button
                className="rounded-[7px] px-2 py-1 text-[10.5px] font-medium text-ink-2 transition-colors hover:bg-white/70"
                onClick={() => void importPresets()}
                title="从 JSON 文件导入自定义预设（同名覆盖）"
              >
                <Download size={11} strokeWidth={2.2} className="mr-0.5 inline" />
                导入
              </button>
            </div>
          </div>

          {customPresets.length > 0 && (
            <div className="mt-2 flex flex-wrap gap-1.5">
              {customPresets.map((p) =>
                renamingPreset === p.name ? (
                  <span key={p.name} className="flex items-center gap-1">
                    <input
                      autoFocus
                      value={renameDraft}
                      onChange={(e) => setRenameDraft(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") {
                          renameCustomPreset(p.name, renameDraft);
                          setRenamingPreset(null);
                        } else if (e.key === "Escape") {
                          setRenamingPreset(null);
                        }
                      }}
                      className="w-24 rounded-[7px] border border-[var(--line)] bg-white/80 px-2 py-1 text-[11px] font-medium text-ink outline-none focus:border-accent"
                    />
                    <button
                      className="rounded-[7px] bg-accent px-2 py-1 text-[10.5px] font-semibold text-white"
                      onClick={() => {
                        renameCustomPreset(p.name, renameDraft);
                        setRenamingPreset(null);
                      }}
                    >
                      确定
                    </button>
                  </span>
                ) : (
                  <span
                    key={p.name}
                    className={cn(
                      "group flex items-center gap-1 rounded-full border py-1 pl-2.5 pr-1 text-[11px] font-medium transition-colors",
                      activeCustomPreset === p.name
                        ? "border-transparent bg-[#222330] text-white"
                        : "border-white/70 bg-white/60 text-ink hover:bg-white/85"
                    )}
                  >
                    <button
                      className="max-w-[120px] truncate"
                      onClick={() => applyCustomPreset(p.name)}
                      title={`套用「${p.name}」`}
                    >
                      {p.name}
                    </button>
                    <button
                      className="rounded-full p-0.5 text-ink-3 opacity-0 transition-opacity hover:text-ink group-hover:opacity-100"
                      onClick={() => {
                        setRenamingPreset(p.name);
                        setRenameDraft(p.name);
                      }}
                      title="重命名"
                    >
                      ✎
                    </button>
                    <button
                      className="rounded-full p-0.5 text-ink-3 opacity-0 transition-opacity hover:text-[#B71F35] group-hover:opacity-100"
                      onClick={() => removeCustomPreset(p.name)}
                      title="删除这个预设"
                    >
                      <Trash2 size={10} strokeWidth={2.2} />
                    </button>
                  </span>
                )
              )}
            </div>
          )}

          {customPresets.length === 0 && (
            <p className="mt-1.5 text-[10.5px] leading-relaxed text-ink-3">
              调好 6 段滑块后，在下面起个名字保存；换歌或重启后可以一键套回来。
            </p>
          )}

          <div className="mt-2.5 flex items-center gap-2">
            <input
              value={presetName}
              onChange={(e) => setPresetName(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && presetName.trim()) {
                  saveCustomPreset(presetName);
                  setPresetName("");
                }
              }}
              placeholder="给当前音效起个名字，例如：夜间耳机"
              className="min-w-0 flex-1 rounded-[8px] border border-white/70 bg-white/70 px-2.5 py-1.5 text-[11.5px] font-medium text-ink outline-none placeholder:text-ink-3 focus:border-accent"
            />
            <Button
              variant="glass"
              size="sm"
              disabled={!presetName.trim()}
              onClick={() => {
                saveCustomPreset(presetName);
                setPresetName("");
              }}
            >
              <Save size={12} strokeWidth={2.2} /> 保存当前
            </Button>
          </div>
        </div>
      </ScrollBody>

      <div className="flex shrink-0 items-center justify-end gap-3 border-t border-[var(--line)] px-6 py-4">
        <Button
          variant="glass"
          size="sm"
          title="恢复标准（EQ 旁路并清空所有动态处理参数）"
          onClick={() => setEffect("standard")}
        >
          <RotateCcw size={12} strokeWidth={2.2} /> 归零
        </Button>
      </div>
    </AnchorPopover>
  );
}
