import { useCallback, useEffect, useState } from "react";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import {
  Activity,
  AlertTriangle,
  CheckCircle2,
  ChevronDown,
  Copy,
  ExternalLink,
  FileCode2,
  Globe,
  HelpCircle,
  Link2,
  Power,
  ShieldAlert,
  Trash2,
  Upload,
} from "lucide-react";
import { api } from "@/lib/api";
import {
  fetchProbeCandidates,
  inspectScript,
  onStatus,
  runtimeStatus,
  syncActiveRuntime,
  type RuntimeStatus,
} from "@/lib/sources-runtime";
import type { ScriptHealth, UserSourceInfo, UserSourceState } from "@/lib/types";
import { toast } from "@/store/toast";
import { Button } from "./ui/Button";
import { Badge } from "./ui/Badge";

/** 洛雪音源合集仓库（README 内含多个在线导入 .js 直链与加速链接） */
const LX_SOURCE_TUTORIAL_URL = "https://github.com/pdone/lx-music-source";
/** 作者官方国内镜像（Netlify，内容与仓库同步，实测连通快；备用镜像 lx-ms.pages.dev） */
const LX_SOURCE_MIRROR_URL = "https://lx-ms.netlify.app";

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
type HealthBadgeTone = "muted" | "success" | "warn" | "danger";

function fmtClock(ms: number): string {
  if (!ms) return "";
  const d = new Date(ms);
  const now = new Date();
  const pad = (n: number) => String(n).padStart(2, "0");
  const hm = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
  if (d.toDateString() !== now.toDateString()) return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${hm}`;
  return hm;
}

/** 计算一张脚本卡片的状态徽标与一行原因（严格只用于设置页） */
export function describeScriptHealth(
  isActive: boolean,
  rt: RuntimeStatus,
  h: ScriptHealth | undefined,
  isTesting: boolean
): { label: string; tone: HealthBadgeTone; reason: string; severity: "ok" | "muted" | "warn" | "danger" } {
  if (isTesting) {
    return {
      label: "检测中…",
      tone: "warn",
      reason: "正在用独立沙箱实测各平台取链与链接可达性（不影响当前启用源与播放/下载）…",
      severity: "warn",
    };
  }
  if (isActive) {
    if (rt.state === "loading") {
      return { label: "初始化中", tone: "warn", reason: "脚本正在沙箱内初始化…", severity: "warn" };
    }
    if (rt.state === "error") {
      return {
        label: "初始化失败",
        tone: "danger",
        reason: h?.status === "init_failed" && h.reason ? h.reason : `初始化失败：${rt.message || "未知错误"}`,
        severity: "danger",
      };
    }
    if (rt.state === "ready") {
      if (h?.status === "failed") {
        return {
          label: "疑似失效",
          tone: "danger",
          reason: `疑似失效，请更换其他可用音源（建议停用或删除该脚本）。检测到的原因：${h.reason || "多平台取链或链接不可用"}`,
          severity: "danger",
        };
      }
      if (h?.status === "partial") {
        return { label: "部分异常", tone: "warn", reason: h.reason || "部分平台取链/链接异常", severity: "warn" };
      }
      if (h?.status === "ok") {
        return {
          label: "已验证",
          tone: "success",
          reason: `已实测可正常出链${h.lastOkAt || h.checkedAt ? `（最近确认 ${fmtClock(h.lastOkAt || h.checkedAt)}）` : ""}`,
          severity: "ok",
        };
      }
      return {
        label: "已加载",
        tone: "muted",
        reason: "脚本已加载成功（尚未验证出链；点右侧「检测」可立即实测）",
        severity: "muted",
      };
    }
    return { label: "未运行", tone: "muted", reason: h?.reason || "", severity: "muted" };
  }

  const when = h?.checkedAt ? `（记录于 ${fmtClock(h.checkedAt)}）` : "";
  switch (h?.status) {
    case "ok":
      return { label: "已验证", tone: "success", reason: `上次实测出链正常${when}`, severity: "ok" };
    case "partial":
      return {
        label: "部分异常",
        tone: "warn",
        reason: `${h.reason || "部分平台取链异常"}${when}`,
        severity: "warn",
      };
    case "failed":
      return {
        label: "疑似失效",
        tone: "danger",
        reason: `疑似失效，请更换其他可用音源（如需再次确认可点「检测」）。检测到的原因：${h.reason || "多平台取链或链接不可用"}${when}`,
        severity: "danger",
      };
    case "init_failed":
      return {
        label: "初始化失败",
        tone: "danger",
        reason: `${h.reason || "初始化失败"}${when}`,
        severity: "danger",
      };
    case "loaded":
      return { label: "已加载", tone: "muted", reason: `上次加载成功但未验证出链${when}`, severity: "muted" };
    default:
      return {
        label: "未验证",
        tone: "muted",
        reason: "未启用也未检测过；点「检测」可立即实测（不改变启用状态）",
        severity: "muted",
      };
  }
}

export function SourcesPanel() {
  const [state, setState] = useState<UserSourceState | null>(null);
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState("");
  const [url, setUrl] = useState("");
  const [confirmDelete, setConfirmDelete] = useState<string | null>(null);
  /** 新手说明折叠状态：null = 未手动点过（无音源时默认展开引导，有音源后默认收起） */
  const [guideToggled, setGuideToggled] = useState<boolean | null>(null);
  const [rt, setRt] = useState<RuntimeStatus>(runtimeStatus());
  /** 音源健康状态：只在当前设置页展示，不弹窗、不 toast */
  const [healthMap, setHealthMap] = useState<Record<string, ScriptHealth>>({});
  const [testingIds, setTestingIds] = useState<string[]>([]);
  const [testingAll, setTestingAll] = useState(false);

  const load = useCallback(() => {
    return api
      .sourcesList()
      .then((s) => setState(s))
      .catch((e) => setMsg(`读取音源失败: ${e}`));
  }, []);

  const refreshHealth = useCallback(() => {
    return api
      .sourcesHealthList()
      .then((list) => {
        const m: Record<string, ScriptHealth> = {};
        for (const h of list || []) {
          if (h && h.scriptId) m[h.scriptId] = h;
        }
        setHealthMap(m);
      })
      .catch(() => {});
  }, []);

  useEffect(() => {
    load();
    void refreshHealth();
    const off = onStatus(setRt);
    // 仅在设置页停留期间每 8s 同步一次内存中的被动健康记录（纯内存读取，零网络请求）
    const timer = window.setInterval(() => void refreshHealth(), 8000);
    return () => {
      off();
      window.clearInterval(timer);
    };
  }, [load, refreshHealth]);

  // 主沙箱初始化完成/失败后会异步上报 health，延迟拉一次让「已加载」等徽标及时刷新
  useEffect(() => {
    if (rt.state !== "ready" && rt.state !== "error") return;
    const t = window.setTimeout(() => void refreshHealth(), 700);
    return () => window.clearTimeout(t);
  }, [rt.state, state?.activeId, refreshHealth]);

  const apis = state?.apis ?? [];
  const active = apis.find((a) => a.id === state?.activeId) ?? null;

  const testOne = useCallback(
    async (item: UserSourceInfo) => {
      if (testingAll || testingIds.includes(item.id)) return;
      setTestingIds((prev) => [...prev, item.id]);
      setMsg("");
      try {
        const cand = await fetchProbeCandidates();
        if (!cand.ok) {
          setMsg(`「${item.name}」本次未检测：当前网络搜索不可用，未获取到测试曲目（未修改音源状态）`);
          return;
        }
        const r = await inspectScript(item.id, cand.byLx);
        await refreshHealth();
        if (r.initFailed) {
          setMsg(`「${item.name}」检测完成：初始化未通过，疑似失效，请更换其他音源（具体原因见下方卡片）`);
        } else if (r.aborted) {
          setMsg(`「${item.name}」${r.message}`);
        } else {
          setMsg(`「${item.name}」检测完成：${r.message}`);
        }
      } catch (e) {
        setMsg(`「${item.name}」检测中断：${e}`);
        await refreshHealth();
      } finally {
        setTestingIds((prev) => prev.filter((x) => x !== item.id));
      }
    },
    [testingAll, testingIds, refreshHealth]
  );

  const testAll = useCallback(async () => {
    if (testingAll || testingIds.length > 0 || apis.length === 0) return;
    setTestingAll(true);
    setMsg("");
    try {
      const cand = await fetchProbeCandidates();
      if (!cand.ok) {
        setMsg("一键检测已取消：当前网络搜索不可用，未获取到测试曲目（未修改任何音源状态）");
        return;
      }
      setTestingIds(apis.map((a) => a.id));
      let verified = 0;
      let withIssue = 0;
      let untested = 0;
      for (const item of apis) {
        const r = await inspectScript(item.id, cand.byLx);
        if (r.aborted) untested++;
        else if (r.ok && !r.initFailed) verified++;
        else withIssue++;
        await refreshHealth();
      }
      setMsg(
        `一键检测完成：共 ${apis.length} 个音源，${verified} 个实测可出链` +
          `${withIssue > 0 ? `，${withIssue} 个存在失效/异常（原因见各卡片）` : "，全部正常"}` +
          `${untested > 0 ? `，${untested} 个因缺少测试曲目未完成` : ""}`
      );
    } finally {
      setTestingIds([]);
      setTestingAll(false);
      await refreshHealth();
    }
  }, [testingAll, testingIds.length, refreshHealth, apis]);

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
        // 先刷新 activeId 再初始化：否则 15s 初始化期间头部仍显示旧音源名 + loading，
        // 看起来像「点的是 A，初始化的却是 B」（用户实测截图）。
        await load();
        await syncActiveRuntime(nextId);
        const finalState = runtimeStatus().state;
        setMsg(
          !nextId
            ? `已停用「${item.name}」`
            : finalState === "ready"
              ? `已启用「${item.name}」`
              : `「${item.name}」初始化失败，请查看上方错误原因或更换音源`
        );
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

  const guideOpen = guideToggled ?? apis.length === 0;

  const openGuideUrl = (target: string) => {
    void api.openExternal(target).catch((e) => {
      toast.error(`无法打开浏览器：${e}`);
    });
  };

  const copyGuideUrl = (target: string) => {
    navigator.clipboard
      .writeText(target)
      .then(() => toast.success(`已复制地址：${target}`))
      .catch(() => toast.info(target));
  };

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

      {/* ---------- 新手折叠教程：第一次去仓库拿链接 → 粘贴导入 → 启用 ---------- */}
      <div className="rounded-inner border border-white/60 bg-white/40">
        <button
          type="button"
          aria-expanded={guideOpen}
          onClick={() => setGuideToggled(!guideOpen)}
          className="flex w-full items-center gap-2 px-3 py-2.5 text-left transition-colors hover:bg-white/45"
        >
          <HelpCircle size={14} className="shrink-0 text-accent-deep" />
          <span className="min-w-0 flex-1 text-[11.5px] font-semibold text-ink">
            第一次用音源？查看新手导入教程（附音源地址）
          </span>
          <span className="shrink-0 text-[10px] text-ink-3">{guideOpen ? "收起" : "展开"}</span>
          <ChevronDown
            size={14}
            className={`shrink-0 text-ink-3 transition-transform ${guideOpen ? "rotate-180" : ""}`}
          />
        </button>

        {guideOpen && (
          <div className="border-t border-white/50 px-3 pb-3 pt-2.5 text-[10.5px] leading-relaxed text-ink-2">
            <p className="text-ink-3">
              本软件不内置音源。只需导入一个第三方洛雪（LX Music）自定义音源脚本（<code className="font-mono text-[10px]">.js</code>），就可以在线搜歌和下载。跟着下面 4 步走即可：
            </p>

            <ol className="mt-2 space-y-1.5 pl-4 list-decimal marker:font-semibold marker:text-accent-deep">
              <li>
                <span className="font-semibold text-ink">去仓库或镜像复制链接</span>：点击下方「打开镜像」（推荐，更稳定）或「打开原地址」，找到音源列表（如 ChangQing、DouBao 等，任选一个即可）。
              </li>
              <li>
                <span className="font-semibold text-ink">选一条 .js 直链</span>：在镜像站里复制该音源的「本站链接」或「加速链接」；在 GitHub 仓库里则复制第一条原始链接，打不开再换第二条「加速链接」。
              </li>
              <li>
                <span className="font-semibold text-ink">粘贴进本软件导入</span>：回到本页，把刚复制的链接粘贴到下方「在线导入」输入框，点「导入」按钮。（也可以下载 .js 文件后用「本地导入 .js」）
              </li>
              <li>
                <span className="font-semibold text-ink">启用后再去搜歌</span>：导入成功后，在下方音源卡片右侧点「启用」，看到「运行中」绿色徽标后，就可以去在线搜索里搜歌下载了。
              </li>
            </ol>

            {/* 地址与操作按钮：国内镜像与 GitHub 原地址并排两列、按钮吸底对齐 */}
            <div className="mt-2.5 grid grid-cols-2 items-stretch gap-2">
              <div className="flex flex-col rounded-[10px] border border-accent/30 bg-accent-soft/30 p-2.5">
                <span className="text-[10px] font-semibold text-accent-deep">国内镜像（推荐 · 更稳定）</span>
                <p className="mt-1 break-all font-mono text-[9.5px] font-medium leading-snug text-accent-deep">
                  {LX_SOURCE_MIRROR_URL}
                </p>
                <div className="mt-auto flex flex-wrap items-center gap-1.5 pt-2">
                  <Button size="sm" onClick={() => openGuideUrl(LX_SOURCE_MIRROR_URL)}>
                    <ExternalLink size={12} /> 打开镜像
                  </Button>
                  <Button size="sm" variant="glass" onClick={() => copyGuideUrl(LX_SOURCE_MIRROR_URL)}>
                    <Copy size={12} /> 复制链接
                  </Button>
                </div>
              </div>

              <div className="flex flex-col rounded-[10px] border border-white/70 bg-white/45 p-2.5">
                <span className="text-[10px] font-semibold text-ink-3">GitHub 原地址</span>
                <p className="mt-1 break-all font-mono text-[9.5px] font-medium leading-snug text-ink-2">
                  {LX_SOURCE_TUTORIAL_URL}
                </p>
                <div className="mt-auto flex flex-wrap items-center gap-1.5 pt-2">
                  <Button size="sm" variant="glass" onClick={() => openGuideUrl(LX_SOURCE_TUTORIAL_URL)}>
                    <ExternalLink size={12} /> 打开原地址
                  </Button>
                  <Button size="sm" variant="glass" onClick={() => copyGuideUrl(LX_SOURCE_TUTORIAL_URL)}>
                    <Copy size={12} /> 复制链接
                  </Button>
                </div>
              </div>
            </div>

            <div className="mt-2 space-y-1 text-[10px] text-ink-3">
              <p>
                <span className="font-semibold text-ink-2">常见问题：</span>导入报错时先看链接是否以 <code className="font-mono">.js</code> 结尾（要复制脚本本身的链接，不要复制 GitHub 普通网页链接）。
              </p>
              <p>镜像说明：上面镜像站是作者 README 提供的同步站点（另一备用镜像为 lx-ms.pages.dev）；镜像站里每个音源都直接列出可导入的 .js 链接，复制后粘贴到下方「在线导入」即可。</p>
              <p>以后某个音源搜不到歌或提示初始化失败，通常是上游接口变动，换另一个音源链接导入并启用即可。</p>
            </div>
          </div>
        )}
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
          <div className="flex flex-wrap items-center justify-between gap-2 px-0.5">
            <span className="text-[10px] text-ink-3">
              健康状态仅在此处标注，不弹窗；失效脚本下载时仍会自动尝试内置兜底
            </span>
            <Button
              size="sm"
              variant="glass"
              disabled={busy || testingAll || testingIds.length > 0}
              onClick={() => void testAll()}
              title="逐个用独立沙箱实测全部已导入脚本（顺序执行，不切换当前启用音源）"
            >
              <Activity size={12} /> {testingAll ? "正在检测全部…" : "一键检测全部"}
            </Button>
          </div>
          {apis.map((item) => {
            const isActive = state?.activeId === item.id;
            const deleting = confirmDelete === item.id;
            const isTesting = testingAll || testingIds.includes(item.id);
            const hv = describeScriptHealth(isActive, rt, healthMap[item.id], isTesting);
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
                  <div className="min-w-0 flex-1">
                    <p className="flex flex-wrap items-center gap-1.5 text-[11.5px] font-semibold text-ink">
                      <span className="truncate">{item.name || "未命名音源"}</span>
                      {item.version && <Badge tone="muted">v{item.version}</Badge>}
                      <Badge tone={hv.tone} title={hv.reason}>{hv.label}</Badge>
                    </p>
                    {item.description && (
                      <p className="mt-0.5 line-clamp-2 text-[10px] text-ink-2">{item.description}</p>
                    )}
                    {hv.reason && (
                      <p
                        title={hv.reason}
                        className={`mt-1 text-[10px] leading-snug ${
                          hv.severity === "danger"
                            ? "text-[#B71F35]"
                            : hv.severity === "warn"
                              ? "text-[#A0560F]"
                              : hv.severity === "ok"
                                ? "text-[#0F7B5E]"
                                : "text-ink-3"
                        }`}
                      >
                        {hv.reason}
                      </p>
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
                      variant="ghost"
                      disabled={busy || testingAll || testingIds.includes(item.id)}
                      onClick={() => void testOne(item)}
                      title="用独立沙箱实测该脚本取链与音频链接（不切换启用状态，不影响正在播放/下载）"
                    >
                      <Activity size={12} /> {testingIds.includes(item.id) && !testingAll ? "检测中" : "检测"}
                    </Button>
                    <Button
                      size="sm"
                      variant={isActive ? "ghost" : "glass"}
                      disabled={busy || isTesting}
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
