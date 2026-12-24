import { useCallback, useEffect, useState } from "react";
import { BarChart3, Disc3, Library, Settings2, SlidersHorizontal, Stethoscope, Subtitles, Trophy } from "lucide-react";
import { api } from "@/lib/api";
import { useApp } from "@/store/app";
import { usePlayer } from "@/store/player";
import { useAchievements } from "@/store/achievements";
import { unreadAchievementIds } from "@/lib/achievements";
import { toast } from "@/store/toast";
import { LIBRARY_ID } from "@/lib/types";
import { cn } from "@/lib/utils";

interface Props {
  /** 传回触发按钮本身，音效浮层以它为锚点「长出来」 */
  onOpenEffects(anchor?: HTMLElement): void;
  /** 传回触发按钮本身，弹窗以它为锚点「长出来 / 缩回去」 */
  onOpenDownload(anchor?: HTMLElement): void;
  /** 听歌成就（插在 音效 / 导入 之间）—— 居中大弹窗，锚点按钮用于从按钮方向展开/收回 */
  onOpenAchievements(anchor?: HTMLElement): void;
  /** 听歌统计 —— 只读报表弹窗 */
  onOpenStats(anchor?: HTMLElement): void;
  /** 传回触发按钮本身，弹窗以它为锚点「长出来 / 缩回去」 */
  onOpenSettings(anchor?: HTMLElement): void;
  onOpenHealth(anchor?: HTMLElement): void;
  /** 关于 Aurora Music（AU 徽章点击）：使用说明弹窗，以徽章为锚点展开 */
  onOpenAbout(anchor?: HTMLElement): void;
}

export function Sidebar({
  onOpenEffects,
  onOpenDownload,
  onOpenAchievements,
  onOpenStats,
  onOpenSettings,
  onOpenHealth,
  onOpenAbout,
}: Props) {
  const currentId = useApp((s) => s.currentId);
  const goTo = useApp((s) => s.goTo);
  const setLyricsWindowOpen = usePlayer((s) => s.setLyricsWindowOpen);
  // 体检发现的待处理问题数（启动时静默扫一次，见 useHealthPing）
  const healthIssues = useApp((s) => s.healthIssues);
  // 成就未读红点：有「已达成但没点开过详情卡」的成就就亮（纯圆点，不显示数字）
  const achTick = useAchievements((s) => s.tick);
  const achData = useAchievements((s) => s.data);
  void achTick;
  const hasUnreadAchievement = unreadAchievementIds(achData).length > 0;

  // 版本号从后端读（唯一来源 = Cargo.toml），避免代码里另有一份会忘同步
  const [version, setVersion] = useState("");
  useEffect(() => {
    void api
      .appVersion()
      .then(setVersion)
      .catch(() => {});
  }, []);

  // 🔴 按钮高亮**以窗口真实可见性为准**，不读 store 里的缓存布尔值。
  //
  //   原来的做法：store 里存 `lyricsWindowOpen`，只有点这个按钮才更新。
  //   漏洞有两条：
  //     ① 用户用歌词窗自己的关闭按钮 / Alt+F4 关掉 → 前端毫不知情，按钮一直亮
  //     ② 这个布尔值被持久化了，重启后读出 true、窗口实际 hidden
  //        → 一打开应用按钮就是错的
  //   现在：挂载时查一次真实值，切换后再查一次，并订阅窗口重建事件。
  const [lyricsWindowOpen, setOpenState] = useState(false);

  const refreshLyricsVisible = useCallback(() => {
    void api
      .lyricsWindowVisible()
      .then((v) => {
        setOpenState(v);
        // 顺手纠正 store：其它地方（设置页）也读它
        setLyricsWindowOpen(v);
      })
      .catch(() => {});
  }, [setLyricsWindowOpen]);

  useEffect(() => {
    refreshLyricsVisible();
    // 歌词窗被手动关闭 / 重新打开时，让状态跟上。
    // 窗口可见性变化没法直接订阅，用低频轮询兜底（1.5s，开销可忽略）。
    const timer = window.setInterval(refreshLyricsVisible, 1500);
    const onFocus = () => refreshLyricsVisible();
    window.addEventListener("focus", onFocus);
    return () => {
      window.clearInterval(timer);
      window.removeEventListener("focus", onFocus);
    };
  }, [refreshLyricsVisible]);

  const toggleLyrics = async () => {
    try {
      const open = await api.toggleLyricsWindow();
      setOpenState(open);
      setLyricsWindowOpen(open);
      // 窗口 show/hide 是异步生效的，稍后再校准一次
      window.setTimeout(refreshLyricsVisible, 120);
    } catch (e) {
      toast.error(`桌面歌词切换失败：${e}`);
    }
  };

  return (
    <nav className="flex w-[74px] shrink-0 flex-col items-center gap-1 rounded-card glass py-3">
      <RailButton
        label="音乐库"
        icon={<Library size={17} strokeWidth={2} />}
        active={currentId === LIBRARY_ID}
        onClick={() => void goTo(LIBRARY_ID)}
      />
      <RailButton
        label="音效"
        anchor
        icon={<SlidersHorizontal size={17} strokeWidth={2} />}
        onClick={(e) => onOpenEffects(e.currentTarget)}
      />
      <RailButton
        label="成就"
        anchor
        dot={hasUnreadAchievement}
        icon={<Trophy size={17} strokeWidth={2} />}
        onClick={(e) => onOpenAchievements(e.currentTarget)}
      />
      <RailButton
        label="统计"
        anchor
        icon={<BarChart3 size={17} strokeWidth={2} />}
        onClick={(e) => onOpenStats(e.currentTarget)}
      />
      <RailButton
        label="导入"
        icon={<Disc3 size={17} strokeWidth={2} />}
        onClick={(e) => onOpenDownload(e.currentTarget)}
      />
      <RailButton
        label="歌词窗"
        icon={<Subtitles size={17} strokeWidth={2} />}
        active={lyricsWindowOpen}
        onClick={() => void toggleLyrics()}
      />
      <RailButton
        label="体检"
        icon={<Stethoscope size={17} strokeWidth={2} />}
        dot={healthIssues > 0}
        onClick={(e) => onOpenHealth(e.currentTarget)}
      />

      <div className="my-1.5 h-px w-8 bg-[var(--line)]" />

      <RailButton
        label="设置"
        icon={<Settings2 size={17} strokeWidth={2} />}
        onClick={(e) => onOpenSettings(e.currentTarget)}
      />

      <div className="mt-auto flex flex-col items-center gap-1.5">
        <button
          type="button"
          onClick={(e) => onOpenAbout(e.currentTarget)}
          className="press flex h-9 w-9 items-center justify-center rounded-full text-[10.5px] font-bold text-white"
          style={{
            background: "linear-gradient(150deg, var(--accent), var(--accent-deep))",
            boxShadow: "0 10px 20px -10px var(--accent-glow)",
          }}
          title="关于 Aurora Music（点击查看使用说明）"
          aria-label="关于 Aurora Music"
        >
          AU
        </button>
        {/* 版本号从后端读（与 Cargo.toml 同源），不写死 —— 否则发版时容易忘改。
            显示**完整 semver**（2.0.0），与「关于」页、更新提示里的版本号一致；
            截成 2.0 会让用户以为是另一个版本。读不到就不渲染。 */}
        {version && (
          <span className="text-[8.5px] font-semibold tracking-[0.06em] text-ink-3">
            v{version}
          </span>
        )}
      </div>
    </nav>
  );
}

function RailButton({
  label,
  icon,
  active,
  anchor,
  dot,
  onClick,
}: {
  label: string;
  icon: React.ReactNode;
  active?: boolean;
  /** 标记为某个浮层的触发按钮：外部点击判定要放过它，交给它自己 toggle */
  anchor?: boolean;
  /** 右上角小红点（用于"有未处理的问题"这类提示） */
  dot?: boolean;
  onClick(e: React.MouseEvent<HTMLButtonElement>): void;
}) {
  return (
    <button
      onClick={onClick}
      data-popover-anchor={anchor ? "" : undefined}
      data-active={active}
      className={cn(
        "group flex w-[58px] flex-col items-center gap-[3px] rounded-[15px] py-2 transition-all duration-200 ease-soft",
        "text-ink-3 hover:text-ink hover:bg-white/55 active:scale-[0.96]",
        active && "bg-white/80 text-accent-deep shadow-[0_8px_18px_-12px_rgba(46,50,110,0.55)]"
      )}
      title={label}
    >
      <span className="relative">
        {icon}
        {dot && (
          <span
            className="absolute -right-1 -top-0.5 h-[6px] w-[6px] rounded-full bg-[#F0435C] ring-[1.5px] ring-white"
            aria-label="有待处理的问题"
          />
        )}
      </span>
      <span className="text-[9px] font-semibold tracking-tight">{label}</span>
    </button>
  );
}
