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

const sliceBetween = (src, startMarker, endMarker) => {
  const i = src.indexOf(startMarker);
  if (i < 0) return "";
  const j = endMarker ? src.indexOf(endMarker, i + startMarker.length) : src.length;
  return src.slice(i, j > i ? j : src.length);
};

const rescanBody = sliceBetween(commands, "pub async fn rescan_folders(", "// 补齐缺失时长");
const importBody = sliceBetween(commands, "fn import_paths(", "// ---------------------------------------------------------------- 数据读取");
const lruBody = sliceBetween(online, "pub fn enforce_cache_limit(", "/// 清理所有在线缓存");
const clearBody = sliceBetween(online, "pub fn clear_cache(", "/// 当前在线缓存占用");
const addBody = sliceBetween(online, "fn online_add_impl(", "/// 内置 adapter 降级取链");
const playIdxBody = sliceBetween(player, "async playIndex(i)", "async seek(");

const checks = [
  ["rescan_folders 函数体可被定位", rescanBody.length > 500],
  [
    "本地文件夹同步清理缺失文件时显式保留在线歌（s.online.is_some()）",
    rescanBody.includes("s.online.is_some()") &&
      !rescanBody.includes("d.songs.retain(|s| Path::new(&s.filepath).is_file());"),
  ],
  [
    "本地文件夹同步跳过应用数据目录（防止把数据目录/缓存扫成新本地歌）",
    rescanBody.includes("in_data_dir") && rescanBody.includes("stream_dir_key"),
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
    "LRU 缓存淘汰只移除被淘汰缓存对应的在线歌（!drop_me）并同步歌单失效 id",
    lruBody.includes("!drop_me") && lruBody.includes("s.online.is_some()") && lruBody.includes("pl.song_ids.retain"),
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
    "手动清理在线缓存同步剔除歌单失效引用",
    clearBody.includes("pl.song_ids.retain(|id| alive.contains(id))"),
  ],
  [
    "前端 playIndex 对在线歌有缓存自愈（onlineAdd 幂等检查 + 切歌代次保护）",
    playIdxBody.includes("song.online?.sourceId") &&
      playIdxBody.includes("api") &&
      playIdxBody.includes(".onlineAdd({") &&
      playIdxBody.includes("if (token !== loadToken) return;"),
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
