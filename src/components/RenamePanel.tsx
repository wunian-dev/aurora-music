import { AlertTriangle, ArrowRight, Check, Loader2, RotateCcw, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { api } from "@/lib/api";
import { useApp } from "@/store/app";
import type { RenamePlanItem, RenameTemplate } from "@/lib/types";
import { toast } from "@/store/toast";
import { Button } from "./ui/Button";
import { cn } from "@/lib/utils";

/**
 * 批量改名面板。
 *
 * 流程刻意做成**三段式**，不允许一步到位：
 *   ① 选模板 → `renamePlan` 预演出建议名
 *   ② **每行都可以手动改**（用户自由度优先，模板只是起点）
 *   ③ 确认无误点「应用」，之后可「撤销上一次」
 *
 * 🔴 为什么必须预演：
 *    改名是不可逆的破坏性操作（撤销只保一次）。一次误操作会让几十个
 *    文件名全乱，用户对工具的信任会直接归零。
 *    "看到结果再执行"不是体验优化，是安全底线。
 *
 * 🔴 冲突处理是**拒绝**，不是自动改名：
 *    目标已存在时标记 conflict 并明示原因，绝不覆盖、也不自动加 (1) 后缀。
 *
 * 🔴 用户手改后必须**重新校验**（见下方 `validated`）：
 *    后端预演只保证"它算出来的名字没撞"，用户改成什么后端并不知道。
 *    不校验就提交，可能两首改成同一个名字、或覆盖已有文件。
 *
 * 🔴 用户能改的**只有歌名**，扩展名固定且不可编辑（User decision）：
 *    改扩展名会让播放器 / 文件管理器认不出文件，在用户眼里等同"文件损坏"。
 *    这个功能的目的只是整理歌名，不该给用户能力去破坏扩展名。
 *    实现上：输入框只绑主名，扩展名作为只读标签显示在旁边，
 *    提交前再拼回去（见 `validated` 里的 `stem + ext`）。
 */

/**
 * 把文件名拆成「主名 + 扩展名」。
 *
 * 用户只能编辑主名 —— 扩展名固定显示在输入框右侧、不可改。
 * 这是刻意的限制：改扩展名会让播放器/文件管理器认不出文件，
 * 在用户眼里等同于"文件损坏"，而这个功能的目的只是整理歌名。
 */
function splitExt(name: string): { stem: string; ext: string } {
  const i = name.lastIndexOf(".");
  // 点在开头（.gitignore 这种）或没有点 → 整个都算主名
  if (i <= 0) return { stem: name, ext: "" };
  return { stem: name.slice(0, i), ext: name.slice(i) };
}

export function RenamePanel({
  ids,
  onDone,
  onClose,
}: {
  ids: string[];
  /** 改名成功后的回调（刷新列表用） */
  onDone(): void;
  onClose(): void;
}) {
  const [template, setTemplate] = useState<RenameTemplate>("titleOnly");
  const [plan, setPlan] = useState<RenamePlanItem[] | null>(null);
  const [planning, setPlanning] = useState(false);
  const [applying, setApplying] = useState(false);
  const [canUndo, setCanUndo] = useState(false);
  /** 用户手动改过的行：id → 自定义**主名**（不含扩展名） */
  const [edits, setEdits] = useState<Record<string, string>>({});
  /** 正在编辑的行（用于高亮 + 显示完整原路径） */
  const [focused, setFocused] = useState<string | null>(null);
  const inputRefs = useRef<Record<string, HTMLInputElement | null>>({});

  // 预演：模板一换就重算，同时清掉手改（换模板 = 重新开始）
  useEffect(() => {
    let cancelled = false;
    setPlanning(true);
    setPlan(null);
    setEdits({});
    void api
      .renamePlan(ids, template)
      .then((res) => {
        if (!cancelled) setPlan(res);
      })
      .catch((e) => {
        if (!cancelled) toast.error(`预演失败：${e}`);
      })
      .finally(() => {
        if (!cancelled) setPlanning(false);
      });
    return () => {
      cancelled = true;
    };
  }, [ids, template]);

  useEffect(() => {
    void api
      .renameCanUndo()
      .then(setCanUndo)
      .catch(() => setCanUndo(false));
  }, []);

  /**
   * 前端复校验。
   *
   * 手改过的行需要重新判定：
   *   · 空 → invalid
   *   · 含 Windows 非法字符 → invalid（这种提交上去后端一定失败）
   *   · 与原文件名相同 → unchanged
   *   · 与**同批次另一行**的新名字相同 → conflict
   *
   * 磁盘检查前端做不了（读不到文件系统），所以真正的磁盘冲突仍靠
   * 后端 `rename_apply` 兜底 —— 它在真正 rename 前会再查一次 `to.exists()`。
   */
  const validated = useMemo(() => {
    if (!plan) return [];
    const seen = new Set<string>();
    return plan.map((p) => {
      // 扩展名固定：永远取原文件名的扩展名（不受 suggested 模板影响）
      const ext = splitExt(p.oldName).ext;
      const suggestedStem = splitExt(p.newName).stem;
      const stem = (edits[p.id] ?? suggestedStem).trim();
      const name = stem + ext;
      // 必须同步重算 newPath：后端与前端都以 newPath 指向的目标为准
      const newPath =
        p.oldPath.slice(0, Math.max(0, p.oldPath.length - p.oldName.length)) + name;
      const edited = edits[p.id] !== undefined;

      // 源文件缺失的行保持原判据，不参与重算
      if (p.status === "missing") {
        return { ...p, newPath: p.oldPath, newName: p.oldName, message: p.message };
      }
      if (!stem) {
        return { ...p, newName: name, newPath, status: "invalid" as const, message: "歌名不能为空" };
      }
      if (/[\\/:*?"<>|]/.test(stem) || stem.endsWith(".")) {
        return {
          ...p,
          newName: name,
          newPath,
          status: "invalid" as const,
          message: '不能包含 \\ / : * ? " < > | 或以点结尾',
        };
      }
      const firstLabel = stem.split(".")[0].toUpperCase();
      if (
        ["CON", "PRN", "AUX", "NUL"].includes(firstLabel) ||
        /^(COM|LPT)[1-9]$/.test(firstLabel)
      ) {
        return {
          ...p,
          newName: name,
          newPath,
          status: "invalid" as const,
          message: "不能使用 Windows 保留名称（CON/NUL/COM1 等）",
        };
      }
      // 批内冲突按「完整目标路径」判：不同目录下的同名文件互不冲突。
      // unchanged 也登记进 seen，避免手改行撞上与原名相同的未改行。
      const key = newPath.toLowerCase();
      const dup = seen.has(key);
      seen.add(key);
      if (name === p.oldName) {
        return { ...p, newName: name, newPath, status: "unchanged" as const, message: "与原名相同，将跳过" };
      }
      if (dup) {
        return { ...p, newName: name, newPath, status: "conflict" as const, message: "与另一首的目标路径相同" };
      }

      // 后端已判磁盘冲突、且用户没动过 → 保留结论
      if (p.status === "conflict" && !edited) {
        return { ...p, newName: name, newPath };
      }
      return { ...p, newName: name, newPath, status: "ok" as const, message: "" };
    });
  }, [plan, edits]);

  const okCount = validated.filter((p) => p.status === "ok").length;
  const conflictCount = validated.filter((p) => p.status === "conflict").length;
  const invalidCount = validated.filter((p) => p.status === "invalid").length;
  const missingCount = validated.filter((p) => p.status === "missing").length;
  const editCount = Object.keys(edits).length;

  const apply = async () => {
    if (okCount === 0) return;
    setApplying(true);
    try {
      const res = await api.renameApply(validated);
      const { outcome } = res;
      // 用返回的**新快照**刷新整个应用状态 —— 歌曲列表立刻显示新名字。
      // 不刷的话列表还停在旧 title 上，看着像没改成功。
      useApp.getState().applySnapshot(res.snapshot);
      const parts: string[] = [];
      if (outcome.renamed > 0) parts.push(`改名 ${outcome.renamed} 首`);
      if (outcome.skipped > 0) parts.push(`跳过 ${outcome.skipped} 首`);
      if (outcome.failed.length > 0) parts.push(`失败 ${outcome.failed.length} 首`);
      if (outcome.failed.length > 0) {
        toast.error(parts.join("，") + `：${outcome.failed[0][1]}`);
      } else {
        toast.info(parts.join("，"));
      }
      setCanUndo(outcome.renamed > 0);
      onDone();
      onClose();
    } catch (e) {
      toast.error(`应用失败：${e}`);
    } finally {
      setApplying(false);
    }
  };

  const undo = async () => {
    try {
      const report = await api.renameUndo();
      // 后端已按磁盘真实回退结果对齐索引并落盘，这里必须用返回的快照刷新列表
      useApp.getState().applySnapshot(report.snapshot);
      if (report.failed > 0) toast.info(report.message);
      else toast.success(report.message);
      // 部分失败时后端保留了剩余未撤销项，允许再次点击撤销重试
      setCanUndo(report.failed > 0);
      onDone();
      if (report.failed === 0) onClose();
    } catch (e) {
      toast.error(String(e));
      try {
        const snap = await api.snapshot();
        useApp.getState().applySnapshot(snap);
      } catch {
        /* 兜底快照失败忽略 */
      }
    }
  };

  const resetEdits = () => {
    setEdits({});
    toast.info("已恢复为模板建议名");
  };

  const revertOne = (id: string) =>
    setEdits((prev) => {
      const next = { ...prev };
      delete next[id];
      return next;
    });

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {/* 模板选择 */}
      <div className="flex shrink-0 flex-wrap items-center gap-2 border-b border-[var(--line)] pb-2.5">
        <span className="text-[11px] font-semibold text-ink-2">模板</span>
        {(
          [
            ["titleOnly", "歌名"],
            ["artistTitle", "歌手 - 歌名"],
            ["trackTitle", "序号. 歌名"],
          ] as [RenameTemplate, string][]
        ).map(([key, label]) => (
          <button
            key={key}
            onClick={() => setTemplate(key)}
            className={cn(
              "rounded-full px-2.5 py-1 text-[11px] font-semibold transition-colors",
              template === key
                ? "bg-[var(--accent)] text-white"
                : "bg-white/60 text-ink-2 hover:bg-white/85"
            )}
          >
            {label}
          </button>
        ))}
        {editCount > 0 && (
          <button
            onClick={resetEdits}
            className="flex items-center gap-1 rounded-full bg-white/60 px-2.5 py-1 text-[11px] font-semibold text-ink-2 transition-colors hover:bg-white/85"
            title="把手动改过的名字恢复成模板建议值"
          >
            <RotateCcw size={10} /> 重置 {editCount} 处手改
          </button>
        )}
      </div>

      {/* 表头 */}
      <div className="mt-1.5 flex shrink-0 items-center gap-1.5 px-2 text-[9.5px] font-semibold text-ink-3/85">
        <span className="min-w-0 flex-1">原名</span>
        <span className="w-2.5 shrink-0" />
        <span className="min-w-0 flex-[1.25]">文件名主名（可编辑）</span>
        <span className="w-4 shrink-0" />
      </div>

      {/* 预演表 */}
      <div className="scroll-thin mt-1 min-h-0 flex-1 overflow-y-auto pr-1">
        {planning && (
          <div className="flex flex-col items-center gap-2 py-12 text-ink-3">
            <Loader2 size={17} className="animate-spin" />
            <p className="text-[11.5px]">正在计算建议名…</p>
          </div>
        )}

        {!planning && validated.length === 0 && (
          <div className="flex flex-col items-center gap-1.5 py-12 text-center">
            <Check size={20} className="text-ink-3/50" strokeWidth={1.8} />
            <p className="text-[12px] font-medium text-ink-2">没有需要改名的曲目</p>
          </div>
        )}

        {!planning &&
          validated.map((p, i) => {
            const bad = p.status === "conflict" || p.status === "invalid" || p.status === "missing";
            const done = p.status === "unchanged";
            const edited = edits[p.id] !== undefined;
            return (
              <div
                key={p.id}
                className={cn(
                  "mb-1 rounded-[9px] px-2 py-1.5 transition-colors",
                  bad
                    ? "bg-[rgba(240,67,92,0.08)] ring-1 ring-[rgba(240,67,92,0.18)]"
                    : done
                      ? "bg-white/25"
                      : "bg-white/55",
                  focused === p.id && "ring-1 ring-[var(--accent)]"
                )}
              >
                <div className="flex items-center gap-1.5">
                  {/* 原名：聚焦时显示完整路径，便于确认改的是哪个文件 */}
                  <span
                    className={cn(
                      "min-w-0 flex-1 truncate text-[10.5px]",
                      done ? "text-ink-3 line-through" : "text-ink-3"
                    )}
                    title={p.oldPath}
                  >
                    {focused === p.id ? p.oldPath : p.oldName}
                  </span>

                  <ArrowRight size={10} className="shrink-0 text-ink-3/60" strokeWidth={2.4} />

                  {/* 歌名输入框 + 固定扩展名。
                      扩展名**不可编辑**：改它会让播放器认不出文件，
                      而这个功能的目的只是整理歌名。 */}
                  <div className="flex min-w-0 flex-[1.25] items-center gap-1">
                    <input
                      ref={(el) => {
                        if (el) inputRefs.current[p.id] = el;
                        else delete inputRefs.current[p.id];
                      }}
                      value={edits[p.id] ?? splitExt(p.newName).stem}
                      onChange={(e) =>
                        setEdits((prev) => ({ ...prev, [p.id]: e.target.value }))
                      }
                      onFocus={() => setFocused(p.id)}
                      onBlur={() => setFocused((f) => (f === p.id ? null : f))}
                      onKeyDown={(e) => {
                        // ↑↓ 在行间跳转：改完一首按 ↓ 直接改下一首，不用摸鼠标
                        if (e.key === "ArrowDown") {
                          e.preventDefault();
                          inputRefs.current[validated[i + 1]?.id ?? ""]?.focus();
                        } else if (e.key === "ArrowUp") {
                          e.preventDefault();
                          inputRefs.current[validated[i - 1]?.id ?? ""]?.focus();
                        } else if (e.key === "Enter") {
                          e.currentTarget.blur();
                        }
                      }}
                      spellCheck={false}
                      className={cn(
                        "w-full rounded-[6px] border bg-white/70 px-1.5 py-1 text-[11.5px] font-semibold",
                        "outline-none transition-colors focus:border-[var(--accent)] focus:bg-white",
                        bad
                          ? "border-[rgba(240,67,92,0.45)] text-[#B71F35]"
                          : "border-white/70 text-ink",
                        edited && !bad && "border-[var(--accent-soft)] bg-white"
                      )}
                    />
                    {splitExt(p.newName).ext && (
                      <span className="shrink-0 select-none rounded-[4px] bg-white/55 px-1 py-0.5 text-[10px] font-semibold text-ink-3">
                        {splitExt(p.newName).ext}
                      </span>
                    )}
                  </div>

                  {/* 状态标记 */}
                  <span className="flex w-4 shrink-0 justify-end">
                    {bad && <AlertTriangle size={11} className="text-[#B71F35]" />}
                    {p.status === "ok" && (
                      <Check
                        size={11}
                        className={edited ? "text-[var(--accent)]" : "text-[#1D7A4D]"}
                      />
                    )}
                    {done && <X size={11} className="text-ink-3/50" />}
                  </span>
                </div>

                {/* 提示行 */}
                {(p.message || edited) && (
                  <p
                    className={cn(
                      "mt-1 pl-0.5 text-[9.5px]",
                      bad ? "font-medium text-[#B71F35]" : "text-ink-3"
                    )}
                  >
                    {p.message || "已手动修改"}
                    {edited && !bad && (
                      <button
                        onClick={() => revertOne(p.id)}
                        className="ml-1.5 text-[var(--accent-deep)] underline-offset-2 hover:underline"
                      >
                        恢复建议名
                      </button>
                    )}
                  </p>
                )}
              </div>
            );
          })}
      </div>

      {/* 底部动作 */}
      <div className="mt-2 flex shrink-0 items-center gap-2 border-t border-[var(--line)] pt-2.5">
        <span className="mr-auto text-[10.5px]">
          {conflictCount > 0 && (
            <span className="font-medium text-[#B71F35]">{conflictCount} 首同名冲突</span>
          )}
          {conflictCount > 0 && <span className="text-ink-3">，</span>}
          {invalidCount > 0 && (
            <span className="font-medium text-[#B71F35]">{invalidCount} 首名字无效</span>
          )}
          {invalidCount > 0 && <span className="text-ink-3">，</span>}
          {missingCount > 0 && (
            <span className="font-medium text-[#B71F35]">{missingCount} 首源文件缺失</span>
          )}
          {missingCount > 0 && <span className="text-ink-3">，</span>}
          {conflictCount + invalidCount + missingCount > 0 ? (
            <span className="text-ink-3">这些会被跳过</span>
          ) : (
            <span className="text-ink-3">不会覆盖任何文件</span>
          )}
        </span>
        {canUndo && (
          <Button variant="ghost" size="sm" onClick={() => void undo()}>
            <RotateCcw size={12} /> 撤销上次改名
          </Button>
        )}
        <Button variant="ghost" size="sm" onClick={onClose}>
          取消
        </Button>
        <Button
          variant="accent"
          size="sm"
          disabled={okCount === 0 || applying}
          onClick={() => void apply()}
        >
          {applying ? <Loader2 size={12} className="animate-spin" /> : <Check size={12} />}
          应用 {okCount} 首
        </Button>
      </div>
    </div>
  );
}
