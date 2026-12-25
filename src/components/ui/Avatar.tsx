import {
  createContext,
  useContext,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
} from "react";
import { ImageOff } from "lucide-react";
import { cn, hashHue } from "@/lib/utils";

/**
 * shadcn/ui 风格的 Avatar 组合件。
 *
 * 设计约束（本项目视觉规范）：
 * - 只在**圆角容器**里放图片或兜底，不留白、不出现碎图标
 * - `AvatarImage` 加载失败必须自动回落到 `AvatarFallback`
 * - 兜底用「标题首字母 + 由标题哈希出的稳定色相」，同一首歌每次打开都一样
 */

interface AvatarCtx {
  failedKey: string | null;
  setFailedKey(v: string | null): void;
  loadedKey: string | null;
  setLoadedKey(v: string | null): void;
  srcRef: { current: string | undefined };
}

const Ctx = createContext<AvatarCtx | null>(null);

function useAvatar() {
  const ctx = useContext(Ctx);
  if (!ctx) throw new Error("Avatar 子组件必须在 <Avatar> 内使用");
  return ctx;
}

export function Avatar({
  children,
  className,
  style,
}: {
  children: ReactNode;
  className?: string;
  style?: CSSProperties;
}) {
  const [failedKey, setFailedKey] = useState<string | null>(null);
  const [loadedKey, setLoadedKey] = useState<string | null>(null);
  const srcRef = useRef<string | undefined>(undefined);
  return (
    <Ctx.Provider value={{ failedKey, setFailedKey, loadedKey, setLoadedKey, srcRef }}>
      <span
        className={cn(
          "relative inline-flex shrink-0 items-center justify-center overflow-hidden",
          "bg-white/55 ring-1 ring-white/70 [container-type:size]",
          className
        )}
        style={style}
      >
        {children}
      </span>
    </Ctx.Provider>
  );
}

export function AvatarImage({
  src,
  alt,
  className,
  draggable = false,
}: {
  src?: string;
  alt?: string;
  className?: string;
  draggable?: boolean;
}) {
  const { failedKey, loadedKey, setFailedKey, setLoadedKey, srcRef } = useAvatar();
  const key = src ?? "";
  // 状态按 src 字符串比对：换 src 后首帧就自然不命中旧 loaded/failed，无需 effect 异步重置
  srcRef.current = src;
  const failed = failedKey === key;

  if (!src || failed) return null;
  return (
    <img
      src={src}
      alt={alt ?? ""}
      draggable={draggable}
      onError={() => setFailedKey(key)}
      onLoad={() => setLoadedKey(key)}
      data-loaded={loadedKey === key ? "true" : "false"}
      className={cn("absolute inset-0 z-10 h-full w-full object-cover", className)}
    />
  );
}

export function AvatarFallback({
  children,
  seed,
  className,
  icon,
}: {
  children?: ReactNode;
  seed?: string;
  className?: string;
  /** 没有标题时用图标兜底 */
  icon?: ReactNode;
}) {
  const { failedKey, loadedKey, srcRef } = useAvatar();
  const curKey = srcRef.current ?? "";
  const failed = failedKey === curKey;
  const loaded = loadedKey === curKey;
  const text = typeof children === "string" && children.trim() ? children : (seed ?? "");
  const letter = firstLetter(text);
  const hue = hashHue(text || "aurora", 60, 232);

  return (
    <span
      className={cn(
        // 图片和兜底叠在同一格里；图片解码成功后兜底透明但保留在 DOM 中，
        // 万一图片后续解码失败（onError）还能立刻露出来。
        "absolute inset-0 flex h-full w-full select-none items-center justify-center transition-opacity duration-150",
        "text-white/[0.92]",
        loaded && !failed && "opacity-0",
        className
      )}
      style={{
        // 兜底底色：由标题哈希出的稳定色相（同一首歌每次都一样）；mono 主题下饱和度归零
        background: `linear-gradient(150deg, hsl(${hue} calc(78% * var(--hue-sat, 1)) 74%) 0%, hsl(${hue + 22} calc(62% * var(--hue-sat, 1)) 52%) 100%)`,
      }}
      aria-hidden={!letter}
      data-failed={failed ? "true" : "false"}
    >
      {letter ? (
        // 用容器查询单位让字号随容器缩放：16px 和 188px 的 Avatar 都不会溢出
        <span
          className="font-semibold leading-none tracking-tight"
          // 用容器查询单位：字号永远等于容器的 42%，16px 和 188px 都不会溢出
          style={{ fontSize: "42cqmin" }}
        >
          {letter}
        </span>
      ) : (
        icon ?? <ImageOff className="h-[42%] w-[42%] opacity-85" strokeWidth={1.6} />
      )}
    </span>
  );
}

/** 取首个「有意义的」字符：跳过空白与标点，中文取首字，英文取首字母 */
export function firstLetter(text: string): string {
  for (const ch of text.trim()) {
    if (/[\p{L}\p{N}]/u.test(ch)) return ch.toUpperCase();
  }
  return "";
}

