/** 预览用事件替身：打开歌词窗口预览时会回放一份示例数据 */
const DEMO_LINES = [
  "夜色漫过安静的窗",
  "风把路灯吹得摇晃",
  "我把耳机调到刚好",
  "听见城市慢慢睡着",
  "山路尽头还有微光",
  "像谁在远处轻轻唱",
  "把心事折成一封信",
  "寄往没有地址的远方",
  "你慢一点长大就好",
  "我慢一点变老就好",
].map((text, i) => ({ timeMs: 2000 + i * 4000, text }));

type Cb = (e: { payload: unknown }) => void;

export async function listen<T>(event: string, cb: (e: { payload: T }) => void) {
  const fn = cb as unknown as Cb;
  // 记录定时器句柄：组件卸载调用 unlisten 时必须取消尚未触发的回调，
  // 避免卸载后仍 setState 或跨窗口写脏状态。
  const timers: number[] = [];
  const later = (ms: number, run: () => void) => {
    timers.push(window.setTimeout(run, ms));
  };

  if (event === "lyric-lines") {
    later(260, () => fn({ payload: { lines: DEMO_LINES, title: "冈仁波齐", artist: "五年" } }));
  }
  if (event === "lyric-style") {
    // ?scheme=mist 之类可以直接预览某套配色（纯预览用，不进产品逻辑）
    const q = new URLSearchParams(window.location.search);
    later(200, () =>
      fn({
        payload: {
          accent: "aurora",
          scheme: q.get("scheme") ?? "aurora",
          fontSize: Number(q.get("font") ?? 32),
          opacity: Number(q.get("opacity") ?? 82),
        },
      })
    );
  }
  if (event === "lyric-tick") {
    later(700, () => fn({ payload: { position: 4000 + 4 * 4000 + 1800, index: 4, playing: true } }));
  }
  // 预览「有新版本」视觉：加 ?update=1 参数即可，默认不触发。
  // 只在预览层用，产品逻辑里这个事件由 Rust 后台推送。
  if (event === "update-available") {
    const q = new URLSearchParams(window.location.search);
    if (q.get("update")) {
      later(900, () =>
        fn({
          payload: {
            check: "update",
            latest: "2.1.0",
            current: "2.0.0",
            url: "https://github.com/wunian-dev/aurora-music/releases/latest",
            notes: "### 更新\n- 修复了独占模式下切歌偶发爆音\n- 歌词滚动更顺滑\n- 嗅探检测新增分层结论",
            published: "2026-12-20T00:00:00Z",
          },
        })
      );
    }
  }
  return () => {
    for (const t of timers) window.clearTimeout(t);
    timers.length = 0;
  };
}

export async function once<T>(event: string, cb: (e: { payload: T }) => void) {
  return listen(event, cb);
}
export async function emit(_event: string, _payload?: unknown) {}
export async function emitTo(_target: string, _event: string, _payload?: unknown) {}
