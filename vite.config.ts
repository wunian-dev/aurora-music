import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { resolve } from "node:path";

export default defineConfig({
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
        main: resolve(__dirname, "index.html"),
        lyrics: resolve(__dirname, "lyrics.html"),
        mini: resolve(__dirname, "mini.html"),
      },
    },
  },
  resolve: {
    alias: { "@": resolve(__dirname, "src") },
  },
});
