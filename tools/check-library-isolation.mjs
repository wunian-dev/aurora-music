// 曲库隔离守护（2026-12-30）：
// 防止「本地歌」与「在线歌（song.online）」在扫描、LRU 淘汰、重建缓存时互相误删。
// 背景：用户搬本地音乐文件夹重开后，rescan_folders 全表 is_file retain 把在线歌一起清掉并波及歌单引用；
// 同时 enforce_cache_limit 的 retain 条件写反（只留在线歌删光本地歌）；
// online_add 在缓存缺失时先删旧记录再联网重建，失败即永久丢失、重建换 id 又导致歌单断链。
import fs from "node:fs";

const read = (p) => fs.readFileSync(new URL(`../${p}`, import.meta.url), "utf8");
const commands = read("src-tauri/src/commands.rs");
const online = read("src-tauri/src/online.rs");
const player = read("src/store/player.ts");
const loginBrowser = read("src-tauri/src/login_browser.rs");

const sliceBetween = (src, startMarker, endMarker) => {
  const i = src.indexOf(startMarker);
  if (i < 0) return "";
  const j = endMarker ? src.indexOf(endMarker, i + startMarker.length) : src.length;
  return src.slice(i, j > i ? j : src.length);
};
const loginOpenBody = sliceBetween(loginBrowser, "pub async fn credential_login_open", "pub async fn credential_login_cancel");
const loginOpenCode = loginOpenBody
  .split("\n")
  .filter((l) => !l.trim().startsWith("//"))
  .join("\n");

const rescanBody = sliceBetween(commands, "pub async fn rescan_folders(", "// 补齐缺失时长");
const collectDiskBody = sliceBetween(commands, "fn collect_disk_audio_files(", "/// 无效索引软标记与自动 relink");
const reconcileBody = sliceBetween(commands, "pub(crate) fn reconcile_local_missing(", "/// 手动重新定位本地歌曲文件");
const importBody = sliceBetween(commands, "fn import_paths(", "// ---------------------------------------------------------------- 数据读取");
const lruBody = sliceBetween(online, "pub fn enforce_cache_limit(", "/// 清理所有在线缓存");
const clearBody = sliceBetween(online, "pub fn clear_cache(", "/// 当前在线缓存占用");
const addBody = sliceBetween(online, "fn online_add_impl(", "/// 内置 adapter 降级取链");
const playIdxBody = sliceBetween(player, "async playIndex(i)", "async seek(");
const queuePanel = read("src/components/QueuePanel.tsx");
const libraryHealth = read("src-tauri/src/library_health.rs");
const renameSrc = read("src-tauri/src/rename.rs");
const decoderSrc = read("src-tauri/src/audio/decoder.rs");
const exclusiveSrc = read("src-tauri/src/audio/exclusive.rs");
const nativePlaybackSrc = read("src-tauri/src/native_playback.rs");
const nativePlayEntry = sliceBetween(nativePlaybackSrc, "pub async fn native_play_file(", "fn play_file_blocking(");
const resumeBody = sliceBetween(decoderSrc, "    fn resume(&mut self) {", "    fn seek(&mut self, ms: u64)");

// 扫描 src 下所有非注释代码行，禁止在 Zustand selector 内直接调用返回新数组的 s.songsOf(...)
const walkTsFiles = (dirUrl) => {
  const out = [];
  for (const ent of fs.readdirSync(dirUrl, { withFileTypes: true })) {
    const child = new URL(`${ent.name}${ent.isDirectory() ? "/" : ""}`, dirUrl);
    if (ent.isDirectory()) out.push(...walkTsFiles(child));
    else if (/\.(ts|tsx)$/.test(ent.name)) out.push({ path: ent.name, text: fs.readFileSync(child, "utf8") });
  }
  return out;
};
const selectorSongsOfHits = [];
for (const f of walkTsFiles(new URL("../src/", import.meta.url))) {
  for (const line of f.text.split(/\r?\n/)) {
    const code = line.replace(/\/\/.*$/, "");
    if (/use(?:App|Player|Settings|Achievements)\s*\([^)]*\.songsOf\s*\(/.test(code)) {
      selectorSongsOfHits.push(f.path);
    }
  }
}

const checks = [
  ["rescan_folders 函数体可被定位", rescanBody.length > 500],
  [
    "本地文件夹同步清理缺失文件时显式保留在线歌（reconcile_local_missing 跳过 online）",
    rescanBody.includes("reconcile_local_missing") &&
      reconcileBody.includes("if s.online.is_some()") &&
      !rescanBody.includes("d.songs.retain(|s| Path::new(&s.filepath).is_file());"),
  ],
  [
    "本地文件夹同步跳过应用数据目录与在线缓存目录（collect_disk_audio_files）",
    collectDiskBody.includes("in_data_dir") &&
      collectDiskBody.includes("stream_dir_key") &&
      collectDiskBody.includes("stream_prefix"),
  ],
  [
    "本地文件缺失不再物理删除曲库记录（软标记保留 id 与歌单引用）",
    !rescanBody.includes("d.songs.retain") && rescanBody.includes("reconcile_local_missing"),
  ],
  [
    "import_paths 拒绝把 stream 在线缓存文件作为本地歌导入",
    importBody.includes("stream_dir_key") && importBody.includes("stream_prefix"),
  ],
  [
    "LRU 缓存淘汰不再含写反的 retain 条件（旧 bug：删光所有本地歌）",
    lruBody.length > 200 && !lruBody.includes("s.online.is_some() && !removed_paths2"),
  ],
  [
    "LRU 只清理音频缓存介质（is_stream_audio_file 过滤），绝不删曲库在线歌索引或歌单引用",
    lruBody.includes("is_stream_audio_file") &&
      !lruBody.includes("d.songs.retain") &&
      !lruBody.includes("pl.song_ids.retain") &&
      lruBody.includes("is_active_play_path"),
  ],
  [
    "online_add 缓存缺失时不预删旧在线记录（禁止先删后建）",
    addBody.length > 500 && !addBody.includes("d.songs.retain(|s| s.id != hit.id)") && addBody.includes("reuse_old"),
  ],
  [
    "online_add 重建复用原 song.id 原位更新（保证歌单引用不断链）",
    addBody.includes("d.songs.iter_mut().find(|s| s.id == id)") && addBody.includes("unwrap_or_else(now_ts)"),
  ],
  [
    "手动清理在线缓存只释放磁盘介质、不删曲库记录与歌单引用、保护当前装载曲目",
    clearBody.includes("is_stream_audio_file") &&
      clearBody.includes("is_active_play_path") &&
      !clearBody.includes("d.songs.retain") &&
      !clearBody.includes("pl.song_ids.retain"),
  ],
  [
    "前端 playIndex 对在线歌有缓存自愈（onlineAdd 幂等检查 + 切歌代次保护）",
    playIdxBody.includes("song.online?.sourceId") &&
      playIdxBody.includes("api") &&
      playIdxBody.includes(".onlineAdd({") &&
      playIdxBody.includes("if (token !== loadToken) return;"),
  ],
  [
    "禁止在 Zustand selector 内直接调用返回新数组的 songsOf（防 Maximum update depth exceeded）",
    selectorSongsOfHits.length === 0,
  ],
  [
    "QueuePanel 浏览列表用 useMemo 基于原始引用派生（依赖不变时引用稳定）",
    queuePanel.includes("}, [librarySongs, playlists, currentId]);"),
  ],
  [
    "native_play_file 入口先查 is_file 再改 WANT_PLAYING（文件不存在直接拒绝不投递装载）",
    nativePlayEntry.includes("!std::path::Path::new(&path).is_file()") &&
      nativePlayEntry.indexOf(".is_file()") < nativePlayEntry.indexOf("WANT_PLAYING.store(true"),
  ],
  [
    "解码器 load 失败与空文件 resume 强制硬暂停（paused=true, playing=false，杜绝空转输出）",
    decoderSrc.includes("self.flags.paused.store(true, Ordering::Release);\n                self.state.playing.store(false, Ordering::Release);") &&
      resumeBody.includes("if self.file.is_none()") &&
      resumeBody.indexOf("if self.file.is_none()") < resumeBody.indexOf("flags.paused.store(false"),
  ],
  [
    "独占输出欠载/暂停/排空写满全部可写空间 space 静音（防 WASAPI 残留旧 PCM 循环成电流杂音）",
    exclusiveSrc.includes("let pad = space.max(1);") && !exclusiveSrc.includes("let pad = space.min(64);"),
  ],
  [
    "前端 playIndex 本地歌起播前调 resolveSongForPlay 实时核查，失败分支显式 native.pause 静音",
    playIdxBody.includes("resolveSongForPlay") && playIdxBody.includes("native.pause()"),
  ],
  [
    "playFromList / playSong 不得用前端缓存的 missing 标记提前拦截（须统一走磁盘实况核查，文件放回即可播）",
    !sliceBetween(player, "async playFromList(", "async playSong(song)").includes("if (target.missing") &&
      !sliceBetween(player, "async playSong(song)", "  toggle() {").includes("if (song.missing"),
  ],
  [
    "toggle 恢复播放前必须核对引擎实际装载路径 canResumeEngineFor（防恢复残留旧曲冒充当前高亮曲）",
    sliceBetween(player, "  toggle() {", "  stop() {").includes("canResumeEngineFor") &&
      nativePlaybackSrc.length > 0 &&
      read("src/lib/native.ts").includes("getLoadedPath()"),
  ],
  [
    "QueuePanel 行点击/播放键仅在「正在播放本曲」时走 toggle，暂停态走 playFromList 重新核查",
    queuePanel.includes("if (isCurrent && playing) toggle()") &&
      queuePanel.includes("if (currentSong?.id === song.id && playing) toggle()"),
  ],
  [
    "命名不规范判据不含「带括号备注」（圆括号豁免），改名 normalize_title 不剥除圆括号",
    !libraryHealth.includes('reasons.push("带括号备注")') &&
      !renameSrc.includes("t.replace(['（', '）'], \" \")") &&
      !renameSrc.includes("t.replace(['(', ')'], \" \")"),
  ],
  [
    "清理缓存/LRU 同步未缓存标记 sync_online_cache_missing，但不删除曲库与歌单记录",
    clearBody.includes("sync_online_cache_missing(state)") &&
      lruBody.includes("sync_online_cache_missing(state)") &&
      !clearBody.includes("d.songs.retain"),
  ],
  [
    "未缓存在线歌列表置灰标缺失，但播放恢复与自动连播只拦截本地 missing（在线歌点击仍自动重下）",
    queuePanel.includes('song.missing ? "text-ink-3"') &&
      queuePanel.includes("{song.missing && (") &&
      player.includes("!(queue[i].missing && !queue[i].online)") &&
      player.includes("if (song.missing && !song.online) return false;"),
  ],
  [
    "内嵌登录建窗走 async 命令工作线程直接 build（禁止 run_on_main_thread 包裹 build 导致 WebView2 重入白窗）",
    loginBrowser.includes("pub async fn credential_login_open") &&
      loginBrowser.includes("pub async fn credential_login_cancel") &&
      !loginOpenCode.includes("run_on_main_thread"),
  ],
  [
    "内嵌登录窗口不指定独立 data_directory（复用共享 WebView2 环境防多环境初始化卡死）",
    !loginOpenCode.includes(".data_directory("),
  ],
];

let failed = 0;
for (const [name, ok] of checks) {
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}`);
  if (!ok) failed++;
}
if (failed > 0) {
  console.error(`\n曲库隔离守护失败：${failed} 项未通过`);
  process.exit(1);
}
console.log(`曲库隔离守护通过（${checks.length} 项）`);
