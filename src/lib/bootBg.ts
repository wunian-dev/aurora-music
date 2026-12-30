/**
 * 开场动画自定义背景（存储、压缩与图层应用）
 * ---------------------------------------------------------------------------
 * 定案（2026-12-30）：
 *   ① 导入时不裁切、不弹裁剪框 —— 保留完整原图构图，只做最长边等比压缩。
 *   ② 显示时 `object-fit: cover` + `object-position: center` —— 按当前窗口实时比例
 *      居中裁掉多余边缘，绝不拉伸变形；窗口缩放/最大化自动跟随。
 *   ③ 背景层在 #boot 内部最底层（浅紫渐变之上、所有原动画元素之下），
 *      其上盖一层浅紫白柔光罩保护深色文字；透明度滑块百分比 = 图片视觉占比。
 *
 * 为什么用 localStorage 同步读，而不是等 settings.json：
 *   #boot 是 index.html 静态 DOM，页面一加载就首帧绘制；settings.json 需异步 IPC
 *   （200~600ms）才 hydrate。等 IPC 再挂背景图会在开场中途突然跳图。
 *   与开场主题音内置段（lib/bootSound.ts 的 bootBuiltinPick）同理走 localStorage。
 *
 * 拆成两个 localStorage key 的原因：
 *   滑块拖动每秒触发几十次，若图片和开关存在一个 JSON 里，每次拖动都要重新序列化
 *   并同步写入几百 KB 的 base64，会卡主线程。分开后拖动只写几十字节的 meta。
 */

export const BOOT_BG_META_KEY = "auroraBootBgMeta";
export const BOOT_BG_SRC_KEY = "auroraBootBgSrc";
/** 内置背景编号选择（localStorage，与开场主题音内置段 bootBuiltinPick 同机制：首屏同步读） */
export const BUILTIN_PICK_STORAGE_KEY = "bootBuiltinBgPick";

/** 两张内置背景图（打包在 public/boot/ 下随包分发，均 16:9 不裁切）。索引 0 = 内置 1（默认），1 = 内置 2 */
export const BUILTIN_BOOT_BG_SRCS = ["/boot/boot-bg-1.jpg", "/boot/boot-bg-2.jpg"] as const;
export const BUILTIN_BG_COUNT = 2;
/** 旧版单张内置图路径（日期不对的版本已替换下线）：读到时归一到内置选择 */
const LEGACY_BUILTIN_SRC = "/boot/boot-bg-default.jpg";

/** 背景图片透明度默认值（0~100，与 settings.json 里 lyricOpacity 同口径） */
export const DEFAULT_BOOT_BG_OPACITY = 30;

/** localStorage 内 data URL 字符数硬上限（约 675KB 二进制），远低于 5MB 配额 */
const MAX_DATA_URL_CHARS = 900_000;

export interface BootBgMeta {
  /** 显示背景开关 */
  enabled: boolean;
  /** 背景图片透明度百分比（0~100） */
  opacity: number;
}

export function normalizeBootBgOpacity(v: unknown): number {
  const n = Number(v);
  if (!Number.isFinite(n)) return DEFAULT_BOOT_BG_OPACITY;
  return Math.min(100, Math.max(0, Math.round(n)));
}

/** 同步读取开关与透明度镜像（首屏脚本读的是同一组 key 与字段名，改动必须同步） */
export function readBootBgMeta(): BootBgMeta {
  try {
    const raw = localStorage.getItem(BOOT_BG_META_KEY);
    if (raw) {
      const p = JSON.parse(raw) as Partial<BootBgMeta> | null;
      if (p && typeof p === "object") {
        return {
          enabled: p.enabled !== false,
          opacity: normalizeBootBgOpacity(p.opacity),
        };
      }
    }
  } catch (e) {
    console.warn("[bootBg] 读取背景开关缓存失败", e);
  }
  // 有内置默认图：显示背景默认开启（用户关掉开关则回纯浅紫原版）
  return { enabled: true, opacity: DEFAULT_BOOT_BG_OPACITY };
}

/** 写入开关与透明度镜像（小 JSON，可在滑块 onChange 中直接调用） */
export function writeBootBgMeta(meta: BootBgMeta): void {
  try {
    localStorage.setItem(
      BOOT_BG_META_KEY,
      JSON.stringify({
        enabled: Boolean(meta.enabled),
        opacity: normalizeBootBgOpacity(meta.opacity),
      })
    );
  } catch (e) {
    console.warn("[bootBg] 写入背景开关缓存失败（settings.json 仍会保存）", e);
  }
}

/**
 * 同步读取当前选用的背景图缓存（auroraBootBgSrc）。
 * 返回值可能为：
 *   - 自定义图 data:image/ URL（用户导入的）；
 *   - 内置图路径 `/boot/boot-bg-1.jpg` 或 `/boot/boot-bg-2.jpg`（用户手动点选了某张内置图）；
 *   - ""（空串 = 使用内置选择，默认内置 1）。
 */
export function readBootBgSrc(): string {
  try {
    const s = localStorage.getItem(BOOT_BG_SRC_KEY) ?? "";
    if (s.startsWith("data:image/") || s === BUILTIN_BOOT_BG_SRCS[0] || s === BUILTIN_BOOT_BG_SRCS[1]) return s;
    return "";
  } catch (e) {
    console.warn("[bootBg] 读取背景图缓存失败", e);
    return "";
  }
}

export function normalizeBuiltinBgPick(v: unknown): number {
  return Number(v) === 2 ? 2 : 1;
}

/** 内置背景编号（1 或 2，默认 1） */
export function getBuiltinBgPick(): number {
  try {
    return normalizeBuiltinBgPick(localStorage.getItem(BUILTIN_PICK_STORAGE_KEY));
  } catch {
    return 1;
  }
}

export function setBuiltinBgPick(n: number): void {
  try {
    localStorage.setItem(BUILTIN_PICK_STORAGE_KEY, String(normalizeBuiltinBgPick(n)));
  } catch (e) {
    console.warn("[bootBg] 写入内置背景编号失败", e);
  }
}

export function builtinBootBgSrc(n: number): string {
  return BUILTIN_BOOT_BG_SRCS[normalizeBuiltinBgPick(n) - 1];
}

/** 计算当前实际应显示的图片地址：显式 src（自定义或指定内置）优先；空串/旧路径按内置编号选择 */
export function resolveBootBgSrc(src: string): string {
  if (typeof src === "string" && src !== LEGACY_BUILTIN_SRC) {
    if (src.startsWith("data:image/") || src === BUILTIN_BOOT_BG_SRCS[0] || src === BUILTIN_BOOT_BG_SRCS[1]) {
      return src;
    }
  }
  return builtinBootBgSrc(getBuiltinBgPick());
}

/** 写入/清除背景图缓存（src 为空串时删除 key）。配额超限时抛错，由调用方提示用户。 */
export function writeBootBgSrc(src: string): void {
  if (src) {
    localStorage.setItem(BOOT_BG_SRC_KEY, src);
  } else {
    localStorage.removeItem(BOOT_BG_SRC_KEY);
  }
}

export interface BootBgVisualState {
  enabled: boolean;
  /** 0~100 */
  opacity: number;
  src: string;
}

/**
 * 把背景状态应用到任意包含 `.boot-bg` 与 `.boot-bg-veil`（可选 `.boot-bg-halo`）的容器。
 * `state.src` 传 "" 时自动使用当前选中的内置图（默认内置 1）；关闭开关或透明度为 0 时彻底隐藏背景层，露出原版浅紫底。
 */
export function applyBootBgToElement(root: ParentNode, state: BootBgVisualState): void {
  const img = root.querySelector<HTMLImageElement>(".boot-bg");
  const veil = root.querySelector<HTMLElement>(".boot-bg-veil");
  const halo = root.querySelector<HTMLElement>(".boot-bg-halo");
  if (!img || !veil) return;

  const pct = normalizeBootBgOpacity(state.opacity);
  const finalSrc = resolveBootBgSrc(state.src);
  const active = state.enabled && pct > 0 && finalSrc.length > 0;
  if (!active) {
    img.style.display = "none";
    veil.style.display = "none";
    if (halo) halo.style.display = "none";
    if (img.getAttribute("src")) img.removeAttribute("src");
    return;
  }

  if (img.getAttribute("src") !== finalSrc) img.src = finalSrc;
  img.style.display = "block";
  veil.style.display = "block";
  // 柔光罩自身底色是原 #boot 的浅紫渐变色，opacity = 1 - 图片不透明度
  veil.style.opacity = String(Math.max(0, Math.min(1, 1 - pct / 100)));
  if (halo) {
    halo.style.display = "block";
    // 底部跳过提示的局部柔光托底：透明度越低越不需要，随图片占比自适应增强
    halo.style.opacity = String(Math.min(1, (pct / 100) * 2.2));
  }
}

function loadImage(src: string): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const img = new Image();
    let done = false;
    const timer = window.setTimeout(() => {
      if (done) return;
      done = true;
      img.onload = null;
      img.onerror = null;
      reject(new Error("图片解码超时，请换一张试试"));
    }, 15000);
    img.onload = () => {
      if (done) return;
      done = true;
      window.clearTimeout(timer);
      if (img.naturalWidth <= 0 || img.naturalHeight <= 0) {
        reject(new Error("图片尺寸无效（宽或高为 0）"));
        return;
      }
      resolve(img);
    };
    img.onerror = () => {
      if (done) return;
      done = true;
      window.clearTimeout(timer);
      reject(new Error("图片解码失败，文件可能已损坏或不是有效图片"));
    };
    img.src = src;
  });
}

/**
 * 把后端读出的原图 data URL 处理为首屏可存的 JPEG data URL。
 *
 * 🔴 绝不裁切：只做等比缩放（最长边 ≤ 1920，绝不放大），原始宽高比与构图完整保留。
 * 透明 PNG 先铺 #f2f3fb 浅紫底色再画，避免转 JPEG 后透明区域变黑块。
 * 用质量/尺寸阶梯压到 MAX_DATA_URL_CHARS 以内，保证 localStorage 放得下、首屏解码快。
 */
export async function prepareBootBgFromDataUrl(
  rawDataUrl: string,
  maxEdge = 1920
): Promise<string> {
  if (typeof rawDataUrl !== "string" || !rawDataUrl.startsWith("data:image/")) {
    throw new Error("图片数据无效或格式不受支持（支持 JPG / PNG / WebP / BMP）");
  }
  const img = await loadImage(rawDataUrl);
  const nw = img.naturalWidth;
  const nh = img.naturalHeight;
  const base = Math.max(400, Math.round(maxEdge));
  const s = (n: number) => Math.round((base * n) / 1920);

  const ladder: Array<[number, number]> = [
    [base, 0.86],
    [base, 0.78],
    [s(1600), 0.76],
    [s(1280), 0.72],
    [s(1024), 0.66],
    [s(800), 0.6],
  ];

  const canvas = document.createElement("canvas");
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("当前环境不支持图片处理（Canvas 不可用）");
  ctx.imageSmoothingEnabled = true;
  ctx.imageSmoothingQuality = "high";

  let last = "";
  for (const [maxEdge, quality] of ladder) {
    const scale = Math.min(1, maxEdge / Math.max(nw, nh));
    canvas.width = Math.max(1, Math.round(nw * scale));
    canvas.height = Math.max(1, Math.round(nh * scale));
    ctx.fillStyle = "#f2f3fb";
    ctx.fillRect(0, 0, canvas.width, canvas.height);
    ctx.drawImage(img, 0, 0, canvas.width, canvas.height);
    last = canvas.toDataURL("image/jpeg", quality);
    if (last.length <= MAX_DATA_URL_CHARS) return last;
  }
  return last;
}
