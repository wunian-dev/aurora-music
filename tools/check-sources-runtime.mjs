import { readFileSync } from "node:fs";
import { buildSync } from "esbuild";

// 防止「CSP 无 unsafe-eval → 音源初始化全灭」和「桥字符串里含 </script> 提前闭合」回归。
const src = readFileSync("src/lib/sources-runtime.ts", "utf8");
const panel = readFileSync("src/components/SourcesPanel.tsx", "utf8");
const compiled = buildSync({
  entryPoints: ["src/lib/sources-runtime.ts"],
  bundle: true,
  write: false,
  format: "esm",
  platform: "browser",
  minify: true,
  external: ["@/lib/api"],
  define: { "import.meta.env.DEV": "false" },
}).outputFiles[0].text;

const bridgeMatch = src.match(/const BRIDGE_FN = `([\s\S]*?)`;\n/);
const bridgeBody = bridgeMatch?.[1] ?? "";
const tauriConf = readFileSync("src-tauri/tauri.conf.json", "utf8");
let confNonceGuard = false;
try {
  const c = JSON.parse(tauriConf);
  const sec = c?.app?.security || {};
  const disabled = sec.dangerousDisableAssetCspModification;
  confNonceGuard =
    (Array.isArray(disabled) ? disabled.includes("script-src") : disabled === true) &&
    /script-src[^;]*'self'[^;]*'unsafe-inline'/.test(String(sec.csp || "")) &&
    !/'nonce-/.test(String(sec.csp || ""));
} catch {
  confNonceGuard = false;
}
const checks = [
  ["运行时已不再用 new Function 执行第三方脚本（CSP 无 unsafe-eval）", !compiled.includes("new Function(")],
  ["用户脚本通过 script 元素 text 注入（inline 而非 eval）", src.includes('document.createElement("script")') && src.includes("userScript.text = msg.payload.rawScript")],
  ["iframe 首选 srcdoc，避免 data: URL 在 WebView2 中的差异", src.includes("iframeEl.srcdoc = html")],
  ["桥字符串没有字面量 </script>（防止内联脚本被提前闭合）", !bridgeBody.toLowerCase().includes("</script")],
  ["启用切换先 await load() 再 syncActiveRuntime，避免显示旧音源初始化中", panel.indexOf("await load();") >= 0 && panel.indexOf("await load();") < panel.indexOf("await syncActiveRuntime(nextId);")],
  ["打包版禁用 Tauri 对 script-src 注入 nonce（否则 unsafe-inline 失效、srcdoc 音源沙箱被 CSP 拦死）", confNonceGuard],
];
let failed = 0;
for (const [name, ok] of checks) {
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}`);
  if (!ok) failed++;
}
console.log(failed === 0 ? "音源运行时 CSP 自检全部通过" : `音源运行时自检失败 ${failed} 项`);
process.exit(failed ? 1 : 0);
