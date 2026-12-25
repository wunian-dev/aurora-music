import { clsx, type ClassValue } from "clsx";
import { twMerge } from "tailwind-merge";

export function cn(...inputs: ClassValue[]) {
  return twMerge(clsx(inputs));
}

/** 稳定哈希 → 用于给每首歌生成固定的封面渐变色相 */
export function hashHue(seed: string, range = 40, base = 250) {
  let h = 0;
  for (let i = 0; i < seed.length; i++) {
    h = (h * 31 + seed.charCodeAt(i)) % 100000;
  }
  return base + (h % range) - range / 2;
}

/**
 * 各音乐平台的加密专有格式。
 *
 * 这些文件**不是**标准音频：平台客户端在下载时把原始 mp3/flac
 * 外面套了一层密钥加密，只有自家客户端能解。
 *
 * 🔴 我们**不做解密**：
 *    · 属于绕过技术保护措施，合规上站不住
 *    · QQ 音乐的 .mflac/.mgg2 密钥绑定账号，公开算法也解不了
 *    · 各平台会升级版本，今天的实现明天可能失效
 *
 * 但**必须认出来并给出提示** —— 否则用户拖进来一堆 .ncm，
 * 程序静默忽略，他会以为软件坏了。
 */
const LOCKED_FORMATS: { exts: string[]; platform: string }[] = [
  { exts: ["ncm"], platform: "网易云音乐" },
  { exts: ["kgm", "kgma"], platform: "酷狗音乐" },
  { exts: ["kwm"], platform: "酷我音乐" },
  { exts: ["qmc0", "qmc2", "qmc3", "qmcflac", "qmcogg", "qmcra", "mflac", "mgg", "mgg1", "mgg2"], platform: "QQ 音乐" },
];

/**
 * 判断一个文件是不是"被平台加密的音频"。
 * 命中时返回平台名，否则返回 null。
 */
export function lockedAudioPlatform(path: string): string | null {
  const m = /\.([a-z0-9]+)$/i.exec(path.trim());
  if (!m) return null;
  const ext = m[1].toLowerCase();
  const hit = LOCKED_FORMATS.find((f) => f.exts.includes(ext));
  return hit ? hit.platform : null;
}

/** 该扩展名是否是已知的加密格式（用于生成提示文案） */
/**
 * 把一批路径里的加密文件挑出来，生成一句人话提示。
 *
 * 返回 null 表示没有加密文件，调用方无需提示。
 * 同一个平台多首只报一次，避免刷屏。
 */
export function lockedAudioHint(paths: string[]): string | null {
  const byPlatform = new Map<string, number>();
  for (const p of paths) {
    const platform = lockedAudioPlatform(p);
    if (platform) byPlatform.set(platform, (byPlatform.get(platform) ?? 0) + 1);
  }
  if (byPlatform.size === 0) return null;
  const parts = [...byPlatform].map(([p, n]) => `${p} ${n} 个`);
  return (
    `检测到 ${parts.join("、")} 的加密格式（平台专用，只有官方客户端能解开），已跳过。` +
    `想要这些歌，用「网络导入」直接搜索下载更方便。`
  );
}
