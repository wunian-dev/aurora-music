import { useCallback, useEffect, useState } from "react";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import {
  AlertTriangle,
  CheckCircle2,
  FileCode2,
  Globe,
  Link2,
  Power,
  ShieldAlert,
  Trash2,
  Upload,
} from "lucide-react";
import { api } from "@/lib/api";
import { onStatus, runtimeStatus, syncActiveRuntime, type RuntimeStatus } from "@/lib/sources-runtime";
import type { UserSourceInfo, UserSourceState } from "@/lib/types";
import { toast } from "@/store/toast";
import { Button } from "./ui/Button";
import { Badge } from "./ui/Badge";

/**
 * 「自定义音源」面板。
 *
 * ## 定位（2026-12-16 用户拍板 方案 A）
 *
 * 对标洛雪音乐（lx-music）的「自定义源」：只做壳——**不内置、不分发任何
 * 音源脚本**，脚本由用户自行导入。
 *
 * ## 存储口径
 *
 * 导入 = **复制内容**（Rust 侧读原文 → 压缩 → 存 sources.json 副本）。
 * 原文件路径只作展示，运行时不读原路径；删音源只删副本，不碰原文件。
 *
 * ## 标签内四块
 * ① 导入（本地 .js / 在线链接）② 列表（名称/版本/作者/平台/启用/删除）
 * ③ 当前启用状态 ④ 免责提示。
 */
export function SourcesPanel() {
  const [state, setState] = useState<UserSourceState | null>(null);
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState("");
  const [url, setUrl] = useState("");
  const [confirmDelete, setConfirmDelete] = useState<string | null>(null);
  const [rt, setRt] = useState<RuntimeStatus>(runtimeStatus());

  const load = useCallback(() => {
    api
      .sourcesList()
      .then((s) => setState(s))
      .catch((e) => setMsg(`读取音源失败: ${e}`));
  }, []);

  useEffect(() => {
    load();
    return onStatus(setRt);
  }, [load]);

  const importFile = useCallback(async () => {
    const picked = await openDialog({
      multiple: false,
      directory: false,
      title: "选择音源脚本（.js）",
      filters: [{ name: "音源脚本", extensions: ["js"] }],
    });
    if (typeof picked !== "string") return;
    setBusy(true);
    setMsg("");
    try {
      const r = await api.sourcesImportFile(picked);
      setMsg(`已导入「${r.apiInfo.name}」（内容已复制，原文件路径仅作展示）`);
      toast.success(`已导入音源「${r.apiInfo.name}」`);
      load();
    } catch (e) {
      setMsg(`${e}`);
    } finally {
      setBusy(false);
    }
  }, [load]);

  const importUrl = useCallback(async () => {
    const link = url.trim();
    if (!link) return;
    if (!/^https?:\/\//.test(link)) {
      setMsg("只支持 http/https 链接");
      return;
    }
    setBusy(true);
    setMsg("");
    try {
      const r = await api.sourcesImportUrl(link);
      setMsg(`已导入「${r.apiInfo.name}」`);
      toast.success(`已导入音源「${r.apiInfo.name}」`);
      setUrl("");
      load();
    } catch (e) {
      setMsg(`${e}`);
    } finally {
      setBusy(false);
    }
  }, [url, load]);

  const toggleActive = useCallback(
    async (item: UserSourceInfo) => {
      const nextId = state?.activeId === item.id ? null : item.id;
      setBusy(true);
      setMsg("");
      try {
        await api.sourcesSetActive(nextId);
        await syncActiveRuntime(nextId);
        setMsg(nextId ? `已启用「${item.name}」` : `已停用「${item.name}」`);
        load();
      } catch (e) {
        setMsg(`切换失败: ${e}`);
      } finally {
        setBusy(false);
      }
    },
    [state, load]
  );

  const toggleAlert = useCallback(async (item: UserSourceInfo, allow: boolean) => {
    try {
      await api.sourcesSetAllowUpdateAlert(item.id, allow);
      load();
    } catch (e) {
      setMsg(`切换更新提示失败: ${e}`);
    }
  }, [load]);

  const remove = useCallback(
    async (item: UserSourceInfo) => {
      setBusy(true);
      setMsg("");
      try {
        await api.sourcesRemove([item.id]);
        if (state?.activeId === item.id) {
          // 后端删除当前启用音源时可能自动切到另一个启用源，读最新 activeId 再同步沙箱
          const latest = await api.sourcesList();
          await syncActiveRuntime(latest.activeId ?? null);
        }
        setMsg(`已删除「${item.name}」的副本（原文件未动）`);
        setConfirmDelete(null);
        load();
      } catch (e) {
        setMsg(`删除失败: ${e}`);
      } finally {
        setBusy(false);
      }
    },
    [load, state?.activeId]
  );

  const apis = state?.apis ?? [];
  const active = apis.find((a) => a.id === state?.activeId) ?? null;

  return (
    <div className="flex min-h-full flex-col gap-3">
      {/* ---------- 头部 ---------- */}
      <div className="rounded-inner border border-white/60 bg-white/40 p-3">
        <div className="flex items-center justify-between">
          <p className="flex items-center gap-1.5 text-[12px] font-semibold text-ink">
            <FileCode2 size={13} className="text-accent-deep" />
            自定义音源
          </p>
          {active ? (
            <Badge tone={rt.state === "ready" ? "success" : rt.state === "error" ? "danger" : "warn"}>
              {rt.state === "ready"
                ? `已启用：${active.name}`
                : rt.state === "error"
                  ? `初始化失败：${(rt.message || "").slice(0, 24)}`
                  : `初始化中：${active.name}`}
            </Badge>
          ) : (
            <Badge tone="muted">未启用</Badge>
          )}
        </div>
        <p className="mt-1 text-[10.5px] leading-relaxed text-ink-3">
          导入第三方音源脚本（.js），让搜索/取链走自定义来源。脚本以原文副本保存在本地，原文件删除不影响。
          <br />
          <span className="text-[#A0560F]">
            免责声明：脚本内容与运行结果（可用性、音质、合规性）由第三方作者负责，与本软件无关；脚本依赖的上游接口可能随时失效，失败时可停用或更换脚本。
          </span>
        </p>
      </div>

      {/* ---------- 导入区 ---------- */}
      <div className="rounded-inner border border-white/60 bg-white/40 p-3">
        <div className="flex flex-wrap items-center gap-1.5">
          <Button size="sm" onClick={importFile} disabled={busy}>
            <Upload size={12} /> 本地导入 .js
          </Button>
          <span className="mx-1 text-[10px] text-ink-3">或</span>
          <div className="flex min-w-0 flex-1 items-center gap-1.5">
            <div className="flex min-w-0 flex-1 items-center gap-1 rounded-btn border border-white/60 bg-white/60 px-2 py-1">
              <Link2 size={11} className="shrink-0 text-ink-3" />
              <input
                value={url}
                onChange={(e) => setUrl(e.target.value)}
                onKeyDown={(e) => e.key === "Enter" && !busy && importUrl()}
                placeholder="在线导入：粘贴 http/https 链接"
                className="min-w-0 flex-1 bg-transparent text-[11px] text-ink outline-none placeholder:text-ink-3/60"
              />
            </div>
            <Button size="sm" variant="ghost" onClick={importUrl} disabled={busy || !url.trim()}>
              <Globe size={12} /> 导入
            </Button>
          </div>
        </div>
        <p className="mt-1 text-[10px] text-ink-3">
          脚本开头必须有 <code className="font-mono text-[9.5px]">/* @name ... */</code> 注释头；在线脚本上限 9MB。
        </p>
      </div>

      {active && rt.state === "error" && rt.message && (
        <p className="flex items-start gap-1.5 text-[10.5px] text-[#B71F35]">
          <AlertTriangle size={12} className="mt-0.5 shrink-0" />
          脚本初始化失败：{rt.message}
        </p>
      )}

      {msg && (() => {
        const isErr = /失败|错误|异常|不可用|拒绝|无效/.test(msg);
        return (
          <p className={`flex items-start gap-1.5 text-[10.5px] ${isErr ? "text-[#B71F35]" : "text-ink-2"}`}>
            {isErr
              ? <AlertTriangle size={12} className="mt-0.5 shrink-0 text-[#D43B48]" />
              : <CheckCircle2 size={12} className="mt-0.5 shrink-0 text-[#11A67F]" />}
            {msg}
          </p>
        );
      })()}

      {/* ---------- 列表 ---------- */}
      {apis.length === 0 ? (
        <div className="rounded-inner border border-dashed border-white/70 bg-white/30 p-4 text-center text-[10.5px] text-ink-3">
          还没有导入任何音源。音源脚本由第三方提供，请只导入你信任的来源。
        </div>
      ) : (
        <div className="space-y-2">
          {apis.map((item) => {
            const isActive = state?.activeId === item.id;
            const deleting = confirmDelete === item.id;
            return (
              <div
                key={item.id}
                className={`rounded-inner border p-3 ${
                  isActive
                    ? "border-[#11A67F]/40 bg-[#11A67F]/5"
                    : "border-white/60 bg-white/40"
                }`}
              >
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0">
                    <p className="flex items-center gap-1.5 text-[11.5px] font-semibold text-ink">
                      <span className="truncate">{item.name || "未命名音源"}</span>
                      {item.version && <Badge tone="muted">v{item.version}</Badge>}
                      {isActive && rt.state === "ready" && <Badge tone="success">运行中</Badge>}
                      {isActive && rt.state === "error" && <Badge tone="danger">初始化失败</Badge>}
                      {isActive && rt.state === "loading" && <Badge tone="warn">初始化中</Badge>}
                    </p>
                    {item.description && (
                      <p className="mt-0.5 line-clamp-2 text-[10px] text-ink-2">{item.description}</p>
                    )}
                    <p className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[9.5px] text-ink-3">
                      {item.author && <span>作者：{item.author}</span>}
                      {(item.sources ?? []).length > 0 && (
                        <span>平台：{(item.sources ?? []).join(" / ")}</span>
                      )}
                      {item.sourcePath && (
                        <span className="truncate" title={item.sourcePath}>
                          来源文件：{item.sourcePath.split(/[\\/]/).pop()}
                        </span>
                      )}
                      {item.sourceUrl && (
                        <span className="truncate" title={item.sourceUrl}>
                          来源链接：{item.sourceUrl}
                        </span>
                      )}
                    </p>
                    <label className="mt-1 flex cursor-pointer items-center gap-1.5 text-[9.5px] text-ink-3">
                      <input
                        type="checkbox"
                        checked={item.allowShowUpdateAlert !== false}
                        onChange={(e) => toggleAlert(item, e.target.checked)}
                        className="h-3 w-3 accent-[var(--accent)]"
                      />
                      允许该音源弹出更新提示
                    </label>
                  </div>

                  <div className="flex shrink-0 items-center gap-1">
                    <Button
                      size="sm"
                      variant={isActive ? "ghost" : "glass"}
                      disabled={busy}
                      onClick={() => toggleActive(item)}
                      title={isActive ? "点击停用" : "点击启用"}
                    >
                      <Power size={12} /> {isActive ? "停用" : "启用"}
                    </Button>
                    {deleting ? (
                      <>
                        <Button
                          size="sm"
                          disabled={busy}
                          onClick={() => remove(item)}
                          className="text-[#B71F35]"
                        >
                          确认删除
                        </Button>
                        <Button size="sm" variant="ghost" disabled={busy} onClick={() => setConfirmDelete(null)}>
                          取消
                        </Button>
                      </>
                    ) : (
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={busy}
                        onClick={() => setConfirmDelete(item.id)}
                        title="删除副本（不碰原文件）"
                      >
                        <Trash2 size={12} />
                      </Button>
                    )}
                  </div>
                </div>
              </div>
            );
          })}
        </div>
      )}

      {/* ---------- 底部：免责 + 触底 ---------- */}
      <div className="mt-auto rounded-inner border border-[#F0A81E]/40 bg-[#F0A81E]/5 p-3">
        <p className="flex items-start gap-1.5 text-[10px] leading-relaxed text-[#8A5D00]">
          <ShieldAlert size={12} className="mt-0.5 shrink-0" />
          <span>
            音源脚本来自第三方，本软件不内置、不分发任何音源。导入的脚本会以本地副本保存，删除音源只删副本、不动原文件。请只导入你信任的来源。
          </span>
        </p>
      </div>
    </div>
  );
}
