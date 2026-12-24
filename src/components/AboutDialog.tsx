import { useEffect, useMemo, useState } from "react";
import {
  ChevronDown,
  Download,
  History,
  Keyboard,
  ListMusic,
  Play,
  Search,
  Sparkles,
  Subtitles,
  Volume2,
} from "lucide-react";
import { api } from "@/lib/api";
import type { UpdateCheck } from "@/lib/types";
import { useSettings } from "@/store/settings";
import { Dialog } from "./ui/Dialog";
import { cn } from "@/lib/utils";

interface Props {
  open: boolean;
  onClose(): void;
  anchor?: HTMLElement | null;
}

interface Section {
  id: string;
  title: string;
  icon: React.ReactNode;
  /** 每条：小标题 + 说明文字 */
  items: { k: string; v: string }[];
  /** 每排几条（默认 1 = 竖排）；快捷键段用 4 */
  gridCols?: number;
}

const SECTIONS: Section[] = [
  {
    id: "start",
    title: "快速开始",
    icon: <Play size={13} strokeWidth={2.2} />,
    items: [
      { k: "导入歌曲", v: "把音频文件/文件夹直接拖进窗口，或用侧栏「导入」里的「添加文件 / 添加文件夹」。" },
      { k: "网络导入", v: "侧栏「导入」→ 搜歌名，选平台与音质加入下载队列，完成后自动入库。" },
      { k: "在线收听", v: "歌曲列表里带「在线」标记的曲子边下边播，自动缓存到本地（占磁盘上限后按 LRU 淘汰）。" },
      { k: "选择音源", v: "设置 → 音源脚本，可本地/在线导入兼容洛雪 lx 协议的音源脚本。" },
    ],
  },
  {
    id: "player",
    title: "播放与输出",
    icon: <Volume2 size={13} strokeWidth={2.2} />,
    items: [
      { k: "独占 / 共享输出", v: "设置 → 音频输出。独占绕开系统混音器，样本直送设备；共享模式经过系统混音器。" },
      { k: "比特完美四条件", v: "独占 + 无重采样 + 位深匹配 + 无音效处理（EQ 全部旁路）。设置页会逐条打勾说明。" },
      { k: "跟随歌曲采样率", v: "默认关闭（恒定 48k，切歌不断音）。打开后 44.1k 的曲子以 44.1k 直出，代价是每首重开设备、约 0.3~0.5 秒静音。" },
      { k: "6 段参数 EQ + 动态链", v: "侧栏「音效」或频谱卡片「切换」打开；预设、自定义预设、导出/导入 JSON。" },
      { k: "缩放播放速度", v: "播放栏右侧的播放模式/速度入口（仅共享模式生效）。" },
    ],
  },
  {
    id: "lyrics",
    title: "歌词",
    icon: <Subtitles size={13} strokeWidth={2.2} />,
    items: [
      { k: "桌面歌词", v: "独立透明置顶窗口；Ctrl+L 或设置 → 歌词 打开。可拖到任意位置。" },
      { k: "任务栏迷你歌词条", v: "贴任务栏显示封面/歌名/当前歌词；拖左侧竖杠可拖出任务栏任意悬停，拖回自动吸附（位置不持久化）。" },
      { k: "逐字扫色", v: "按字定时推进；增强 LRC 的逐字时间、能量包络 / 平分兜底；长音字有隆起涟漪（阈值可调）。" },
      { k: "关联歌词", v: "把同名 .lrc/.srt 放在音频旁会自动匹配；也可在歌词栏点「关联歌词」手动选文件。" },
      { k: "纯文本歌词", v: "无时间轴时静态展示，不可逐行高亮/跳转。" },
    ],
  },
  {
    id: "library",
    title: "曲库管理",
    icon: <ListMusic size={13} strokeWidth={2.2} />,
    items: [
      { k: "曲库体检", v: "7 个维度（缺失文件 / 重复 / 标签残缺 / 低码率·假无损 / 无歌词 / 无封面 / 命名不规范）；支持一键补全、批量改名、移除。" },
      { k: "歌曲信息编辑", v: "右键「编辑歌曲信息…」或体检「手动补全」：逐首编辑歌名/歌手/专辑/封面/歌词，只写改动字段并写回内嵌标签；封面可本地选图并裁切。" },
      { k: "重下高音质", v: "体检「低码率」维度点「重下高音质」：按下载设置音质重下，完成后旧低码率文件移入回收站。" },
      { k: "命名规范", v: "「歌手 - 歌名」格式，去掉括号备注/下划线/网址；批量改名同时写回文件标签。" },
      { k: "列表倒序", v: "表头首列箭头切换正/倒序；倒序时序号仍对标正序、拖动排序与正序一致，上一首/下一首跟随列表方向。" },
    ],
  },
  {
    id: "online",
    title: "在线与下载",
    icon: <Download size={13} strokeWidth={2.2} />,
    items: [
      { k: "在线音乐", v: "歌曲列表的虚拟「在线音乐」页；右键可「下载到本地」，完成后自动替换在线歌并替换歌单里的旧 id。" },
      { k: "多平台搜索", v: "网易云 / 酷狗 / QQ音乐 / 酷我 / 咪咕，结果合并排序；可展开查看歌词预览与封面自选来源。" },
      { k: "删除本地缓存", v: "在线歌右键「清除本地缓存…」：删缓存文件不进回收站；本地歌「删除本地文件…」进回收站。" },
      { k: "音质判断", v: "按魔数 / Content-Disposition / Content-Type / 后缀判断真无损；<320kbps 必假，只降档标注不改行为。" },
    ],
  },
  {
    id: "stats",
    title: "听歌统计与成就",
    icon: <Sparkles size={13} strokeWidth={2.2} />,
    items: [
      { k: "听歌统计", v: "侧栏「统计」：概览、近 14 天柱状图（悬停看当天详情）、最常听歌曲/歌手、周几分布、详细数据。" },
      { k: "听歌成就", v: "侧栏「成就」：时长/歌曲/连续段位 + 19 个隐藏成就；仅统计真实播放时长（暂停/拖动不计）。" },
      { k: "数据文件", v: "%APPDATA%\\com.fiveyears.auroramusic\\：library.json / settings.json / achievements.json（带 .bak 备份）。" },
    ],
  },
  {
    id: "keys",
    title: "快捷键",
    icon: <Keyboard size={13} strokeWidth={2.2} />,
    gridCols: 4,
    items: [
      { k: "空格", v: "播放 / 暂停" },
      { k: "Ctrl + ← / →", v: "上一首 / 下一首" },
      { k: "Ctrl + ↑ / ↓", v: "音量 ±5" },
      { k: "Ctrl + O", v: "导入音频文件" },
      { k: "Ctrl + Shift + O", v: "导入文件夹" },
      { k: "Ctrl + L", v: "开关桌面歌词" },
      { k: "Ctrl + K", v: "聚焦搜索" },
    ],
  },
  {
    id: "faq",
    title: "常见问题",
    icon: <Search size={13} strokeWidth={2.2} />,
    items: [
      { k: "听不到声音", v: "按顺序排查：① 系统输出设备是否被切换；② 是否开了独占且设备被其它程序占用；③ 音量是否静音；④ 设置 → 音频输出看设备状态。" },
      { k: "切歌有停顿", v: "「跟随歌曲采样率」开着时，异采样率切歌需要重建输出流（约 0.3~0.5 秒）。关掉它可消除停顿（默认关闭）。" },
      { k: "偶发启动空库", v: "已修复（app.manage 提前注册 + 前端重试）。若仍遇到，退出重启一次即可。" },
      { k: "缓存 / 数据位置", v: "%APPDATA%\\com.fiveyears.auroramusic\\；在线缓存上限 1GB，设置 → 关于 里可一键清理。" },
    ],
  },
];

/**
 * 关于 Aurora Music —— 侧栏 AU 徽章点击打开的使用说明弹窗（纯文字，按 8 段组织）。
 * 只读展示，不改任何数据/播放行为。
 */
export function AboutDialog({ open, onClose, anchor }: Props) {
  const [active, setActive] = useState(SECTIONS[0].id);
  /** 顶部搜索：过滤条目（标题或内容包含关键字） */
  const [query, setQuery] = useState("");
  /** 折叠态集合：默认全部展开 */
  const [collapsed, setCollapsed] = useState<Set<string>>(new Set());

  // ---- 版本更新内容（方案 B，2026-12-24）----
  // 两块数据：
  //   1) 「当前版本」说明：settings.lastUpdateNotes（升级/检测时写入的本地缓存，
  //      离线也能看到自己这版更新了什么）
  //   2) 「待升级版本」说明：实时 update_check 的 notesFull（有新版本才显示）
  const [update, setUpdate] = useState<UpdateCheck | null>(null);
  /** 当前版本说明：缓存内容 + 缓存时的版本号（用于标题显示 vX） */
  const settings = useSettings();
  const cachedNotes = useMemo(() => {
    const raw = settings.get<unknown>("lastUpdateNotes", null);
    if (raw && typeof raw === "object") {
      const o = raw as { version?: unknown; notes?: unknown };
      return {
        version: typeof o.version === "string" ? o.version : "",
        notes: typeof o.notes === "string" ? o.notes : "",
      };
    }
    return { version: "", notes: "" };
  }, [settings.values]);
  /** 当前版本号（appVersion），用于判断缓存是不是本版本的 */
  const [current, setCurrent] = useState("");

  useEffect(() => {
    if (!open) return;
    let alive = true;
    void api
      .appVersion()
      .then((v) => {
        if (alive) setCurrent(v);
      })
      .catch(() => {});
    void api
      .updateCheck()
      .then((r) => {
        if (!alive) return;
        setUpdate(r);
        // 有新版本：把它的完整说明存进本地缓存，升级后仍可看（方案 B）
        if (r.check === "update") {
          const notes = (r.notesFull ?? r.notes ?? "").trim();
          if (notes) {
            const prev = settings.get<unknown>("lastUpdateNotes", null);
            // 只更新「待升级版本」；不要用旧版本说明盖掉当前版本
            const prevObj = prev && typeof prev === "object" ? (prev as { version?: string; notes?: string }) : null;
            const sameTarget = prevObj && prevObj.version === r.latest;
            if (!sameTarget) {
              settings.set("lastUpdateNotes", { version: r.latest, notes });
            }
          }
        }
      })
      .catch(() => {
        /* 检查失败不打扰：待升级说明区不显示（当前版本说明仍来自本地缓存） */
      });
    return () => {
      alive = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  /** 待升级版本的更新说明（有新版本且 notesFull / notes 非空） */
  const hasUpdateNotes =
    update?.check === "update" &&
    ((update.notesFull ?? update.notes ?? "").trim().length > 0);

  /** 当前版本的更新说明（本地缓存，版本号须与当前版本一致才显示） */
  const currentVersionNotes =
    cachedNotes.version && current && cachedNotes.version === current
      ? cachedNotes.notes.trim()
      : "";

  const q = query.trim().toLowerCase();

  const filtered = useMemo(() => {
    if (!q) return SECTIONS;
    return SECTIONS.map((s) => ({
      ...s,
      items: s.items.filter(
        (it) =>
          it.k.toLowerCase().includes(q) ||
          it.v.toLowerCase().includes(q) ||
          s.title.toLowerCase().includes(q)
      ),
    })).filter((s) => s.items.length > 0);
  }, [q]);

  const toggle = (id: string) =>
    setCollapsed((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });

  return (
    <Dialog
      open={open}
      onClose={onClose}
      anchor={anchor}
      title="关于 Aurora Music"
      description="本地音乐播放器 · 使用说明"
      width={780}
      height="min(700px, calc(100dvh - 3rem))"
      bodyClassName="flex flex-col"
    >
      {/* 搜索 + 目录导航 */}
      <div className="flex shrink-0 flex-col gap-2">
        <div className="flex items-center gap-2 rounded-[10px] border border-white/60 bg-white/45 px-2.5 py-1.5">
          <Search size={13} className="shrink-0 text-ink-3" />
          <input
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="搜索功能或关键词（如：独占、歌词、缓存…）"
            className="min-w-0 flex-1 bg-transparent text-[13px] text-ink outline-none placeholder:text-ink-3"
          />
          {query && (
            <button
              onClick={() => setQuery("")}
              className="shrink-0 text-[11px] font-semibold text-ink-3 hover:text-ink-2"
            >
              清除
            </button>
          )}
        </div>
        <div className="flex flex-wrap gap-1">
          {SECTIONS.map((s) => (
            <button
              key={s.id}
              onClick={() => {
                setActive(s.id);
                // 点到被搜索过滤掉的目录时清空搜索，保证能看到内容
                if (q && !filtered.some((f) => f.id === s.id)) setQuery("");
                setCollapsed((prev) => {
                  if (!prev.has(s.id)) return prev;
                  const next = new Set(prev);
                  next.delete(s.id);
                  return next;
                });
                document.getElementById(`about-${s.id}`)?.scrollIntoView({ block: "start", behavior: "smooth" });
              }}
              className={cn(
                "flex items-center gap-1 rounded-full px-2.5 py-1 text-[11.5px] font-semibold transition-colors",
                active === s.id
                  ? "bg-[linear-gradient(180deg,var(--accent),var(--accent-deep))] text-white"
                  : "bg-white/50 text-ink-2 hover:bg-white/80"
              )}
            >
              {s.icon}
              {s.title}
            </button>
          ))}
        </div>
      </div>

      {/* 内容区 */}
      <div className="scroll-thin mt-3 min-h-0 flex-1 space-y-2 overflow-y-auto pr-1">
        {/* 版本更新内容区（方案 B）：
            · 待升级版本：实时 update_check 的 notesFull（有新版本才显示）
            · 当前版本：settings.lastUpdateNotes 本地缓存（升级后仍能看到自己这版更新了什么） */}
        {hasUpdateNotes && update?.check === "update" && (
          <section className="rounded-[12px] border border-white/60 bg-white/45">
            <div className="flex items-center gap-2 px-3 py-2">
              <span className="flex h-6 w-6 shrink-0 items-center justify-center rounded-full bg-accent-soft text-accent-deep">
                <Sparkles size={13} strokeWidth={2.2} />
              </span>
              <span className="flex-1 text-[13px] font-semibold text-ink">
                新版本 v{update.latest}
                <span className="ml-1.5 text-[10.5px] font-medium text-ink-3">
                  待升级 · 当前 v{update.current}
                </span>
              </span>
              {update.published && (
                <span className="text-[10.5px] font-medium text-ink-3">
                  {update.published.slice(0, 10)}
                </span>
              )}
            </div>
            <pre className="max-h-[240px] overflow-y-auto whitespace-pre-wrap break-words px-3 pb-3 text-[12px] leading-relaxed text-ink-2">
              {(update.notesFull ?? update.notes ?? "").trim()}
            </pre>
          </section>
        )}
        {currentVersionNotes && (
          <section className="rounded-[12px] border border-white/60 bg-white/45">
            <div className="flex items-center gap-2 px-3 py-2">
              <span className="flex h-6 w-6 shrink-0 items-center justify-center rounded-full bg-accent-soft text-accent-deep">
                <History size={13} strokeWidth={2.2} />
              </span>
              <span className="flex-1 text-[13px] font-semibold text-ink">
                当前版本 v{cachedNotes.version}
                <span className="ml-1.5 text-[10.5px] font-medium text-ink-3">
                  更新内容
                </span>
              </span>
            </div>
            <pre className="max-h-[240px] overflow-y-auto whitespace-pre-wrap break-words px-3 pb-3 text-[12px] leading-relaxed text-ink-2">
              {currentVersionNotes}
            </pre>
          </section>
        )}
        {filtered.length === 0 ? (
          <p className="py-8 text-center text-[12px] text-ink-3">没有找到匹配的内容</p>
        ) : (
          filtered.map((s) => {
            const isCollapsed = collapsed.has(s.id) && s.id !== active;
            return (
              <section
                key={s.id}
                id={`about-${s.id}`}
                className="rounded-[12px] border border-white/60 bg-white/45"
              >
                <button
                  type="button"
                  onClick={() => toggle(s.id)}
                  className="flex w-full items-center gap-2 px-3 py-2 text-left"
                >
                  <span className="flex h-6 w-6 shrink-0 items-center justify-center rounded-full bg-accent-soft text-accent-deep">
                    {s.icon}
                  </span>
                  <span className="flex-1 text-[13px] font-semibold text-ink">{s.title}</span>
                  <span className="text-[10.5px] font-medium text-ink-3">{s.items.length} 条</span>
                  <ChevronDown
                    size={13}
                    className={cn("text-ink-3 transition-transform", isCollapsed && "-rotate-90")}
                  />
                </button>
                {!isCollapsed && (
                  <ul
                    className={cn(
                      "px-3 pb-2.5",
                      s.gridCols
                        ? "grid gap-1.5"
                        : "space-y-1.5"
                    )}
                    style={s.gridCols ? { gridTemplateColumns: `repeat(${s.gridCols}, minmax(0, 1fr))` } : undefined}
                  >
                    {s.items.map((it, i) => (
                      <li
                        key={i}
                        className={cn(
                          "rounded-[10px] bg-white/40 px-2.5 py-1.5",
                          s.gridCols && "flex flex-col justify-center"
                        )}
                      >
                        <p className="text-[12px] font-semibold text-ink-2">{it.k}</p>
                        <p className="mt-0.5 text-[12px] leading-relaxed text-ink-3">{it.v}</p>
                      </li>
                    ))}
                  </ul>
                )}
              </section>
            );
          })
        )}
        <p className="px-1 pb-1 text-[10.5px] leading-relaxed text-ink-3">
          以上为当前版本的功能说明；版本更新后内容以发版说明为准。
        </p>
      </div>
    </Dialog>
  );
}
