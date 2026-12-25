/**
 * 更新说明 Markdown 解析自检（无需测试框架）
 *   node tools/check-release-markdown.mjs
 *
 * 用 tsc 编译真实 src/lib/releaseMarkdown.ts 到临时目录跑断言，保证：
 *   - 不残留 `###`、`**`、反引号等裸 Markdown 符号；
 *   - 二级缩进识别为空心圆点层级；
 *   - 真实内置快照 src-tauri/release-notes.md 解析成规范标题+列表结构。
 */
import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, existsSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import path from "node:path";

const require = createRequire(import.meta.url);
const root = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const out = mkdtempSync(path.join(tmpdir(), "aurora-md-"));

try {
  execFileSync(
    "npx",
    [
      "tsc",
      "src/lib/releaseMarkdown.ts",
      "--outDir",
      out,
      "--module",
      "commonjs",
      "--target",
      "es2020",
      "--moduleResolution",
      "node",
      "--strict",
    ],
    { cwd: root, stdio: "inherit", shell: true }
  );

  const file = path.join(out, "releaseMarkdown.js");
  if (!existsSync(file)) throw new Error("releaseMarkdown.js not produced");
  const { parseReleaseMarkdown } = require(file);

  const checks = [];
  const check = (name, ok, detail) => checks.push({ name, ok, detail });

  const sample = [
    "/n### 新增",
    "- **曲库体检增强**：",
    "  - 「无歌词」「无封面」拆成两个独立维度，可分开处理",
    "  - 一键补全：按维度自动带上对应项",
    "- **播放记忆**：记住上次播放的歌曲与进度，调用 `seek` 恢复",
    "",
    "### 修复",
    "- 修复切歌停顿 **2~4 秒** 的问题",
    "",
    "### 说明",
    "- 安装包：**Aurora-Music-2.5.2-Setup.exe**",
  ].join("\r\n");

  const blocks = parseReleaseMarkdown(sample);
  const headings = blocks.filter((b) => b.type === "heading").map((b) => b.text);
  const lists = blocks.filter((b) => b.type === "list");
  const allText = JSON.stringify(blocks);

  check(
    "开头字面量 /n 清理，### 标题解析为纯文本「新增 / 修复 / 说明」",
    JSON.stringify(headings) === JSON.stringify(["新增", "修复", "说明"]),
    `headings=${JSON.stringify(headings)}`
  );
  check(
    "整份 AST 不含裸 `###`、`**`、反引号标记",
    !allText.includes("**") && !allText.includes("`") && !/"[^"]*###/.test(allText),
    "无裸标记残留"
  );
  check(
    "三级/多行块聚合：列表组按预期切分（说明小节与新增之间正确分组）",
    lists.length === 3 && lists[0].items.length === 4,
    `lists=${lists.map((l) => l.items.length).join(",")}`
  );
  const sub = lists[0].items.filter((it) => it.depth === 1);
  check(
    "2 空格缩进子项识别为二级圆点（depth=1）且父项为一级（depth=0）",
    lists[0].items[0].depth === 0 && sub.length === 2 && lists[0].items[3].depth === 0,
    `depths=${lists[0].items.map((i) => i.depth).join(",")}`
  );

  const boldInline = lists[0].items[0].inline[0];
  check(
    "**加粗小标题** 解析为 bold 节点（不含星号）",
    boldInline?.type === "bold" && boldInline.text === "曲库体检增强",
    JSON.stringify(boldInline)
  );

  const codeItem = lists[0].items[3].inline;
  check(
    "行内 `seek` 解析为 code 节点，文本不含反引号",
    codeItem.some((n) => n.type === "code" && n.text === "seek") && !JSON.stringify(codeItem).includes("`"),
    JSON.stringify(codeItem)
  );

  // 真实内置快照文件
  const bundled = readFileSync(path.join(root, "src-tauri", "release-notes.md"), "utf8")
    .split(/\r?\n/)
    .slice(1)
    .join("\n");
  const bBlocks = parseReleaseMarkdown(bundled);
  check(
    "真实内置 release-notes.md 全部正文无残留 ** 与反引号，且至少包含「修复」「说明」标题",
    !JSON.stringify(bBlocks).includes("**") && !JSON.stringify(bBlocks).includes("`") &&
      bBlocks.some((b) => b.type === "heading" && b.text === "修复") &&
      bBlocks.some((b) => b.type === "heading" && b.text === "说明"),
    `blocks=${bBlocks.length}`
  );

  // 未闭合粗体容错
  const unclosed = parseReleaseMarkdown("- **未闭合粗体 照常显示");
  check("未闭合 ** 不崩溃、不丢正文", unclosed.length === 1 && JSON.stringify(unclosed).includes("未闭合粗体"), JSON.stringify(unclosed));

  let failed = 0;
  for (const c of checks) {
    console.log(`${c.ok ? "PASS" : "FAIL"}  ${c.name}  —  ${c.detail}`);
    if (!c.ok) failed++;
  }
  console.log(`${checks.length - failed}/${checks.length} passed`);
  if (failed > 0) process.exitCode = 1;
} finally {
  rmSync(out, { recursive: true, force: true });
}
