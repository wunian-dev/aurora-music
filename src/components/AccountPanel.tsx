import { AnimatePresence, motion } from "framer-motion";
import {
  CheckCircle2,
  ChevronDown,
  ExternalLink,
  Info,
  KeyRound,
  Loader2,
  LogOut,
  QrCode,
  ShieldCheck,
  TriangleAlert,
} from "lucide-react";
import { listen } from "@tauri-apps/api/event";
import { useCallback, useEffect, useState } from "react";
import { api } from "@/lib/api";
import type { CredentialStatus } from "@/lib/types";
import { cn } from "@/lib/utils";
import { toast } from "@/store/toast";
import { Button } from "./ui/Button";

/**
 * 音源账号面板 —— 支持「软件内扫码自动登录」为主、「手动填写 Cookie」为备用。
 *
 * 一键扫码登录方案（`login_browser.rs`）已针对旧版 `<iframe>` 内嵌失败的三个原因做了规避：
 * 1. 反嵌入：使用 Tauri 原生顶层 WebView2 窗口直接加载官方登录页（`top === self`，非 iframe 嵌入），
 *    不会触发 `X-Frame-Options` / `top.location` 反嵌入白屏。
 * 2. Cookie 死锁：所有 `cookies()` 调用都放在**独立后台线程**执行（绝不在同步命令/主线程里调），
 *    主线程消息泵正常响应，避开 wry#583。
 * 3. 跨子域：一次读取独立 WebView2 Profile 下的全部 Cookie（含 HttpOnly），按严格域名后缀筛选合并。
 *
 * 约束保持不变：
 * 1. **凭据只写不读** —— 前端只拿到脱敏摘要；扫码 Cookie 由后端直接写入系统凭据库，不经过前端 JS。
 * 2. 未登录不是错误状态，只是「用不了 VIP 曲目」。
 * 3. 凭据落系统凭据管理器；它不可用时明确告知「仅本次运行有效」。
 */
export function AccountPanel() {
  const [list, setList] = useState<CredentialStatus[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [draft, setDraft] = useState<Record<string, string>>({});
  const [account, setAccount] = useState("");
  const [saving, setSaving] = useState(false);
  /** 正在展开手动填写的平台 */
  const [manual, setManual] = useState<string | null>(null);
  /** 正在弹出登录窗口并等待扫码的平台集合 */
  const [loggingIn, setLoggingIn] = useState<Set<string>>(new Set());
  /** 登录各阶段的提示文字（等待扫码 → 已获取信息核验中 → 完成） */
  const [loginStage, setLoginStage] = useState<Record<string, string>>({});
  // 切换平台时清空上一份草稿，防止把 A 平台的 Cookie/备注提交给 B 平台
  const openManual = (platform: string) => {
    setDraft({});
    setAccount("");
    setManual((cur) => (cur === platform ? cur : platform));
  };

  const load = useCallback(async () => {
    try {
      setList(await api.credentialStatus());
      setError("");
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  // 订阅后端登录窗口监听线程的状态事件（成功自动写库后实时刷新账号卡片）
  useEffect(() => {
    let disposed = false;
    let unsub: (() => void) | null = null;
    listen<{ platform: string; state: string; message: string }>(
      "credential-login-changed",
      (e) => {
        if (disposed) return;
        const { platform, state, message } = e.payload;
        if (state === "waiting" || state === "verifying") {
          setLoggingIn((prev) => {
            const next = new Set(prev);
            next.add(platform);
            return next;
          });
          setLoginStage((prev) => ({
            ...prev,
            [platform]:
              state === "verifying"
                ? message.includes("已获取")
                  ? "已获取信息，核验中…"
                  : "已获取信息…"
                : "等待扫码…",
          }));
          return;
        }
        // success / cancelled / timeout / error → 结束等待态并刷新凭据状态
        setLoggingIn((prev) => {
          const next = new Set(prev);
          next.delete(platform);
          return next;
        });
        setLoginStage((prev) => {
          const next = { ...prev };
          delete next[platform];
          return next;
        });
        void load();
        if (state === "success") {
          toast.success(message || `${platformName(platform)} 登录成功`);
        } else if (state === "timeout" || state === "error") {
          toast.error(message);
        } else if (state === "cancelled") {
          toast.info(message || "已取消登录");
        }
      }
    )
      .then((fn) => {
        if (disposed) fn();
        else unsub = fn;
      })
      .catch(() => {}); // 浏览器预览环境无 Tauri 事件桥，静默忽略
    return () => {
      disposed = true;
      unsub?.();
    };
  }, [load]);

  const startWebLogin = async (platform: string) => {
    try {
      setLoggingIn((prev) => {
        const next = new Set(prev);
        next.add(platform);
        return next;
      });
      const active = await api.credentialLoginOpen(platform);
      setLoggingIn(new Set(active));
      toast.info(`已打开${platformName(platform)}官方登录窗口，扫码确认后将自动登录`);
    } catch (e) {
      setLoggingIn((prev) => {
        const next = new Set(prev);
        next.delete(platform);
        return next;
      });
      toast.error(`打开登录窗口失败：${e}`);
    }
  };

  const cancelWebLogin = async (platform: string) => {
    try {
      const active = await api.credentialLoginCancel(platform);
      setLoggingIn(new Set(active));
      setLoginStage((prev) => {
        const next = { ...prev };
        delete next[platform];
        return next;
      });
    } catch (e) {
      toast.error(`取消登录失败：${e}`);
    }
  };

  const save = async (platform: string) => {
    setSaving(true);
    try {
      const next = await api.credentialSave(platform, account, draft);
      setList(next);
      setManual(null);
      setDraft({});
      setAccount("");
      const st = next.find((s) => s.platform === platform);
      toast.success(
        st?.vaultError ? "已登录（仅本次运行有效）" : `已保存 ${platformName(platform)} 登录信息`
      );
    } catch (e) {
      toast.error(`保存失败：${e}`);
    } finally {
      setSaving(false);
    }
  };

  const clear = async (platform: string) => {
    try {
      setList(await api.credentialClear(platform));
      toast.info(`已退出 ${platformName(platform)}`);
    } catch (e) {
      toast.error(`退出失败：${e}`);
    }
  };

  if (loading) {
    return (
      <div className="flex items-center justify-center gap-2 py-10 text-[11.5px] text-ink-3">
        <Loader2 size={13} className="animate-spin" /> 读取登录状态…
      </div>
    );
  }

  const vaultErr = list.find((s) => s.vaultError)?.vaultError;

  return (
    <div className="space-y-2.5">
      <div className="flex items-start gap-2 rounded-inner border border-white/60 bg-white/40 p-3">
        <ShieldCheck size={14} className="mt-0.5 shrink-0 text-accent-deep" />
        <p className="text-[10.5px] leading-relaxed text-ink-3">
          点击「<strong className="text-ink-2">扫码登录</strong>」会在软件内弹出官方登录窗口，扫码确认后<strong className="text-ink-2">自动读取登录状态并写回</strong>，无需手动复制 Cookie。登录信息保存在<strong className="text-ink-2">系统凭据管理器</strong>中，不会上传或共享。
        </p>
      </div>

      {vaultErr && (
        <div className="flex items-start gap-2 rounded-ctl bg-[rgba(192,138,46,0.13)] px-3 py-2 text-[10.5px] leading-relaxed text-[#8A6114]">
          <TriangleAlert size={12} className="mt-0.5 shrink-0" />
          {vaultErr}
        </div>
      )}

      {error && (
        <div className="rounded-ctl bg-[rgba(240,67,92,0.1)] px-3 py-2 text-[11px] text-[#B71F35]">
          {error}
        </div>
      )}

      {list.map((p) => (
        <div
          key={p.platform}
          className="rounded-inner border border-white/60 bg-white/40 p-3"
        >
          <div className="flex items-center gap-2">
            <span
              className={cn(
                "h-1.5 w-1.5 shrink-0 rounded-full",
                p.loggedIn ? "bg-[#11A67F]" : "bg-[rgba(120,126,180,0.6)]"
              )}
            />
            <p className="text-[12px] font-semibold text-ink">{platformName(p.platform)}</p>
            {p.loggedIn && (
              <span className="pill h-[18px] px-1.5 text-[9.5px]">
                <CheckCircle2 size={9} /> {p.summary}
              </span>
            )}
            <div className="ml-auto flex shrink-0 items-center gap-1.5">
              {loggingIn.has(p.platform) ? (
                <>
                  <span className="flex items-center gap-1 whitespace-nowrap rounded-[8px] bg-accent/10 px-2 py-1 text-[10.5px] font-medium text-accent-deep">
                    <Loader2 size={11} className="animate-spin" /> {loginStage[p.platform] ?? "等待扫码…"}
                  </span>
                  <Button variant="ghost" size="xs" onClick={() => void cancelWebLogin(p.platform)}>
                    取消
                  </Button>
                </>
              ) : p.loggedIn ? (
                <>
                  <Button variant="soft" size="xs" onClick={() => void startWebLogin(p.platform)}>
                    <QrCode size={11} /> 扫码换号
                  </Button>
                  <Button variant="ghost" size="xs" onClick={() => openManual(p.platform)}>
                    <KeyRound size={11} /> 手动
                  </Button>
                  <Button variant="danger" size="xs" onClick={() => void clear(p.platform)}>
                    <LogOut size={11} /> 退出
                  </Button>
                </>
              ) : (
                <>
                  <Button variant="soft" size="xs" onClick={() => void startWebLogin(p.platform)}>
                    <QrCode size={11} /> 扫码登录
                  </Button>
                  <Button variant="ghost" size="xs" onClick={() => openManual(p.platform)}>
                    <KeyRound size={11} /> 手动
                  </Button>
                </>
              )}
            </div>
          </div>

          <p className="mt-1 text-[10.5px] text-ink-3">{p.unlockHint}</p>

          <AnimatePresence initial={false}>
            {manual === p.platform && (
              <motion.div
                initial={{ height: 0, opacity: 0 }}
                animate={{ height: "auto", opacity: 1 }}
                exit={{ height: 0, opacity: 0 }}
                transition={{ duration: 0.22, ease: [0.22, 1, 0.36, 1] }}
                className="overflow-hidden"
              >
                <div className="mt-2.5 space-y-2 border-t border-[var(--line)] pt-2.5">
                  <HowToGet status={p} />
                  {p.requiredFields.map((f) => (
                    <label key={f.key} className="block">
                      <span className="mb-1 block text-[10.5px] font-semibold text-ink-2">
                        {f.label}
                      </span>
                      <input
                        type={f.secret ? "password" : "text"}
                        autoComplete="off"
                        spellCheck={false}
                        value={draft[f.key] ?? ""}
                        onChange={(e) =>
                          setDraft((d) => ({ ...d, [f.key]: e.target.value }))
                        }
                        placeholder={f.placeholder}
                        className="w-full rounded-[10px] bg-white/75 px-2.5 py-2 text-[11.5px] font-medium text-ink outline-none ring-1 ring-white/80 placeholder:text-[10.5px] placeholder:text-ink-3 focus:ring-2 focus:ring-[var(--accent-soft)]"
                      />
                    </label>
                  ))}
                  <label className="block">
                    <span className="mb-1 block text-[10.5px] font-semibold text-ink-2">
                      账号备注<span className="ml-1 font-normal text-ink-3">（可选，仅用于回显）</span>
                    </span>
                    <input
                      value={account}
                      onChange={(e) => setAccount(e.target.value)}
                      placeholder="例如 QQ 号或昵称"
                      className="w-full rounded-[10px] bg-white/75 px-2.5 py-2 text-[11.5px] font-medium text-ink outline-none ring-1 ring-white/80 placeholder:text-[10.5px] placeholder:text-ink-3 focus:ring-2 focus:ring-[var(--accent-soft)]"
                    />
                  </label>
                  <div className="flex items-center justify-end gap-2 pt-0.5">
                    <Button
                      variant="ghost"
                      size="xs"
                      onClick={() => {
                        setManual(null);
                        setDraft({});
                        setAccount("");
                      }}
                    >
                      取消
                    </Button>
                    <Button
                      variant="accent"
                      size="xs"
                      disabled={saving || Object.values(draft).every((v) => !v.trim())}
                      onClick={() => void save(p.platform)}
                    >
                      {saving ? <Loader2 size={11} className="animate-spin" /> : "保存登录"}
                    </Button>
                  </div>
                </div>
              </motion.div>
            )}
          </AnimatePresence>
        </div>
      ))}
    </div>
  );
}

/**
 * 手动获取凭据的引导。
 *
 * 步骤由后端下发（`CredentialStatus.steps`），前端只负责渲染 ——
 * 平台页面结构一变，改 Rust 一处即可，不用动这里。
 *
 * 默认收起（用户点「手动」进入手动 Cookie 模式时再按需展开，避免喧宾夺主）。
 */
function HowToGet({ status }: { status: CredentialStatus }) {
  const [open, setOpen] = useState(false);
  if (status.steps.length === 0) return null;

  const openSite = () => {
    if (!status.loginUrl) return;
    // 🔴 不能用 window.open：Tauri 的 WebView2 会拦截脚本弹窗，
    // 表现为「点了完全没反应」。必须走后端调系统浏览器。
    void api
      .openExternal(status.loginUrl)
      .catch((e) => toast.error(`打开浏览器失败：${e}`));
  };

  return (
    <div className="rounded-[12px] bg-[var(--accent-soft)]/45 p-2.5">
      <div className="flex items-center gap-1.5">
        <button
          onClick={() => setOpen((v) => !v)}
          className="flex min-w-0 flex-1 items-center gap-1.5 text-left"
        >
          <Info size={11} className="shrink-0 text-accent-deep" />
          <span className="text-[10.5px] font-semibold text-accent-deep">
            怎么获取？{status.steps.length} 步
          </span>
          <ChevronDown
            size={11}
            className={cn(
              "shrink-0 text-accent-deep/70 transition-transform duration-200",
              open && "rotate-180"
            )}
          />
        </button>
        {status.loginUrl && (
          <Button variant="glass" size="xs" className="shrink-0" onClick={openSite}>
            <ExternalLink size={10} /> 打开登录页
          </Button>
        )}
      </div>

      <AnimatePresence initial={false}>
        {open && (
          <motion.ol
            initial={{ height: 0, opacity: 0 }}
            animate={{ height: "auto", opacity: 1 }}
            exit={{ height: 0, opacity: 0 }}
            transition={{ duration: 0.2, ease: [0.22, 1, 0.36, 1] }}
            className="overflow-hidden"
          >
            <div className="mt-2 space-y-1.5">
              {status.steps.map((step, i) => (
                <li key={i} className="flex items-start gap-2">
                  <span className="mt-[1px] flex h-[15px] w-[15px] shrink-0 items-center justify-center rounded-full bg-white/85 text-[8.5px] font-bold text-accent-deep">
                    {i + 1}
                  </span>
                  <span className="text-[10.5px] leading-[1.65] text-ink-2">
                    {step.text}
                    {step.key && (
                      <code className="ml-1 rounded-[4px] bg-white/90 px-1 py-[1px] text-[10px] font-semibold text-accent-deep">
                        {step.key}
                      </code>
                    )}
                  </span>
                </li>
              ))}
            </div>
            {status.note && (
              <p className="mt-1.5 border-t border-white/50 pt-1.5 text-[9.5px] leading-relaxed text-ink-3">
                {status.note}
              </p>
            )}
          </motion.ol>
        )}
      </AnimatePresence>
    </div>
  );
}

function platformName(key: string) {
  return key === "netease" ? "网易云音乐" : key === "kugou" ? "酷狗音乐" : key === "qqmusic" ? "QQ 音乐" : key;
}
