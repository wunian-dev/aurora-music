import { listen } from "@tauri-apps/api/event";
import {
  Check,
  ChevronDown,
  ChevronRight,
  CircleSlash,
  Disc3,
  FileMusic,
  Loader2,
  RefreshCw,
  Sparkles,
  Tags,
  TriangleAlert,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { api } from "@/lib/api";
import { invalidateLocalCover } from "@/lib/cover";
import { useApp } from "@/store/app";
import type {
  EnrichApplyItem,
  EnrichCandidate,
  EnrichConfidence,
  EnrichMatch,
  EnrichScanItem,
  EnrichWant,
} from "@/lib/types";
import { toast } from "@/store/toast";
import { Button } from "./ui/Button";
import { Dialog } from "./ui/Dialog";
import { Switch } from "./ui/Switch";
import { cn } from "@/lib/utils";

interface Props {
  open: boolean;
  onClose(): void;
  /** 指定要补的歌曲 id；空 = 整库 */
  ids: string[];
  /** 打开时默认勾选的项（体检页「一键补全」会直接带过来） */
  want?: EnrichWant;
}

type Phase = "scan" | "match" | "apply" | "done";

const CONFIDENCE_LABEL: Record<EnrichConfidence, string> = {
  high: "高",
  mid: "中",
  low: "低",
  none: "未命中",
};

/**
 * 歌词 / 封面抓取器。
 *
 * 三步：扫描缺项 → 联网匹配（预演）→ 勾选后写回。
 * 中间那一步是「预演」，不写任何东西；用户看到平台返回的歌名/歌手/时长差
 * 之后再决定，避免自动往里塞错歌词。
 */
export function EnrichDialog({ open, onClose, ids, want: initialWant }: Props) {
  const [want, setWant] = useState<EnrichWant>(initialWant ?? { lyric: true, cover: true });
  const [overwrite, setOverwrite] = useState(false);
  const [phase, setPhase] = useState<Phase>("scan");
  const [scanning, setScanning] = useState(false);
  const [scan, setScan] = useState<{ items: EnrichScanItem[]; clean: number; total: number } | null>(
    null
  );
  /** 已经跑过一轮匹配（用来区分「匹配中」和「还没开始匹配」） */
  const [matched, setMatched] = useState(false);
  const [matches, setMatches] = useState<EnrichMatch[]>([]);
  /** 勾选要写的曲目 id 集合 */
  const [chosen, setChosen] = useState<Set<string>>(new Set());
  /** 每条曲目当前选中的候选（key = song id，value = 候选的下标；缺省 = 0 最高分） */
  const [pickedCandidate, setPickedCandidate] = useState<Record<string, number>>({});
  /** 展开查看候选列表的曲目 id */
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [progress, setProgress] = useState<{ done: number; total: number; title: string }>({
    done: 0,
    total: 0,
    title: "",
  });
  const [result, setResult] = useState<{ ok: number; failed: number } | null>(null);
  const [writing, setWriting] = useState(false);
  // 「正在匹配」和「正在写入」才算忙；apply 阶段平时是可以点按钮的
  const busy = scanning || (phase === "match" && !matched) || writing;
  const unlisten = useRef<(() => void) | null>(null);
  const genRef = useRef(0);
  const cancelAndClose = () => {
    genRef.current += 1;
    onClose();
  };

  // 每次打开都从「扫描」重新来，避免上一次的残留结果骗人
  useEffect(() => {
    genRef.current += 1;
    if (!open) return;
    setPhase("scan");
    setScan(null);
    setMatches([]);
    setMatched(false);
    setChosen(new Set());
    setPickedCandidate({});
    setExpanded(new Set());
    setResult(null);
    setProgress({ done: 0, total: 0, title: "" });
    if (initialWant) setWant(initialWant);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  // 进度事件
  useEffect(() => {
    if (!open) return;
    let disposed = false;
    void listen<{ phase: string; done: number; total: number; title: string }>(
      "enrich:progress",
      (ev) => {
        if (disposed) return;
        setProgress({ done: ev.payload.done, total: ev.payload.total, title: ev.payload.title });
      }
    ).then((fn) => {
      if (disposed) fn();
      else unlisten.current = fn;
    });
    return () => {
      disposed = true;
      unlisten.current?.();
      unlisten.current = null;
    };
  }, [open]);

  const doScan = async () => {
    const gen = ++genRef.current;
    setScanning(true);
    setResult(null);
    try {
      const res = await api.enrichScan({ ids, want, overwrite });
      if (gen !== genRef.current) return;
      setScan(res);
      if (res.items.length === 0) {
        toast.info(
          res.total === 0
            ? "没有可处理的曲目"
            : `这 ${res.total} 首都已齐全，不需要补全`
        );
        setPhase("done");
      } else {
        setPhase("match");
        // 扫描完立刻匹配：用户点「扫描缺项」本意就是要结果，多一次点击没意义
        void doMatch(res.items.map((i) => i.id), gen);
      }
    } catch (e) {
      if (gen === genRef.current) toast.error(`扫描失败：${e}`);
    } finally {
      if (gen === genRef.current) setScanning(false);
    }
  };

  const doMatch = async (overrideIds?: string[], inheritGen?: number) => {
    const gen = inheritGen ?? genRef.current;
    const idsToMatch = overrideIds ?? scan?.items.map((i) => i.id) ?? [];
    if (idsToMatch.length === 0) return;
    setPhase("match");
    setMatched(false);
    setProgress({ done: 0, total: idsToMatch.length, title: "" });
    setPickedCandidate({});
    setExpanded(new Set());
    try {
      const res = await api.enrichRun(idsToMatch, want, overwrite, []);
      if (gen !== genRef.current) return;
      setMatched(true);
      setMatches(res.matches);
      // 默认只勾高置信度且确实有东西可写的
      setChosen(
        new Set(
          res.matches
            .filter((m) => m.confidence === "high" && (m.willWriteLyric || m.willWriteCover || want.tag))
            .map((m) => m.id)
        )
      );
      setPhase("apply");
    } catch (e) {
      if (gen !== genRef.current) return;
      toast.error(`匹配失败：${e}`);
      setPhase("scan");
    }
  };

  /** 取某条曲目当前选中的候选（缺省 = 最高分那条，即 candidates[0]） */
  const candidateOf = (m: EnrichMatch) => {
    const idx = pickedCandidate[m.id] ?? 0;
    return m.candidates[idx] ?? null;
  };

  /** 候选上是否可写词 / 图（按 want + 候选自身能力算） */
  const candidateWillWrite = (_m: EnrichMatch, c: EnrichCandidate | null) => {
    if (!c) return { lyric: false, cover: false };
    return {
      lyric: want.lyric && c.hasLyric,
      cover: want.cover && c.hasCover,
    };
  };

  const doApply = async () => {
    const gen = ++genRef.current;
    const picks = matches.filter((m) => chosen.has(m.id));
    if (picks.length === 0) {
      toast.info("还没有勾选任何一项");
      return;
    }
    const payload: EnrichApplyItem[] = picks.map((m) => {
      const c = candidateOf(m);
      const w = candidateWillWrite(m, c);
      return {
        id: m.id,
        sourceId: c?.sourceId ?? m.sourceId,
        trackId: c?.trackId ?? m.trackId,
        wantLyric: w.lyric,
        wantCover: w.cover,
        wantTag: Boolean(want.tag),
      };
    });
    setWriting(true);
    setProgress({ done: 0, total: payload.length, title: "" });
    try {
      const res = await api.enrichRun(
        scan?.items.map((i) => i.id) ?? [],
        want,
        overwrite,
        payload
      );
      // 写入了封面/标签：失效本地封面缓存并立即刷新曲库快照（即使弹窗已关也刷新数据层）
      const idSet = new Set(payload.map((p) => p.id));
      for (const s of useApp.getState().songs) {
        if (idSet.has(s.id) && s.filepath) invalidateLocalCover(s.filepath);
      }
      void api.snapshot().then((snap) => useApp.getState().applySnapshot(snap)).catch(() => {});
      if (gen !== genRef.current) return;
      setResult({ ok: res.applied.ok, failed: res.applied.failed });
      setPhase("done");
      if (res.applied.ok > 0) toast.success(`已补全 ${res.applied.ok} 首`);
      if (res.applied.failed > 0) toast.error(`${res.applied.failed} 首写入失败`);
    } catch (e) {
      if (gen === genRef.current) toast.error(`写入失败：${e}`);
    } finally {
      if (gen === genRef.current) setWriting(false);
    }
  };

  const toggle = (id: string) => {
    setChosen((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  /** 用户点选了某个候选：记住下标；同时自动勾选该曲目（用户显然想写它） */
  const pickCandidate = (m: EnrichMatch, idx: number) => {
    setPickedCandidate((prev) => ({ ...prev, [m.id]: idx }));
    setChosen((prev) => {
      const next = new Set(prev);
      next.add(m.id);
      return next;
    });
  };

  const toggleExpand = (id: string) => {
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const writeCount = useMemo(
    () =>
      matches.filter((m) => {
        if (!chosen.has(m.id)) return false;
        const c = candidateOf(m);
        const w = candidateWillWrite(m, c);
        return w.lyric || w.cover || Boolean(want.tag);
      }).length,
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [matches, chosen, pickedCandidate, want]
  );

  const pct = progress.total > 0 ? (progress.done / progress.total) * 100 : 0;

  /** 可勾选（能写入）的曲目 id 集合 */
  const selectableIds = useMemo(
    () =>
      matches
        .filter((m) => {
          const c = candidateOf(m);
          if (!c) return false;
          const w = candidateWillWrite(m, c);
          if (!(w.lyric || w.cover || want.tag)) return false;
          return c.confidence !== "none";
        })
        .map((m) => m.id),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [matches, pickedCandidate, want]
  );
  const allSelected = selectableIds.length > 0 && selectableIds.every((id) => chosen.has(id));
  const someSelected = selectableIds.some((id) => chosen.has(id));
  const toggleAll = () => {
    setChosen((prev) => {
      const next = new Set(prev);
      if (allSelected) {
        for (const id of selectableIds) next.delete(id);
      } else {
        for (const id of selectableIds) next.add(id);
      }
      return next;
    });
  };

  return (
    <Dialog
      open={open}
      onClose={() => {
        if (busy) return;
        onClose();
      }}
      title="补全歌词与封面"
      description="从网易云 / 酷狗 / QQ 音乐找匹配的歌词与封面，按你自己的确认写回文件。"
      width={880}
      height="min(700px, calc(100dvh - 3rem))"
      bodyClassName="flex flex-col"
      footer={
        <>
          <span className="mr-auto text-[11px] text-ink-3">
            {phase === "scan" && scan
              ? `${scan.total} 首里 ${scan.items.length} 首需要处理`
              : phase === "apply"
                ? `已选中 ${writeCount} 项待写`
                : phase === "done" && result
                  ? `成功 ${result.ok} · 失败 ${result.failed}`
                  : ""}
          </span>
          {phase === "scan" && (
            <>
              <Button variant="ghost" size="sm" onClick={cancelAndClose} title={busy ? "停止等待并关闭窗口（已在后台执行的写入会完成，迟到结果不再写入界面）" : undefined}>
                取消
              </Button>
              <Button
                variant="accent"
                size="sm"
                disabled={busy || (!want.lyric && !want.cover)}
                onClick={() => void doScan()}
              >
                {scanning ? <Loader2 size={13} className="animate-spin" /> : <Sparkles size={13} />}
                扫描缺项
              </Button>
            </>
          )}
          {phase === "match" && !matched && (
            <>
              <Button variant="ghost" size="sm" onClick={cancelAndClose} title="停止等待并关闭窗口，迟到结果不再写入界面">
                取消
              </Button>
              <Button variant="accent" size="sm" disabled>
                <Loader2 size={13} className="animate-spin" /> 正在匹配
              </Button>
            </>
          )}
          {phase === "apply" && (
            <>
              <Button variant="ghost" size="sm" disabled={busy} onClick={() => void doMatch()}>
                <RefreshCw size={12} /> 重新匹配
              </Button>
              <Button
                variant="accent"
                size="sm"
                disabled={busy || writeCount === 0}
                onClick={() => void doApply()}
              >
                {busy ? <Loader2 size={13} className="animate-spin" /> : <Check size={13} />}
                {busy ? "正在写入…" : `写入选中的 ${writeCount} 项`}
              </Button>
            </>
          )}
          {phase === "done" && (
            <Button variant="accent" size="sm" onClick={onClose}>
              完成
            </Button>
          )}
        </>
      }
    >
      {/* 选项区 */}
      <div className="mb-3 flex shrink-0 flex-wrap items-center gap-4 rounded-inner border border-white/60 bg-white/40 px-3 py-2.5">
        {/* 左侧全选：勾选/取消所有「可写入」的曲目 */}
        <label
          className={cn(
            "flex items-center gap-2 text-[12px] font-medium text-ink-2",
            selectableIds.length === 0 && "pointer-events-none opacity-50"
          )}
          title="勾选全部可写入的曲目"
        >
          <input
            type="checkbox"
            checked={allSelected}
            ref={(el) => {
              if (el) el.indeterminate = !allSelected && someSelected;
            }}
            onChange={toggleAll}
            disabled={selectableIds.length === 0}
            className="accent-[var(--accent)]"
          />
          全选
        </label>
        <span className="h-4 w-px shrink-0 bg-[var(--line)]" aria-hidden />
        <label className="flex items-center gap-2 text-[12px] font-medium text-ink-2">
          <input
            type="checkbox"
            checked={want.lyric}
            onChange={(e) => setWant((w) => ({ ...w, lyric: e.target.checked }))}
            className="accent-[var(--accent)]"
          />
          <FileMusic size={13} /> 歌词
        </label>
        <label className="flex items-center gap-2 text-[12px] font-medium text-ink-2">
          <input
            type="checkbox"
            checked={want.cover}
            onChange={(e) => setWant((w) => ({ ...w, cover: e.target.checked }))}
            className="accent-[var(--accent)]"
          />
          <Disc3 size={13} /> 封面
        </label>
        <label
          className="flex items-center gap-2 text-[12px] font-medium text-ink-2"
          title="补写缺失的歌手 / 专辑标签（已有的不动）"
        >
          <input
            type="checkbox"
            checked={Boolean(want.tag)}
            onChange={(e) => setWant((w) => ({ ...w, tag: e.target.checked }))}
            className="accent-[var(--accent)]"
          />
          <Tags size={13} /> 标签
        </label>
        <div className="ml-auto flex items-center gap-2">
          <span className="text-[11.5px] font-medium text-ink-3">覆盖已有内容</span>
          <Switch checked={overwrite} onCheckedChange={setOverwrite} />
        </div>
      </div>

      {/* 进度条（跑起来才有） */}
      {busy && phase !== "scan" && (
        <div className="mb-2 shrink-0">
          <div className="h-1 w-full overflow-hidden rounded-full bg-white/70">
            <div
              className="h-full rounded-full bg-[var(--accent)] transition-[width] duration-200"
              style={{ width: `${pct}%` }}
            />
          </div>
          <p className="mt-1 truncate text-[10.5px] text-ink-3">
            {progress.done} / {progress.total}
            {progress.title ? ` · ${progress.title}` : ""}
          </p>
        </div>
      )}

      <div className="min-h-0 flex-1 overflow-y-auto pr-1">
        {/* 阶段一：还没扫描 */}
        {phase === "scan" && !scan && (
          <div className="flex h-full flex-col items-center justify-center gap-2 text-center">
            <Sparkles size={24} className="text-ink-3/60" strokeWidth={1.6} />
            <p className="text-[12.5px] font-medium text-ink-2">
              {ids.length > 0 ? `已选 ${ids.length} 首` : "整个音乐库"}
            </p>
            <p className="max-w-[380px] text-[11px] leading-relaxed text-ink-3">
              先扫描哪些歌缺歌词或封面，再联网匹配。匹配结果只是预览，勾选之后才会写回文件。
            </p>
          </div>
        )}

        {/* 阶段二：匹配结果表 */}
        {(phase === "apply" || (phase === "match" && matches.length > 0)) && matches.length > 0 && (
          <div className="flex flex-col gap-1">
            <div className="flex items-center gap-2 px-1 pb-1 text-[10px] font-semibold text-ink-3">
              <span className="w-4" />
              <span className="min-w-0 flex-1">本地曲目</span>
              <span className="w-[210px] shrink-0">平台匹配（点「展开候选」可换源）</span>
              <span className="w-[52px] shrink-0 text-right">时长差</span>
              <span className="w-[54px] shrink-0 text-center">置信度</span>
              <span className="w-[62px] shrink-0 text-center">写入</span>
            </div>
            {matches.map((m) => {
              const picked = chosen.has(m.id);
              const cand = candidateOf(m);
              const w = candidateWillWrite(m, cand);
              const selectable = Boolean(cand) && cand!.confidence !== "none" && (w.lyric || w.cover || Boolean(want.tag));
              const isExpanded = expanded.has(m.id);
              const chosenIdx = pickedCandidate[m.id] ?? 0;
              return (
                <div key={m.id} className="flex flex-col">
                  <MatchRow
                    m={m}
                    cand={cand}
                    picked={picked}
                    selectable={selectable}
                    willLyric={w.lyric}
                    willCover={w.cover}
                    expanded={isExpanded}
                    candidateCount={m.candidates?.length ?? 0}
                    onToggle={() => selectable && toggle(m.id)}
                    onToggleExpand={() => toggleExpand(m.id)}
                  />
                  {isExpanded && (
                    <div className="mb-1 ml-5 flex flex-col gap-1 rounded-[10px] border border-white/70 bg-white/60 p-1.5">
                      {(m.candidates ?? []).map((c, i) => (
                        <CandidateCard
                          key={`${c.sourceId}-${c.trackId}`}
                          c={c}
                          selected={i === chosenIdx}
                          onSelect={() => pickCandidate(m, i)}
                        />
                      ))}
                      {(m.candidates ?? []).length === 0 && (
                        <p className="px-2 py-1 text-[10.5px] text-ink-3">没有其他候选</p>
                      )}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}

        {/* 阶段四：结果 */}
        {phase === "done" && result && (
          <div className="flex h-full flex-col items-center justify-center gap-2 text-center">
            {result.ok > 0 ? (
              <Check size={24} className="text-[#1F8A5B]" strokeWidth={2} />
            ) : (
              <CircleSlash size={24} className="text-ink-3" strokeWidth={1.8} />
            )}
            <p className="text-[13px] font-semibold text-ink">
              成功 {result.ok} 首{result.failed > 0 ? `，失败 ${result.failed} 首` : ""}
            </p>
            <p className="max-w-[400px] text-[11px] leading-relaxed text-ink-3">
              歌词写在音频同目录的同名 .lrc 文件里，封面直接内嵌进音频文件，只替换封面那一张图。
            </p>
          </div>
        )}

        {phase === "done" && !result && scan && (
          <div className="flex h-full flex-col items-center justify-center gap-2 text-center">
            <Check size={24} className="text-[#1F8A5B]" strokeWidth={2} />
            <p className="text-[13px] font-semibold text-ink">所有曲目都已齐全</p>
            <p className="text-[11px] text-ink-3">没有需要补的歌词或封面。</p>
          </div>
        )}
      </div>
    </Dialog>
  );
}

function MatchRow({
  m,
  cand,
  picked,
  selectable,
  willLyric,
  willCover,
  expanded,
  candidateCount,
  onToggle,
  onToggleExpand,
}: {
  m: EnrichMatch;
  cand: EnrichCandidate | null;
  picked: boolean;
  selectable: boolean;
  willLyric: boolean;
  willCover: boolean;
  expanded: boolean;
  candidateCount: number;
  onToggle(): void;
  onToggleExpand(): void;
}) {
  const dt = cand ? Math.round(cand.durationDeltaMs / 1000) : 0;
  const conf = cand?.confidence ?? "none";
  return (
    <div
      className={cn(
        "flex items-center gap-2 rounded-[10px] px-1.5 py-1.5 transition-colors",
        picked ? "bg-white/70" : "hover:bg-white/40",
        !selectable && "opacity-60"
      )}
    >
      <input
        type="checkbox"
        checked={picked}
        disabled={!selectable}
        onChange={onToggle}
        className="h-3.5 w-3.5 shrink-0 accent-[var(--accent)]"
      />
      <div className="min-w-0 flex-1">
        <p className="truncate text-[12px] font-semibold text-ink">{m.title}</p>
        <p className="truncate text-[10px] text-ink-3">{m.artist || "未知歌手"}</p>
      </div>
      <div className="w-[210px] shrink-0">
        {!cand || conf === "none" ? (
          <p className="flex items-center gap-1 text-[10.5px] text-ink-3">
            <TriangleAlert size={10} /> {m.note || "没有匹配"}
          </p>
        ) : (
          <>
            <p className="truncate text-[11.5px] font-medium text-ink-2" title={`${cand.foundTitle} - ${cand.foundArtist}`}>
              {cand.foundTitle}
            </p>
            <p className="truncate text-[10px] text-ink-3">
              {cand.foundArtist} · {cand.source}
            </p>
          </>
        )}
      </div>
      <span className="w-[52px] shrink-0 text-right text-[10.5px] tabular-nums text-ink-3">
        {conf === "none" ? "—" : dt === 0 ? "一致" : `±${dt}s`}
      </span>
      <span className="flex w-[54px] shrink-0 justify-center">
        <span
          className={cn(
            "rounded-full px-1.5 py-[1px] text-[10px] font-semibold",
            conf === "high"
              ? "bg-[rgba(31,138,91,0.14)] text-[#1F8A5B]"
              : conf === "mid"
                ? "bg-[rgba(214,158,46,0.16)] text-[#8a6412]"
                : "bg-white/70 text-ink-3"
          )}
        >
          {CONFIDENCE_LABEL[conf]}
        </span>
      </span>
      <span className="flex w-[62px] shrink-0 justify-center gap-1 text-[10px] font-semibold">
        <span className={willLyric ? "text-accent-deep" : "text-ink-3/50"}>词</span>
        <span className={willCover ? "text-accent-deep" : "text-ink-3/50"}>图</span>
      </span>
      <button
        type="button"
        onClick={onToggleExpand}
        className="flex shrink-0 items-center gap-0.5 rounded-[6px] px-1 py-0.5 text-[10px] font-medium text-ink-3 transition-colors hover:bg-white/60 hover:text-ink"
        title={expanded ? "收起候选" : `展开查看 ${candidateCount} 个候选（可换源）`}
        disabled={candidateCount === 0}
      >
        {expanded ? <ChevronDown size={11} strokeWidth={2.2} /> : <ChevronRight size={11} strokeWidth={2.2} />}
        {candidateCount > 1 ? candidateCount : "内容"}
      </button>
    </div>
  );
}

/** 候选卡片：显示平台内容（歌名/歌手/来源/时长差/歌词预览/封面缩略图），点击选中 */
function CandidateCard({
  c,
  selected,
  onSelect,
}: {
  c: EnrichCandidate;
  selected: boolean;
  onSelect(): void;
}) {
  const dt = Math.round(c.durationDeltaMs / 1000);
  const [imgErr, setImgErr] = useState(false);
  useEffect(() => setImgErr(false), [c.coverUrl]);
  return (
    <button
      type="button"
      onClick={onSelect}
      className={cn(
        "flex items-start gap-2 rounded-[8px] px-2 py-1.5 text-left transition-colors",
        selected ? "bg-accent/12 ring-1 ring-[var(--accent)]" : "hover:bg-white/70"
      )}
    >
      <span
        className={cn(
          "mt-0.5 h-3 w-3 shrink-0 rounded-full border-2",
          selected ? "border-[var(--accent)] bg-[var(--accent)]" : "border-ink-3/40"
        )}
      />
      {c.coverUrl && !imgErr ? (
        <img
          src={c.coverUrl}
          alt=""
          className="h-9 w-9 shrink-0 rounded-[5px] object-cover"
          loading="lazy"
          referrerPolicy="no-referrer"
          onError={() => setImgErr(true)}
        />
      ) : (
        <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-[5px] bg-white/60 text-ink-3/60">
          <Disc3 size={14} />
        </span>
      )}
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-2">
          <p className="truncate text-[11.5px] font-semibold text-ink">{c.foundTitle}</p>
          <span className="shrink-0 rounded-full bg-white/70 px-1.5 py-[1px] text-[9.5px] font-medium text-ink-3">
            {c.source}
          </span>
          <span
            className={cn(
              "shrink-0 rounded-full px-1.5 py-[1px] text-[9.5px] font-semibold",
              c.confidence === "high"
                ? "bg-[rgba(31,138,91,0.14)] text-[#1F8A5B]"
                : c.confidence === "mid"
                  ? "bg-[rgba(214,158,46,0.16)] text-[#8a6412]"
                  : "bg-white/70 text-ink-3"
            )}
          >
            {CONFIDENCE_LABEL[c.confidence]}
          </span>
          <span className="ml-auto shrink-0 text-[10px] tabular-nums text-ink-3">
            {dt === 0 ? "时长一致" : `±${dt}s`}
          </span>
        </div>
        <p className="truncate text-[10px] text-ink-3">
          {c.foundArtist}
          {c.foundAlbum ? ` · ${c.foundAlbum}` : ""}
        </p>
        {c.lyricPreview && (
          <p className="mt-1 line-clamp-2 whitespace-pre-wrap text-[10px] leading-snug text-ink-2/80">
            {c.lyricPreview}
          </p>
        )}
        <div className="mt-0.5 flex items-center gap-2 text-[9.5px] text-ink-3">
          <span className={c.hasLyric ? "text-[#1F8A5B]" : ""}>歌词 {c.hasLyric ? "有" : "无"}</span>
          <span className={c.hasCover ? "text-[#1F8A5B]" : ""}>封面 {c.hasCover ? "有" : "无"}</span>
        </div>
      </div>
    </button>
  );
}
