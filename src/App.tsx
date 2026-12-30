import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { useEffect, useRef, useState } from "react";
import { AmbientBackground } from "@/components/AmbientBackground";
import { DownloadDialog, type DownloadTab } from "@/components/DownloadDialog";
import { EnrichDialog } from "@/components/EnrichDialog";
import { SongInfoDialog } from "@/components/SongInfoDialog";
import { HealthDialog } from "@/components/HealthDialog";
import { EffectsPanel } from "@/components/EffectsPanel";
import { AchievementsPanel } from "@/components/AchievementsPanel";
import { StatsPanel } from "@/components/StatsPanel";
import { AboutDialog } from "@/components/AboutDialog";
import { AchievementCelebration } from "@/components/AchievementCelebration";
import { LyricsPanel } from "@/components/LyricsPanel";
import { NowPlaying } from "@/components/NowPlaying";
import { QueuePanel } from "@/components/QueuePanel";
import { SettingsDialog } from "@/components/SettingsDialog";
import { Sidebar } from "@/components/Sidebar";
import { TitleBar } from "@/components/TitleBar";
import { VisualizerCard } from "@/components/Visualizer";
import { Toasts } from "@/components/ui/Toasts";
import { api } from "@/lib/api";
import { QUALITY_LABEL, type DownloadTask, type EnrichWant, type QueueStats, type Song } from "@/lib/types";
import { engine } from "@/lib/audio";
import { playBootSound, resolveBootSoundSrc, builtinBootSrc, getBuiltinPick } from "@/lib/bootSound";
import { native } from "@/lib/native";
import { useApp } from "@/store/app";
import { usePlayer } from "@/store/player";
import { flushAchievementsNow, useAchievements } from "@/store/achievements";
import { useSettings } from "@/store/settings";
import { useUpdateCache } from "@/store/updateCache";
import type { UpdateCacheSnapshot } from "@/lib/types";
import { toast } from "@/store/toast";
import { lockedAudioHint, lockedAudioPlatform } from "@/lib/utils";
import { LyricBridge } from "@/components/LyricBridge";
import { bootSourcesRuntime } from "@/lib/sources-runtime";

/**
 * 开场幕布自动进入的时长（ms）。
 * 默认内置音（质感女·中文）时长 10.03s，在 10s 开始切走淡出 0.7s，正好收尾。
 * 🔴 与按钮出现时机解耦：`#boot-enter` 仍在 6.6s 淡入（见 index.html），这里只控制自动跳转。
 */
const BOOT_AUTO_ENTER_MS = 10000;

export default function App() {
  const init = useApp((s) => s.init);
  const ready = useApp((s) => s.ready);
  const importFiles = useApp((s) => s.importFiles);
  const importFolder = useApp((s) => s.importFolder);

  const [effects, setEffects] = useState<{ open: boolean; anchor: HTMLElement | null }>({
    open: false,
    anchor: null,
  });
  // 同一个入口再点一次就是收起（触发按钮在浮层外部，popover 自己不会处理它）
  const openEffects = (anchor?: HTMLElement) =>
    setEffects((s) => (s.open ? { ...s, open: false } : { open: true, anchor: anchor ?? null }));
  const closeEffects = () => setEffects((s) => ({ ...s, open: false }));
  // 听歌成就：居中大弹窗（锚点按钮决定展开/收起的原点方向，与体检/设置同套）
  const [achievementsOpen, setAchievementsOpen] = useState(false);
  const achievementsAnchor = useRef<HTMLElement | null>(null);
  const openAchievements = (anchor?: HTMLElement) => {
    if (anchor) achievementsAnchor.current = anchor;
    setAchievementsOpen(true);
  };
  const closeAchievements = () => setAchievementsOpen(false);
  // 听歌统计：只读报表
  const [statsOpen, setStatsOpen] = useState(false);
  const statsAnchor = useRef<HTMLElement | null>(null);
  const openStats = (anchor?: HTMLElement) => {
    if (anchor) statsAnchor.current = anchor;
    setStatsOpen(true);
  };
  const closeStats = () => setStatsOpen(false);
  // 关于 Aurora Music（AU 徽章 → 使用说明弹窗）
  const [aboutOpen, setAboutOpen] = useState(false);
  const aboutAnchor = useRef<HTMLElement | null>(null);
  const openAbout = (anchor?: HTMLElement) => {
    if (anchor) aboutAnchor.current = anchor;
    setAboutOpen(true);
  };
  const closeAbout = () => setAboutOpen(false);
  const [downloadOpen, setDownloadOpen] = useState(false);
  /** 本次打开网络导入落在哪个页签（在线音乐空态会直达 search） */
  const [downloadTab, setDownloadTab] = useState<DownloadTab>("search");
  /** 队列栏「查看更多网络结果」传入的搜索词与序号 */
  const [downloadInitialSearch, setDownloadInitialSearch] = useState<{ query: string; nonce: number } | null>(null);
  const downloadSearchNonceRef = useRef(0);
  // 抓取器：要补的歌曲 id（空数组 = 整库）+ 可选的默认 want（体检按维度带入）
  const [enrich, setEnrich] = useState<{
    open: boolean;
    ids: string[];
    want?: EnrichWant;
  }>({
    open: false,
    ids: [],
  });
  const openEnrich = (ids: string[] = [], want?: EnrichWant) =>
    setEnrich({ open: true, ids, want });
  // 歌曲信息编辑（队列式）：右键菜单 / 体检「手动补全」共用
  const [editSongs, setEditSongs] = useState<Song[]>([]);
  const openEditSongs = (songs: Song[]) => setEditSongs(songs);
  const [healthOpen, setHealthOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  /** 打开设置时停留的标签。"听不到声音"要直接跳到「关于」看排查说明。 */
  const [settingsTab, setSettingsTab] = useState<
    "appearance" | "audio" | "account" | "rules" | "sources" | "lyrics" | "about" | undefined
  >(undefined);
  /**
   * 弹窗的锚点按钮。弹窗以它为 transform-origin「长出来 / 缩回去」，
   * 和音效浮层同一套液体感动效。为 null 时退化为居中缩放。
   */
  const settingsAnchor = useRef<HTMLElement | null>(null);
  const healthAnchor = useRef<HTMLElement | null>(null);
  const downloadAnchor = useRef<HTMLElement | null>(null);

  /** 打开网络导入。anchor = 触发按钮，弹窗以它为锚点长出来 */
  const openDownload = (anchor?: HTMLElement, tab: DownloadTab = "search") => {
    if (anchor) downloadAnchor.current = anchor;
    setDownloadInitialSearch(null);
    setDownloadTab(tab);
    setDownloadOpen(true);
  };

  /** 队列栏混合搜索底部「查看更多网络结果」：打开下载弹窗搜索页并自动搜当前关键词 */
  const openOnlineMore = (anchor?: HTMLElement, query?: string) => {
    const q = (query ?? "").trim();
    if (!q) return;
    if (anchor) downloadAnchor.current = anchor;
    downloadSearchNonceRef.current += 1;
    setDownloadInitialSearch({ query: q, nonce: downloadSearchNonceRef.current });
    setDownloadTab("search");
    setDownloadOpen(true);
  };

  const openSettings = (tab?: typeof settingsTab, anchor?: HTMLElement) => {
    if (anchor) settingsAnchor.current = anchor;
    setSettingsTab(tab);
    setSettingsOpen(true);
  };
  const [dropping, setDropping] = useState(false);

  const toggle = usePlayer((s) => s.toggle);
  const next = usePlayer((s) => s.next);
  const prev = usePlayer((s) => s.prev);
  const volume = usePlayer((s) => s.volume);
  const setVolume = usePlayer((s) => s.setVolume);

  useEffect(() => {
    // 位置轮询必须在应用启动时就建立，不能等第一次播放。
    // 否则 start 一旦失败，界面永远显示 00:00（而引擎可能正在出声）。
    native.ensurePolling();

    /**
     * 🔴 软件内刷新：WebView 重新加载，但音频引擎是**独立于页面**的 Rust 侧线程，
     *    不会跟着停。不清的话刷新后主曲继续播，叠加开场主题音 → 双重声音。
     *
     * 用 `nativeStop`（后端 `stop_all`）而不是 `nativePause`：
     *   · pause 只置暂停标志，位置/ring 都还在；
     *     刷新后位置轮询会把旧位置读回来 → 界面显示 2:30 但引擎是暂停的，状态错乱。
     *   · stop_all 把 output / decoder 全部拆掉，引擎回到"从未播放"的干净状态，
     *     之后进主界面再 playIndex 是全新的从头装载。
     *   冷启动时引擎不存在，stop 是无害空操作（`native_stop` 内部就取锁 + stop_all）。
     *
     * 🔴 必须在 `init()` **之前**、且**不 await**：
     *   init() 里有 `prepare(lastSongId)` 会把歌装回播放器，
     *   如果先 prepare 再 stop，会有几十毫秒的双声。
     *
     * 失败只记日志：不影响启动，但必须留痕 ——
     * 否则以后排查"刷新后还是双重声音"完全没有线索。
     */
    void api.nativeStop().catch((e) => {
      console.warn("[boot] 刷新后清空主音频失败（不影响启动流程）", e);
    });

    // 听歌成就：独立加载（失败也只是按全新用户处理，不影响启动）
    void useAchievements.getState().hydrate();
    void init();
    // 自定义音源运行时：启动当前启用的脚本（沙箱 iframe）+ 桥轮询
    void bootSourcesRuntime().catch((e) => console.warn("[sources] 启动失败", e));
    // 把"独占开关"的持久化状态同步给后端，并**持续订阅**后续变化。
    //
    // 后端 `want_exclusive` 是内存标志，进程重启后归 false；
    // 前端只在设置里存了 `exclusiveOutput`。
    //
    // 🔴 之前是 `setTimeout(1500)` 猜一个时间点同步一次，而且只同步 true、
    // 不同步 false —— 结果：
    //   ① 设置 hydrate 慢了就永远不同步（开关亮着但引擎不知道）
    //   ② 关掉开关时后端从没收到，仍然按独占跑
    // 现在改成订阅 store：hydrate 完成、用户每次拨动，都会推一次。
    // 🔴 防抖：两次推送之间至少隔 1.5 秒。
    //
    // 每次 push 都会让后端重建引擎（WASAPI 协商 2-8 秒）。
    // 如果设置因某种原因快速变化（例如多处代码同时 set），
    // 连续重建会互相打架、并把主线程占满 —— 正是 2026-12-12
    // 「开独占后退设置，界面完全无响应」的成因之一。
    let lastPushAt = 0;
    let pending: number | undefined;
    const push = (on: boolean, immediate = false) => {
      const now = Date.now();
      const wait = immediate ? 0 : Math.max(0, 1500 - (now - lastPushAt));
      if (pending !== undefined) window.clearTimeout(pending);
      pending = window.setTimeout(() => {
        lastPushAt = Date.now();
        void native.syncExclusiveFromSettings(on).catch((e) => {
          console.warn("[exclusive] 同步失败", e);
        });
      }, wait);
    };
    // 初始值（hydrate 后就绪）。立即推送 —— 启动时不能等 1.5 秒，
    // 否则后端前 1.5 秒仍按默认（非独占）跑，会先建一条共享流再拆掉。
    push(Boolean(useSettings.getState().get("exclusiveOutput", false)), true);
    // 订阅后续变化
    // 没有 subscribeWithSelector 中间件，用整体订阅 + 自己比对
    let lastOn = Boolean(useSettings.getState().get("exclusiveOutput", false));
    const unsub = useSettings.subscribe((st) => {
      const on = Boolean(st.values.exclusiveOutput);
      if (on !== lastOn) {
        lastOn = on;
        push(on);
      }
    });
    return () => {
      unsub();
      if (pending !== undefined) window.clearTimeout(pending);
    };
  }, [init]);

  // ------------------------------------------------------------- 下载完成入库（常驻）
  //
  // 🔴 第三批起：下载完成入库由 **Rust 后端在任务完成时直接执行事务**（并持久化 task.ingested），
  //    不再依赖前端窗口在线监听 `done` 事件去调 downloadIngest（杜绝 Ctrl+R 间隙漏入库 / 重复弹两条 toast）。
  //    前端 App 层这里只负责「提示展示 + 兜底刷新曲库快照」（StrictMode 下用 disposed + notified 防重复提示）。
  useEffect(() => {
    const notified = new Set<string>();
    let disposed = false;
    let unsub: (() => void) | null = null;
    void listen<{ kind: string; task: DownloadTask; stats: QueueStats }>(
      "download:task",
      (e) => {
        if (disposed) return;
        const { kind, task } = e.payload;
        if (kind === "done" && !notified.has(task.id)) {
          notified.add(task.id);
          const ingestOk = task.ingested === true || (task.ingested === undefined && !task.ingestError);
          useApp.getState().noteIngestStatus(task.id, ingestOk ? "ok" : "failed");
          void api
            .snapshot()
            .then((snap) => useApp.getState().applySnapshot(snap))
            .catch(() => {});
          if (ingestOk) {
            toast.success(
              `已导入「${task.song.name}」${
                task.actualQuality ? ` · ${QUALITY_LABEL[task.actualQuality]}` : ""
              }`
            );
          } else {
            toast.error(
              `「${task.song.name}」已下载到本地，但写入歌曲列表失败：${task.ingestError || "未知原因"}（可在下载列表点「重新入库」）`
            );
          }
        } else if (kind === "ingest") {
          // 手动点「重新入库」完成后后端推来的状态更新（按钮处已给反馈，这里只刷新列表与曲库快照）
          useApp.getState().noteIngestStatus(task.id, task.ingested === false ? "failed" : "ok");
          void api
            .snapshot()
            .then((snap) => useApp.getState().applySnapshot(snap))
            .catch(() => {});
        } else if (kind === "failed") {
          toast.error(`「${task.song.name}」下载失败：${task.error ?? task.message}`);
        }
      }
    ).then((fn) => {
      if (disposed) {
        fn();
        return;
      }
      unsub = fn;
    });
    return () => {
      disposed = true;
      unsub?.();
    };
  }, []);

  // 更新说明本地缓存：启动先读本地快照（0 网络），订阅后端节流检测/手动检查落盘后的广播实时同步。
  // 打开 AU 弹窗本身不触发任何联网检查。
  useEffect(() => {
    void useUpdateCache.getState().refreshLocal();
    let disposed = false;
    let unsub: (() => void) | null = null;
    void listen<UpdateCacheSnapshot>("update-cache-changed", (e) => {
      if (disposed) return;
      useUpdateCache.getState().applySnapshot(e.payload);
    }).then((fn) => {
      if (disposed) {
        fn();
        return;
      }
      unsub = fn;
    });
    return () => {
      disposed = true;
      unsub?.();
    };
  }, []);

  // 把引擎挂到 window 上，便于在 devtools 里快速排查音频问题（例如 aurora.engine.el.volume）
  useEffect(() => {
    if (!import.meta.env.DEV) return;
    (window as unknown as { aurora: unknown }).aurora = {
      engine,
      player: usePlayer,
      app: useApp,

      /**
       * 诊断"界面点不动"：告诉你某个屏幕坐标处最上层是什么元素。
       *
       * 用法（DevTools 控制台）：
       *   aurora.hit()          → 检测屏幕正中
       *   aurora.hit(300, 500)  → 检测指定坐标
       *
       * 如果返回的不是你想要的按钮，而是某个 div / 遮罩，
       * 那就是它挡住了点击 —— 输出里带完整 CSS 路径和 z-index，
       * 可以直接定位到是哪个组件漏了关闭。
       */
      hit(x?: number, y?: number) {
        const px = x ?? window.innerWidth / 2;
        const py = y ?? window.innerHeight / 2;
        const el = document.elementFromPoint(px, py);
        if (!el) return { point: [px, py], element: null };

        // 拼一条可读的 CSS 路径，例如 div#root > div.fixed.inset-0 > button
        const path: string[] = [];
        let cur: Element | null = el;
        let depth = 0;
        while (cur && depth++ < 8) {
          const id = cur.id ? `#${cur.id}` : "";
          const cls = (cur.className && typeof cur.className === "string")
            ? "." + cur.className.trim().split(/\s+/).slice(0, 4).join(".")
            : "";
          path.unshift(`${cur.tagName.toLowerCase()}${id}${cls}`);
          cur = cur.parentElement;
        }
        const cs = getComputedStyle(el);
        const info = {
          point: [px, py],
          element: `${el.tagName.toLowerCase()}${el.id ? "#" + el.id : ""}`,
          path: path.join(" > "),
          zIndex: cs.zIndex,
          pointerEvents: cs.pointerEvents,
          position: cs.position,
          helps: [
            "如果这里显示的是 #boot / 遮罩 / dialog 背景，说明它没被移除或没设 pointer-events:none",
            "在控制台执行：document.querySelectorAll('#boot').length  （应为 0）",
          ],
        };
        console.warn("[hit]", info);
        return info;
      },
    };
  }, []);

  /**
   * 启动幕布的离场：**由用户点击按钮触发，不再自动关闭**。
   *
   * 交互流程：
   *   ① 第一轮动画播放（约 6.6 秒）→ 按钮「推门而入」淡入（自动跳转仍是 10s，见 BOOT_AUTO_ENTER_MS）
   *   ② 用户点击 → 幕布淡出 → 露出主界面
   *
   * 🔴 为什么不自动关：
   *    用户明确要求"不要让软件自己进入主界面"。品牌动画是给用户看的，
   *    自动 10 秒后消失等于强迫用户掐着秒表等 —— 用户想多看一会儿就该能看到。
   *
   * 🔴 为什么失败路径也要能进：
   *    如果 ready 因某种原因一直为 false（例如数据库损坏），
   *    按钮点了也不该把用户永远困在启动页。所以点击只负责"移除幕布"，
   *    不依赖 ready —— ready 只用于决定按钮**是否可点**（置灰 vs 可点）。
   */
  useEffect(() => {
    const boot = document.getElementById("boot");
    const btn = document.getElementById("boot-enter") as HTMLButtonElement | null;
    if (!boot || !btn) return;

    /**
     * 开场主题音。
     *
     * 音频来源：用户导入的（`%APPDATA%\...\boot-theme.<ext>`）优先，
     * 没有就用打包内置的 `public/boot-theme.mp3`。两条路径**没有区别**，
     * 都从头播（用户拍板 2026-12-12，取消了原先"内置从 3.4s 起播"的特殊逻辑）。
     *
     * 🔴 必须在**最早**的时机开播，且不能依赖任何 await ——
     *    CSS 时间轴从页面加载那一刻就开始跑，这里晚 200ms 才启动
     *    就会整体错位，后段的音对不上画面。
     *
     * 🔴 但设置项 hydrate 一定晚于这里（要 await api.snapshot()，读盘 + IPC，
     *    实测 200~600ms）。之前"先用默认值 true 起播，发现关了再 stop"
     *    会**先漏出几百毫秒的声音** —— 用户反馈「关闭开场音效的时候开始还会有声音」
     *    就是这个原因（≈0.3s 足够听出一次进音）。
     *
     * 🔴 现在：**用音量 0 起播**。
     *    - 元素立刻开始解码 + 走时间轴（时机对，后面抬高音量不错位）
     *    - hydrate 后：
     *        · 用户关了 → `stop(0.15)`，音量本来就是 0，一秒都听不到
     *        · 用户开着 → `setVolume(1)`，从当前正确进度无缝接上，不漏拍
     *
     * 🔴 音源选择：空源元素先建好，`bootSoundSrc()` 一次 IPC（<5ms，失败回落内置）
     *    拿到最终地址后 `setSrc` 只装一次 —— 不先播内置再换源（那样会先漏 1~2 秒内置音）。
     *
     * 🔴 播放行为（用户拍板）：
     *    · 不循环，播完即静默；
     *    · 自动模式在切页那一刻淡出（0.7s，与幕布 leaving 同步）；
     *    · 手动模式播完就停，不主动淡出。
     */
    // 🔴 不再「先用内置起播，查到自定义再换源」：
    //    内置与自定义音频头里有 1~2 秒延迟/前导静音，换源时 keepTime=0 且内置早已可闻，
    //    用户会听到内置先响 1~2 秒才切到自定义（2026-12-25 反馈）。
    //    现在先建空源元素（占住自动播放许可、保住时间轴），一次 IPC 查到最终地址后**只装一次源**：
    //    有自定义 → 只播自定义；没有 → 只播内置。全程同一个元素，绝不出两次声。
    const sound = playBootSound("", 0);
    let soundStopped = false;
    /** 淡出时长（秒）。自动模式切页用 0.7，与 `.leaving` 的 0.7s 过渡对齐 */
    const stopSound = (duration = 0.7) => {
      if (soundStopped) return;
      soundStopped = true;
      // 🔴 必须 try/catch —— 淡出链里要建 AudioContext，失败会抛。
      //    吞掉的话失败完全静默，声音就一直挂着。
      try {
        sound.stop(duration);
      } catch (e) {
        console.warn("[bootSound] 淡出失败", e);
        sound.kill();
      }
    };
    /**
     * 根据设置决定"抬起来还是收掉"。
     *
     * 只在设置**已 hydrate** 时才动 —— hydrate 前 `values` 是空对象 {}，
     * 这时读 `bootSound` 只能拿到 fallback，可能刚抬起来又被关掉（一次可听见的闪音）。
     */
    const applySoundSetting = () => {
      const st = useSettings.getState();
      if (Object.keys(st.values).length === 0) return; // 还没 hydrate
      if (st.values.bootSound === false) stopSound(0.15);
      else sound.setVolume(1);
    };
    applySoundSetting();
    const unsubSound = useSettings.subscribe(applySoundSetting);

    // 解析最终音源（自定义优先，否则内置），装一次。失败只记日志并回落内置。
    void resolveBootSoundSrc()
      .then((src) => {
        if (soundStopped) return;
        sound.setSrc(src || builtinBootSrc(getBuiltinPick()));
      })
      .catch((e) => {
        console.warn("[bootSound] 解析开场音源失败，回落内置", e);
        if (!soundStopped) sound.setSrc(builtinBootSrc(getBuiltinPick()));
      });

    // ready 未就绪时按钮不可点，避免在数据没加载完时露出空界面。
    // 🔴 用 class 控制视觉，不用内联 style.opacity ——
    //    内联样式会覆盖 `btnIn` 动画的终态（opacity: 1），
    //    导致按钮永远停在 0.55 的半透明状态。
    // 🔴 这里用 getState() 实时读（本 effect 只跑一次，捕获的 ready 是初始 false）：
    //    真正的禁用状态由下面的 [ready] effect 负责同步。
    const readyNow = useApp.getState().ready;
    btn.disabled = !readyNow;
    btn.classList.toggle("is-waiting", !readyNow);

    /**
     * 幕布离场。**必须幂等** —— 现在有两个入口（按钮 click、document 冒泡），
     * 快速连点/点按钮时两边都会调过来。重复执行会叠出多次 stopSound 与
     * 多个 720ms 后的 remove（第二次 remove 已无节点，无害但浪费）。
     */
    let left = false;
    const leave = () => {
      if (left) return;
      left = true;
      // 🔴 先收音：用户可能 1 秒就点进来，后面十几秒的音乐不能再冒出来。
      //    0.7s 淡出，与 `.leaving` 的 0.7s 过渡完全同步 —— 画面暗下去的同时声音收掉。
      stopSound(0.7);
      boot.classList.add("leaving");
      // 必须等淡出结束再 remove，否则会看到"咣"一下切走
      window.setTimeout(() => boot.remove(), 720);
      // 同时解除 pointer-events，让主界面立刻可交互
      boot.style.pointerEvents = "none";
    };

    /**
     * 🔴 幕布存在期间，主播放器必须是停的。
     *
     * 场景：软件内刷新 → WebView 重新加载 → 幕布重现。引擎在 Rust 侧，
     * 不一定随页面销毁，所以这里再补一道保险（上面的 `nativeStop()` 已经清过一次，
     * 但那次是 effect 刚跑时，若引擎正在异步重建就可能漏掉）。
     *
     * 冷启动时这是无害空操作。失败只记日志。
     */
    void api.nativeStop().catch((e) => {
      console.warn("[boot] 幕布期间停止主音频失败（不影响启动流程）", e);
    });
    // store 同步：否则界面显示"在播"，点播放按钮走暂停分支，点了没反应
    if (usePlayer.getState().playing) {
      usePlayer.setState({ playing: false });
    }

    const onClick = () => {
      if (!useApp.getState().ready) return;
      leave();
    };
    // 键盘：Enter / Space 都能触发（button 原生支持，这里只补一层保险）
    btn.addEventListener("click", onClick);

    /**
     * 点击画面任意处跳过开场。
     *
     * 🔴 之前只有按钮可点 —— 而幕布上唯一 pointer-events:auto 的元素就是
     *    那个按钮，其余全是 none（防止幕布卡住时挡点击）。所以「点别处」
     *    什么都不会发生，而用户以为随便点都能跳过（页面上写着提示）。
     *
     *    这里在 document 上挂一个冒泡监听：幕布还在时，任何点击都触发离开。
     *    用 document 而不是 #boot —— 幕布 pointer-events:none，收不到事件。
     *    挂冒泡阶段 + 检查 `e.target` 不在按钮内，避免按钮自己的 click
     *    和这里重复触发（leave 有 own 守卫，但双份 stopSound 会出问题）。
     */
    const onDocClick = (e: MouseEvent) => {
      if (!document.getElementById("boot")) return;   // 幕布已移除
      if (e.target instanceof Node && btn.contains(e.target)) return; // 交给 onClick
      onClick();
    };
    document.addEventListener("click", onDocClick);

    // 兜底：如果用户 30 秒没点，且 ready 早就绪，仍然**不自动关**，
    // 只在控制台提示一次，方便排查"用户以为卡住了"的反馈。
    const hint = window.setTimeout(() => {
      if (document.getElementById("boot")) {
        console.log("[boot] 幕布仍在等待用户点击「推门而入」");
      }
    }, 30000);

    return () => {
      btn.removeEventListener("click", onClick);
      document.removeEventListener("click", onDocClick);
      window.clearTimeout(hint);
      unsubSound();
      // 组件卸载（例如设置项变化导致 effect 重建）时也要收音，
      // 否则多次重复进入会叠出多条音轨。
      stopSound();
    };
    // 🔴 依赖必须是 []（只在挂载时跑一次）：
    //    之前依赖 [ready] → ready 变成 true 时清理会 stopSound() 并重新
    //    playBootSound()，音乐会从 0 重播，表现为「声音先播了一段又从头开始」。
    //    `ready` 只影响按钮可点状态与自动跳转，放到下面的独立 effect 里处理。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // 幕布按钮可点状态 + 自动跳转（与音频 effect 解耦）：
  // ready 变化只改按钮 / 定时器，不碰音频，避免音乐从头重播。
  useEffect(() => {
    const btn = document.getElementById("boot-enter") as HTMLButtonElement | null;
    if (!btn) return;
    btn.disabled = !ready;
    btn.classList.toggle("is-waiting", !ready);

    // ---- 自动跳转 ----
    // 设置项 `bootAutoEnter` 为真时，第一轮动画播完（按钮淡入的时刻）自动离开。
    //
    // 🔴 计时基准必须用「幕布出现时刻」__bootShownAt（index.html 内联脚本记录），
    //    不能用此刻重新起 10s：画面动画（CSS）从页面加载就开始了，而这里
    //    要等 ready（snapshot+IPC，实测 200~800ms）。若从此刻起 10s，画面早跑、
    //    声音被延后，表现就是「开场音效播放滞后、没播完就切进主界面」。
    //    所以按「已展示时长」反推剩余时间；remaining<=0 时立刻离开。
    let autoTimer = 0;
    if (ready && useSettings.getState().get<boolean>("bootAutoEnter", false)) {
      const shownAt =
        typeof (window as unknown as { __bootShownAt?: number }).__bootShownAt === "number"
          ? (window as unknown as { __bootShownAt?: number }).__bootShownAt!
          : performance.now();
      const remaining = Math.max(0, BOOT_AUTO_ENTER_MS - (performance.now() - shownAt));
      autoTimer = window.setTimeout(() => {
        // 幕布还在才触发（别重复 leave / 别对已移除的幕布操作）
        if (document.getElementById("boot")) {
          const b = document.getElementById("boot-enter") as HTMLButtonElement | null;
          if (b) b.click(); // 复用原 click 路径（leave 幂等）
        }
      }, remaining);
    }
    return () => {
      if (autoTimer) window.clearTimeout(autoTimer);
    };
  }, [ready]);

  // ------------------------------------------------------------- 记住窗口尺寸
  useEffect(() => {
    const win = getCurrentWindow();
    let timer = 0;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    const save = async () => {
      try {
        const size = await win.innerSize();
        const scale = await win.scaleFactor();
        await api.saveWindowSize(Math.round(size.width / scale), Math.round(size.height / scale));
      } catch {
        /* 忽略 */
      }
    };
    void win
      .onResized(() => {
        window.clearTimeout(timer);
        timer = window.setTimeout(() => void save(), 600);
      })
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      });
    return () => {
      disposed = true;
      window.clearTimeout(timer);
      unlisten?.();
    };
  }, []);

  // ------------------------------------------------------------- 关窗前把设置写盘
  //
  // 🔴 `settings.set()` 有 320ms 尾随防抖（拖动滑块时避免频繁写盘）。
  //    以前只有 TitleBar 的 X 按钮会先 `flush()` 再退出；
  //    用 **Alt+F4 / 任务栏关闭 / 系统关机** 走的是后端的 CloseRequested
  //    直通路径 —— 防抖里还没落盘的那一次改动（音量、窗口尺寸、
  //    刚点的某个开关）就直接丢了。
  //
  //    现在后端在 CloseRequested 里 `prevent_close()` 并推
  //    `app-close-requested` 事件，这里收到后 flush → quit。
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    let closing = false;
    void listen("app-close-requested", () => {
      if (closing) return;
      closing = true;
      void (async () => {
        // 播放记忆：退出前把当前曲目与进度立刻写入设置（不等 3s 节流）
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
        try {
          await useSettings.getState().flush();
        } catch {
          /* 写盘失败也得能退出 */
        }
        // 听歌成就：退出前尽力把内存里的最新累计写盘
        try {
          await flushAchievementsNow();
        } catch {
          /* 失败不影响退出 */
        }
        try {
          await api.quit();
        } catch {
          // 老后端没有 quit 命令时兜底关闭
          await getCurrentWindow().close().catch(() => {});
        }
      })();
    }).then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  // ------------------------------------------------------------- 托盘菜单 / 隐藏到托盘
  //
  // 托盘菜单的播放控制由后端转发成 `tray-control` 事件（payload: toggle/prev/next）。
  // 用 getState() 取最新动作本体，避免闭包里拿到旧引用。
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let unlistenHide: (() => void) | undefined;
    let closeDisposed = false;
    void listen<string>("tray-control", (e) => {
      const s = usePlayer.getState();
      if (e.payload === "toggle") s.toggle();
      else if (e.payload === "prev") s.prev();
      else if (e.payload === "next") s.next();
    }).then((fn) => {
      if (closeDisposed) fn();
      else unlisten = fn;
    });
    // 隐藏到托盘前：把防抖中的设置写盘（隐藏不退出，但下次崩了就没机会补写）
    void listen("app-hide-to-tray", () => {
      // 播放记忆：隐藏前也立刻记录当前进度
      try {
        const p = usePlayer.getState();
        const id = p.playingId || p.current()?.id || "";
        if (id) {
          const st = useSettings.getState();
          st.set("lastSongId", id);
          st.set("lastPosition", Math.max(0, Math.round(p.position)));
        }
      } catch {
        /* ignore */
      }
      void useSettings.getState().flush().catch(() => undefined);
      try {
        flushAchievementsNow();
      } catch {
        /* ignore */
      }
    }).then((fn) => {
      if (closeDisposed) fn();
      else unlistenHide = fn;
    });
    return () => {
      closeDisposed = true;
      unlisten?.();
      unlistenHide?.();
    };
  }, []);

  // ------------------------------------------------------------- 记住最后播放
  // lastSongId / lastPosition 由 player.ts 在切歌/暂停/seek/tick 节流/退出时写入；
  // 这里不再覆盖（否则切换歌单时 current() 变了也会写，且会把进度冲掉）。

  // ------------------------------------------------------------- 拖拽导入
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void getCurrentWindow()
      .onDragDropEvent((event) => {
        const p = event.payload;
        if (p.type === "over") setDropping(true);
        else if (p.type === "leave") setDropping(false);
        else if (p.type === "drop") {
          setDropping(false);
          const paths = p.paths ?? [];
          if (!paths.length) return;
          void (async () => {
            const files: string[] = [];
            const locked: string[] = [];
            let skippedNonAudio = 0;
            for (const path of paths) {
              // 🔴 先挑出平台加密格式。
              //    不挑的话它会落进 else 分支被当成文件夹导入 ——
              //    一个 .ncm 文件传给 importFolder，得到的是空结果，
              //    用户完全不知道发生了什么。
              if (lockedAudioPlatform(path)) {
                locked.push(path);
                continue;
              }
              if (/\.(mp3|wav|flac|ogg|oga|opus|m4a|m4r|aac|mp4)$/i.test(path)) {
                files.push(path);
              } else if (/\.(jpe?g|png|webp|gif|bmp|ico|txt|lrc|srt|pdf|zip|rar|7z|exe|mp4|mkv|avi|mov)$/i.test(path)) {
                skippedNonAudio++;
              } else {
                await importFolder(path);
              }
            }
            if (skippedNonAudio > 0) {
              toast.info(`已忽略 ${skippedNonAudio} 个非音频文件（支持导入音频文件或整个文件夹）`);
            }
            if (locked.length) {
              const hint = lockedAudioHint(locked);
              if (hint) toast.info(hint);
            }
            if (files.length) await importFiles(files);
          })();
        }
      })
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [importFiles, importFolder]);

  // ------------------------------------------------------------- 禁用空白处右键菜单
  //
  // WebView2 的默认右键菜单里有「刷新 / 另存为 / 打印 / 检查」这些浏览器项，
  // 桌面播放器里出现不合适（用户反馈）。
  //
  // 🔴 只保留输入框的原生菜单：只有它真正需要「复制 / 粘贴 / 拼写检查」。
  //    按钮、列表、歌词等一律禁掉 —— 它们右键出来也就是浏览器菜单，没意义。
  //
  // ⚠️ 不会误伤自定义右键菜单：QueuePanel 的歌单/歌曲右键菜单走
  //    `menu.open()`，里面有 `e.stopPropagation()`，事件到不了 document，
  //    这里的监听根本收不到（见 ui/ContextMenu.tsx）。
  useEffect(() => {
    const onContextMenu = (e: MouseEvent) => {
      const t = e.target as HTMLElement | null;
      if (!t) return;
      // 输入类元素保留原生菜单
      if (t.closest("input, textarea, [contenteditable='true']")) return;
      e.preventDefault();
    };
    document.addEventListener("contextmenu", onContextMenu);
    return () => document.removeEventListener("contextmenu", onContextMenu);
  }, []);

  // ------------------------------------------------------------- 快捷键
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      const typing =
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.isContentEditable);

      if (typing) return;

      if (e.ctrlKey && e.key.toLowerCase() === "o") {
        e.preventDefault();
        void (async () => {
          if (e.shiftKey) {
            const folder = await openDialog({ directory: true, multiple: false });
            if (typeof folder === "string") await importFolder(folder);
          } else {
            const picked = await openDialog({
              multiple: true,
              filters: [
                {
                  name: "音频文件",
                  extensions: ["mp3", "wav", "flac", "ogg", "m4a", "aac", "opus"],
                },
              ],
            });
            if (Array.isArray(picked) && picked.length) {
              // 文件对话框的过滤器挡不住全部（用户可能选"所有文件"），
              // 这里再筛一遍并提示
              const hint = lockedAudioHint(picked);
              if (hint) toast.info(hint);
              await importFiles(picked.filter((f) => !lockedAudioPlatform(f)));
            }
          }
        })();
        return;
      }

      // 有弹窗打开时，空格/方向键留给弹窗内交互，不操控后台播放
      const modalOpen = Boolean(document.querySelector('.dlg-panel[data-phase="in"], [role="dialog"][data-phase="in"]'));
      if (modalOpen) return;

      if (e.code === "Space") {
        if (target?.closest('button, [role="slider"], [type="range"]')) return;
        e.preventDefault();
        toggle();
      } else if (e.ctrlKey && e.key === "ArrowRight") {
        e.preventDefault();
        next();
      } else if (e.ctrlKey && e.key === "ArrowLeft") {
        e.preventDefault();
        prev();
      } else if (e.ctrlKey && e.key === "ArrowUp") {
        e.preventDefault();
        setVolume(Math.min(100, volume + 5));
      } else if (e.ctrlKey && e.key === "ArrowDown") {
        e.preventDefault();
        setVolume(Math.max(0, volume - 5));
      } else if (e.ctrlKey && e.key.toLowerCase() === "l") {
        e.preventDefault();
        void (async () => {
          const open = await api.toggleLyricsWindow();
          usePlayer.getState().setLyricsWindowOpen(open);
        })();
      } else if (e.ctrlKey && e.key.toLowerCase() === "k") {
        e.preventDefault();
        window.dispatchEvent(new CustomEvent("aurora:focus-search"));
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [toggle, next, prev, setVolume, volume, importFiles, importFolder]);

  // ------------------------------------------------------------- 歌词窗口握手
  const bridgeRef = useRef(false);
  useEffect(() => {
    let disposed = false;
    const unsubs: Array<() => void> = [];
    const track = (p: Promise<() => void>) =>
      p.then((fn) => {
        if (disposed) fn();
        else unsubs.push(fn);
      });
    void track(listen("lyrics-ready", () => {
      usePlayer.getState().setLyricsWindowOpen(true);
      bridgeRef.current = true;
    }));
    void track(listen("lyrics-closed", () => {
      usePlayer.getState().setLyricsWindowOpen(false);
    }));
    return () => {
      disposed = true;
      unsubs.forEach((fn) => fn());
    };
  }, []);

  return (
    <div className="aurora-canvas flex h-full w-full flex-col">
      <AmbientBackground />
      <TitleBar />

      <div className="flex min-h-0 flex-1 gap-2.5 px-3 pb-3">
        <Sidebar
          onOpenEffects={openEffects}
          onOpenAchievements={openAchievements}
          onOpenStats={openStats}
          onOpenAbout={openAbout}
          onOpenDownload={openDownload}
          onOpenSettings={(a) => openSettings(undefined, a)}
          onOpenHealth={(a) => {
            if (a) healthAnchor.current = a;
            setHealthOpen(true);
          }}
        />

        <main className="flex min-w-0 flex-1 flex-col gap-2.5">
          <NowPlaying
            onOpenDownload={openDownload}
            // 直达「关于」：那里有完整的无声排查步骤
            onOpenSettings={() => openSettings("about")}
          />
          <div className="flex min-h-0 flex-1 gap-2.5">
            <LyricsPanel className="flex-1" />
            {/* 频谱卡片宽度**跟随窗口**，不再固定 300px。
                🔴 原来写死 300px：全屏后歌词区被拉得很宽、
                频谱仍是 300px 却跟着拉高 → 变成又窄又高的一条，
                横向的柱状图完全失去可读性。
                现在用 clamp：
                  · 下限 300px（和原来一致，小窗口不变）
                  · 上限 46% 且不超过 560px（防止吃掉歌词）
                  · 中间按视口宽度 26% 增长（1920 屏约 500px） */}
            <VisualizerCard
              className="shrink-0"
              onOpenEffects={openEffects}
            />
          </div>
        </main>

        <QueuePanel
          onOpenDownload={openDownload}
          onSearchOnlineMore={openOnlineMore}
          onOpenEnrich={openEnrich}
          onEditSongInfo={openEditSongs}
        />
      </div>

      <EffectsPanel open={effects.open} anchor={effects.anchor} onClose={closeEffects} />
      <AchievementsPanel
        open={achievementsOpen}
        anchor={achievementsAnchor.current}
        onClose={closeAchievements}
      />
      <StatsPanel open={statsOpen} anchor={statsAnchor.current} onClose={closeStats} />
      <AboutDialog open={aboutOpen} anchor={aboutAnchor.current} onClose={closeAbout} />
      <AchievementCelebration />
      <DownloadDialog
        anchor={downloadAnchor.current}
        open={downloadOpen}
        initialTab={downloadTab}
        initialSearch={downloadInitialSearch}
        onClose={() => setDownloadOpen(false)}
      />
      <EnrichDialog
        open={enrich.open}
        ids={enrich.ids}
        want={enrich.want}
        onClose={() => setEnrich((s) => ({ ...s, open: false }))}
      />
      <SongInfoDialog
        open={editSongs.length > 0}
        queue={editSongs}
        onClose={() => setEditSongs([])}
      />
      <HealthDialog
        anchor={healthAnchor.current}
        open={healthOpen}
        onClose={() => setHealthOpen(false)}
        onEnrich={(ids, want) => {
          setHealthOpen(false);
          openEnrich(ids, want);
        }}
        onManualEdit={(songs) => {
          setHealthOpen(false);
          openEditSongs(songs);
        }}
      />
      <SettingsDialog
        anchor={settingsAnchor.current}
        open={settingsOpen}
        initialTab={settingsTab}
        // 关闭时清掉"指定标签"，否则下次从侧边栏打开也会跳到关于页
        onClose={() => {
          setSettingsOpen(false);
          setSettingsTab(undefined);
        }}
      />
      <LyricBridge />
      <Toasts />

      {dropping && (
        <div className="pointer-events-none fixed inset-0 z-[150] flex items-center justify-center bg-[rgba(255,255,255,0.28)] backdrop-blur-[3px]">
          <div className="rounded-panel glass px-8 py-6 text-center shadow-float">
            <p className="text-[15px] font-semibold text-ink">松开即可导入</p>
            <p className="mt-1 text-[11.5px] text-ink-3">支持音频文件与整个文件夹</p>
          </div>
        </div>
      )}
    </div>
  );
}
