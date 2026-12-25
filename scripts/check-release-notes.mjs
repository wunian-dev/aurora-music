#!/usr/bin/env node
/**
 * 内置更新说明快照版本一致性检查。
 *
 * 「关于 Aurora Music」里的「当前版本更新内容」有一份 include_str! 编译进程序的内置兜底
 * （src-tauri/release-notes.md），保证断网首次启动 / 刚升级完也能看到本版说明。
 * 如果升了版本却忘了同步这份文件，内置快照就会变成上一版的说明 —— 在打包前直接拦截。
 *
 * 格式约定：
 *   第 1 行：<!-- version: X.Y.Z -->
 *   第 2 行起：本版本 Release Notes Markdown 正文（与 GitHub Release body 一致）
 *
 * 挂接在 npm run build（即 tauri build 的 beforeBuildCommand），不会阻塞 npm run dev。
 */
import { readFileSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");
const cargo = readFileSync(join(ROOT, "src-tauri", "Cargo.toml"), "utf8");
const version = cargo.match(/^version\s*=\s*"([^"]+)"/m)?.[1]?.trim();

if (!version) {
  console.error("❌ 无法从 src-tauri/Cargo.toml 读取版本号");
  process.exit(1);
}

let raw = "";
try {
  raw = readFileSync(join(ROOT, "src-tauri", "release-notes.md"), "utf8");
} catch {
  console.error("❌ 缺少 src-tauri/release-notes.md（「关于」页内置更新说明快照）");
  process.exit(1);
}

const firstLine = raw.split(/\r?\n/, 1)[0] ?? "";
const snapVer = firstLine.match(/^<!--\s*version:\s*([^\s>]+)\s*-->\s*$/)?.[1] ?? null;
const body = raw.split(/\r?\n/).slice(1).join("\n").trim();

if (snapVer !== version || !body) {
  console.error("❌ 内置更新说明快照（src-tauri/release-notes.md）未随版本同步：");
  console.error(`   Cargo.toml 版本 = ${version}，快照标记版本 = ${snapVer ?? "(缺失/格式错误)"}，正文${body ? "非空" : "为空"}`);
  console.error(`   请写入第 1 行 <!-- version: ${version} -->，第 2 行起为本版本 Release Notes 正文后重试。`);
  process.exit(1);
}

console.log(`✅ 内置更新说明快照版本一致: ${snapVer}（${body.split(/\r?\n/).length} 行）`);
