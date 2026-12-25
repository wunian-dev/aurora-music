import { useCallback, useEffect, useRef, useState } from "react";
import {
  AlertTriangle,
  CheckCircle2,
  ClipboardCopy,
  Stethoscope,
  Wifi,
  WifiOff,
  XCircle,
} from "lucide-react";
import { api } from "@/lib/api";
import type { DiagnoseResult, EndpointInfo } from "@/lib/types";
import { Button } from "./ui/Button";
import { Badge } from "./ui/Badge";

/**
 * 「下载不工作」诊断面板。
 *
 * ## 定位（2026-12-14 用户拍板：方案 B）
 *
 * 普通用户来这里一定是**「下载坏了」**，而不是「我想改配置」。
 * 所以入口是「一键诊断」，不是「编辑 JSON」。
 *
 * ## 诊断分层是这个面板的核心
 *
 * 实测数据表明，用户「下载不了」的真实原因分布是：
 *
 * | 原因 | 占比 | 该做什么 |
 * |---|---|---|
 * | 没登录 / 要会员 | 绝大多数 | 去「账号」页填 Cookie |
 * | 该平台没版权 | 少数 | 换个平台 |
 * | 接口地址失效 | 极罕见 | 才算规则问题 |
 *
 * 所以结论必须**指向真正的原因**，而不是笼统说「规则有问题」。
 *
 * ## 开发者功能放在页面最底部
 *
 * 改 JSON 能修的故障（路径变更）一年也未必发生一次，而改错会导致
 * 搜索全挂 —— 所以放在最底部、弱样式，普通用户不会注意到。
 * 但入口是**明确可点**的按钮，不搞连点这种难发现又难触发的隐藏门。
 */
export function SnifferRulesPanel() {
  const [result, setResult] = useState<DiagnoseResult | null>(null);
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState("");
  const [keyword, setKeyword] = useState("周杰伦");

  const [devOpen, setDevOpen] = useState(false);

  // 开发者视图的数据
  const [endpoints, setEndpoints] = useState<EndpointInfo[]>([]);
  const [text, setText] = useState("");
  const [errors, setErrors] = useState<string[]>([]);

  const loadDev = useCallback(() => {
    Promise.all([api.snifferRulesGet(), api.snifferEndpoints()])
      .then(([r, e]) => {
        setEndpoints(e.endpoints);
        setText(r.userText || JSON.stringify(r.effective, null, 2));
      })
      .catch((err) => setMsg(`读取规则失败: ${err}`));
  }, []);

  useEffect(() => {
    if (devOpen) loadDev();
  }, [devOpen, loadDev]);

  /** 展开开发者视图后，把滚动容器滚到底，保证「收起开发者功能」可见 */
  const devBtnRef = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!devOpen) return;
    // 等一帧让布局稳定，再滚到按钮位置
    const id = requestAnimationFrame(() => {
      devBtnRef.current?.scrollIntoView({ block: "nearest", behavior: "smooth" });
    });
    return () => cancelAnimationFrame(id);
  }, [devOpen]);

  const diagnose = useCallback(async () => {
    setBusy(true);
    setMsg("");
    try {
      const r = await api.snifferDiagnose(keyword.trim() || undefined);
      setResult(r);
    } catch (e) {
      setMsg(`诊断失败: ${e}`);
    } finally {
      setBusy(false);
    }
  }, [keyword]);

  const copyReport = useCallback(async () => {
    if (!result) return;
    try {
      await navigator.clipboard.writeText(result.report);
      setMsg("诊断报告已复制，可以直接粘贴给开发者");
    } catch {
      setMsg("复制失败，请手动选中报告文本");
    }
  }, [result]);

  const saveRules = useCallback(async () => {
    setBusy(true);
    setMsg("正在实测连通性（会真实搜索一次）…");
    try {
      const check = await api.snifferRulesValidate(text);
      if (!check.ok) {
        setErrors(check.errors);
        setMsg("语法校验失败，未保存");
        return;
      }
      await api.snifferRulesSet(text, { probeKeyword: keyword.trim() || undefined });
      setErrors([]);
      setMsg("已保存并立即生效（保存前已实测通过）");
    } catch (e) {
      setMsg(`未保存：${e}`);
    } finally {
      setBusy(false);
    }
  }, [text, keyword]);

  const overriddenCount = endpoints.filter((e) => e.overridden).length;

  // 分层对应的视觉
  const layerStyle = (layer: DiagnoseResult["layer"]) =>
    layer === "search-ok"
      ? {
          icon: CheckCircle2,
          color: "text-[#11A67F]",
          bg: "bg-[#11A67F]/5",
          border: "border-[#11A67F]/30",
        }
      : layer === "search-empty"
        ? {
            icon: AlertTriangle,
            color: "text-[#8A5D00]",
            bg: "bg-[#F0A81E]/8",
            border: "border-[#F0A81E]/30",
          }
        : {
            icon: XCircle,
            color: "text-[#B71F35]",
            bg: "bg-[#F0435C]/5",
            border: "border-[#F0435C]/30",
          };

  return (
    // 🔴 用 flex-col + min-h-full 让最底部的「开发者功能」真正触底。
    //
    //    父级（SettingsDialog 内容层）用了 `h-full flex-col`，height 是确定值，
    //    这里的 min-height:100% 才能解析成功；`mt-auto` 才能吃掉剩余空间。
    //    内容超长时自然增高，由外层 overflow-y-auto 滚动，不会被压扁。
    <div className="flex min-h-full flex-col gap-3">
      {/* ---------- 头部 ---------- */}
      <div className="rounded-inner border border-white/60 bg-white/40 p-3">
        <div className="flex items-center justify-between">
          <p className="flex items-center gap-1.5 text-[12px] font-semibold text-ink">
            <Stethoscope size={13} className="text-[#11A67F]" />
            嗅探检测
          </p>
          {devOpen && <Badge tone="accent">开发者功能已展开</Badge>}
        </div>
        <p className="mt-1 text-[10.5px] leading-relaxed text-ink-3">
          下载不出声、搜不到歌时，点下方一键检测三个平台。
        </p>
      </div>

      {/* ---------- 关键词 + 诊断按钮 ---------- */}
      <div className="rounded-inner border border-white/60 bg-white/40 p-3">
        <div className="flex items-center gap-1.5">
          <input
            value={keyword}
            onChange={(e) => setKeyword(e.target.value)}
            onKeyDown={(e) => e.key === "Enter" && !busy && diagnose()}
            placeholder="用来测试的歌名或歌手"
            className="min-w-0 flex-1 rounded-btn border border-white/60 bg-white/60 px-2.5 py-1.5 text-[11px] text-ink outline-none"
          />
          <Button size="sm" onClick={diagnose} disabled={busy}>
            {busy ? "检测中…" : "一键检测"}
          </Button>
        </div>
        <p className="mt-1 text-[10px] text-ink-3">
          用常见歌手名（如「周杰伦」）更容易测出真实状态。
        </p>
      </div>

      {/* ---------- 诊断结果（分层引导） ---------- */}
      {result && (
        <div
          className={`rounded-inner border p-3 ${layerStyle(result.layer).border} ${
            layerStyle(result.layer).bg
          }`}
        >
          {(() => {
            const { icon: Icon, color } = layerStyle(result.layer);
            return (
              <>
                <p className={`flex items-start gap-1.5 text-[11.5px] font-medium ${color}`}>
                  <Icon size={13} className="mt-0.5 shrink-0" />
                  {result.verdict}
                </p>
                <p className="mt-1.5 text-[10.5px] leading-relaxed text-ink-2">{result.hint}</p>
              </>
            );
          })()}

          {/* 每平台状态 */}
          <div className="mt-2 space-y-1">
            {result.platforms.map((p) => (
              <div key={p.sourceId} className="flex items-center gap-1.5 text-[10.5px]">
                {p.state === "ok" && p.count > 0 ? (
                  <Wifi size={11} className="shrink-0 text-[#11A67F]" />
                ) : p.state === "empty" ? (
                  <AlertTriangle size={11} className="shrink-0 text-[#8A5D00]" />
                ) : (
                  <WifiOff size={11} className="shrink-0 text-[#B71F35]" />
                )}
                <span className="w-16 shrink-0 text-ink">{p.sourceName}</span>
                <span className="text-ink-3">{p.stateLabel}</span>
                {p.count > 0 && <span className="text-ink-3">· {p.count} 条</span>}
                {p.elapsedMs > 0 && <span className="text-ink-3/70">· {p.elapsedMs}ms</span>}
              </div>
            ))}
          </div>

          {/* 只剩需要发报告的情况才显示复制按钮 */}
          {result.layer !== "search-ok" && (
            <div className="mt-2 flex gap-1.5">
              <Button size="sm" variant="ghost" onClick={copyReport}>
                <ClipboardCopy size={12} /> 复制诊断报告
              </Button>
            </div>
          )}
        </div>
      )}

      {msg && (() => {
        const isErr = /失败|错误|异常|不可用|拒绝|无效|不通过/.test(msg);
        return (
          <p className={`flex items-start gap-1.5 text-[10.5px] ${isErr ? "text-[#B71F35]" : "text-ink-2"}`}>
            {isErr
              ? <AlertTriangle size={12} className="mt-0.5 shrink-0 text-[#D43B48]" />
              : <CheckCircle2 size={12} className="mt-0.5 shrink-0 text-[#11A67F]" />}
            {msg}
          </p>
        );
      })()}

      {/* ---------- 底部区（mt-auto 触底；展开时内容在按钮上方） ---------- */}
      <div className="mt-auto space-y-2 pt-1">
        {/* 开发者视图：展开时出现在按钮**上方**，把按钮往下推 */}
        {devOpen && (
          <div className="space-y-2 rounded-inner border border-[#F0A81E]/40 bg-[#F0A81E]/5 p-3">
            <div className="flex items-center justify-between">
              <p className="flex items-center gap-1.5 text-[11px] font-semibold text-[#8A5D00]">
                <AlertTriangle size={12} />
                开发者选项
              </p>
              {overriddenCount > 0 && <Badge tone="accent">{overriddenCount} 项已改</Badge>}
            </div>

            <p className="text-[10px] leading-relaxed text-ink-2">
              改错会导致搜索或下载失效。保存前会强制实测一次。配置文件：
              <code className="font-mono text-[9.5px]">
                %APPDATA%/com.fiveyears.auroramusic/sniffer-rules.json
              </code>
            </p>

            {/* 端点清单（只读速查） */}
            {endpoints.length > 0 && (
            <details className="rounded-btn bg-white/50 px-2 py-1.5">
              <summary className="cursor-pointer text-[10.5px] text-ink-2">
                当前端点（{endpoints.length} 个，点开查看）
              </summary>
              <div className="mt-1.5 space-y-1">
                {endpoints.map((ep) => (
                  <div key={`${ep.platform}.${ep.name}`} className="text-[9.5px]">
                    <span className="text-ink">
                      {ep.platform}.{ep.name}
                    </span>
                    {ep.overridden && <span className="ml-1 text-[#8A5D00]">（已改）</span>}
                    <p className="truncate font-mono text-ink-3" title={ep.value}>
                      {ep.value || "（空）"}
                    </p>
                  </div>
                ))}
              </div>
            </details>
          )}

          <textarea
            value={text}
            onChange={(e) => setText(e.target.value)}
            spellCheck={false}
            className="h-40 w-full resize-none rounded-inner border border-white/60 bg-white/55 p-2.5 font-mono text-[10px] leading-relaxed text-ink outline-none focus:border-accent/50"
            placeholder="规则 JSON（只写要改的字段即可）"
          />

          {errors.length > 0 && (
            <div className="rounded-inner border border-[#F0435C]/30 bg-[#F0435C]/5 p-2">
              {errors.map((e, i) => (
                <p key={i} className="flex items-start gap-1.5 text-[10px] text-[#B71F35]">
                  <AlertTriangle size={11} className="mt-0.5 shrink-0" />
                  {e}
                </p>
              ))}
            </div>
          )}

          <div className="flex flex-wrap gap-1.5">
            <Button size="sm" onClick={saveRules} disabled={busy}>
              校验并保存
            </Button>
            <Button
              size="sm"
              variant="ghost"
              disabled={busy}
              onClick={async () => {
                setBusy(true);
                try {
                  await api.snifferRulesReset();
                  setMsg("已恢复内置默认规则");
                  loadDev();
                } catch (e) {
                  setMsg(`恢复失败: ${e}`);
                } finally {
                  setBusy(false);
                }
              }}
            >
              恢复默认
            </Button>
          </div>
          {/* 底部留白：给 sticky 的「收起开发者功能」让位，避免遮挡按钮 */}
          <div className="h-2" />
          </div>
        )}

        {/* 入口：收起态贴容器底部，平时只显示文字（无边框），
            鼠标 hover 才浮现白色胶囊底；展开态在开发者视图下方。
            外层用 flex 居中 —— button 自身是 w-fit，在 block 容器里 mx-auto
            不会居中，得靠父级 justify-center。 */}
        <div className="flex justify-center">
          <button
            ref={devBtnRef}
            onClick={() => setDevOpen((v) => !v)}
            className="rounded-full px-3 py-1 text-[10px] font-medium text-ink-3/70 transition-colors hover:bg-white hover:text-ink-2 hover:shadow-[0_8px_18px_-12px_rgba(30,32,80,0.5)]"
          >
            {devOpen ? "收起开发者功能" : "开发者功能"}
          </button>
        </div>
      </div>
    </div>
  );
}
