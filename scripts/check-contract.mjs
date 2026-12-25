#!/usr/bin/env node
/**
 * Tauri 前后端契约检查
 *
 * 这个项目里最贵的一类 bug 全是同一形状：**前端 invoke 的参数和后端
 * `#[tauri::command]` 的签名对不上，而错误被 `void` 吞掉**。
 * 已经因此踩过的坑：
 *
 *   - `native_seek(ms: u64)` ← 前端传 `62990.32`（浮点）→ 整条命令被拒
 *   - `native_start(..., exclusive)` ← 后端加了参数，前端没补 → 静默失效
 *   - `exclusiveOutput` 只存在前端设置里 → 后端内存标志重启即丢
 *
 * 所以有了这个脚本。它做四件事：
 *   1. 从 `src-tauri/src/**` 抽出所有 `#[tauri::command] pub fn NAME(参数)`
 *   2. 从 `src/lib/api.ts` 抽出所有 `invoke("<name>", { ... })` 的键
 *   3. 比对：命令名是否都存在、参数名是否一一对应
 *   4. 比对：前端调用的命令是否都注册进了 `invoke_handler`
 *
 * 第 4 条是后补的。踩过的坑：`sniffer_endpoints` 函数写好了、api.ts 也写了，
 * 但忘了加进 `lib.rs` 的 `invoke_handler!`，运行时直接报
 * `Command sniffer_endpoints not found` —— 编译期完全看不出来。
 *
 * 用法：`node scripts/check-contract.mjs`
 * 退出码非 0 说明契约破了，不要打包。
 */
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const ts = require("typescript");

const ROOT = process.cwd();
const RUST_DIR = join(ROOT, "src-tauri", "src");
const API_FILE = join(ROOT, "src", "lib", "api.ts");
const PREVIEW_API_FILE = join(ROOT, "src", "preview", "api.ts");
const LIB_FILE = join(ROOT, "src-tauri", "src", "lib.rs");

/** 递归收集 .rs 文件 */
function walk(dir, out = []) {
  for (const name of readdirSync(dir)) {
    const p = join(dir, name);
    const st = statSync(p);
    if (st.isDirectory()) walk(p, out);
    else if (name.endsWith(".rs")) out.push(p);
  }
  return out;
}

/**
 * 从 Rust 源码抽出命令签名。
 *
 * 匹配形如：
 *   #[tauri::command]
 *   pub fn native_start<R: tauri::Runtime>(
 *       app: AppHandle<R>,
 *       device: Option<String>,
 *   ) -> Result<...>
 *
 * 参数名统一转成 camelCase —— Tauri 2 会把前端的 camelCase 键
 * 映射到后端的 snake_case 形参，比对时两边要同一套写法。
 */
function parseRustCommands() {
  const cmds = new Map();
  for (const file of walk(RUST_DIR)) {
    const src = readFileSync(file, "utf8");
    const re = /#\[tauri::command\][\s\S]{0,80}?pub\s+(?:async\s+)?fn\s+(\w+)\s*(?:<[^>]*>)?\s*\(([\s\S]*?)\)\s*(?:->|{)/g;
    let m;
    while ((m = re.exec(src))) {
      const [, name, rawParams] = m;
      const params = parseRustParams(rawParams);
      cmds.set(name, { params, file: relative(ROOT, file) });
    }
  }
  return cmds;
}

/** 拆 Rust 形参列表，只保留名字（丢弃类型） */
function parseRustParams(raw) {
  const out = [];
  // 按顶层逗号切（忽略泛型里的逗号）
  let depth = 0;
  let cur = "";
  const parts = [];
  for (const ch of raw) {
    if (ch === "<" || ch === "(" || ch === "[") depth++;
    else if (ch === ">" || ch === ")" || ch === "]") depth--;
    if (ch === "," && depth === 0) {
      parts.push(cur);
      cur = "";
    } else {
      cur += ch;
    }
  }
  if (cur.trim()) parts.push(cur);

  for (const p of parts) {
    const t = p.trim();
    if (!t) continue;
    // 形如 `name: Type` / `mut name: Type`
    const mm = t.match(/^(?:mut\s+)?([a-z_][a-z0-9_]*)\s*:/i);
    if (!mm) continue;
    const name = mm[1];
    // AppHandle / State / Window 这类注入参数前端不用传
    if (/AppHandle|State<|Window|WebviewWindow|WindowCompat/.test(t)) continue;
    out.push(toCamel(name));
  }
  return out;
}

function toCamel(s) {
  return s.replace(/_([a-z0-9])/g, (_, c) => c.toUpperCase());
}

/**
 * 从 api.ts 抽出 invoke 调用。
 *
 * 两种写法都要支持：
 *   invoke<T>("cmd", { a, b: expr })
 *   invoke<T>("cmd", { a, b })            —— 简写
 */
function parseFrontendCalls() {
  const src = readFileSync(API_FILE, "utf8");
  const calls = new Map();
  const re = /invoke<[^>]*>\(\s*"([a-z0-9_]+)"\s*(?:,\s*\{([\s\S]*?)\}\s*)?\)/g;
  let m;
  while ((m = re.exec(src))) {
    const [, name, body] = m;
    const keys = [];
    if (body) {
      // 顶层键：`foo:` 或裸标识符 `foo`
      for (const seg of splitTopLevel(body)) {
        const t = seg.trim();
        if (!t) continue;
        const km = t.match(/^([a-zA-Z_][a-zA-Z0-9_]*)\s*(?::|$)/);
        if (km) keys.push(km[1]);
      }
    }
    calls.set(name, keys);
  }
  return calls;
}

function splitTopLevel(s) {
  const parts = [];
  let depth = 0;
  let cur = "";
  for (const ch of s) {
    if ("{([<".includes(ch)) depth++;
    else if ("})]>".includes(ch)) depth--;
    if (ch === "," && depth === 0) {
      parts.push(cur);
      cur = "";
    } else cur += ch;
  }
  if (cur.trim()) parts.push(cur);
  return parts;
}

/**
 * 从 `lib.rs` 的 `invoke_handler` 抽出已注册的命令名。
 *
 * Tauri 2 的写法：
 *   tauri::generate_handler![
 *       commands::foo,
 *       commands::bar,
 *   ]
 *
 * 没注册的命令函数**能编译通过**，但运行时 invoke 会报
 * `Command xxx not found`。这条检查专门挡这种情况。
 */
function parseRegisteredCommands() {
  const registered = new Set();
  let src;
  try {
    src = readFileSync(LIB_FILE, "utf8");
  } catch {
    return registered;
  }
  // 截取 generate_handler! [ ... ] 的区间
  const block = src.match(/generate_handler!\s*\[([\s\S]*?)\]/);
  if (!block) return registered;
  const re = /([A-Za-z_][A-Za-z0-9_]*)\s*::\s*([A-Za-z_][A-Za-z0-9_]*)/g;
  let m;
  while ((m = re.exec(block[1]))) {
    registered.add(m[2]); // 取 `module::fn` 里的 fn
  }
  return registered;
}

/**
 * 用 TypeScript AST 精确提取 `export const api = { ... }` 的属性名。
 * 预览替身不进入 tsc 的 `@/lib/api` 类型检查路径（vite 构建时才做别名替换），
 * 因此必须在这里单独比对：真实 api.ts 有的方法，preview/api.ts 也必须有，
 * 否则纯浏览器预览点击对应功能时会抛 `xxx is not a function`。
 */
function parseApiObjectMethods(file) {
  const src = ts.createSourceFile(file, readFileSync(file, "utf8"), ts.ScriptTarget.Latest, true);
  const out = new Set();
  src.forEachChild((node) => {
    if (!ts.isVariableStatement(node)) return;
    for (const decl of node.declarationList.declarations) {
      if (
        decl.name.getText(src) === "api" &&
        decl.initializer &&
        ts.isObjectLiteralExpression(decl.initializer)
      ) {
        for (const prop of decl.initializer.properties) {
          if (prop.name) out.add(prop.name.getText(src).replace(/["']/g, ""));
        }
      }
    }
  });
  return out;
}

const rust = parseRustCommands();
const fe = parseFrontendCalls();
const registered = parseRegisteredCommands();

let broken = 0;

// 1. 前端调用了不存在的命令
for (const name of fe.keys()) {
  if (!rust.has(name)) {
    console.error(`✗ 前端调用了不存在的命令: ${name}`);
    broken++;
  }
}

// 2. 参数名不匹配
for (const [name, keys] of fe) {
  const r = rust.get(name);
  if (!r) continue;
  const missing = r.params.filter((p) => !keys.includes(p));
  if (missing.length) {
    console.error(
      `✗ ${name}: 前端缺少参数 [${missing.join(", ")}]（后端需要 ${r.params.join(", ") || "无"}）`
    );
    broken++;
  }
  const extra = keys.filter((k) => !r.params.includes(k));
  if (extra.length) {
    console.error(
      `✗ ${name}: 前端多传了参数 [${extra.join(", ")}]（后端只接受 ${r.params.join(", ") || "无"}）`
    );
    broken++;
  }
}

// 3. 前端调用的命令必须注册进 invoke_handler
//    函数写了、api.ts 也写了，但忘了登记 → 运行时报 Command not found
if (registered.size === 0) {
  console.error("⚠ 没能从 lib.rs 解析出 invoke_handler 注册列表，跳过第 3 项检查");
} else {
  for (const name of fe.keys()) {
    if (!registered.has(name)) {
      console.error(
        `✗ ${name}: 前端在调用，但没注册进 lib.rs 的 invoke_handler（运行时会报 Command not found）`
      );
      broken++;
    }
  }
}

// 4. 预览替身方法覆盖：真实 api.ts 里的方法，src/preview/api.ts 必须全部提供
const realMethods = parseApiObjectMethods(API_FILE);
const previewMethods = parseApiObjectMethods(PREVIEW_API_FILE);
for (const m of realMethods) {
  if (!previewMethods.has(m)) {
    console.error(`✗ 预览替身 src/preview/api.ts 缺少 api 方法: ${m}（预览下调用会报 not a function）`);
    broken++;
  }
}

console.log(
  `\n检查了 ${rust.size} 个后端命令、${fe.size} 个前端调用、${registered.size} 个已注册命令、${realMethods.size} 个预览替身方法覆盖。`
);
if (broken) {
  console.error(`发现 ${broken} 处契约不一致。\n`);
  process.exit(1);
}
console.log("契约一致 ✓\n");
