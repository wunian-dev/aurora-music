import appIcon from "@/assets/app-icon.png";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { emit, listen } from "@tauri-apps/api/event";
import { Minus, Scaling, Square, X } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { useApp } from "@/store/app";
import { usePlayer } from "@/store/player";
import { useSettings } from "@/store/settings";
import { toast } from "@/store/toast";
import { useUpdateCache } from "@/store/updateCache";
import { api } from "@/lib/api";
import type { UpdateCheck } from "@/lib/types";
import { AnchorPopover } from "./ui/AnchorPopover";
import { UpdateNotice, setCachedUpdate, useUpdateDlState } from "./UpdateNotice";
import { Button } from "./ui/Button";

export function TitleBar() {
  const songCount = useApp((s) => s.songs.length);
  const playlistCount = useApp((s) => s.playlists.length);
  const playing = usePlayer((s) => s.playing);
  const [maximized, setMaximized] = useState(false);

  /** 有新版本时非空；点击品牌区弹出提示 */
  const [update, setUpdate] = useState<UpdateCheck | null>(null);
  const [noticeOpen, setNoticeOpen] = useState(false);
  const updateDl = useUpdateDlState();
  // 下载完成但用户还没打开过提示 → 红点提醒；打开提示后清除
  const [dlAck, setDlAck] = useState(false);
  const dlDoneUnseen = updateDl.state === "done" && !dlAck;
  // 自定义音源 updateAlert 的提示（独立于软件版本更新）
  const [srcAlert, setSrcAlert] = useState<{ name: string; log: string; updateUrl: string } | null>(null);
  const [srcNoticeOpen, setSrcNoticeOpen] = useState(true);
  // 用 state 存锚点 DOM（回调 ref）：update 首次非空时按钮才挂载，
  // 若只传 ref.current 会在首帧拿到 null 且不再重渲染，导致弹窗定位不到品牌区。
  const [brandAnchor, setBrandAnchor] = useState<HTMLButtonElement | null>(null);

  /** 新版本提示是否已读（点开过弹窗 → 停止呼吸光晕）。按版本号存，新版本会重新呼吸。 */
  const [updateSeen, setUpdateSeen] = useState(false);
  // 有新版本时：从 localStorage 读「这一版的提示是否已读过」
  useEffect(() => {
    if (!update || update.check !== "update") return;
    try {
      const seen = localStorage.getItem(`updateSeen:${update.latest}`) === "1";
      setUpdateSeen(seen);
    } catch {
      setUpdateSeen(false);
    }
  }, [update]);

  /** 有新版本时只更新左上角品牌区胶囊与缓存，不自动弹窗（2026-12-26 用户拍板：左上角提示够显眼）。 */
  const applyIncomingUpdate = useCallback((p: UpdateCheck | null | undefined) => {
    if (!p || p.check !== "update" || !p.latest) return;
    // 双保险比较 latest > current，挡「exe 是旧版、源码是新版」的错位误报
    if (p.current && compareSemver(p.latest, p.current) <= 0) return;
    const latest = p.latest;
    setUpdate((prev) =>
      prev && prev.check === "update" && prev.latest === latest && prev.notesFull === p.notesFull
        ? prev
        : p
    );
    setCachedUpdate(p);
  }, []);

  // 后端冷启动/24h 后台复查/手动检查查到了新版本会推这个事件（左上角亮胶囊）
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void listen<UpdateCheck>("update-available", (e) => {
      const p = e.payload;
      void api.nativeLog(
        `update-available 收到: check=${p?.check} latest=${(p as { latest?: string })?.latest} current=${(p as { current?: string })?.current}`
      ).catch(() => {});
      applyIncomingUpdate(p);
    }).then((fn) => {
      // listen 是异步 Promise：若 cleanup 发生在 Promise resolve 前，需立即解绑避免监听器泄漏
      if (disposed) fn();
      else unlisten = fn;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [applyIncomingUpdate]);

  // 本地缓存 / update-cache-changed 快照同步：断网或 304 时也能靠本地已知新版点亮左上角胶囊。
  const storePending = useUpdateCache((s) => s.pendingUpdate);
  useEffect(() => {
    applyIncomingUpdate(storePending);
  }, [storePending, applyIncomingUpdate]);

  useEffect(() => {
    const win = getCurrentWindow();
    let unlisten: (() => void) | undefined;
    void win.isMaximized().then(setMaximized).catch(() => {});
    void win
      .onResized(() => {
        void win.isMaximized().then(setMaximized).catch(() => {});
      })
      .then((fn) => {
        unlisten = fn;
      });
    return () => unlisten?.();
  }, []);

  // 自定义音源 updateAlert：轮询后端取待展示提示（只取一次，取到就弹）
  useEffect(() => {
    let stopped = false;
    const timer = window.setInterval(() => {
      void api
        .sourcesAlertTake()
        .then((a) => {
          if (!stopped && a) {
            setSrcAlert(a);
            setSrcNoticeOpen(true);
          }
        })
        .catch(() => {});
    }, 4000);
    return () => {
      stopped = true;
      window.clearInterval(timer);
    };
  }, []);

  const win = () => getCurrentWindow();

  /** 一键恢复默认窗口尺寸（1490×960 居中并写回尺寸记忆，最大化状态也能一键还原） */
  const resetWindowSize = async () => {
    try {
      await api.resetMainWindowSize();
    } catch (e) {
      console.warn("[TitleBar] 恢复默认窗口尺寸失败", e);
      toast.error(`恢复默认窗口尺寸失败：${e instanceof Error ? e.message : String(e)}`);
    }
  };

  return (
    <header
      data-tauri-drag-region
      data-titlebar
      className="relative z-30 flex h-[46px] shrink-0 items-center gap-3 px-3"
    >
      <div data-tauri-drag-region className="flex flex-1 items-center gap-2.5 pl-1">
        {/* 用真实的 App 图标，不要用渐变方块画占位 —— 那和桌面快捷方式上的
            图标对不上，用户会以为是两个软件。 */}
        <img
          data-tauri-drag-region
          src={appIcon}
          alt=""
          draggable={false}
          className="h-[26px] w-[26px] shrink-0 rounded-[7px] object-contain"
        />
        <div data-tauri-drag-region className="leading-none">
          {/* 品牌区：有新版本时可点击弹出提示；没有更新时是纯文字（不可点） */}
          {update ? (
            <button
              ref={setBrandAnchor}
              data-popover-anchor
              onClick={() => {
                setNoticeOpen((v) => {
                  if (!v) {
                    setDlAck(true);
                    // 点开即已读：停止呼吸光晕，并记住这一版（换新版本会重新呼吸）
                    if (update.check === "update" && update.latest) {
                      try {
                        localStorage.setItem(`updateSeen:${update.latest}`, "1");
                      } catch {
                        /* localStorage 不可用时忽略 */
                      }
                    }
                    setUpdateSeen(true);
                  }
                  return !v;
                });
              }}
              title={`发现新版本 ${update.check === "update" ? update.latest : ""}，点击查看`}
              className="group flex items-center gap-2"
            >
              <span className="text-[13px] font-semibold tracking-tight text-ink">
                Aurora Music
              </span>
              {/* 6px 小圆点实测几乎看不见（用户截图确认），改成带文字的胶囊。
                  白点去掉：它和「新」字挤在一起像脏点，文字本身已经说明了意思。
                  2026-12-24：加「呼吸光晕」（update-badge）——外层 blur 光晕缓慢扩散，
                  胶囊本体极轻 scale，不做颜色闪烁；点开后加 is-seen 停止呼吸（已读）。 */}
              <span
                className={`relative rounded-full bg-accent px-[7px] py-[2.5px] text-[9.5px] font-semibold leading-none text-white shadow-[0_3px_10px_-3px_var(--accent-glow)] transition group-hover:brightness-110 update-badge ${
                  updateSeen ? "is-seen" : ""
                }`}
              >
                {update.check === "update" ? `新版本 ${update.latest}` : "有新版本"}
                {dlDoneUnseen && (
                  <span
                    className="absolute -right-1 -top-1 h-[7px] w-[7px] rounded-full bg-[#F0435C] ring-2 ring-white"
                    aria-label="新版本已下载"
                    title="新版本安装包已下载完成"
                  />
                )}
              </span>
            </button>
          ) : (
            <p data-tauri-drag-region className="text-[13px] font-semibold tracking-tight text-ink">
              Aurora Music
            </p>
          )}
          <p
            data-tauri-drag-region
            className="mt-[3px] text-[9.5px] font-medium tracking-[0.06em] text-ink-3"
          >
            LOCAL PLAYER · TAURI
          </p>
        </div>
      </div>

      {/* 更新提示：左上角胶囊手动点击后，从品牌区锚点展开（不自动弹窗） */}
      <AnchorPopover
        open={noticeOpen && !!update}
        onClose={() => setNoticeOpen(false)}
        anchor={brandAnchor}
        width={460}
        label="版本更新"
      >
        {update && <UpdateNotice data={update} onClose={() => setNoticeOpen(false)} />}
      </AnchorPopover>

      {/* 自定义音源更新提示（updateAlert）：同样锚点展开，粘在品牌区旁边 */}
      <AnchorPopover
        open={srcNoticeOpen && !!srcAlert}
        onClose={() => setSrcNoticeOpen(false)}
        anchor={brandAnchor}
        width={360}
        label="音源更新提示"
      >
        {srcAlert && (
          <div className="flex flex-col">
            <div className="flex items-start gap-2.5 px-4 pb-3 pt-4">
              <div className="min-w-0 flex-1">
                <p className="text-[12.5px] font-semibold text-ink">
                  音源「{srcAlert.name}」提示
                </p>
              </div>
              <button
                onClick={() => setSrcNoticeOpen(false)}
                aria-label="关闭"
                className="-mr-1 -mt-1 shrink-0 rounded-[7px] p-1 text-ink-3 transition hover:bg-white/60 hover:text-ink"
              >
                ✕
              </button>
            </div>
            <div className="mx-4 mb-3 max-h-52 overflow-y-auto rounded-inner border border-white/50 bg-white/45 p-2.5">
              <pre className="whitespace-pre-wrap font-sans text-[10.5px] leading-relaxed text-ink-2">
                {srcAlert.log}
              </pre>
            </div>
            <p className="mx-4 mb-2 text-[9.5px] leading-relaxed text-ink-3">
              该提示由第三方音源脚本发出，内容与真实性由其作者负责，与本软件无关。
            </p>
            <div className="flex items-center justify-end gap-2 border-t border-white/50 px-4 py-3">
              <Button size="sm" variant="ghost" onClick={() => setSrcNoticeOpen(false)}>
                稍后
              </Button>
              {srcAlert.updateUrl && (
                <Button
                  size="sm"
                  onClick={() => {
                    void api.openExternal(srcAlert.updateUrl).catch(() => {});
                    setSrcNoticeOpen(false);
                  }}
                >
                  查看更新
                </Button>
              )}
            </div>
          </div>
        )}
      </AnchorPopover>

      <div
        data-tauri-drag-region
        className="pointer-events-none absolute left-1/2 flex -translate-x-1/2 items-center gap-2"
      >
        {/* 同底色胶囊 + 极轻阴影：不抢标题栏，但仍有"胶囊感" */}
        <span
          className="flex h-7 items-center gap-1.5 rounded-full bg-white/55 px-3 text-[11.5px] font-medium text-ink-2 shadow-[0_1px_2px_rgba(30,32,80,0.08),0_4px_10px_-6px_rgba(30,32,80,0.18)] backdrop-blur-sm"
        >
          <span className={`h-1.5 w-1.5 rounded-full ${playing ? "bg-[#11A67F]" : "bg-[var(--ink-3)]"}`} />
          {songCount} 首歌曲 · {playlistCount} 个歌单
        </span>
      </div>

      <div className="flex items-center gap-1">
        <button
          className="titlebar-btn"
          onClick={() => void resetWindowSize()}
          title="恢复默认窗口尺寸（1490×960）"
          aria-label="恢复默认窗口尺寸"
        >
          <Scaling size={13.5} strokeWidth={2.2} />
        </button>
        <button className="titlebar-btn" onClick={() => void win().minimize()} title="最小化">
          <Minus size={14} strokeWidth={2.2} />
        </button>
        <button
          className="titlebar-btn"
          onClick={() => void win().toggleMaximize()}
          title={maximized ? "还原" : "最大化"}
        >
          <Square size={11.5} strokeWidth={2.4} />
        </button>
        <button
          className="titlebar-btn hover:!bg-[#F0435C] hover:!text-white"
          onClick={() => {
            // 🔴 必须调 quit 命令，不能只 `win().close()`。
            // `close()` 只销毁主窗口，而桌面歌词窗口（`visible:false`）
            // 从启动就存在、这时还活着 → Tauri 认为"还有窗口"就不退出
            // 事件循环 → 界面没了、歌还在放、进程留在任务管理器里。
            // 后端 `quit_app` 会停音频引擎、收掉歌词窗口、结束进程。
            void (async () => {
              // 播放记忆：退出/隐藏前立刻记录当前曲目与进度
              try {
                const p = usePlayer.getState();
                const id = p.playingId || p.current()?.id || "";
                if (id) {
                  const st = useSettings.getState();
                  st.set("lastSongId", id);
                  st.set("lastPosition", Math.max(0, Math.round(p.position)));
                }
              } catch {
                /* 失败不影响退出 */
              }
              // 先把防抖中的设置写盘（音量、窗口尺寸可能刚改过），
              // 进程一退就再没机会补写。
              try {
                await useSettings.getState().flush();
              } catch {
                /* 写盘失败也要能退出/隐藏 */
              }
              // 关闭行为设置：tray（默认，最小化到托盘）/ exit（退出）。
              // 🔴 托盘模式必须走 `hide()`：后端 CloseRequested 也会按同一设置分流，
              //    这里提前处理是为了「标题栏 X」和 Alt+F4 一致。
              const closeAction = useSettings.getState().get<string>("closeAction", "tray");
              if (closeAction === "tray") {
                // 直接调 hide 绕过后端 CloseRequested，不会自动发 app-hide-to-tray：
                // 这里显式触发一次，让 App 的隐藏监听把播放记忆与成就进度一并落盘。
                await emit("app-hide-to-tray").catch(() => undefined);
                await new Promise((r) => setTimeout(r, 120));
                await useSettings.getState().flush().catch(() => undefined);
                await win().hide().catch(() => undefined);
                return;
              }
              try {
                await api.quit();
              } catch {
                // 老后端没有这条命令时退回关窗，至少别卡住
                await win().close();
              }
            })();
          }}
          title="关闭"
        >
          <X size={14} strokeWidth={2.4} />
        </button>
      </div>
    </header>
  );
}

/**
 * 比较两个 semver 字符串。返回 >0 表示 a 更新。
 *
 * 🔴 必须按**数字**比较，不能按字符串：`"2.10.0" > "2.9.0"` 在字符串
 * 比较下是 false（因为 "1" < "9"），会导致漏报更新。
 *
 * 与后端 `updatecheck::Ver::parse` 保持同一套宽松规则：
 * 允许 `v` 前缀、缺段补 0、忽略预发布后缀；解析失败返回 0（视为相同，
 * 宁可不提示也不误报）。
 */
function compareSemver(a: string, b: string): number {
  const parse = (s: string): number[] | null => {
    const t = s.trim().replace(/^[vV]/, "");
    const core = t.split(/[-+]/)[0];
    const parts = core.split(".");
    if (parts.length === 0 || parts.length > 3) return null;
    const nums: number[] = [];
    for (const p of parts) {
      if (!/^\d+$/.test(p)) return null;
      nums.push(Number(p));
    }
    while (nums.length < 3) nums.push(0);
    return nums;
  };

  const pa = parse(a);
  const pb = parse(b);
  if (!pa || !pb) return 0;

  for (let i = 0; i < 3; i++) {
    if (pa[i] !== pb[i]) return pa[i] - pb[i];
  }
  return 0;
}
