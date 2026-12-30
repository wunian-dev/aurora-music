import { invoke } from "@tauri-apps/api/core";
import type {
  ChartResponse,
  CoverArt,
  CredentialStatus,
  DownloadSettings,
  DownloadTask,
  LazyEnqueueRequest,
  ImportOutcome,
  ResolvePlayResult,
  ParsedLyrics,
  EnergyEnvelope,
  PlatformCapability,
  Quality,
  QueueStats,
  RemoteSong,
  SearchResponse,
  Snapshot,
  SnifferRulesInfo,
  Song,
  UserSourceInfo,
  UserSourceState,
  ScriptHealth,
  EndpointList,
  DiagnoseResult,
  UpdateCacheSnapshot,
  UpdateCheck,
  TrackMeta,
  DeleteReport,
  EnrichApplyItem,
  EnrichRunReport,
  EnrichScanRequest,
  EnrichScanResult,
  EnrichWant,
  HealthDimension,
  HealthDimKey,
  HealthOverview,
  AlignMetaReport,
  RenamePlanItem,
  RenameApplyResult,
  RenameUndoReport,
  RenameTemplate,
} from "./types";

/** media:// URL 缓存：同一首歌反复播放不必重复 invoke */
const mediaUrlCache = new Map<string, string>();

export interface NativeStatus {
  running: boolean;
  device: string;
  sample_rate: number;
  /** 当前曲目源采样率，0 = 未知 */
  source_rate: number;
  /** 源与输出采样率是否一致。「无重采样」直接用它，不要靠 reason 猜 */
  rate_matched: boolean;
  channels: number;
  sample_format: string;
  exclusive_requested: boolean;
  exclusive_engaged: boolean;
  bit_perfect: boolean;
  bit_perfect_reason: string | null;
  /** 独占尝试失败原因（有值 = 回退到了共享） */
  exclusive_error: string | null;
  /** 独占流的实际样本格式（F32 / S24_3LE / S24_4LE / S16_LE），共享时为空 */
  exclusive_format: string;
  /** EQ 当前是否生效。界面不能靠"完美=EQ旁路"去猜，必须读这个 */
  eq_enabled: boolean;
  /** 动态链是否有一档在生效 */
  dynamics_enabled: boolean;
}

export interface DeviceInfo {
  name: string;
  is_default: boolean;
  /** 该设备是否支持 WASAPI 独占 */
  exclusive_capable: boolean;
}

export async function mediaUrl(path: string): Promise<string> {
  const cached = mediaUrlCache.get(path);
  if (cached) return cached;
  const url = await invoke<string>("media_url", { path });
  mediaUrlCache.set(path, url);
  return url;
}

export const api = {
  snapshot: () => invoke<Snapshot>("get_snapshot"),
  setSetting: (key: string, value: unknown) =>
    invoke<void>("set_setting", { key, value }),

  // ---- 原生播放引擎（Rust 解码 + cpal 输出）----
  nativeStart: (
    device: string | null,
    matchSourceRate = false,
    sourceRate?: number,
    exclusive?: boolean,
    resume?: boolean
  ) =>
    invoke<NativeStatus>("native_start", {
      device,
      matchSourceRate,
      sourceRate,
      exclusive,
      resume,
    }),
  nativeStatus: () => invoke<NativeStatus>("native_status"),
  nativeLoad: (path: string) => invoke<void>("native_load", { path }),
  nativePlayFile: (path: string) => invoke<void>("native_play_file", { path }),
  nativePlay: () => invoke<void>("native_play"),
  nativePause: () => invoke<void>("native_pause"),
  nativeSeek: (ms: number) => invoke<boolean>("native_seek", { ms }),
  nativeSetVolume: (volume: number) => invoke<void>("native_set_volume", { volume }),
  nativeDurationOf: (path: string) =>
    invoke<number | null>("native_duration_of", { path }),
  nativeEnded: () => invoke<boolean>("native_ended"),
  nativeProbeRate: (path: string) => invoke<number | null>("native_probe_rate", { path }),
  nativePosition: () =>
    invoke<[number, number, boolean] | null>("native_position"),
  nativeSetEq: (enabled: boolean, gains: number[]) =>
    invoke<void>("native_set_eq", { enabled, gains }),
  nativeSetSpectrum: (enabled: boolean) =>
    invoke<void>("native_set_spectrum", { enabled }),
  nativeStop: () => invoke<void>("native_stop"),

  // ---- 开场主题音（自定义音频导入） ----
  // 🔴 数据目录由后端自己取，前端不传 —— 前端 `dataDir` 来自 snapshot，
  //    启动早期是空字符串，传空会让文件写到进程当前目录去。
  /** 当前自定义主题音的绝对路径；没导入过返回 null（前端回落内置） */
  bootSoundPath: () => invoke<string | null>("boot_sound_path"),
  bootSoundSrc: () => invoke<string | null>("boot_sound_src"),
  /** 导入。失败时 reject 的 message 是可直接显示给用户的中文原因 */
  importBootSound: (src: string) => invoke<string>("import_boot_sound", { src }),
  importBootSoundWavB64: (dataUrl: string) =>
    invoke<string>("import_boot_sound_wav_b64", { dataUrl }),
  /** 移除自定义，回落到内置 */
  clearBootSound: () => invoke<void>("clear_boot_sound"),
  /** 读任意音频的时长（秒），用于导入前即时提示 */
  bootSoundDuration: (path: string) =>
    invoke<number | null>("boot_sound_duration", { path }),

  nativeDevices: () => invoke<DeviceInfo[]>("native_devices"),
  nativeSetExclusive: (on: boolean) =>
    invoke<NativeStatus>("native_set_exclusive", { on }),
  nativeLog: (msg: string) => invoke<void>("native_log", { msg }),
  nativeSetDynamics: (stages: Record<string, unknown>) =>
    invoke<void>("native_set_dynamics", { stages }),
  nativeDiag: () =>
    invoke<{
      frames_served: number;
      errors: number;
      alive: boolean;
      device: string;
      rate: number;
      position_ms: number;
      duration_ms: number;
      playing: boolean;
    }>("native_diag"),

  importFiles: (paths: string[]) =>
    invoke<ImportOutcome>("import_files", { paths }),
  importFolder: (folder: string) =>
    invoke<ImportOutcome>("import_folder", { folder }),
  rescanFolders: () =>
    invoke<ImportOutcome>("rescan_folders").catch(() => null),
  probeDurations: () => invoke<Snapshot>("probe_durations"),

  removeSongs: (ids: string[]) => invoke<Snapshot>("remove_songs", { ids }),
  relocateSong: (songId: string, newPath: string) =>
    invoke<Snapshot>("relocate_song", { songId, newPath }),
  resolveSongForPlay: (songId: string) =>
    invoke<ResolvePlayResult>("resolve_song_for_play", { songId }),
  /** 删除本地文件：进回收站 + 移出索引。逐条结果由后端判定。 */
  deleteLocalFiles: (ids: string[]) =>
    invoke<DeleteReport>("delete_local_files", { ids }),

  // ---- 曲库体检 ----
  healthScan: () => invoke<HealthOverview>("health_scan"),
  healthDetail: (dim: HealthDimKey) =>
    invoke<HealthDimension>("health_detail", { dim }),
  alignMetaNames: (ids: string[]) =>
    invoke<AlignMetaReport>("align_meta_names", { ids }),

  writeTextFile: (path: string, content: string) =>
    invoke<void>("write_text_file", { path, content }),
  readTextFile: (path: string) => invoke<string>("read_text_file", { path }),
  readImageDataUrl: (path: string) => invoke<string>("read_image_data_url", { path }),

  // ---- 批量改名 ----
  renamePlan: (ids: string[], template: RenameTemplate) =>
    invoke<RenamePlanItem[]>("rename_plan", { ids, template }),
  renameApply: (items: RenamePlanItem[]) =>
    invoke<RenameApplyResult>("rename_apply", { items }),
  renameUndo: () => invoke<RenameUndoReport>("rename_undo"),
  renameCanUndo: () => invoke<boolean>("rename_can_undo"),

  // ---- 歌词 / 封面抓取 ----
  enrichScan: (req: EnrichScanRequest) =>
    invoke<EnrichScanResult>("enrich_scan", { req }),
  enrichRun: (ids: string[], want: EnrichWant, overwrite: boolean, apply: EnrichApplyItem[]) =>
    invoke<EnrichRunReport>("enrich_run", { ids, want, overwrite, apply }),
  setCurrent: (id: string) => invoke<Snapshot>("set_current", { id }),
  attachLyric: (songId: string, path: string) =>
    invoke<Snapshot>("attach_lyric", { songId, path }),
  updateSongMeta: (
    songId: string,
    edits: {
      title?: string;
      artist?: string;
      album?: string;
      /** 新封面（base64，可带 data URL 前缀）；与 clearCover 互斥 */
      coverBase64?: string;
      /** true = 清除封面 */
      clearCover?: boolean;
      /** 新的歌词文件路径（空串 = 不改） */
      lyricPath?: string;
      /** 是否同步重命名关联的歌词文件（本地歌改文件名时把歌词改为同 stem，默认 true） */
      syncLyricName?: boolean;
    }
  ) =>
    invoke<Snapshot>("update_song_meta", {
      songId,
      title: edits.title,
      artist: edits.artist,
      album: edits.album,
      coverBase64: edits.coverBase64,
      clearCover: edits.clearCover,
      lyricPath: edits.lyricPath,
      syncLyricName: edits.syncLyricName,
    }),

  createPlaylist: (name: string) =>
    invoke<Snapshot>("create_playlist", { name }),
  renamePlaylist: (id: string, name: string) =>
    invoke<Snapshot>("rename_playlist", { id, name }),
  deletePlaylist: (id: string) => invoke<Snapshot>("delete_playlist", { id }),
  addToPlaylist: (playlistId: string, songIds: string[]) =>
    invoke<Snapshot>("add_to_playlist", { playlistId, songIds }),
  removeFromPlaylist: (playlistId: string, songId: string) =>
    invoke<Snapshot>("remove_from_playlist", { playlistId, songId }),
  /**
   * 重排列表顺序（拖拽排序落盘）。`dirIds` = LIBRARY_ID 时重排「全部音乐」，
   * 否则重排对应歌单。`songIds` 只传可见前 N 首的新顺序，后端会补回其余。
   */
  reorderSongs: (dirId: string, songIds: string[]) =>
    invoke<Snapshot>("reorder_songs", { dirId, songIds }),

  readLyrics: (path: string) =>
    invoke<ParsedLyrics>("read_lyrics", { path }),
  analyzeEnergy: (path: string) =>
    invoke<EnergyEnvelope>("analyze_energy", { path }),
  findLyric: (filepath: string) =>
    invoke<string | null>("find_lyric", { filepath }),

  revealPath: (path: string) => invoke<void>("reveal_path", { path }),
  openDataDir: () => invoke<void>("open_data_dir"),

  openLyricsWindow: () => invoke<void>("open_lyrics_window"),
  toggleLyricsWindow: () => invoke<boolean>("toggle_lyrics_window"),
  /** 歌词窗口**实际**是否可见（不查缓存 —— 用户可能手动关窗） */
  lyricsWindowVisible: () => invoke<boolean>("lyrics_window_visible"),
  openMiniWindow: () => invoke<void>("open_mini_window"),
  closeMiniWindow: () => invoke<void>("close_mini_window"),
  miniWindowVisible: () => invoke<boolean>("mini_window_visible"),
  /** 迷你条拖动开始（暂停 watcher 重定位，走系统原生拖动） */
  miniBeginDrag: () => invoke<void>("mini_begin_drag"),
  /** 双击任务栏迷你歌词条打开并聚焦主界面 */
  openMainWindow: () => invoke<void>("open_main_window"),
  saveWindowSize: (width: number, height: number) =>
    invoke<void>("save_window_size", { width, height }),
  /** 恢复出厂默认主窗口尺寸 1490×960 并居中（同时写回尺寸记忆） */
  resetMainWindowSize: () => invoke<void>("reset_main_window_size"),

  saveLyricsGeometry: (width: number, height: number, x: number, y: number) =>
    invoke<void>("save_lyrics_geometry", { width, height, x, y }),
  quit: () => invoke<void>("quit_app"),

  // ---- 嗅探规则（前端配置、后端执行）----
  snifferRulesGet: () => invoke<SnifferRulesInfo>("sniffer_rules_get"),
  /** 端点诊断清单：默认视图的数据源，只读 */
  snifferEndpoints: () => invoke<EndpointList>("sniffer_endpoints"),
  /** 一键诊断：并发测三平台，返回分层结论（决定引导用户做什么） */
  snifferDiagnose: (probeKeyword?: string) =>
    invoke<DiagnoseResult>("sniffer_diagnose", { probeKeyword: probeKeyword ?? null }),
  snifferRulesValidate: (json: string) =>
    invoke<{ ok: boolean; errors: string[] }>("sniffer_rules_validate", { json }),
  /**
   * 保存规则。后端默认会**先实测连通性**，测不通直接拒绝。
   * `requireConnectivity=false` 仅供高级用户明确跳过。
   */
  snifferRulesSet: (json: string, opts?: { requireConnectivity?: boolean; probeKeyword?: string }) =>
    invoke<boolean>("sniffer_rules_set", {
      json,
      requireConnectivity: opts?.requireConnectivity ?? true,
      probeKeyword: opts?.probeKeyword ?? null,
    }),
  snifferRulesReset: () => invoke<boolean>("sniffer_rules_reset"),

  // ---- 听歌成就（独立 achievements.json，不污染设置）----
  achievementsGet: () =>
    invoke<Record<string, unknown>>("achievements_get"),
  achievementsSet: (data: Record<string, unknown>) =>
    invoke<void>("achievements_set", { data }),
  achievementsReset: () => invoke<void>("achievements_reset"),

  // ---- 版本检查（L2：只检查 + 提示，不自动安装）----
  /** 手动检查更新（启动时后端也会自动查一次并主动推事件） */
  updateCheck: () => invoke<UpdateCheck>("update_check"),
  /** 当前软件版本号 */
  appVersion: () => invoke<string>("app_version"),
  /** 读取更新说明本地缓存快照（纯本地内存/快照读取，绝不发起网络请求） */
  getUpdateNotesCache: () => invoke<UpdateCacheSnapshot>("get_update_notes_cache"),
  /** 软件内下载新版本安装包（只下载不安装） */
  updateDownload: (url: string, fileName?: string, sha256?: string) =>
    invoke<{ path: string; fileName: string; size: number; source?: string }>("update_download", { url, fileName, sha256 }),
  updateCancelDownload: () => invoke<void>("update_cancel_download"),
  /** 启动已下载的新版本安装程序（等价双击，非静默） */
  updateInstall: (path: string) => invoke<void>("update_install", { path }),

  // ---- 在线收听（边下边播 · 本地缓存）----
  onlineAdd: (p: {
    sourceId: string;
    trackId: string;
    title: string;
    artist: string;
    album: string;
    coverUrl?: string;
    durationSecs?: number;
  }) =>
    invoke<{ kind: "added" | "already" | "exists_local" | "failed"; message: string; song?: Song }>(
      "online_add",
      {
        sourceId: p.sourceId,
        trackId: p.trackId,
        title: p.title,
        artist: p.artist,
        album: p.album,
        coverUrl: p.coverUrl,
        durationSecs: p.durationSecs,
      }
    ),
  onlineClearCache: () =>
    invoke<{ removed: number; removedSongs: number; freedBytes?: number }>("online_clear_cache"),
  onlineCacheStats: () =>
    invoke<{ bytes: number; files: number; limit: number; dir?: string }>("online_cache_stats"),
  /** 在线歌再次播放时补全封面/歌词（只对在线歌生效） */
  onlineRepair: (songId: string) =>
    invoke<{ ok: boolean; cover: boolean; lyric: boolean; lrcPath?: string }>("online_repair", { songId }),

  // ---- 网络导入（解析 → 入队 → 事件驱动进度）----
  resolveLink: (text: string) => invoke<RemoteSong>("resolve_link", { text }),
  downloadEnqueue: (remote: RemoteSong) =>
    invoke<string>("download_enqueue", { remote }),
  /** 懒解析入队：只传曲目身份与元信息毫秒级入队，Worker 轮到后现场解析最新直链 */
  downloadEnqueueByRef: (req: LazyEnqueueRequest) =>
    invoke<string>("download_enqueue_by_ref", { req }),
  /** 批量懒解析入队：整批一次 IPC 入队，后端只广播一次队列变更 */
  downloadEnqueueBatch: (reqs: LazyEnqueueRequest[]) =>
    invoke<string[]>("download_enqueue_batch", { reqs }),
  downloadList: () =>
    invoke<[DownloadTask[], QueueStats]>("download_list"),
  downloadPause: (id: string) => invoke<boolean>("download_pause", { id }),
  downloadResume: (id: string) => invoke<boolean>("download_resume", { id }),
  downloadCancel: (id: string) => invoke<boolean>("download_cancel", { id }),
  downloadRetry: (id: string) => invoke<boolean>("download_retry", { id }),
  downloadRemove: (id: string) => invoke<boolean>("download_remove", { id }),
  downloadPauseAll: () => invoke<number>("download_pause_all"),
  downloadClearFinished: () => invoke<number>("download_clear_finished"),
  downloadSettingsGet: () => invoke<DownloadSettings>("download_settings_get"),
  downloadSettingsSet: (settings: DownloadSettings) =>
    invoke<DownloadSettings>("download_settings_set", { settings }),
  downloadPlatforms: () =>
    invoke<PlatformCapability[]>("download_platforms"),
  downloadIngest: (taskId: string, replaceLowerQuality?: boolean) =>
    invoke<Snapshot>("download_ingest", { taskId, replaceLowerQuality }),

  /** 用系统浏览器打开链接（Tauri 里 window.open 会被拦，必须走后端） */
  openExternal: (url: string) => invoke<void>("open_external", { url }),

  // ---- 音源账号（凭据只写不读）----
  credentialStatus: () => invoke<CredentialStatus[]>("credential_status"),
  credentialSave: (platform: string, account: string, fields: Record<string, string>) =>
    invoke<CredentialStatus[]>("credential_save", { platform, account, fields }),
  credentialClear: (platform: string) =>
    invoke<CredentialStatus[]>("credential_clear", { platform }),
  /** 在软件内弹出内嵌登录窗口并自动监听扫码 Cookie（成功后自动写入凭据库） */
  credentialLoginOpen: (platform: string) =>
    invoke<string[]>("credential_login_open", { platform }),
  /** 取消正在进行的内嵌登录并关闭登录窗口 */
  credentialLoginCancel: (platform: string) =>
    invoke<string[]>("credential_login_cancel", { platform }),

  // ---- 关键词搜索（聚合多源）----
  musicSearch: (query: string, preferred?: Quality) =>
    invoke<SearchResponse>("music_search", { query, preferred }),
  /** 当前热歌榜：force=true 跳过缓存重新拉取；失败/缓存降级由后端处理。 */
  musicCharts: (force = false) => invoke<ChartResponse>("music_charts", { force }),
  resolveTrack: (
    sourceId: string,
    trackId: string,
    preferred?: Quality,
    hint?: { name?: string; artist?: string; album?: string; durationSecs?: number; coverUrl?: string }
  ) =>
    invoke<RemoteSong>("resolve_track", {
      sourceId,
      trackId,
      preferred,
      name: hint?.name,
      artist: hint?.artist,
      album: hint?.album,
      durationSecs: hint?.durationSecs,
      coverUrl: hint?.coverUrl,
    }),

  // ---- 自定义音源（只做壳：不内置、不分发音源）----
  sourcesList: () => invoke<UserSourceState>("sources_list"),
  sourcesImportFile: (path: string) =>
    invoke<{ apiInfo: UserSourceInfo; apiList: UserSourceInfo[] }>("sources_import_file", { path }),
  sourcesImportUrl: (url: string) =>
    invoke<{ apiInfo: UserSourceInfo; apiList: UserSourceInfo[] }>("sources_import_url", { url }),
  sourcesRemove: (ids: string[]) => invoke<UserSourceState>("sources_remove", { ids }),
  sourcesSetActive: (id: string | null) => invoke<{ activeId: string | null }>("sources_set_active", { id }),
  /** 运行时：取启动脚本（含已解压原文） */
  sourcesScript: (id: string) =>
    invoke<{ id: string; name: string; description: string; version: string; author: string; homepage: string; script: string } | null>(
      "sources_script",
      { id }
    ),
  /** 运行时：脚本 lx.request 的 Rust 端执行 */
  sourcesHttp: (url: string, opts: Record<string, unknown>) =>
    invoke<{
      statusCode: number;
      headers: Record<string, string>;
      bytes: number;
      raw: string;
      rawBase64?: string;
    }>("sources_http", { url, opts }),
  /** 运行时：脚本 lx.utils.* 的 Rust 端执行 */
  sourcesCrypto: (op: string, args: unknown[]) => invoke<unknown>("sources_crypto", { op, args }),
  /** 运行时：inited 后回传声明（白名单求交后） */
  sourcesSetDeclared: (sources: unknown) => invoke<void>("sources_set_declared", { sources }),
  /** 脚本健康状态（仅设置页展示）：列表 / 事件上报 / 音频 URL 预检 */
  sourcesHealthList: () => invoke<ScriptHealth[]>("sources_health_list"),
  sourcesHealthReport: (scriptId: string, payload: Record<string, unknown>) =>
    invoke<ScriptHealth | null>("sources_health_report", { scriptId, payload }),
  sourcesProbeAudioUrl: (url: string, referer?: string | null) =>
    invoke<{ ok: boolean; format: string | null; message: string }>("sources_probe_audio_url", {
      url,
      referer: referer ?? null,
    }),
  /** 运行时：状态查询 */
  /** 运行时桥：轮询待处理请求 */
  sourcesBridgePoll: () => invoke<[number, string] | null>("sources_bridge_poll"),
  /** 运行时桥：回填结果 */
  sourcesBridgeRespond: (slotId: number, ok: boolean, json: string) =>
    invoke<boolean>("sources_bridge_respond", { slotId, ok, json }),
  /** 运行时桥：取消挂起请求 */
  sourcesBridgeCancel: () => invoke<void>("sources_bridge_cancel"),
  /** 自定义音源 local 源 · lyric 动作（未启用/失败 → null，调用方回退本地 .lrc） */
  sourcesLocalLyric: (name: string, artist: string, album: string, path: string) =>
    invoke<ParsedLyrics | null>("sources_local_lyric", { name, artist, album, path }),
  /** 自定义音源 local 源 · pic 动作（未启用/失败 → null） */
  sourcesLocalPic: (name: string, artist: string, album: string, path: string) =>
    invoke<CoverArt | null>("sources_local_pic", { name, artist, album, path }),
  /** updateAlert：脚本发来更新提示 → 按开关决定是否收下 */
  sourcesAlertPush: (name: string, log: string, updateUrl: string | null) =>
    invoke<boolean>("sources_alert_push", { name, log, updateUrl }),
  /** updateAlert：取走待展示的提示（只取一次） */
  sourcesAlertTake: () => invoke<{ name: string; log: string; updateUrl: string } | null>("sources_alert_take"),
  /** 设置某音源是否允许弹更新提示 */
  sourcesSetAllowUpdateAlert: (id: string, allow: boolean) =>
    invoke<boolean>("sources_set_allow_update_alert", { id, allow }),

  // ---- 本地音轨元数据 / 封面（统一走 data: URL）----
  trackMeta: (path: string) => invoke<TrackMeta>("get_track_meta", { path }),
  trackCover: (path: string) =>
    invoke<CoverArt | null>("get_track_cover", { path }),
  /** 远程封面：必须由后端代取（带 Referer / 认证头），前端只消费 data: URL */
  remoteCover: (url: string, referer: string) =>
    invoke<CoverArt>("fetch_cover", { url, referer }),
};
