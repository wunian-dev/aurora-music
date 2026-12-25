import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { resolve } from "node:path";

// 统一盘符为大写的根路径：Git Bash 启动的 Node 其 process.cwd() / __dirname 盘符是小写（c:\...），
// 而 Rollup 处理 HTML 内联 style 的 import 时 path.resolve 会生成大写 C:/，导致 Vite html-inline-proxy
// 用 config.root 剥离缓存键时两侧不一致（报 "No matching HTML proxy module found"）。
// root、rollupOptions.input、alias 全部基于 rootDir，保证所有路径前缀大小写一致。
const rootDir = resolve(__dirname).replace(/^([a-z]):/, (_, d: string) => d.toUpperCase() + ":");

export default defineConfig({
  root: rootDir,
  plugins: [react()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    // 明确绑到 127.0.0.1（IPv4）。
    //
    // 不写 host 时 vite 可能只监听 `::1`（IPv6 回环），而 WebView2 在
    // `devUrl = localhost:1420` 下会先试 IPv4 —— 连不上就是**纯白屏**，
    // 且 vite 日志一切正常、TS 也没有报错，极难定位。
    host: "127.0.0.1",
    watch: { ignored: ["**/src-tauri/**"] },
  },
  build: {
    target: "chrome110",
    outDir: "dist",
    emptyOutDir: true,
    rollupOptions: {
      input: {
        main: resolve(rootDir, "index.html"),
        lyrics: resolve(rootDir, "lyrics.html"),
        mini: resolve(rootDir, "mini.html"),
      },
    },
  },
  resolve: {
    alias: { "@": resolve(rootDir, "src") },
  },
});
