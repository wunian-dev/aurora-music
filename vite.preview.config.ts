import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { resolve } from "node:path";

// 同 vite.config.ts：统一盘符大写，避免 Git Bash 下 __dirname 小写 c: 与 Rollup path.resolve 大写 C: 不一致导致 html-proxy 找不到
const rootDir = resolve(__dirname).replace(/^([a-z]):/, (_, d: string) => d.toUpperCase() + ":");
const r = (p: string) => resolve(rootDir, p);

/** 纯浏览器预览构建：把 Tauri 相关模块替换成内存替身 */
export default defineConfig({
  root: rootDir,
  plugins: [react()],
  resolve: {
    alias: [
      { find: /^@\/lib\/api$/, replacement: r("src/preview/api.ts") },
      { find: "@tauri-apps/api/window", replacement: r("src/preview/window.ts") },
      { find: "@tauri-apps/api/event", replacement: r("src/preview/event.ts") },
      { find: "@tauri-apps/plugin-dialog", replacement: r("src/preview/dialog.ts") },
      { find: "@", replacement: r("src") },
    ],
  },
  build: {
    outDir: "preview-dist",
    emptyOutDir: true,
    target: "chrome110",
    rollupOptions: {
      input: { preview: r("preview.html"), lyrics: r("lyrics.html") },
    },
  },
  server: { port: 4180, strictPort: true },
  preview: { port: 4180, strictPort: true },
});
