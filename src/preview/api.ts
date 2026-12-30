/**
 * 浏览器预览用的 Tauri API 替身（只在 `vite.preview.config.ts` 里被别名替换，
 * 不会进入正式构建的产物）。
 */
import type {
  LazyEnqueueRequest,
  ChartResponse,
  CoverArt,
  CredentialStatus,
  DeleteReport,
  DownloadSettings,
  DownloadTask,
  EnrichApplyItem,
  EnrichRunReport,
  EnrichScanRequest,
  EnrichScanResult,
  EnrichWant,
  ImportOutcome,
  LyricLine,
  ParsedLyrics,
  Playlist,
  PlatformCapability,
  Quality,
  QueueStats,
  RemoteSong,
  SearchResponse,
  Snapshot,
  Song,
  TrackMeta,
} from "@/lib/types";
import { LIBRARY_ID } from "@/lib/types";

const now = Math.floor(Date.now() / 1000);

// ---- 自定义音源（预览内存态）----
const previewSourceState = {
  apis: [
    {
      id: "user_api_a1_1001",
      name: "示例音源（预览）",
      description: "仅用于界面预览，不执行任何脚本",
      version: "1.0.0",
      author: "preview",
      homepage: "",
      sourcePath: "C:/Users/demo/示例音源.js",
      sourceUrl: null,
      allowShowUpdateAlert: true,
      importedAt: now,
      sources: ["酷我音乐", "QQ音乐"],
    },
  ] as Array<Record<string, unknown> & { id: string; name: string; sources: string[] }>,
  activeId: null as string | null,
};
const previewSources = () => ({ apis: previewSourceState.apis, activeId: previewSourceState.activeId });
const previewImport = (name: string, sourcePath: string | null, sourceUrl: string | null) => {
  const id = `user_api_p_${Date.now()}`;
  const entry = {
    id,
    name: name.replace(/\.js$/, "") || "未命名音源",
    description: "（预览导入）",
    version: "1.0.0",
    author: "preview",
    homepage: "",
    sourcePath,
    sourceUrl,
    allowShowUpdateAlert: true,
    importedAt: Math.floor(Date.now() / 1000),
    sources: ["网易云音乐"],
  };
  previewSourceState.apis.push(entry);
  return { apiInfo: entry, apiList: previewSourceState.apis };
};

/** 预览模式的成就数据（内存，不落盘） */
let previewAchievements: Record<string, unknown> = {};

const songs: Song[] = [
  { id: "s1", filepath: "C:/Music/冈仁波齐.mp3", title: "冈仁波齐", artist: "五年", album: "雪线以上", duration: 258000, lrcPath: "C:/Music/冈仁波齐.lrc", addedAt: now },
  { id: "s2", filepath: "C:/Music/小城平南.mp3", title: "小城平南", artist: "五年", album: "", duration: 236000, lrcPath: "", addedAt: now },
  { id: "s3", filepath: "C:/Music/天台夜语.mp3", title: "天台夜语", artist: "五年", album: "", duration: 213000, lrcPath: "", addedAt: now },
  { id: "s4", filepath: "C:/Music/弦上征途.mp3", title: "弦上征途", artist: "五年", album: "", duration: 271000, lrcPath: "", addedAt: now },
  { id: "s5", filepath: "C:/Music/你慢点长大.mp3", title: "你慢点长大", artist: "五年", album: "", duration: 305000, lrcPath: "", addedAt: now },
  { id: "s6", filepath: "C:/Music/光语漫过星墟.mp3", title: "光语漫过星墟", artist: "五年", album: "", duration: 189000, lrcPath: "", addedAt: now },
];

const playlists: Playlist[] = [
  { id: "p1", name: "夜里开车", songIds: ["s2", "s3", "s6"] },
  { id: "p2", name: "藏地民谣", songIds: ["s1", "s4"] },
];

const lyricTexts = [
  "夜色漫过安静的窗",
  "风把路灯吹得摇晃",
  "我把耳机调到刚好",
  "听见城市慢慢睡着",
  "山路尽头还有微光",
  "像谁在远处轻轻唱",
  "把心事折成一封信",
  "寄往没有地址的远方",
  "你慢一点长大就好",
  "我慢一点变老就好",
  "风穿过经幡的缝隙",
  "带走了所有的喧闹",
  "如果还有一首歌没唱完",
  "就让它一直唱下去",
];

const lyrics: ParsedLyrics = {
  lines: lyricTexts.map<LyricLine>((text, i) => ({ timeMs: 8000 + i * 9000, text })),
  title: "冈仁波齐",
  artist: "五年",
  album: "雪线以上",
  offsetMs: 0,
};

const settings = {
  volume: 72,
  playMode: "sequence",
  effect: "classical",
  accent: "aurora",
  lyricFontSize: 50,
  lyricScheme: "lime",
  lyricOpacity: 70,
  lyricAlign: "center",
  lyricFluidBackdrop: true,
  lyricFluidIntensity: 60,
  closeAction: "tray",
  lastSongId: "s1",
};

const snapshot = (): Snapshot => ({
  // 每次返回新数组：zustand 用 Object.is 比较引用，同一引用不会触发重渲染。
  // （songs 也一样 —— reorderSongs 原地排序后必须换引用，否则界面不刷新）
  songs: [...songs],
  playlists: [...playlists],
  currentId: LIBRARY_ID,
  settings,
  dataDir: "C:\\Users\\you\\AppData\\Roaming\\com.fiveyears.auroramusic",
});

const importOutcome = (): ImportOutcome => ({ added: 0, skipped: 0, locked: 0, snapshot: snapshot() });

const wait = (ms = 60) => new Promise((r) => setTimeout(r, ms));

export async function mediaUrl(_path: string): Promise<string> {
  await wait(10);
  return "";
}

export const api = {
  snapshot: async () => (await wait(), snapshot()),
  setSetting: async () => {},
  importFiles: async () => (await wait(200), importOutcome()),
  importFolder: async () => (await wait(300), importOutcome()),
  rescanFolders: async () => null,
  probeDurations: async () => (await wait(200), snapshot()),
  removeSongs: async () => snapshot(),
  relocateSong: async () => snapshot(),
  resolveSongForPlay: async () => ({ status: "ok", song: null, snapshot: snapshot() }),
  deleteLocalFiles: async (ids: string[] = []): Promise<DeleteReport> => {
    await wait(80);
    const list = ids.length ? ids : [];
    return {
      trashed: list.length,
      missing: 0,
      skipped: 0,
      trashedLyrics: 0,
      items: list.map((id) => {
        const s = songs.find((x) => x.id === id);
        return {
          id,
          path: s?.filepath ?? "",
          ok: true,
          reason: "预览环境模拟删除（未触碰磁盘）",
          warnings: [],
        };
      }),
    };
  },
  enrichScan: async (req: EnrichScanRequest): Promise<EnrichScanResult> => {
    await wait(80);
    const selected = songs.filter((s) => (req.ids ?? []).includes(s.id));
    const items = selected.map((s) => ({
      id: s.id,
      path: s.filepath,
      title: s.title,
      artist: s.artist,
      hasLyric: Boolean(s.lrcPath),
      hasCover: false,
      hasArtist: Boolean(s.artist),
    }));
    return { items, clean: 0, total: items.length };
  },
  enrichRun: async (
    _ids: string[] = [],
    _want?: EnrichWant,
    _overwrite?: boolean,
    apply: EnrichApplyItem[] = []
  ): Promise<EnrichRunReport> => {
    await wait(100);
    return {
      applied: {
        ok: 0,
        failed: apply.length,
        items: apply.map((a) => ({
          id: a.id,
          ok: false,
          wroteLyric: false,
          wroteCover: false,
          lyricPath: "",
          message: "预览环境不写入本地标签/歌词文件",
        })),
      },
      matches: [],
    };
  },
  // 预览里要能真的切歌单，否则没法验证「切换歌单后正在播放的曲目不被顶掉」
  setCurrent: async (id?: string) => ({
    ...snapshot(),
    currentId: id ?? LIBRARY_ID,
  }),
  attachLyric: async () => snapshot(),
  updateSongMeta: async () => snapshot(),
  // 预览里真的要能建歌单，否则没法验证"歌单多了会不会挤爆"
  createPlaylist: async (name?: string) => {
    playlists.push({ id: `p${playlists.length + 1}_${Date.now()}`, name: name ?? "新歌单", songIds: [] });
    return snapshot();
  },
  renamePlaylist: async () => snapshot(),
  deletePlaylist: async () => snapshot(),
  addToPlaylist: async () => snapshot(),
  removeFromPlaylist: async () => snapshot(),
  // 预览里真的重排，便于验证拖拽排序（与后端同语义：只改顺序、不丢歌）
  reorderSongs: async (dirId?: string, songIds?: string[]) => {
    if (Array.isArray(songIds)) {
      const ids = songIds.slice();
      if (!dirId || dirId === LIBRARY_ID) {
        songs.sort((a, b) => {
          const ia = ids.indexOf(a.id);
          const ib = ids.indexOf(b.id);
          if (ia === -1 && ib === -1) return 0;
          if (ia === -1) return 1;
          if (ib === -1) return -1;
          return ia - ib;
        });
      } else {
        const pl = playlists.find((p) => p.id === dirId);
        if (pl) {
          pl.songIds.sort((a, b) => {
            const ia = ids.indexOf(a);
            const ib = ids.indexOf(b);
            if (ia === -1 && ib === -1) return 0;
            if (ia === -1) return 1;
            if (ib === -1) return -1;
            return ia - ib;
          });
        }
      }
    }
    return snapshot();
  },
  // 按路径返回不同内容，便于验证「关联歌词」是否真的换了来源
  readLyrics: async (path: string) => {
    await wait(80);
    if (path.includes("新关联")) {
      return {
        ...lyrics,
        lines: [
          { timeMs: 0, text: "（这是新关联的歌词文件）" },
          { timeMs: 3000, text: "第一行来自新文件" },
          { timeMs: 8000, text: "第二行来自新文件" },
        ],
      };
    }
    return lyrics;
  },
  findLyric: async () => lyrics.lines.length && true ? "C:/Music/demo.lrc" : null,
  // 预览里造一份起伏的能量包络：每 400ms 一个字，第 3 个字拖长音
  analyzeEnergy: async (path: string) => {
    void path;
    const stepMs = 50;
    const rms: number[] = [];
    for (let t = 0; t < 200_000; t += stepMs) {
      const inLine = t % 3500;
      // 0-2400 有唱（每 400ms 一个字的包络），2400-3500 间奏静音
      let v = 0.02;
      if (inLine < 2400) {
        const k = Math.floor(inLine / 400);
        v = k === 2 ? 0.5 : (inLine % 400) < 80 ? 0.6 : 0.32;
      }
      rms.push(v);
    }
    return { rms, durationMs: 200_000, stepMs };
  },
  revealPath: async () => {},
  openDataDir: async () => {},
  openLyricsWindow: async () => {},
  // ---- 曲库体检（预览环境模拟数据） ----
  healthScan: async () => ({
    total: 128,
    dims: [
      { key: "missing", label: "缺失文件", count: 2, items: [] },
      { key: "duplicate", label: "重复曲目", count: 4, items: [] },
      { key: "tags", label: "标签残缺", count: 55, items: [] },
      { key: "quality", label: "低码率 / 假无损", count: 14, items: [] },
      { key: "lyric", label: "无歌词", count: 17, items: [] },
      { key: "cover", label: "无封面", count: 14, items: [] },
      { key: "naming", label: "命名不规范", count: 9, items: [] },
      { key: "all", label: "全部歌曲", count: 128, items: [], ids: [] },
    ],
  }),
  alignMetaNames: async () => ({ renamedFiles: 0, wroteTags: 0, failed: [], snapshot: snapshot() }),
  healthDetail: async (dim: string) => {
    const label: Record<string, string> = {
      missing: "缺失文件", duplicate: "重复曲目", tags: "标签残缺",
      quality: "低码率 / 假无损", lyric: "无歌词", cover: "无封面", naming: "命名不规范",
      all: "全部歌曲",
    };
    const mk = (i: number) => ({
      id: `demo-${dim}-${i}`,
      title: ["我想_有你真好", "夜行【DJ版】", "弦上征途", "月色很重"][i % 4],
      artist: "五年",
      path: `C:/Music/示例专辑/我想_有你真好 (${i + 1}).mp3`,
      detail: dim === "naming" ? "含下划线 / 带【】标记" : "缺专辑 / 时长未知",
      action: "none",
      size: 4_800_000 + i * 320_000,
      duration: 233_000 + i * 1000,
      ...(dim === "all"
        ? {
            meta: {
              format: "Mp3",
              album: "示例专辑",
              albumArtist: "五年",
              genre: "流行",
              year: 2023,
              trackNo: i + 1,
              bitrate: 320,
              sampleRate: 44_100,
              bitsPerSample: 16,
              channels: 2,
              hasCover: true,
              hasLyric: i % 2 === 0,
              lossless: false,
            },
          }
        : {}),
    });
    const n = dim === "all" ? 6 : dim === "naming" ? 4 : 2;
    return {
      key: dim,
      label: label[dim] ?? dim,
      count: n,
      items: Array.from({ length: n }, (_, i) => mk(i)),
    };
  },

  // ---- 批量改名（预览环境模拟） ----
  // 模拟真实的「脏名字 → 规范化」场景：
  // 旧名带下划线/【】，新名已按 rename.rs 的规则清洗
  renamePlan: async (ids: string[], template: string) =>
    ids.map((id, i) => {
      const dirty = i === 0 ? "此生必驾318_英语版" : i === 1 ? "夜行【DJ版】" : "我想_有你真好";
      const clean = i === 0 ? "此生必驾318 英语版" : i === 1 ? "夜行 (DJ版)" : "我想 有你真好";
      const stem = template === "trackTitle" ? `0${i + 1}. ${clean}` : `五年 - ${clean}`;
      return {
        id,
        oldName: `五年 - ${dirty}.mp3`,
        newName: `${stem}.mp3`,
        oldPath: `C:/Music/示例专辑/五年 - ${dirty}.mp3`,
        newPath: `C:/Music/示例专辑/${stem}.mp3`,
        status: i === 2 ? "conflict" : "ok",
        message: i === 2 ? "同名文件已存在，为避免覆盖已跳过" : "",
        template: "titleOnly",
      };
    }),
  renameApply: async () => ({ outcome: { renamed: 0, skipped: 0, failed: [] }, snapshot: snapshot() }),
  renameUndo: async () => ({ ok: 0, failed: 0, message: "预览环境不支持撤销", snapshot: snapshot() }),
  renameCanUndo: async () => false,
  writeTextFile: async () => {},
  readTextFile: async () => "{}",
  readImageDataUrl: async () => "",
  toggleLyricsWindow: async () => false,
  lyricsWindowVisible: async () => false,
  openMiniWindow: async () => {},
  closeMiniWindow: async () => {},
  miniWindowVisible: async () => false,
  miniBeginDrag: async () => {},
  openMainWindow: async () => {
    const w = window as unknown as { __previewOpenMainCount?: number };
    w.__previewOpenMainCount = (w.__previewOpenMainCount ?? 0) + 1;
  },
  saveWindowSize: async () => {},
  resetMainWindowSize: async () => {
    const w = window as unknown as { __previewResetWindowSizeCount?: number };
    w.__previewResetWindowSizeCount = (w.__previewResetWindowSizeCount ?? 0) + 1;
  },
  saveLyricsGeometry: async () => {},

  // 预览替身：原生引擎不存在，全部返回"未启动"
  nativeStart: async () => ({
    running: false,
    device: "",
    sample_rate: 0,
    channels: 0,
    sample_format: "",
    exclusive_requested: false,
    exclusive_engaged: false,
    bit_perfect: false,
    bit_perfect_reason: "预览模式",
    exclusive_error: null,
    exclusive_format: "",
  }),
  nativeStatus: async () => ({
    // 预览里假装引擎在独占跑，否则「完美比特」药丸永远不出现，没法看视觉。
    // 源 44.1k / 输出 48k → 如实模拟「关掉跟随采样率」时的重采样场景，
    // 这样预览里也能验证「无重采样」那一项会不会正确显示未达成。
    running: true,
    device: "扬声器 (Realtek(R) Audio)",
    sample_rate: 48000,
    source_rate: 48000,
    rate_matched: true,
    channels: 2,
    sample_format: "S24_4LE",
    exclusive_requested: true,
    exclusive_engaged: true,
    bit_perfect: true,
    bit_perfect_reason: null,
    exclusive_error: null,
    exclusive_format: "S24_4LE",
    eq_enabled: false,
    dynamics_enabled: false,
  }),
  nativeLoad: async () => {},
  nativePlayFile: async () => {},
  nativePlay: async () => {},
  nativePause: async () => {},
  nativeSeek: async () => {},
  nativeSetVolume: async () => {},
  nativePosition: async () => null,
  nativeEnded: async () => false,
  nativeProbeRate: async () => null,
  nativeDurationOf: async () => null,
  nativeSetEq: async () => {},
  nativeSetSpectrum: async () => {},
  nativeStop: async () => {},
  // ---- 开场主题音（预览环境无后端，一律走内置） ----
  bootSoundPath: async () => null,
  bootSoundSrc: async () => null,
  importBootSound: async () => {
    throw new Error("预览环境不支持导入音频");
  },
  importBootSoundWavB64: async () => {
    throw new Error("预览环境不支持导入音频");
  },
  clearBootSound: async () => {},
  bootSoundDuration: async () => null,
  nativeDevices: async (): Promise<{name:string;is_default:boolean;exclusive_capable:boolean}[]> => [],
  nativeSetExclusive: async () => ({
    running: false,
    device: "",
    sample_rate: 0,
    channels: 0,
    sample_format: "",
    exclusive_requested: false,
    exclusive_engaged: false,
    bit_perfect: false,
    bit_perfect_reason: "预览模式",
    exclusive_error: null,
    exclusive_format: "",
  }),
  nativeLog: async () => {},
  nativeSetDynamics: async () => {},
  nativeDiag: async () => ({
    frames_served: 0,
    errors: 0,
    alive: false,
    device: "",
    rate: 0,
    position_ms: 0,
    duration_ms: 0,
    playing: false,
  }),
  quit: async () => {},
  // 自定义音源：预览模式内存假装，不落盘
  sourcesList: async () => {
    const hook = (window as unknown as { __mockSourcesList?: () => Promise<unknown> }).__mockSourcesList;
    if (hook) return hook();
    return previewSources();
  },
  sourcesImportFile: async (path: string) => previewImport(path.split(/[\\/]/).pop() || "local.js", path, null),
  sourcesImportUrl: async (url: string) => previewImport("在线音源（预览）", null, url),
  sourcesRemove: async (ids: string[]) => {
    previewSourceState.apis = previewSourceState.apis.filter((a) => !ids.includes(a.id));
    if (previewSourceState.activeId && ids.includes(previewSourceState.activeId)) previewSourceState.activeId = null;
    return previewSources();
  },
  sourcesSetActive: async (id: string | null) => {
    const hook = (window as unknown as { __mockSourcesSetActive?: (id: string | null) => Promise<unknown> }).__mockSourcesSetActive;
    if (hook) return hook(id);
    previewSourceState.activeId = id;
    return { activeId: id };
  },
  // 运行时：预览模式空实现（不支持执行脚本）
  sourcesScript: async (id: string) => {
    const hook = (window as unknown as { __mockSourcesScript?: (id: string) => Promise<unknown> }).__mockSourcesScript;
    if (hook) return hook(id);
    return null;
  },
  sourcesHttp: async () => ({ statusCode: 200, headers: {}, bytes: 2, raw: "{}" }),
  sourcesCrypto: async (op: string, args: unknown[]) => {
    if (op === "md5") {
      // 仅预览测试用：用 SubtleCrypto 出不了 md5，走已知值兜底
      const a = String(args[0] ?? "");
      return a === "abc" ? "900150983cd24fb0d6963f7d28e17f72" : "0".repeat(32);
    }
    if (op === "deflate" || op === "inflate") return "";
    return null;
  },
  sourcesSetDeclared: async () => {},
  sourcesHealthList: async () => [],
  sourcesHealthReport: async (_scriptId: string, _payload: Record<string, unknown>) => null,
  sourcesProbeAudioUrl: async (_url: string, _referer?: string | null) => ({
    ok: true,
    format: "flac",
    message: "预检通过（flac）",
  }),
  sourcesBridgePoll: async () => null as [number, string] | null,
  sourcesBridgeRespond: async (_slotId: number, _ok: boolean, _json: string) => false,
  sourcesBridgeCancel: async () => {},
  sourcesLocalLyric: async () => null,
  sourcesLocalPic: async () => null,
  sourcesAlertPush: async () => false,
  sourcesAlertTake: async () => null,
  sourcesSetAllowUpdateAlert: async () => true,
  // 嗅探规则：预览模式只回默认值，不写盘
  snifferRulesGet: async () => ({
    effective: {},
    userText: "",
    default: {},
    valid: true,
  }),
  // 端点清单：给几个假端点，够驱动 UI 布局即可
  snifferEndpoints: async () => ({
    endpoints: [
      { platform: "netease", platformLabel: "网易云音乐", name: "search", kind: "search", kindLabel: "搜索", testable: true, value: "https://music.163.com/api/search/get", defaultValue: "https://music.163.com/api/search/get", overridden: false },
      { platform: "netease", platformLabel: "网易云音乐", name: "streamEapi", kind: "stream", kindLabel: "取音频地址", testable: false, value: "https://interface3.music.163.com/eapi/song/enhance/player/url/v1", defaultValue: "https://interface3.music.163.com/eapi/song/enhance/player/url/v1", overridden: false },
      { platform: "kugou", platformLabel: "酷狗音乐", name: "search", kind: "search", kindLabel: "搜索", testable: true, value: "https://songsearch.kugou.com/song_search_v2", defaultValue: "https://songsearch.kugou.com/song_search_v2", overridden: false },
      { platform: "qqmusic", platformLabel: "QQ 音乐", name: "search", kind: "search", kindLabel: "搜索", testable: true, value: "https://c.y.qq.com/splcloud/fcgi-bin/smartbox_new.fcg", defaultValue: "https://c.y.qq.com/splcloud/fcgi-bin/smartbox_new.fcg", overridden: false },
    ],
  }),
  // 一键诊断：预览返回「搜索正常」这一档
  snifferDiagnose: async (probeKeyword?: string) => ({
    keyword: probeKeyword || "周杰伦",
    layer: "search-ok" as const,
    verdict: "[预览] 接口地址正常，搜索能拿到结果。",
    hint: "如果下载拿不到音频，通常是：① 没登录 ② 需要会员 ③ 该平台没版权。",
    platforms: [
      { sourceId: "netease", sourceName: "网易云音乐", state: "ok" as const, stateLabel: "搜索正常", count: 3, elapsedMs: 412, message: "" },
      { sourceId: "kugou", sourceName: "酷狗音乐", state: "ok" as const, stateLabel: "搜索正常", count: 3, elapsedMs: 176, message: "" },
      { sourceId: "qqmusic", sourceName: "QQ 音乐", state: "ok" as const, stateLabel: "搜索正常", count: 3, elapsedMs: 168, message: "" },
    ],
    report: "[预览] 诊断报告",
    okCount: 3,
    emptyCount: 0,
    failCount: 0,
  }),
  snifferRulesValidate: async () => ({ ok: true, errors: [] }),
  snifferRulesSet: async () => true,
  snifferRulesReset: async () => true,
  // 听歌成就：预览里用内存对象（不落盘）
  achievementsGet: async () => previewAchievements,
  achievementsSet: async (data: Record<string, unknown>) => {
    previewAchievements = data;
  },
  achievementsReset: async () => {
    previewAchievements = {};
  },
  // 版本检查：预览返回「已是最新」，不弹提示（避免预览界面出现假更新）
  updateCheck: async () => ({ check: "up-to-date" as const, current: "2.0.0" }),
  updateDownload: async () => ({ path: "C:/demo/updates/Aurora-Music-Setup.exe", fileName: "Aurora-Music-Setup.exe", size: 0 }),
  updateCancelDownload: async () => {},
  updateInstall: async () => {},
  onlineAdd: async () => {
    const hook = (window as unknown as { __mockOnlineAdd?: () => Promise<{ kind: "failed"; message: string }> }).__mockOnlineAdd;
    if (hook) return hook();
    return { kind: "failed" as const, message: "preview 不支持在线收听" };
  },
  onlineClearCache: async () => ({ removed: 0, removedSongs: 0, freedBytes: 0 }),
  onlineCacheStats: async () => ({
    bytes: 0,
    files: 0,
    limit: 1073741824,
    dir: "C:/AuroraData/stream",
  }),
  onlineRepair: async () => ({ ok: false, cover: false, lyric: false }),
  appVersion: async () => "2.0.0",
  getUpdateNotesCache: async () => ({
    currentVersion: "2.0.0",
    currentNotes:
      "### 新增\n- **预览说明**：升级后此处依然常驻显示本版本更新内容\n  - 二级圆点示例：支持加粗小标题与 `code` 行内样式\n\n### 修复\n- 修复切歌停顿问题，文本排版不再显示裸 Markdown 符号",
    currentPublished: "2026-12-24T00:00:00Z",
    currentUrl: "https://github.com/wunian-dev/aurora-music/releases/tag/v2.0.0",
    pendingUpdate: null,
    lastCheckAt: 0,
    isChecking: false,
  }),
  // ---- 网络导入（预览用假数据：只驱动 UI，不落盘）----
  resolveLink: async (): Promise<RemoteSong> => ({
    platform: "netease",
    platformName: "网易云音乐",
    songId: "1901371647",
    name: "冈仁波齐",
    artist: "五年",
    album: "雪线以上",
    duration: 258000,
    streams: [
      {
        url: "https://example.com/a.flac",
        quality: "lossless" as Quality,
        ext: "flac",
        referer: "https://music.163.com/",
      },
    ],
    lyricText: lyricTexts.join("\n"),
    coverUrl: "",
    downloadable: true,
    note: "",
    requestedQuality: "lossless" as Quality,
    availableQuality: "lossless" as Quality,
    sourceRef: "",
  }),
  downloadEnqueue: async () => `dl-${Date.now()}`,
  downloadEnqueueByRef: async (req: LazyEnqueueRequest) => `dl-lazy-${req.trackId}-${Date.now()}`,
  downloadEnqueueBatch: async (reqs: LazyEnqueueRequest[]) =>
    reqs.map((r, i) => `dl-lazy-${r.trackId}-${Date.now()}-${i}`),
  downloadList: async (): Promise<[DownloadTask[], QueueStats]> => [
    [],
    { total: 0, active: 0, queued: 0, completed: 0, failed: 0, paused: 0, bytesDone: 0 },
  ],
  downloadPause: async () => true,
  downloadResume: async () => true,
  downloadCancel: async () => true,
  downloadRetry: async () => true,
  downloadRemove: async () => true,
  downloadPauseAll: async () => 0,
  downloadClearFinished: async () => 0,
  downloadSettingsGet: async (): Promise<DownloadSettings> => ({
    concurrency: 3,
    maxAttempts: 3,
    preferredQuality: "lossless",
    fallbackChain: ["lossless", "high", "standard"],
    embedCover: true,
    saveLyrics: true,
    retryBaseMs: 1200,
    speedLimitKbps: 0,
    saveDir: "",
  }),
  downloadSettingsSet: async (s: DownloadSettings) => s,
  downloadPlatforms: async (): Promise<PlatformCapability[]> => [
    { key: "netease", name: "网易云音乐", audio: true, lyrics: true, needsLogin: false, note: "完整支持" },
    { key: "kugou", name: "酷狗音乐", audio: true, lyrics: true, needsLogin: false, note: "分享链解析" },
    { key: "qqmusic", name: "QQ 音乐", audio: false, lyrics: true, needsLogin: true, note: "仅歌词" },
  ],
  downloadIngest: async (): Promise<Snapshot> => snapshot(),
  // ---- 音源账号（预览：内存里存，刷新即丢）----
  openExternal: async () => {},
  credentialStatus: async (): Promise<CredentialStatus[]> => [
    {
      platform: "netease",
      loggedIn: false,
      summary: "未登录",
      requiredFields: [
        { key: "cookie", label: "Cookie", placeholder: "MUSIC_U=xxxx", secret: true },
      ],
      unlockHint: "登录后可获取会员曲目的无损音质",
      steps: [
        { text: "用系统浏览器打开网易云音乐网页版，扫码登录", key: "" },
        { text: "按 F12 → Application → Cookies", key: "" },
        { text: "找到这一行，双击 Value 复制", key: "MUSIC_U" },
      ],
      loginUrl: "https://music.163.com/#/login",
      note: "Cookie 有效期通常几个月。",
      vaultError: "",
    },
    {
      platform: "kugou",
      loggedIn: false,
      summary: "未登录",
      requiredFields: [
        { key: "token", label: "Token", placeholder: "Cookie 里的 token", secret: true },
        { key: "userid", label: "用户 ID", placeholder: "Cookie 里的 userid", secret: false },
      ],
      unlockHint: "登录后可下载需付费/VIP 的曲目",
      steps: [
        { text: "打开酷狗网页版并登录", key: "" },
        { text: "F12 → Application → Cookies，复制 Value", key: "token" },
        { text: "同样方式复制", key: "userid" },
      ],
      loginUrl: "https://www.kugou.com/",
      note: "只需要 token 和 userid 两项。",
      vaultError: "",
    },
    {
      platform: "qqmusic",
      loggedIn: false,
      summary: "未登录",
      requiredFields: [
        { key: "uin", label: "QQ 号", placeholder: "例如 123456789", secret: false },
        { key: "authst", label: "authst", placeholder: "Cookie 里的 qm_keyst", secret: true },
      ],
      unlockHint: "登录后才能拿到音频直链（否则仅歌词）",
      steps: [
        { text: "打开 QQ 音乐网页版扫码登录", key: "" },
        { text: "F12 → Application → Cookies，复制 Value", key: "qm_keyst" },
        { text: "uin 填你的 QQ 号", key: "uin" },
      ],
      loginUrl: "https://y.qq.com/",
      note: "authst 等同密码，切勿外传。",
      vaultError: "",
    },
  ],
  credentialSave: async (platform: string) => (await api.credentialStatus()).map((s) =>
    s.platform === platform
      ? { ...s, loggedIn: true, summary: "已登录 · 2 项凭据" }
      : s
  ),
  credentialClear: async (platform: string) =>
    (await api.credentialStatus()).map((s) =>
      s.platform === platform ? { ...s, loggedIn: false, summary: "未登录" } : s
    ),
  credentialLoginOpen: async (_platform: string) => [],
  credentialLoginCancel: async (_platform: string) => [],

  // ---- 关键词搜索（预览：假数据只驱动 UI）----
  musicSearch: async (query: string): Promise<SearchResponse> => {
    const hook = (window as unknown as { __mockMusicSearch?: (q: string) => Promise<SearchResponse> }).__mockMusicSearch;
    if (hook) return hook(query);
    await wait(420);
    const mk = (
      i: number,
      src: string,
      name: string,
      qs: Quality[],
      dur: number
    ) => ({
      sourceId: src,
      sourceName: src === "netease" ? "网易云音乐" : src === "kugou" ? "酷狗音乐" : "QQ音乐",
      trackId: `${src}-${i}`,
      title: i === 0 ? query : name,
      artist: "周杰伦",
      album: "叶惠美",
      durationSecs: dur,
      coverUrl: "",
      availableQualities: qs,
      qualitiesProbed: qs.length > 0,
      requestedQuality: "lossless" as Quality,
      effectiveQuality: qs.includes("lossless") ? ("lossless" as Quality) : (qs[0] ?? null),
      downgraded: qs.length > 0 && !qs.includes("lossless"),
    });
    return {
      query,
      results: [
        mk(0, "netease", "", ["master", "lossless", "high", "standard"], 269),
        mk(1, "kugou", "晴天", ["lossless", "high", "standard"], 269),
        mk(2, "qqmusic", "晴天 (Live)", [], 288),
        mk(3, "netease", "晴天 (钢琴版)", [], 210),
        mk(4, "kugou", "晴天 (女声版)", ["high", "standard"], 255),
        mk(5, "netease", "晴天 (吉他版)", ["lossless", "high"], 231),
        mk(6, "kugou", "晴天 (DJ版)", ["standard"], 301),
        mk(7, "qqmusic", "晴天 (伴奏)", [], 269),
        mk(8, "netease", "晴天 (现场)", ["high"], 342),
        mk(9, "kugou", "晴天 (纯音乐)", ["lossless"], 269),
        mk(10, "netease", "晴天 (童声)", ["standard"], 198),
        mk(11, "kugou", "晴天 (钢琴慢版)", ["high"], 287),
      ],
      sources: [
        { sourceId: "netease", sourceName: "网易云音乐", state: "ok", message: "3 条", count: 3, elapsedMs: 401 },
        { sourceId: "kugou", sourceName: "酷狗音乐", state: "ok", message: "5 条", count: 5, elapsedMs: 221 },
        { sourceId: "qqmusic", sourceName: "QQ音乐", state: "error", message: "接口已变更", count: 0, elapsedMs: 90 },
      ],
      elapsedMs: 430,
    };
  },
  musicCharts: async (): Promise<ChartResponse> => {
    await wait(180);
    const songs = ["晴天", "白日梦见", "小熊", "一眼万年", "成全", "稻香", "海阔天空", "起风了"];
    const mk = (sourceId: string, sourceName: string, chartName: string) => ({
      sourceId,
      sourceName,
      chartName,
      state: "ok" as const,
      message: "8 首",
      elapsedMs: 120,
      songs: songs.map((title, i) => ({
        rank: i + 1,
        title,
        artist: i % 2 === 0 ? "周杰伦" : "群星",
        query: title,
      })),
    });
    return {
      platforms: [
        mk("netease", "网易云音乐", "热歌榜"),
        mk("kugou", "酷狗音乐", "TOP500 热歌榜"),
        mk("qqmusic", "QQ 音乐", "热歌榜"),
      ],
      fetchedAtMs: Date.now(),
      stale: false,
    };
  },
  resolveTrack: async (sourceId: string, trackId: string): Promise<RemoteSong> => ({
    platform: sourceId,
    platformName: sourceId,
    songId: trackId,
    name: "晴天",
    artist: "周杰伦",
    album: "叶惠美",
    duration: 269000,
    streams: [],
    lyricText: "",
    coverUrl: "",
    downloadable: true,
    note: "",
    requestedQuality: "lossless",
    availableQuality: "high",
    sourceRef: "",
  }),

  trackMeta: async (path: string): Promise<TrackMeta> => ({
    format: "Mp3",
    title: path.split("/").pop()?.replace(/\.mp3$/, "") ?? null,
    artist: "五年",
    album: "雪线以上",
    albumArtist: "五年",
    genre: null,
    year: null,
    trackNo: null,
    durationMs: 258000,
    bitrate: 320,
    sampleRate: 44100,
    bitsPerSample: 16,
    channels: 2,
    cover: null,
  }),
  trackCover: async (): Promise<CoverArt | null> => null,
  remoteCover: async (): Promise<CoverArt> => ({ mime: "image/jpeg", dataBase64: "" }),
};
