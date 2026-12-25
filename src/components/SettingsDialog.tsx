import appIcon from "@/assets/app-icon.png";
import { AnimatePresence, motion } from "framer-motion";
import { Boxes, ChevronDown, Cloud, Code2, Download, ExternalLink, FolderOpen, Info, Keyboard, Loader2, Palette, Rocket, RefreshCw, Speaker, Subtitles, Trash2, Type, Volume2 } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { api } from "@/lib/api";
import {
  HELD_THRESHOLD_DEFAULT,
  HELD_THRESHOLD_MAX,
  HELD_THRESHOLD_MIN,
} from "@/lib/karaoke";
import { ACCENTS, applyAccent } from "@/lib/theme";
import { useApp } from "@/store/app";
import { usePlayer } from "@/store/player";
import { useSettings } from "@/store/settings";
import { toast } from "@/store/toast";
import { AccountPanel } from "./AccountPanel";
import { AudioOutputCard } from "./AudioOutputCard";
import { BootSoundImport } from "./BootSoundImport";
import { SnifferRulesPanel } from "./SnifferRulesPanel";
import { getCachedUpdate, onCachedUpdate, startUpdateDownload, startUpdateInstall, useUpdateDlState } from "./UpdateNotice";
import { SourcesPanel } from "./SourcesPanel";
import { Button } from "./ui/Button";
import { Dialog } from "./ui/Dialog";
import { Switch } from "./ui/Switch";
import { cn } from "@/lib/utils";
import { resolveMotionFx, toggleMotionFx } from "@/lib/lyricFx";

interface Props {
  open: boolean;
  onClose(): void;
  /** 打开时默认停留的标签页。默认「外观」。 */
  initialTab?: Tab;
  /** 触发按钮，弹窗以它为锚点「长出来 / 缩回去」 */
  anchor?: HTMLElement | null;
}

type Tab = "appearance" | "audio" | "account" | "rules" | "sources" | "lyrics" | "about";

/** 配色方案。色值在 LyricsWindow 的 lyricPalette() 里统一定义，这里只放文案。 */
const SCHEMES: { key: string; name: string; desc: string; swatch: string }[] = [
  // 烟玫（2026-12-15 替换「极光白」）：莫兰迪双色 —— 未唱藕灰紫 / 扫色干玫瑰
  { key: "rose", name: "烟玫", desc: "莫兰迪双色 · 藕紫→干玫瑰", swatch: "linear-gradient(140deg,#2b2433 0%,#433a4a 32%,#beb2c9 62%,#dda8a5 100%)" },
  { key: "mist", name: "雾霭", desc: "冷灰蓝玻璃，字色偏冷，安静", swatch: "linear-gradient(150deg,#7d90b3,#2c385c)" },
  // 雾陶（2026-12-15 替换原「可可」）：莫兰迪双色 —— 未唱雾蓝灰 / 扫色陶杏
  { key: "clay", name: "雾陶", desc: "莫兰迪双色 · 灰蓝→陶杏", swatch: "linear-gradient(140deg,#3a4652 0%,#687683 40%,#9db0bc 62%,#e4b998 100%)" },
  // 苔沙（2026-12-15 替换「香槟金」）：莫兰迪双色 —— 未唱灰豆绿 / 扫色麦沙
  { key: "moss", name: "苔沙", desc: "莫兰迪双色 · 豆绿→麦沙", swatch: "linear-gradient(140deg,#1e2a24 0%,#37463d 32%,#afc3b2 62%,#e3cea0 100%)" },
  { key: "ocean", name: "深海", desc: "深靛蓝玻璃 + 冰蓝字，低饱和", swatch: "linear-gradient(150deg,#2a4462,#081428)" },
  { key: "lime", name: "青柠黄", desc: "深炭绿玻璃 + 青柠黄字，醒目", swatch: "linear-gradient(150deg,#3a4a2c,#0e140c)" },
];

/** 已下线的旧配色 key → 替代方案（旧存档迁移用）。
 *  2026-12-15：「可可」移除，由「雾陶」双色方案接替 ——
 *  存着 cocoa 的用户直接高亮/显示雾陶，不必手动重选。 */
const SCHEME_LEGACY: Record<string, string> = {
  cocoa: "clay",
  aurora: "rose",
  gold: "moss",
};

/**
 * 三项歌词外观设置的**出厂默认值**。
 *
 * 界面上会给默认位置画一个红点标记：用户调乱之后能一眼看到
 * "原本在哪"，也方便对比自己现在的设置偏了多少。
 * 改这里的值必须和 `settings.get(...)` 里的 fallback 同步，
 * 否则红点会标在一个错误的位置上。
 */
const LYRIC_DEFAULTS = {
  fontSize: 50,
  scheme: "lime",
  opacity: 70,
} as const;

const SHORTCUTS = [
  ["空格", "播放 / 暂停"],
  ["Ctrl + →", "下一首"],
  ["Ctrl + ←", "上一首"],
  ["Ctrl + ↑ / ↓", "音量增减"],
  ["Ctrl + O", "导入音频文件"],
  ["Ctrl + Shift + O", "导入文件夹"],
  ["Ctrl + L", "开关桌面歌词"],
  ["Ctrl + K", "聚焦搜索"],
];

export function SettingsDialog({ open, onClose, initialTab, anchor }: Props) {
  const [tab, setTab] = useState<Tab>(initialTab ?? "appearance");
  // 每次「打开」都回到调用方指定的标签（如"听不到声音"→关于页）。
  // 只依赖 open：用户自己切标签时不该被拽回来。
  useEffect(() => {
    if (open && initialTab) setTab(initialTab);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);
  // 「听不到声音？按顺序排查」可折叠，默认收起。从播放页点「听不到声音？点这里」
  // 跳进来（initialTab === "about"）时自动展开，免得用户还要再点一次。
  const [silentHelpOpen, setSilentHelpOpen] = useState(false);
  useEffect(() => {
    if (open && initialTab === "about") setSilentHelpOpen(true);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);
  // 关于页底部「联系开发者」：点击后原地变成微信号，不跳转、不引用任何功能。
  const [showWechat, setShowWechat] = useState(false);
  useEffect(() => {
    if (open) setShowWechat(false); // 每次打开设置重置回「联系开发者」
  }, [open]);
  const settings = useSettings();
  const dataDir = useApp((s) => s.dataDir);
  const setLyricsWindowOpen = usePlayer((s) => s.setLyricsWindowOpen);

  // 关于页：真实版本号（唯一来源 = Cargo.toml）+ 手动检查更新
  const [aboutVersion, setAboutVersion] = useState("");
  const [checkState, setCheckState] = useState<
    | { kind: "idle" }
    | { kind: "busy" }
    | { kind: "text"; msg: string; url?: string; setupUrl?: string; setupSha256?: string }
  >({ kind: "idle" });
  const rawAboutDl = useUpdateDlState();
  const aboutDl = rawAboutDl.state !== "idle" && checkState.kind === "text" && rawAboutDl.url !== checkState.setupUrl
    ? ({ state: "idle" } as const)
    : rawAboutDl;
  const downloadUpdate = useCallback((url: string, sha256?: string) => {
    const c = getCachedUpdate();
    void startUpdateDownload(url, c?.check === "update" ? c.latest : undefined, sha256);
  }, []);
  const [aboutInstallMsg, setAboutInstallMsg] = useState<string | null>(null);

  useEffect(() => {
    void api
      .appVersion()
      .then(setAboutVersion)
      .catch(() => {});
  }, []);

  // 标题栏已收到「有新版本」事件时，关于页直接同步显示，不必再点「检查更新」
  useEffect(() => {
    const apply = () => {
      const c = getCachedUpdate();
      if (!c || c.check !== "update") return;
      setCheckState((prev) =>
        prev.kind === "idle"
          ? {
              kind: "text",
              msg: `发现新版本 ${c.latest}（当前 ${c.current}）`,
              url: c.url,
              setupUrl: c.setupUrl,
              setupSha256: c.setupSha256,
            }
          : prev
      );
    };
    apply();
    return onCachedUpdate(apply);
  }, []);

  /** 手动检查更新。只查不装 —— 有新版就开浏览器，由用户决定。 */
  const runUpdateCheck = useCallback(async () => {
    setCheckState({ kind: "busy" });
    try {
      const r = await api.updateCheck();
      if (r.check === "update") {
        setCheckState({
          kind: "text",
          msg: `发现新版本 ${r.latest}（当前 ${r.current}）`,
          url: r.url,
          setupUrl: r.setupUrl,
          setupSha256: r.setupSha256,
        });
      } else if (r.check === "up-to-date") {
        setCheckState({
          kind: "text",
          msg: r.throttled && r.message ? r.message : "已是最新版本",
        });
      } else {
        setCheckState({ kind: "text", msg: `检查失败：${r.message}` });
      }
    } catch (e) {
      setCheckState({ kind: "text", msg: `检查失败：${e}` });
    }
  }, []);

  const accent = settings.get<string>("accent", "aurora");
  // 关闭窗口时的行为：tray（默认，最小化到托盘）/ exit（退出）。
  // 后端 CloseRequested 与标题栏 X 都读这个键，fallback 必须一致。
  const closeAction = settings.get<string>("closeAction", "tray");
  // 开场动画播完第一轮后是否自动进入主界面。
  // 默认 false（关闭）= 必须点「推门而入」，保持"用户主动进入"的仪式感。
  const bootAutoEnter = settings.get<boolean>("bootAutoEnter", false);
  /** 开场音效默认开 —— 它是品牌动画的一部分，默认静音的动画等于白做 */
  const bootSound = settings.get<boolean>("bootSound", true);
  const fontSize = settings.get<number>("lyricFontSize", LYRIC_DEFAULTS.fontSize);
  // 已下线的方案在旧存档里可能还留着：先把旧 key 别名映射到替代方案，
  // 再校验是否在现行清单里，否则归到默认
  const rawScheme = settings.get<string>("lyricScheme", LYRIC_DEFAULTS.scheme);
  const saved = SCHEME_LEGACY[rawScheme] ?? rawScheme;
  const scheme = SCHEMES.some((s) => s.key === saved) ? saved : LYRIC_DEFAULTS.scheme;
  /** 流体背景（T1 试验版）。默认开，强度 100 */
  const fluidOn = settings.get<boolean>("lyricFluidBackdrop", true);
  // 默认 60：从首屏取色铺出的色团在 100 时边缘偏硬、会压住字，
  // 60 是「能看出氛围感又不抢歌词」的档位（用户实测反馈）。
  const fluidIntensity = Number(settings.get("lyricFluidIntensity", 60)) || 60;
  const opacity = settings.get<number>("lyricOpacity", LYRIC_DEFAULTS.opacity);
  // 长音涟漪阈值（毫秒）。夹紧到安全范围 —— 配置文件被手改成 0 或极大值时
  // 也不能让动效变成"每字都跳"或"永不触发"。
  const heldMs = Math.min(
    HELD_THRESHOLD_MAX,
    Math.max(
      HELD_THRESHOLD_MIN,
      settings.get<number>("lyricHeldThresholdMs", HELD_THRESHOLD_DEFAULT)
    )
  );
  // 歌词特效（2026-12-24，默认开，可单独关）
  const fxGlow = settings.get<boolean>("lyricFxGlow", true);
  const fxFade = settings.get<boolean>("lyricFxFade", true);
  const fxBase = settings.get<boolean>("lyricFxBase", true);
  // 逐字入场与长音涟漪互斥：开关显示与歌词面板实际生效状态都用同一份解析结果
  const motionFx = resolveMotionFx(
    settings.get("lyricFxEntrance", true),
    settings.get("lyricFxHeld", true)
  );
  const applyMotionToggle = (kind: "entrance" | "held", next: boolean) => {
    const st = useSettings.getState();
    const cur = resolveMotionFx(st.get("lyricFxEntrance", true), st.get("lyricFxHeld", true));
    const patch = toggleMotionFx(kind, next, cur);
    st.set("lyricFxEntrance", patch.lyricFxEntrance);
    st.set("lyricFxHeld", patch.lyricFxHeld);
  };

  const pickAccent = (key: string) => {
    applyAccent(key);
    settings.set("accent", key);
  };

  return (
    <Dialog
      open={open}
      onClose={onClose}
      anchor={anchor}
      width={620}
      // 固定高度：五个标签的内容长短差别很大（关于很短、外观很长），
      // 不锁高度会在切标签时整窗跳高跳低，很突兀。
      // 与「网络导入」窗口同一套做法：外框锁死，正文区自己滚。
      // 620px：实测各标签 560px 就够，留 60px 余量给「音源账号」
      // 展开登录表单后的增长，同时避免空页面留白过多。
      // 620px 时「嗅探规则」的编辑器 + 按钮 + 测试区放不下，
      // 底部被挤出可视区。提到 700px 并给内容区加滚动兜底。
      height="min(700px, calc(100dvh - 3rem))"
      bodyClassName="flex flex-col"
      title="设置"
      description="外观、桌面歌词与本地数据。所有偏好都会自动保存。"
    >
      <div className="mb-4 flex shrink-0 gap-1 rounded-ctl bg-white/45 p-1">
        {(
          [
            ["appearance", "外观", <Palette size={13} key="p" />],
            ["audio", "音频输出", <Speaker size={13} key="a" />],
            ["lyrics", "歌词", <Subtitles size={13} key="s" />],
            ["account", "音源账号", <Cloud size={13} key="c" />],
            ["sources", "音源脚本", <Boxes size={13} key="b" />],
            ["rules", "嗅探检测", <Code2 size={13} key="r" />],
            ["about", "关于", <Info size={13} key="i" />],
          ] as [Tab, string, JSX.Element][]
        ).map(([key, label, icon]) => (
          <button
            key={key}
            onClick={() => setTab(key)}
            className={cn(
              "flex flex-1 items-center justify-center gap-1 whitespace-nowrap rounded-[11px] px-1.5 py-2 text-[11.5px] font-semibold transition-all duration-200",
              tab === key ? "bg-white text-ink shadow-[0_6px_16px_-10px_rgba(30,32,80,0.6)]" : "text-ink-3 hover:text-ink-2"
            )}
          >
            {icon}
            {label}
          </button>
        ))}
      </div>

      {/* 内容容器：标签栏固定不动，内容从顶部开始排。
          弹窗高度锁死 → 切标签时窗口不跳；
          内容短的标签多出来的空间留在底部（不与顶部空白对半分，
          那会让每个标签都像「悬浮在半空」）。
          overflow-y-auto：内容超长（如「嗅探检测」的编辑器 + 测试区）
          时在本区域内滚动，而不是把弹窗底部的按钮挤出可视区。

          🔴 内层必须 `h-full`（不是 `min-h-full`）：
          子面板用 `mt-auto` 把某项推到最底部时，需要父级有**确定的
          height** 才能解析百分比。`min-height:100%` 只让父级「至少」这么高，
          height 仍是 auto —— 于是孙级的 `min-height:100%` 解析成 auto，
          `mt-auto` 失效（实测：面板只有 215px，容器 506px，差 291px）。

          用 `h-full` 后父级 height = 506px 有确定值，孙级百分比才成立。
          内容超长时由外层 `overflow-y-auto` 滚动，不会压扁。 */}
      <div className="min-h-0 flex-1 overflow-y-auto pr-1">
        <div className="flex h-full flex-col">
      {tab === "audio" && <AudioOutputCard />}

      {tab === "account" && <AccountPanel />}

      {tab === "rules" && <SnifferRulesPanel />}

      {tab === "sources" && <SourcesPanel />}

      {tab === "appearance" && (
        /*
          排列顺序（用户 2026-12-12 指定）：
            ① 主题色  ② 开场动画自动跳转  ③ 开场主题音  ④ 界面说明
          顺序逻辑：先外观（选色）→ 再启动体验（动画/音）→ 最后说明文档。

          🔴 「听不到声音？按顺序排查」已从本页移除 —— 关于页有同一份更完整的
             排查指引（含设备合成器、直出回退），两处重复维护必然走偏。
             播放页的「听不到声音？点这里」跳转的目标就是关于页，不受影响。
        */
        <div className="space-y-4">
          {/* ① 主题色 */}
          <div>
            <p className="mb-2 text-[11.5px] font-semibold text-ink-2">主题色</p>
            {/* 9 个主题用 3 列排（3 行 × 3，2026-12-16 用户指定并新增「暗黑」）：
                梦幻紫 雾蓝 翡翠绿 / 黑白灰 烈焰红 暖纸 / 深海蓝 尊贵金 暗黑 */}
            <div className="grid grid-cols-3 gap-2">
              {ACCENTS.map((a) => (
                <button
                  key={a.key}
                  onClick={() => pickAccent(a.key)}
                  className={cn(
                    "group flex flex-col items-center gap-1.5 rounded-inner border py-2.5 transition-all duration-200",
                    accent === a.key
                      ? "border-transparent bg-white shadow-[0_10px_22px_-14px_rgba(30,32,80,0.55)]"
                      : "border-white/50 bg-white/35 hover:bg-white/60"
                  )}
                >
                  <span
                    className="h-7 w-7 rounded-full ring-2 ring-white/80"
                    style={{
                      background: `linear-gradient(150deg, ${a.art[0]}, ${a.art[1]} 55%, ${a.art[2]})`,
                      boxShadow: `0 8px 18px -8px ${a.glow}`,
                    }}
                  />
                  <span className="text-[10.5px] font-semibold text-ink-2">{a.name}</span>
                </button>
              ))}
            </div>
          </div>

          {/* ② 关闭窗口时（2026-12-15 新增；关窗行为，紧跟在主题色后） */}
          <div className="rounded-inner border border-white/60 bg-white/40 p-3">
            <div className="min-w-0">
              <p className="text-[11.5px] font-semibold text-ink-2">关闭窗口时</p>
            </div>
            <div className="mt-2 grid grid-cols-2 gap-2">
              {(
                [
                  { key: "tray", name: "最小化到托盘" },
                  { key: "exit", name: "关窗退出" },
                ] as const
              ).map((opt) => {
                const active = closeAction === opt.key;
                return (
                  <button
                    key={opt.key}
                    onClick={() => settings.set("closeAction", opt.key)}
                    className={cn(
                      "rounded-inner border px-3 py-2 text-center transition-all duration-200",
                      active
                        ? "border-transparent bg-white shadow-[0_10px_22px_-14px_rgba(30,32,80,0.55)]"
                        : "border-white/50 bg-white/35 hover:bg-white/60"
                    )}
                  >
                    <span className="block text-[11.5px] font-semibold text-ink">{opt.name}</span>
                  </button>
                );
              })}
            </div>
          </div>

          {/* ③ 开场动画自动跳转：只有单行文本 + Switch，用 items-center 上下居中 */}
          <div className="flex items-center gap-3 rounded-inner border border-white/60 bg-white/40 p-3">
            <div className="min-w-0 flex-1">
              <p className="text-[11.5px] font-semibold text-ink-2">开场动画自动跳转</p>
            </div>
            <Switch
              checked={bootAutoEnter}
              onCheckedChange={(v) => settings.set("bootAutoEnter", v)}
              label="开场动画自动跳转"
            />
          </div>

          {/* ③ 开场主题音 */}
          <div className="flex items-start gap-3 rounded-inner border border-white/60 bg-white/40 p-3">
            <div className="min-w-0 flex-1">
              <p className="text-[11.5px] font-semibold text-ink-2">开场主题音</p>
              {/* 自定义音频导入：选文件 / 试听 / 恢复内置 */}
              <BootSoundImport />
            </div>
            <Switch
              checked={bootSound}
              onCheckedChange={(v) => settings.set("bootSound", v)}
              label="开场主题音"
            />
          </div>

        </div>
      )}

      {tab === "lyrics" && (
        <div className="space-y-4">
          {/* 任务栏迷你歌词条：默认开启，随托盘图标占位自动左移。
              与下方特效卡片同一行结构（p-3 + px-2.5 + items-center），
              开关右缘落在同一条垂直线上。 */}
          <div className="rounded-inner border border-white/60 bg-white/40 p-3">
            <div className="flex items-center gap-3 rounded-[10px] px-2.5 py-1.5">
              <div className="min-w-0 flex-1">
                <p className="text-[12px] font-semibold text-ink">任务栏迷你歌词条</p>
              </div>
              <Switch
                checked={settings.get<boolean>("taskbarMiniEnabled", true)}
                onCheckedChange={(v) => {
                  settings.set("taskbarMiniEnabled", v);
                  void (v ? api.openMiniWindow() : api.closeMiniWindow()).catch((e) =>
                    toast.error(`切换任务栏歌词失败：${e}`)
                  );
                }}
                label="任务栏迷你歌词条"
              />
            </div>
          </div>

          <div>
            <p className="mb-2 text-[11.5px] font-semibold text-ink-2">配色方案</p>
            <div className="grid grid-cols-2 gap-2 sm:grid-cols-3">
              {SCHEMES.map((s) => (
                <button
                  key={s.key}
                  onClick={() => settings.set("lyricScheme", s.key)}
                  className={cn(
                    "relative flex items-center gap-2 rounded-inner border px-2 py-2 text-left transition-all duration-200 ease-soft",
                    scheme === s.key
                      ? "border-transparent bg-[linear-gradient(180deg,#2b2d3a,#191a22)] text-white shadow-[0_12px_22px_-14px_rgba(20,21,28,0.8)]"
                      : "border-white/55 bg-white/40 text-ink hover:bg-white/65"
                  )}
                >
                  {/* 色板：直接给眼睛看这套配色长什么样，比纯文字描述有用 */}
                  <span
                    className="h-7 w-7 shrink-0 rounded-[9px] ring-1 ring-black/10"
                    style={{ background: s.swatch }}
                  />
                  <span className="min-w-0">
                    <span className="block truncate whitespace-nowrap text-[11.5px] font-semibold">
                      {s.name}
                      {/* 默认配色在名字后面标注。写在名字行内而不是另起一行，
                          省掉一格高度，六个卡片仍能排成 3×2 的整齐网格。 */}
                      {s.key === LYRIC_DEFAULTS.scheme && (
                        <span
                          className={cn(
                            "ml-0.5 text-[9px] font-medium",
                            scheme === s.key ? "text-white/60" : "text-ink-3"
                          )}
                        >
                          （默认）
                        </span>
                      )}
                    </span>
                    <span
                      className={cn(
                        "mt-0.5 block truncate text-[9.5px] leading-snug",
                        scheme === s.key ? "text-white/55" : "text-ink-3"
                      )}
                    >
                      {s.desc}
                    </span>
                  </span>
                </button>
              ))}
            </div>
          </div>

          <div>
            <div className="mb-1 flex items-center justify-between">
              <p className="text-[11.5px] font-semibold text-ink-2">
                背景透明度
                <span className="ml-1 font-medium text-ink-3">（默认 70%）</span>
              </p>
              <span className="text-[11px] font-semibold tabular-nums text-accent-deep">{opacity}%</span>
            </div>
            <input
              type="range"
              min={0}
              max={100}
              value={opacity}
              onChange={(e) => settings.set("lyricOpacity", Number(e.target.value))}
              className="slider"
            />
          </div>

          <div>
            <div className="mb-1 flex items-center justify-between">
              <p className="text-[11.5px] font-semibold text-ink-2">
                字号
                <span className="ml-1 font-medium text-ink-3">（默认 50px）</span>
              </p>
              <span className="text-[11px] font-semibold tabular-nums text-accent-deep">{fontSize}px</span>
            </div>
            <input
              type="range"
              min={16}
              max={56}
              value={fontSize}
              onChange={(e) => settings.set("lyricFontSize", Number(e.target.value))}
              className="slider"
            />
          </div>

          {/*
            流体背景。
            🔴 这是 T1 试验版：去掉了 `lighter` 加法混合，改普通 alpha 叠加。
               2026-12-11 完整版曾因「切独占后界面点不动」被永久移除，
               现在按影响因素逐项验证，这一项是最可疑的。
               如果这版仍然卡死，说明不是混合模式的问题，需要继续 T2/T3。
          */}
          <div className="rounded-inner border border-white/60 bg-white/40 p-3">
            {/* 与特效卡片同一行结构（px-2.5 + items-center），开关右缘才能对齐 */}
            <div className="flex items-center gap-3 rounded-[10px] px-2.5 py-1">
              <div className="min-w-0 flex-1">
                <p className="text-[11.5px] font-semibold text-ink-2">歌词区流体背景</p>
              </div>
              <Switch
                checked={fluidOn}
                onCheckedChange={(v) => settings.set("lyricFluidBackdrop", v)}
                label="歌词区流体背景"
              />
            </div>

            {fluidOn && (
              <>
                <div className="mt-2.5 flex items-center justify-between">
                  <p className="text-[11px] font-semibold text-ink-2">强度</p>
                  <span className="text-[11px] font-semibold tabular-nums text-accent-deep">
                    {fluidIntensity}%
                  </span>
                </div>
                <input
                  type="range"
                  min={20}
                  max={100}
                  step={5}
                  value={fluidIntensity}
                  onChange={(e) =>
                    settings.set("lyricFluidIntensity", Number(e.target.value))
                  }
                  className="slider mt-1"
                />
                <p className="mt-1 text-[10px] leading-relaxed text-ink-3/85">
                  数值越高色团越明显；嫌抢字就把这里调低。
                </p>
              </>
            )}
          </div>

          {/* 歌词/频谱特效开关（2026-12-24）—— 统一单列 + 统一行结构：
              label 左、Switch 右且垂直居中，所有 Switch 落在同一条垂直线上（右侧对齐）。 */}
          <div className="rounded-inner border border-white/60 bg-white/40 p-3">
            {/* 标题也套 px-2.5：否则它比下一张卡片的标题左端少 2.5px */}
            <div className="rounded-[10px] px-2.5">
              <p className="text-[11.5px] font-semibold text-ink-2">歌词特效</p>
            </div>
            <div className="mt-1 flex flex-col gap-1">
              {[
                { key: "lyricFxGlow", label: "逐字发光", desc: "唱到的字外发光", value: fxGlow },
                { key: "lyricFxFade", label: "唱过淡出", desc: "唱完先保持再渐隐", value: fxFade },
                { key: "lyricFxBase", label: "当前行底座", desc: "竖条 + 内阴影 + 内边框", value: fxBase },
              ].map((it) => (
                <div
                  key={it.key}
                  className="flex items-center gap-3 rounded-[10px] bg-white/35 px-2.5 py-1.5"
                >
                  <div className="min-w-0 flex-1">
                    <p className="truncate text-[11px] font-semibold text-ink-2">{it.label}</p>
                    <p className="truncate text-[9.5px] text-ink-3">{it.desc}</p>
                  </div>
                  <Switch
                    checked={Boolean(it.value)}
                    onCheckedChange={(v) => settings.set(it.key, v)}
                    label={it.label}
                  />
                </div>
              ))}
            </div>

            {/* 字体重叠动效二选一：两者都作用在同一个字的位移/透明度上（CSS 入场动画会盖住涟漪），
                放在同一个组合框内并互斥联动 —— 开这个，另一个自动关闭。 */}
            <div className="mt-2 rounded-[12px] border border-accent/25 bg-accent-soft/35 p-1.5">
              <div className="flex items-center justify-between px-1.5 pb-1 pt-0.5">
                <span className="text-[10.5px] font-semibold text-ink-2">字体重叠动效</span>
                <span className="rounded-full bg-white/60 px-1.5 py-0.5 text-[9px] font-semibold text-accent-deep">
                  二选一 · 开一关一
                </span>
              </div>
              <div className="flex flex-col gap-1">
                <div className="flex items-center gap-3 rounded-[10px] bg-white/45 px-2.5 py-1.5">
                  <div className="min-w-0 flex-1">
                    <p className="truncate text-[11px] font-semibold text-ink-2">长音涟漪</p>
                    <p className="truncate text-[9.5px] text-ink-3">拖长音的字抬起再落下</p>
                  </div>
                  <Switch
                    checked={motionFx.held}
                    onCheckedChange={(v) => applyMotionToggle("held", v)}
                    label="长音涟漪"
                  />
                </div>
                <div className="flex items-center gap-3 rounded-[10px] bg-white/45 px-2.5 py-1.5">
                  <div className="min-w-0 flex-1">
                    <p className="truncate text-[11px] font-semibold text-ink-2">逐字入场</p>
                    <p className="truncate text-[9.5px] text-ink-3">新行逐字错峰淡入上浮</p>
                  </div>
                  <Switch
                    checked={motionFx.entrance}
                    onCheckedChange={(v) => applyMotionToggle("entrance", v)}
                    label="逐字入场"
                  />
                </div>
              </div>
            </div>
          </div>

          {/* 长音涟漪：拖长音的那一个字会抬起来再落下。
              判定依据是「这个字持续了多久」，阈值越高越不容易触发。
              灵敏度数值独立保存；涟漪开关关闭时记住数值、提示当前未生效，可一键切回。 */}
          <div
            className={cn(
              "rounded-inner border border-white/60 bg-white/40 p-3 transition-opacity",
              !motionFx.held && "bg-white/25"
            )}
          >
            <div className="flex items-center justify-between">
              <div className="flex items-center gap-2">
                <p className="text-[11.5px] font-semibold text-ink-2">长音涟漪灵敏度</p>
                {!motionFx.held && (
                  <span className="rounded-[4px] bg-white/70 px-1.5 py-0.5 text-[9px] font-semibold text-ink-3 ring-1 ring-white/80">
                    未开启
                  </span>
                )}
              </div>
              <span className="text-[11px] font-semibold tabular-nums text-accent-deep">
                {heldMs} ms
                {heldMs === HELD_THRESHOLD_DEFAULT && (
                  <span className="ml-1 rounded-[4px] bg-[rgba(46,160,92,0.14)] px-1 py-0.5 text-[9px] font-bold text-[#0A6E55]">
                    默认最优
                  </span>
                )}
              </span>
            </div>

            <input
              type="range"
              min={HELD_THRESHOLD_MIN}
              max={HELD_THRESHOLD_MAX}
              step={50}
              value={heldMs}
              onChange={(e) =>
                settings.set("lyricHeldThresholdMs", Number(e.target.value))
              }
              className={cn("slider mt-2 transition-opacity", !motionFx.held && "opacity-45")}
            />
            {/* 刻度：左右标出极端值的效果，让人知道自己在往哪调 */}
            <div className="mt-1 flex justify-between text-[9.5px] text-ink-3">
              <span>{HELD_THRESHOLD_MIN}ms · 很容易触发</span>
              <span>{HELD_THRESHOLD_MAX}ms · 几乎不触发</span>
            </div>

            <div className="mt-2 flex items-center justify-between gap-2">
              <button
                className="text-[10.5px] font-semibold text-accent-deep hover:underline"
                onClick={() =>
                  settings.set("lyricHeldThresholdMs", HELD_THRESHOLD_DEFAULT)
                }
              >
                恢复默认（{HELD_THRESHOLD_DEFAULT}ms）
              </button>
              {!motionFx.held && (
                <button
                  type="button"
                  className="rounded-full bg-accent-soft px-2.5 py-1 text-[10px] font-semibold text-accent-deep transition hover:brightness-95"
                  onClick={() => applyMotionToggle("held", true)}
                  title="开启长音涟漪并自动关闭逐字入场"
                >
                  开启长音涟漪（关闭逐字入场）
                </button>
              )}
            </div>
          </div>

          {/* 打开桌面歌词窗口：移到长音涟漪下面 */}
          <Button
            variant="accent"
            size="sm"
            className="w-full"
            onClick={async () => {
              try {
                await api.openLyricsWindow();
                // 用**真实可见性**回填，而不是想当然写 true
                const visible = await api.lyricsWindowVisible().catch(() => true);
                setLyricsWindowOpen(visible);
                if (visible) toast.info("桌面歌词已开启，可拖拽到任意位置");
              } catch (e) {
                toast.error(`打开失败：${e}`);
              }
            }}
          >
            <Type size={13} /> 打开桌面歌词窗口
          </Button>

        </div>
      )}

      {tab === "about" && (
        <div className="space-y-3">
          <div className="flex items-center gap-3 rounded-inner border border-white/60 bg-white/45 p-3">
            {/* 真实图标，和桌面/任务栏一致 */}
            <img
              src={appIcon}
              alt=""
              draggable={false}
              className="h-11 w-11 shrink-0 rounded-[12px] object-contain"
            />
            <div>
              <p className="text-[13px] font-semibold text-ink">
                Aurora Music{aboutVersion ? ` ${aboutVersion}` : ""}
              </p>
              <p className="mt-0.5 text-[10.5px] text-ink-2">
                制作者：<b className="font-semibold">五年</b>
              </p>
              <p className="mt-0.5 text-[10.5px] text-ink-3">
                Tauri 2 · Rust 后端 · React + Tailwind 前端 · Web Audio 播放链
              </p>
            </div>
          </div>

          {/* 检查更新：只查不装，有新版开浏览器。启动时后端也会自动查一次，
              查到会在标题栏显示一个小圆点（不打扰）。 */}
          <div className="rounded-inner border border-white/60 bg-white/40 p-3">
            <div className="flex items-start justify-between gap-2">
              <div className="min-w-0 flex-1">
                <p className="text-[11.5px] font-semibold text-ink-2">版本更新</p>
                <p className="mt-0.5 text-[10px] leading-relaxed text-ink-3">
                  {checkState.kind === "busy"
                    ? "正在检查…"
                    : checkState.kind === "text"
                      ? checkState.msg
                      : "从 GitHub 检查是否有新版本，不会自动安装。"}
                </p>
                {aboutDl.state === "downloading" && (
                  <div className="mt-1.5">
                    <p className="text-[9.5px] leading-relaxed text-ink-3">
                      正在下载新版本安装包…{aboutDl.total > 0 ? ` ${aboutDl.percent}%` : ""}
                    </p>
                    <div className="mt-1 h-[5px] w-full overflow-hidden rounded-full bg-black/10">
                      <div
                        className="h-full rounded-full bg-accent transition-[width] duration-200"
                        style={{ width: aboutDl.total > 0 ? `${Math.min(100, aboutDl.percent)}%` : "35%" }}
                      />
                    </div>
                  </div>
                )}
                {aboutDl.state === "done" && (
                  <p className="mt-0.5 break-all text-[9.5px] leading-relaxed text-[#0F7A5F]">
                    已下载到本地：{aboutDl.path}
                  </p>
                )}
                {aboutDl.state === "error" && (
                  <p className="mt-0.5 text-[9.5px] leading-relaxed text-[#B71F35]">下载失败：{aboutDl.msg}</p>
                )}
                {aboutInstallMsg && (
                  <p className="mt-0.5 text-[9.5px] leading-relaxed text-ink-2">{aboutInstallMsg}</p>
                )}
              </div>
              {/* 检查更新：一直放在右上角，不与下面的操作按钮抢行 */}
              <Button
                size="sm"
                variant="ghost"
                className="shrink-0 whitespace-nowrap"
                disabled={checkState.kind === "busy"}
                onClick={runUpdateCheck}
              >
                <RefreshCw size={12} /> 检查更新
              </Button>
            </div>

            {/* 操作按钮：按行排列（每行最多 2 个），不再挤成一排 */}
            {checkState.kind === "text" && checkState.setupUrl && (
              <div className="mt-2.5 space-y-1.5">
                {aboutDl.state === "done" ? (
                  <div className="grid grid-cols-2 gap-1.5">
                    <Button
                      size="sm"
                      variant="soft"
                      className="whitespace-nowrap"
                      onClick={() => void api.revealPath(aboutDl.path).catch(() => {})}
                    >
                      <FolderOpen size={12} /> 打开所在文件夹
                    </Button>
                    <Button
                      size="sm"
                      className="whitespace-nowrap"
                      onClick={() => {
                        void startUpdateInstall(aboutDl.path).then((r) => {
                          setAboutInstallMsg(
                            r.ok
                              ? "已启动安装向导，本软件将自动保存并退出以便覆盖安装；完成向导后重新打开即可。"
                              : `启动安装程序失败：${r.msg}`
                          );
                        });
                      }}
                    >
                      <Rocket size={12} /> 立即安装
                    </Button>
                  </div>
                ) : (
                  <div className="grid grid-cols-2 gap-1.5">
                    <Button
                      size="sm"
                      variant="soft"
                      className="whitespace-nowrap"
                      disabled={aboutDl.state === "downloading"}
                      onClick={() => void downloadUpdate(checkState.setupUrl!, checkState.setupSha256)}
                    >
                      {aboutDl.state === "downloading" ? (
                        <Loader2 size={12} className="animate-spin" />
                      ) : (
                        <Download size={12} />
                      )}
                      {aboutDl.state === "downloading" ? "下载中…" : "软件内下载"}
                    </Button>
                    <Button
                      size="sm"
                      className="whitespace-nowrap"
                      onClick={() => {
                        void api.openExternal(checkState.url!).catch(() => {});
                      }}
                    >
                      <ExternalLink size={12} /> 打开下载页
                    </Button>
                  </div>
                )}
              </div>
            )}
            {checkState.kind === "text" && !checkState.setupUrl && checkState.url && (
              <div className="mt-2.5">
                <Button
                  size="sm"
                  className="whitespace-nowrap"
                  onClick={() => {
                    void api.openExternal(checkState.url!).catch(() => {});
                  }}
                >
                  <ExternalLink size={12} /> 打开下载页
                </Button>
              </div>
            )}
          </div>

          {/* 在线收听缓存 */}
          <OnlineCacheCard />

          <div className="rounded-inner border border-white/60 bg-white/40 p-3">
            <div className="flex items-center justify-between">
              <p className="text-[11.5px] font-semibold text-ink-2">本地数据</p>
              <Button variant="glass" size="xs" onClick={() => void api.openDataDir()}>
                <FolderOpen size={12} /> 打开目录
              </Button>
            </div>
            <p className="mt-1 break-all text-[10.5px] leading-relaxed text-ink-3">{dataDir}</p>
          </div>

          <div className="rounded-inner border border-white/60 bg-white/40 p-3">
            <p className="mb-1.5 flex items-center gap-1.5 text-[11.5px] font-semibold text-ink-2">
              <Keyboard size={13} /> 快捷键
            </p>
            <div className="grid grid-cols-2 gap-x-4 gap-y-1">
              {SHORTCUTS.map(([key, label]) => (
                <div key={key} className="flex items-center justify-between gap-2">
                  <span className="text-[10.5px] text-ink-3">{label}</span>
                  <span className="rounded-[6px] bg-white/70 px-1.5 py-0.5 text-[9.5px] font-semibold text-ink-2">
                    {key}
                  </span>
                </div>
              ))}
            </div>
          </div>

          {/* 无声排查指引：播放页的"听不到声音？点这里"会直接跳到本页（并自动展开）。
              默认折叠，点击标题展开/收起。 */}
          <div className="rounded-inner border border-white/60 bg-white/40 p-3">
            <button
              type="button"
              className="flex w-full items-center justify-between text-left"
              onClick={() => setSilentHelpOpen((v) => !v)}
              aria-expanded={silentHelpOpen}
            >
              <span className="flex items-center gap-1.5 text-[11.5px] font-semibold text-ink-2">
                <Volume2 size={13} /> 听不到声音？按顺序排查
              </span>
              <ChevronDown
                size={14}
                strokeWidth={2.4}
                className={cn(
                  "shrink-0 text-ink-3 transition-transform duration-200",
                  silentHelpOpen && "rotate-180"
                )}
              />
            </button>
            <AnimatePresence initial={false}>
              {silentHelpOpen && (
                <motion.div
                  initial={{ height: 0, opacity: 0 }}
                  animate={{ height: "auto", opacity: 1 }}
                  exit={{ height: 0, opacity: 0 }}
                  transition={{ duration: 0.2, ease: [0.22, 1, 0.36, 1] }}
                  className="overflow-hidden"
                >
                  <ol className="space-y-1.5 pt-1.5 text-[10.5px] leading-relaxed text-ink-3">
                    <li className="flex gap-1.5">
                      <span className="shrink-0 font-semibold text-ink-2">1.</span>
                      <span>
                        确认左上角是<b className="text-ink-2">「正在播放」</b>且进度条在走。
                        若进度不动，说明音频没起来 —— 双击歌曲重新播放一次。
                      </span>
                    </li>
                    <li className="flex gap-1.5">
                      <span className="shrink-0 font-semibold text-ink-2">2.</span>
                      <span>
                        点<b className="text-ink-2">「音频输出」</b>标签，确认输出设备不是
                        「系统默认」而是<b className="text-ink-2">你正在用的音箱/耳机</b>。
                        USB DAC、显示器音箱常见问题是选错了设备。
                      </span>
                    </li>
                    <li className="flex gap-1.5">
                      <span className="shrink-0 font-semibold text-ink-2">3.</span>
                      <span>
                        若开了<b className="text-ink-2">独占模式</b>，先关掉试一次。
                        某些声卡（尤其是 HDMI、USB 音频）独占协商成功但不出声，
                        关掉会回退到共享模式，通常立刻有声。
                      </span>
                    </li>
                    <li className="flex gap-1.5">
                      <span className="shrink-0 font-semibold text-ink-2">4.</span>
                      <span>
                        检查<b className="text-ink-2">音量</b>（播放栏右下角）和系统音量，
                        以及是否误触了静音。
                      </span>
                    </li>
                    <li className="flex gap-1.5">
                      <span className="shrink-0 font-semibold text-ink-2">5.</span>
                      <span>
                        仍无声：点上方<b className="text-ink-2">「打开目录」</b>，进入
                        <code className="mx-0.5 rounded bg-white/70 px-1 text-[10px]">logs</code>
                        文件夹，把 <code className="rounded bg-white/70 px-1 text-[10px]">aurora.log</code>
                        发给开发者 —— 里面记录了设备协商、解码和输出回调的完整过程。
                      </span>
                    </li>
                  </ol>
                  <p className="mt-2 border-t border-white/60 pt-1.5 text-[10px] leading-relaxed text-ink-3">
                    提示：日志里搜 <code className="rounded bg-white/70 px-1">独占引擎启动</code>
                    、<code className="mx-0.5 rounded bg-white/70 px-1">输出回调</code>
                    、<code className="rounded bg-white/70 px-1">解码装载</code>
                    三行，通常能直接定位问题在哪一环。
                  </p>
                </motion.div>
              )}
            </AnimatePresence>
          </div>

          {/* 联系开发者：贴底常驻，点击后原地显示微信号（不跳转、不引用其他功能）。
              Dialog 正文自带 pb-5，在 h-full 弹性列里 mt-auto 会把内容推到底部；
              负 bottom margin 抵消内容的 pb 部分，让按钮真正贴住弹窗底部。 */}
          <div className="mt-auto -mb-4 flex justify-center pt-3">
            <button
              type="button"
              onClick={() => setShowWechat(true)}
              className={cn(
                "rounded-full px-3 py-1 text-[11px] font-medium transition-colors",
                showWechat
                  ? "cursor-default text-ink-2"
                  : "text-ink-3 hover:bg-white/50 hover:text-ink-2"
              )}
            >
              {showWechat ? "微信号：hhqwx001" : "联系开发者"}
            </button>
          </div>
        </div>
      )}
        </div>
      </div>
    </Dialog>
  );
}


/** 关于页「在线收听缓存」卡片：显示占用 + 清理按钮 */
function OnlineCacheCard() {
  const [stats, setStats] = useState<{ bytes: number; files: number; limit: number } | null>(null);
  const [busy, setBusy] = useState(false);
  const load = useCallback(() => {
    void api
      .onlineCacheStats()
      .then(setStats)
      .catch(() => setStats(null));
  }, []);
  useEffect(() => {
    load();
  }, [load]);
  const clear = async () => {
    setBusy(true);
    try {
      const r = await api.onlineClearCache();
      toast.success(`已清理在线缓存（${r.removed} 个文件，移除 ${r.removedSongs} 首在线歌）`);
      const snap = await api.snapshot();
      useApp.getState().applySnapshot(snap);
      load();
    } catch (e) {
      toast.error(`清理失败：${e}`);
    } finally {
      setBusy(false);
    }
  };
  const bytes = stats?.bytes ?? 0;
  const mb = bytes <= 0 ? "0 MB" : bytes < 1024 * 1024 ? `${(bytes / 1024).toFixed(0)} KB` : `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  return (
    <div className="rounded-inner border border-white/60 bg-white/40 p-3">
      <div className="flex items-center justify-between gap-2">
        <div className="min-w-0">
          <p className="text-[11.5px] font-semibold text-ink-2">在线收听缓存</p>
          <p className="mt-0.5 text-[10px] leading-relaxed text-ink-3">
            已用 {mb} · {stats?.files ?? 0} 个文件（上限 {stats ? Math.round(stats.limit / 1024 / 1024) : 1024} MB，超出自动淘汰最旧缓存）
          </p>
        </div>
        <Button variant="glass" size="xs" className="shrink-0 whitespace-nowrap" disabled={busy} onClick={() => void clear()}>
          {busy ? <Loader2 size={12} className="animate-spin" /> : <Trash2 size={12} />} 清理在线缓存
        </Button>
      </div>
    </div>
  );
}
