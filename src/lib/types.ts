// 与 Rust 端 serde(camelCase) 一一对应的数据结构

export interface OnlineMeta {
  sourceId: string;
  trackId: string;
  quality: string;
  cachedAt: number;
  key: string;
}

export interface Song {
  id: string;
  filepath: string;
  title: string;
  artist: string;
  album: string;
  duration: number; // 毫秒
  lrcPath: string;
  addedAt: number;
  /** 非空 = 在线收听（缓存到本地的在线歌）；空/未定义 = 本地歌曲 */
  online?: OnlineMeta | null;
  /** 本地歌曲软失效标记：文件暂不在原位置（保留 id 与歌单位置），文件恢复/重定位后自动为 false */
  missing?: boolean;
}

export interface Playlist {
  id: string;
  name: string;
  songIds: string[];
}

/** 起播前本地文件实时核查结果（ok / relocated 自动重定位 / missing 已标灰） */
export interface ResolvePlayResult {
  status: "ok" | "relocated" | "missing";
  song: Song | null;
  snapshot: Snapshot;
}

export interface Snapshot {
  songs: Song[];
  playlists: Playlist[];
  currentId: string;
  settings: Record<string, unknown>;
  dataDir: string;
}

export interface ImportOutcome {
  added: number;
  skipped: number;
  /** 因「平台加密格式」被跳过的数量（.ncm / .kgm / .qmc* 等）。
   *  与 skipped 分开：加密不是损坏，要单独提示用户。 */
  locked: number;
  snapshot: Snapshot;
}

export interface LyricLine {
  timeMs: number;
  text: string;
  /**
   * 逐字开始时间（毫秒），**相对本行行首**，下标与 `text` 的字符一一对应。
   *
   * 只有增强 LRC（`[00:18.24]<18.24>地<18.48>铁`）才有；
   * 普通 LRC / SRT 为空数组，界面按「行时长 ÷ 字数」平分估算。
   */
  wordTimes?: number[];
}

/**
 * 整首歌的能量包络（后端离线分析）。
 * `rms[i]` 是第 `i*stepMs` 毫秒起的 RMS 能量（0..1）。
 */
export interface EnergyEnvelope {
  rms: number[];
  durationMs: number;
  stepMs: number;
}

export interface ParsedLyrics {
  lines: LyricLine[];
  title: string;
  artist: string;
  album: string;
  offsetMs: number;
  /** 纯文本歌词（无任何时间标签）→ 歌词区走静态展示，不做逐行高亮/滚动 */
  staticText?: boolean;
}

/** 音质档位（与 Rust `Quality` 的 serde snake_case 一一对应） */
export type Quality = "master" | "lossless" | "high" | "standard" | "low";

export const QUALITY_LABEL: Record<Quality, string> = {
  master: "超清母带",
  lossless: "无损",
  high: "高品质 320k",
  standard: "标准 128k",
  low: "低码率",
};

/** 候选音频流（adapter 产物，前端只读） */
export interface AudioStream {
  url: string;
  quality: Quality;
  ext: string;
  referer: string;
}

export interface RemoteSong {
  platform: string;
  platformName: string;
  songId: string;
  name: string;
  artist: string;
  album: string;
  duration: number;
  streams: AudioStream[];
  lyricText: string;
  coverUrl: string;
  downloadable: boolean;
  note: string;
  requestedQuality: Quality | null;
  availableQuality: Quality | null;
  sourceRef: string;
}

// ---- 下载队列 ----

export type TaskState =
  | "queued"
  | "preprocess"
  | "downloading"
  | "postprocess"
  | "retrying"
  | "paused"
  | "cancelled"
  | "failed"
  | "completed"
  | "skipped";

export interface QualityAttempt {
  requested: Quality;
  result: string;
  ok: boolean;
}

/** 懒解析入队载荷：只带曲目身份与元信息，直链由后端 Worker 轮到时现场解析 */
export interface LazyEnqueueRequest {
  sourceId: string;
  trackId: string;
  title?: string;
  artist?: string;
  album?: string;
  durationSecs?: number;
  coverUrl?: string;
  preferred?: Quality | null;
  /** 体检「重下高音质」专用：下载完成后入库替换低码率旧文件（持久化在任务上） */
  replaceLowerQuality?: boolean;
}

export interface DownloadTask {
  id: string;
  song: RemoteSong;
  state: TaskState;
  progress: number;
  downloaded: number;
  total: number;
  speed: number;
  attempt: number;
  maxAttempts: number;
  requestedQuality: Quality;
  /** 降级链的答案：最终实际拿到的音质 */
  actualQuality: Quality | null;
  qualityTrail: QualityAttempt[];
  message: string;
  error: string | null;
  audioPath: string;
  lrcPath: string;
  coverEmbedded: boolean;
  resumed: boolean;
  createdAt: number;
  updatedAt: number;
  size: number;
  /** 懒解析曲目引用（非空 = 尚未取直链，由 Worker 现场解析） */
  lazyRef?: LazyEnqueueRequest | null;
  /** 重下高音质替换旧文件标记（持久化在任务上） */
  replaceLowerQuality?: boolean;
  /** 是否已写入音乐库（由后端自治入库维护并持久化） */
  ingested?: boolean;
  /** 最近一次自动入库失败原因 */
  ingestError?: string | null;
}

export interface QueueStats {
  total: number;
  active: number;
  queued: number;
  completed: number;
  failed: number;
  paused: number;
  bytesDone: number;
}

export interface DownloadSettings {
  concurrency: number;
  maxAttempts: number;
  preferredQuality: Quality;
  fallbackChain: Quality[];
  embedCover: boolean;
  saveLyrics: boolean;
  retryBaseMs: number;
  speedLimitKbps: number;
  /** 下载保存目录；空串 = 用默认（AppData/cache/songs） */
  saveDir: string;
}

export interface PlatformCapability {
  key: string;
  name: string;
  audio: boolean;
  lyrics: boolean;
  needsLogin: boolean;
  note: string;
}

// ---- 关键词搜索 ----

export interface SearchResult {
  sourceId: string;
  sourceName: string;
  trackId: string;
  title: string;
  artist: string;
  album: string;
  durationSecs: number;
  coverUrl: string;
  availableQualities: Quality[];
  /** true = 实际探测所得；false = 未探测（还没轮到这个结果） */
  qualitiesProbed: boolean;
  requestedQuality: Quality;
  /** 按降级链实际会拿到的音质；null = 拿不到音频 */
  effectiveQuality: Quality | null;
  downgraded: boolean;
  /** 后端按实测/脚本声明给出的具体不可下载原因（优先于前端平台默认文案） */
  note?: string;
}

/** 嗅探规则：前端可编辑，但实际请求由后端执行（CORS / Referer / Cookie 限制） */
export interface SnifferRulesInfo {
  /** 当前生效规则（默认 + 用户覆盖合并后） */
  effective: Record<string, unknown>;
  /** 用户覆盖原文（空串 = 未覆盖） */
  userText: string;
  /** 内置默认规则 */
  default: Record<string, unknown>;
  /** 用户覆盖是否通过校验 */
  valid: boolean;
}

/** 自定义音源条目（不含脚本原文；副本存在 sources.json） */
export interface UserSourceInfo {
  id: string;
  name: string;
  description: string;
  version: string;
  author: string;
  homepage: string;
  sourcePath: string | null;
  sourceUrl: string | null;
  allowShowUpdateAlert: boolean;
  importedAt: number;
  /** 静态分析到的音源平台名（只作展示） */
  sources?: string[];
}

export interface UserSourceState {
  apis: UserSourceInfo[];
  activeId: string | null;
  /** 每次启用/停用/删除激活项递增，运行时据此判断 iframe 是否过期 */
  activeVersion?: number;
}

/** 音源脚本健康记录（只在设置 → 音源脚本展示） */
export interface ScriptHealth {
  scriptId: string;
  /** unknown 未验证 | loaded 已加载未验证链接 | ok 已验证 | partial 部分异常 | failed 疑似失效 | init_failed 初始化失败 */
  status: string;
  reason: string;
  platformsOk: string[];
  platformsBad: string[];
  platformReasons: Record<string, string>;
  consecutiveFails: number;
  checkedAt: number;
  lastOkAt: number;
}

export type SourceState = "ok" | "empty" | "timeout" | "error";

export interface SourceStatus {
  sourceId: string;
  sourceName: string;
  state: SourceState;
  message: string;
  count: number;
  elapsedMs: number;
}

export interface SearchResponse {
  query: string;
  results: SearchResult[];
  sources: SourceStatus[];
  elapsedMs: number;
}

// ---- 当前热歌榜（只读发现入口，不接入下载/在线播放）----

export interface ChartSong {
  rank: number;
  title: string;
  artist: string;
  /** 点击后填进搜索框的关键词（只用歌名） */
  query: string;
}

export type ChartState = "ok" | "error" | "timeout";

export interface ChartPlatform {
  sourceId: string;
  sourceName: string;
  chartName: string;
  state: ChartState;
  message: string;
  songs: ChartSong[];
  elapsedMs: number;
}

export interface ChartResponse {
  platforms: ChartPlatform[];
  fetchedAtMs: number;
  /** 有平台更新失败、展示的是缓存 */
  stale: boolean;
}

// ---- 音源账号 ----

export interface CredentialField {
  key: string;
  label: string;
  placeholder: string;
  /** true = 密码框（不回显） */
  secret: boolean;
}

/** 一条手动获取凭据的步骤（由后端下发，前端不硬编码） */
export interface CredentialStep {
  text: string;
  /** 需要照抄的键名，如 MUSIC_U；空 = 普通步骤 */
  key: string;
}

/** 凭据状态（脱敏，前端不接触凭据原文） */
export interface CredentialStatus {
  platform: string;
  loggedIn: boolean;
  summary: string;
  requiredFields: CredentialField[];
  unlockHint: string;
  /** 手动获取步骤 */
  steps: CredentialStep[];
  /** 平台登录页（系统浏览器打开） */
  loginUrl: string;
  /** 补充提醒 */
  note: string;
  /** 系统凭据管理器不可用时的说明 */
  vaultError: string;
}

/** 内嵌封面：前端只认 data: URL，二进制不出后端 */
export interface CoverArt {
  mime: string;
  dataBase64: string;
}

export interface TrackMeta {
  format: string;
  title: string | null;
  artist: string | null;
  album: string | null;
  albumArtist: string | null;
  genre: string | null;
  year: number | null;
  trackNo: number | null;
  durationMs: number | null;
  bitrate: number | null;
  sampleRate: number | null;
  bitsPerSample: number | null;
  channels: number | null;
  cover: CoverArt | null;
}

export const LIBRARY_ID = "__library__";
/** 虚拟「在线音乐」歌单：按 song.online 实时过滤，不落盘为真实歌单 */
export const ONLINE_ID = "__online__";

// ---- 删除本地文件 ----

export interface DeleteItemResult {
  id: string;
  path: string;
  ok: boolean;
  /** 结果说明（成功/失败/文件本就不存在） */
  reason: string;
  /** 软提示：不影响删除，只提示「这条有点异常」 */
  warnings: string[];
}

export interface DeleteReport {
  trashed: number;
  /** 文件本就不存在、顺手清了索引 */
  missing: number;
  /** 被拦住的数量（这些只从音乐库移出，文件保留） */
  skipped: number;
  items: DeleteItemResult[];
  /** 随本地音频一并移入回收站的配套歌词文件数量（.lrc / .srt） */
  trashedLyrics: number;
}

// ---- 歌词 / 封面抓取 ----

export interface EnrichWant {
  lyric: boolean;
  cover: boolean;
  /** 补标签（缺专辑/缺歌手时写回文件标签） */
  tag?: boolean;
}

export interface EnrichScanRequest {
  ids: string[];
  want: EnrichWant;
  overwrite: boolean;
}

export interface EnrichScanItem {
  id: string;
  path: string;
  title: string;
  artist: string;
  hasLyric: boolean;
  hasCover: boolean;
  hasArtist: boolean;
}

export interface EnrichScanResult {
  items: EnrichScanItem[];
  clean: number;
  total: number;
}

export type EnrichConfidence = "high" | "mid" | "low" | "none";

/** 一个平台候选（同一首歌可在多平台搜到多条，合并排序） */
export interface EnrichCandidate {
  source: string;
  sourceId: string;
  trackId: string;
  foundTitle: string;
  foundArtist: string;
  foundAlbum: string;
  durationDeltaMs: number;
  foundDurationSecs: number;
  score: number;
  confidence: EnrichConfidence;
  hasLyric: boolean;
  hasCover: boolean;
  /** 封面 URL（空 = 无封面） */
  coverUrl: string;
  /** 歌词预览（前 8 行） */
  lyricPreview: string;
}

export interface EnrichMatch {
  id: string;
  title: string;
  artist: string;
  source: string;
  sourceId: string;
  trackId: string;
  foundTitle: string;
  foundArtist: string;
  durationDeltaMs: number;
  foundDurationSecs: number;
  score: number;
  confidence: EnrichConfidence;
  hasLyric: boolean;
  hasCover: boolean;
  willWriteLyric: boolean;
  willWriteCover: boolean;
  note: string;
  /** 全部候选（合并排序，前端可展开查看并点选） */
  candidates: EnrichCandidate[];
}

export interface EnrichApplyItem {
  id: string;
  sourceId: string;
  trackId: string;
  wantLyric: boolean;
  wantCover: boolean;
  wantTag?: boolean;
}

export interface EnrichApplyItemResult {
  id: string;
  ok: boolean;
  wroteLyric: boolean;
  wroteCover: boolean;
  wroteTag?: boolean;
  lyricPath: string;
  message: string;
}

export interface EnrichApplyReport {
  ok: number;
  failed: number;
  items: EnrichApplyItemResult[];
}

export interface EnrichRunReport {
  applied: EnrichApplyReport;
  matches: EnrichMatch[];
}

// ---- 曲库体检 ----

export type HealthDimKey =
  | "missing"
  | "duplicate"
  | "tags"
  | "quality"
  | "lyric"
  | "cover"
  | "naming"
  | "metaname"
  | "all";

/** 体检「歌名与文件名不同」一键对齐结果 */
export interface AlignMetaReport {
  renamedFiles: number;
  wroteTags: number;
  failed: string[];
  snapshot: Snapshot;
}

/** 「全部歌曲」维度的详细信息（来自后端读容器 + 标签） */
export interface HealthIssueMeta {
  /** 容器格式名，如 `Mp3` / `Flac` */
  format: string;
  album: string;
  albumArtist: string;
  genre: string;
  year: number | null;
  trackNo: number | null;
  /** kbps（0 = 未知） */
  bitrate: number;
  /** Hz（0 = 未知） */
  sampleRate: number;
  /** bit（0 = 未知） */
  bitsPerSample: number;
  /** 声道数（0 = 未知） */
  channels: number;
  /** 是否有内嵌封面 */
  hasCover: boolean;
  /** 是否有歌词（关联文件或同目录 .lrc） */
  hasLyric: boolean;
  /** 是否为无损容器（flac/wav/alac） */
  lossless: boolean;
}

export interface HealthIssue {
  id: string;
  title: string;
  artist: string;
  path: string;
  detail: string;
  /** `remove` = 建议移除索引 / `enrich` = 建议补全 / `none` = 只提示 */
  action: "remove" | "enrich" | "none";
  /** 文件大小（字节），取不到为 0 */
  size: number;
  /** 时长（毫秒） */
  duration: number;
  /** 是否在线收听（缓存到本地的在线歌） */
  online?: boolean;
  /** 「全部歌曲」维度的详细信息（仅 all 维度有） */
  meta?: HealthIssueMeta;
}

export interface HealthDimension {
  key: HealthDimKey;
  label: string;
  count: number;
  items: HealthIssue[];
  /** 全部问题条目 id（概览也返回，供红点按差集判断新增；旧替身可缺省） */
  ids?: string[];
}

export interface HealthOverview {
  total: number;
  dims: HealthDimension[];
}

// ---- 批量改名 ----

export type RenameTemplate = "titleOnly" | "artistTitle" | "trackTitle";

export interface RenamePlanItem {
  id: string;
  oldName: string;
  newName: string;
  oldPath: string;
  newPath: string;
  /** `ok` 可执行 / `unchanged` 已规范 / `conflict` 目标已存在
   *  / `missing` 源不存在 / `invalid` 算不出新名 */
  status: "ok" | "unchanged" | "conflict" | "missing" | "invalid";
  message: string;
  /** 后端生成计划所用模板（用于剥前缀写标签 title）；旧调用可缺省 */
  template?: string;
}

export interface RenameOutcome {
  renamed: number;
  skipped: number;
  failed: [string, string][];
  /** 实际在磁盘上改名成功的条目：[原路径, 新路径] */
  moved?: [string, string][];
  /** 本次实际跟着改名搬动的主歌词文件：[原路径, 新路径] */
  lrcMoved?: [string, string][];
}

/** 改名返回：结果 + 改名后的完整快照（前端靠它刷新列表） */
export interface RenameApplyResult {
  outcome: RenameOutcome;
  snapshot: Snapshot;
}

/** 撤销改名返回：真实撤销成功/失败计数 + 对齐后的完整快照 */
export interface RenameUndoReport {
  ok: number;
  failed: number;
  message: string;
  snapshot: Snapshot;
}

// ---------------------------------------------------------------- 嗅探规则诊断

/** 端点分类（与后端 `EndpointKind::as_str()` 一致） */
export type EndpointKind = "search" | "stream" | "detail" | "lyric" | "mapping";

/**
 * 一个端点的诊断信息。
 *
 * 🔴 默认视图只显示这些，不显示整份规则 JSON ——
 * 少一个可编辑入口，就少一次「改错一个字符搜不出歌」。
 */
export interface EndpointInfo {
  platform: string;
  platformLabel: string;
  name: string;
  kind: EndpointKind;
  kindLabel: string;
  /** 能否用关键词直接实测（只有 search 类可以） */
  testable: boolean;
  /** 当前生效值 */
  value: string;
  /** 内置默认值，用于对比 */
  defaultValue: string;
  /** 是否被用户覆盖过 */
  overridden: boolean;
}

export interface EndpointList {
  endpoints: EndpointInfo[];
}

/** 诊断分层结果 */
export type DiagnoseLayer = "search-ok" | "search-empty" | "search-fail" | "error";

export interface DiagnosePlatform {
  sourceId: string;
  sourceName: string;
  state: "ok" | "empty" | "timeout" | "error";
  stateLabel: string;
  count: number;
  elapsedMs: number;
  message: string;
}

/**
 * 一键诊断的结果。
 *
 * 🔴 `layer` 决定引导用户做什么，这是整个功能的重点：
 * - `search-ok`    → 地址没问题，去填 Cookie
 * - `search-empty` → 换个关键词再试
 * - `search-fail`  → 才可能是接口地址问题，发报告给开发者
 */
export interface DiagnoseResult {
  keyword: string;
  layer: DiagnoseLayer;
  verdict: string;
  hint: string;
  platforms: DiagnosePlatform[];
  /** 可直接复制粘贴的纯文本报告 */
  report: string;
  okCount: number;
  emptyCount: number;
  failCount: number;
}

// ---------------------------------------------------------------- 版本检查（L2）

/**
 * 版本检查结果。
 *
 * 🔴 这是「检查 + 提示」，**不含下载/安装** —— 用户点「查看更新」只是
 * 打开浏览器到 Release 页，由用户自己决定装不装。
 */
export type UpdateCheck =
  | {
      check: "update";
      /** 最新版本号（如 "2.1.0"） */
      latest: string;
      /** 当前版本 */
      current: string;
      /** Release 页面地址 */
      url: string;
      /** 更新说明（已截到前 8 行） */
      notes: string;
      /** 完整更新说明（上限 200 行，用于「关于」弹窗的版本更新内容区） */
      notesFull?: string;
      published: string;
      /** 安装版安装包直链（Release 资产 *-Setup.exe） */
      setupUrl?: string;
      /** 便携版直链（Release 资产 *-Portable.exe） */
      portableUrl?: string;
      /** 安装版 SHA-256（GitHub asset digest，hex 小写） */
      setupSha256?: string;
      /** 便携版 SHA-256（GitHub asset digest，hex 小写） */
      portableSha256?: string;
    }
  | {
      check: "up-to-date";
      current: string;
      /** 本次未发网络（20 秒防连点 / 节流跳过），message 为提示文案 */
      throttled?: boolean;
      message?: string;
    }
  | { check: "failed"; message: string };

/** 「关于」页与更新缓存共用的纯本地快照（后端 `get_update_notes_cache` 返回，绝不联网） */
export interface UpdateCacheSnapshot {
  currentVersion: string;
  currentNotes: string;
  currentPublished: string;
  currentUrl: string;
  /** 本地缓存中的待升级版本（已含完整说明 notesFull），无则为 null */
  pendingUpdate: UpdateCheck | null;
  lastCheckAt: number;
  isChecking: boolean;
}
