// 编辑歌曲信息 · 本地文件重命名与索引一致性守护（2026-12-30 用户拍板）
//
// 铁律：修改本地歌歌名/歌手必须真实重命名本地音频文件，绝不允许只改索引。
// 索引必须与本地音频文件 100% 对得上：
//   - 全部预检通过后 → 先 fs::rename 磁盘音频 → 写标签 → 改关联歌词名 → 最后才更新索引；
//   - 任一步失败立即回滚已改文件名并返回 Err（前端弹提醒），索引字段一律不动；
//   - 同名目标文件绝不覆盖；在线歌缓存文件不纳入重命名。
import fs from "node:fs";

const read = (p) => fs.readFileSync(new URL(`../${p}`, import.meta.url), "utf8");
const commands = read("src-tauri/src/commands.rs");
const dialog = read("src/components/SongInfoDialog.tsx");
const api = read("src/lib/api.ts");
const decoder = read("src-tauri/src/audio/decoder.rs");
const audioMeta = read("src-tauri/src/audio_meta.rs");

const slice = (src, start, end) => {
  const i = src.indexOf(start);
  if (i < 0) return "";
  const j = end ? src.indexOf(end, i + start.length) : src.length;
  return src.slice(i, j > i ? j : src.length);
};

const resolveBody = slice(audioMeta, "pub fn resolve_names_with_tags(", "/// 与音频同名/同目录的歌词文件");
const innerBody = slice(commands, "pub(crate) fn update_song_meta_inner(", "#[cfg(test)]\nmod song_meta_edit_tests");
const cmdWrap = slice(commands, "pub fn update_song_meta(", "pub(crate) fn update_song_meta_inner(");
const firstRenameIdx = innerBody.indexOf("std::fs::rename(&filepath, dst)");
const stateWriteIdx = innerBody.indexOf("state.write(|d| {");
const tagWriteIdx = innerBody.indexOf("let write_path = if audio_renamed");
const rollbackIdx = innerBody.indexOf("let rollback_audio =");
const rollbackCallIdx = innerBody.indexOf("rollback_audio(audio_renamed, false)");

const checks = [
  ["update_song_meta 命令委托给可单测的内部函数且带 sync_lyric_name 参数",
    cmdWrap.includes("update_song_meta_inner(") && cmdWrap.includes("sync_lyric_name: Option<bool>")],
  ["本地歌保存即检查并对齐磁盘文件名为歌名（不按歌名变没变判断）",
    innerBody.includes("if is_local {") && innerBody.includes("let stem = t_clean;") && !innerBody.includes("title_changed || artist_changed")],
  ["前端保存全量回传弹窗当前 title/artist/album（不做单字段增量过滤）",
    dialog.includes("edits.title = title;") && dialog.includes("edits.artist = artist;") && dialog.includes("edits.album = album;")],
  ["同名目标音频冲突在预检阶段直接 Err（不覆盖文件）",
    innerBody.includes("同名音频文件已存在，为避免覆盖本次未做任何修改")],
  ["磁盘音频 rename 真实执行且位于首次写内嵌标签之前（先改文件名再写标签）",
    firstRenameIdx > 0 && (tagWriteIdx < 0 || firstRenameIdx < tagWriteIdx)],
  ["本地文件重命名失败直接返回 Err（绝不先改索引）",
    innerBody.includes("本地音乐文件重命名失败，已取消本次修改（索引未改动）")],
  ["写标签失败与歌词改名失败均触发 rollback_audio 回滚文件名",
    rollbackIdx > 0 && rollbackCallIdx > firstRenameIdx && innerBody.includes("rollback_audio(audio_renamed, need_tag_write)")],
  ["索引 state.write 更新位于全部磁盘重命名与标签写入成功之后",
    stateWriteIdx > firstRenameIdx && firstRenameIdx > 0 && (innerBody.indexOf("state.write(|d| {") === stateWriteIdx)],
  ["歌词同步重命名仅在本地歌且勾选复选框时执行，且目标为与音频同 stem",
    innerBody.includes("if is_local && sync_lrc") && innerBody.includes('format!("{final_stem}.{ext}")')],
  ["内嵌标签与索引的 title/artist/album 口径一致（歌名统一 eff_title_str）",
    innerBody.includes("song.title = eff_title_str.clone()") && innerBody.includes("Some(eff_title_str.as_str())") && innerBody.includes("if let Some(a) = artist_trim")],
  ["解码器打开音频显式带 FILE_SHARE_DELETE 共享标志（播放中改名不受阻）",
    decoder.includes("opts.share_mode(0x1 | 0x2 | 0x4)")],
  ["前端弹窗含「同步修改关联的歌词名称」复选框（本地歌显示、默认勾选）",
    dialog.includes("同步修改关联的歌词名称") && dialog.includes("setSyncLyricName(true)") && dialog.includes("syncLyricName = syncLyricName")],
  ["前端 updateSongMeta 透传 syncLyricName 参数",
    api.includes("syncLyricName: edits.syncLyricName")],
  ["前端保存失败提示明确且拉取快照兜底对齐磁盘索引",
    dialog.includes("文件与索引保持原名")],
  ["曲库歌手只在歌曲内信息中识别（resolve_names_with_tags 不调 split_artist_title 猜歌手）",
    resolveBody.length > 100 && !resolveBody.includes("split_artist_title") && resolveBody.includes("tag_artist") && resolveBody.includes('unwrap_or("")')],
];

let failed = 0;
for (const [name, ok] of checks) {
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}`);
  if (!ok) failed++;
}
if (failed > 0) {
  console.error(`\n歌曲信息重命名一致性守护失败：${failed} 项未通过`);
  process.exit(1);
}
console.log(`歌曲信息重命名一致性守护通过（${checks.length} 项）`);
