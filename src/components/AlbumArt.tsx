import { motion } from "framer-motion";
import { Music4 } from "lucide-react";
import { useRef } from "react";
import { useLocalCover } from "@/lib/cover";
import { hashHue } from "@/lib/utils";
import type { Song } from "@/lib/types";
import { cn } from "@/lib/utils";
import { Avatar, AvatarFallback, AvatarImage } from "./ui/Avatar";

interface AlbumArtProps {
  song: Song | null;
  playing?: boolean;
  className?: string;
  rounded?: string;
}

/**
 * 播放栏封面。
 *
 * 数据来源：本地文件内嵌封面（Rust lofty 读出 → data: URL）。
 * 拿不到就退回「按标题哈希生成固定色相的极光唱片」——
 * 永远不留白，也不引入任何图片占位资源。
 *
 * 注意 `<Avatar>` 只做容器；这里的图片还要叠唱片环、光斑与高光，
 * 所以内嵌图放在 Avatar 里，装饰层在外层 div 上。
 */
export function AlbumArt({ song, playing = false, className, rounded = "rounded-[26px]" }: AlbumArtProps) {
  const cover = useLocalCover(song?.filepath, song ? { name: song.title, artist: song.artist, album: song.album } : undefined);
  // 保留上一张已加载成功的封面：切歌瞬间新歌封面还在 loading 时，
  // 不要立刻回退到渐变占位再等图回来（那会「先空后图」闪两次）。
  // 等新图就绪后 key 变化触发交叉淡入；只有「确认无图」才走渐变兜底。
  const lastUrlRef = useRef<string | null>(null);
  if (cover.url) lastUrlRef.current = cover.url;
  const displayUrl = cover.url ?? (cover.loading ? lastUrlRef.current : null);
  const seed = song ? `${song.title}${song.artist}` : "aurora";
  const hue = hashHue(seed, 44, 252);
  const hue2 = hue + 26;

  return (
    <div
      className={cn("album-art relative shrink-0 overflow-hidden", rounded, className)}
      style={{
        // 饱和度用 `--hue-sat` 倍率（mono 主题为 0 → 黑白灰占位封面）
        background: `linear-gradient(148deg, hsl(${hue} calc(96% * var(--hue-sat, 1)) 86%) 0%, hsl(${hue} calc(84% * var(--hue-sat, 1)) 68%) 42%, hsl(${hue2} calc(72% * var(--hue-sat, 1)) 46%) 100%)`,
        boxShadow: `0 26px 50px -28px hsl(${hue} calc(60% * var(--hue-sat, 1)) 40% / 0.65), inset 0 1px 0 rgba(255,255,255,0.7)`,
      }}
    >
      {/* 真实内嵌封面：有图就用它，没有就靠下面那层渐变兜底 */}
      {displayUrl && (
        <motion.img
          key={displayUrl}
          src={displayUrl}
          alt={song?.title ?? ""}
          initial={{ opacity: 0, scale: 1.03 }}
          animate={{ opacity: 1, scale: 1 }}
          transition={{ duration: 0.32, ease: [0.22, 1, 0.36, 1] }}
          className="absolute inset-0 h-full w-full object-cover"
          draggable={false}
        />
      )}

      {!displayUrl && (
        <>
          {/* 光斑 */}
          <div
            className="absolute -left-6 -top-8 h-2/3 w-2/3 rounded-full opacity-70 blur-2xl animate-drift"
            style={{ background: `radial-gradient(circle, hsl(${hue + 18} calc(100% * var(--hue-sat, 1)) 92% / 0.95), transparent 70%)` }}
          />
          <div
            className="absolute -bottom-10 -right-6 h-2/3 w-2/3 rounded-full opacity-55 blur-2xl"
            style={{ background: `radial-gradient(circle, hsl(${hue2 + 30} calc(90% * var(--hue-sat, 1)) 78% / 0.9), transparent 70%)` }}
          />
          {/* 唱片同心环 */}
          <svg className="absolute inset-0 h-full w-full opacity-[0.22]" viewBox="0 0 200 200">
            {[92, 76, 60, 44, 28].map((r) => (
              <circle key={r} cx="100" cy="100" r={r} fill="none" stroke="white" strokeWidth="0.9" />
            ))}
          </svg>
        </>
      )}

      {/* 唱片轴心（有封面时弱化成小圆点，避免挡住画面） */}
      <div className="pointer-events-none absolute inset-0 flex items-center justify-center">
        <motion.div
          animate={playing ? { rotate: 360 } : { rotate: 0 }}
          transition={
            playing
              ? { repeat: Infinity, duration: 22, ease: "linear" }
              : { duration: 0.6, ease: "easeOut" }
          }
          className={cn(
            "flex items-center justify-center rounded-full border border-white/40 bg-white/22 backdrop-blur-[3px]",
            displayUrl ? "h-[16%] w-[16%] opacity-70" : "h-[38%] w-[38%]"
          )}
          style={{ boxShadow: "inset 0 1px 0 rgba(255,255,255,0.6)" }}
        >
          <Music4
            size={displayUrl ? 12 : 22}
            className="text-white/85"
            strokeWidth={1.7}
          />
        </motion.div>
      </div>

      {/* 高光 / 压暗：有封面时用底部渐隐保证播放指示器可读 */}
      {displayUrl ? (
        <div className="pointer-events-none absolute inset-0 bg-[linear-gradient(180deg,rgba(255,255,255,0.12),transparent_35%,rgba(20,22,48,0.28))]" />
      ) : (
        <div className="pointer-events-none absolute inset-x-0 top-0 h-1/2 bg-[linear-gradient(180deg,rgba(255,255,255,0.42),transparent)]" />
      )}

      {playing && (
        <div className="absolute bottom-3 left-1/2 flex -translate-x-1/2 items-end gap-[3px]">
          {[0, 1, 2, 3].map((i) => (
            <motion.span
              key={i}
              className="w-[3px] rounded-full bg-white/85"
              animate={{ height: [4, 12, 6, 14, 5] }}
              transition={{
                repeat: Infinity,
                duration: 1.1 + i * 0.14,
                ease: "easeInOut",
                delay: i * 0.08,
              }}
            />
          ))}
        </div>
      )}
    </div>
  );
}

/** 是否有内嵌封面（列表行要据此在「封面」和「序号」之间切换） */
export function useHasCover(path: string | undefined): boolean {
  const cover = useLocalCover(path);
  return Boolean(cover.url);
}

/**
 * 小尺寸封面（队列行 / 下载卡片 / 正在播放面板）。
 * 用 shadcn 的 Avatar 组合：有图显示图，无图/加载失败显示首字母兜底。
 */
export function SongAvatar({
  song,
  size = 34,
  rounded = "rounded-[10px]",
  className,
  fallbackIcon,
  hideWhenEmpty = false,
}: {
  song: Song | { title: string; artist: string; filepath: string } | null;
  size?: number;
  rounded?: string;
  className?: string;
  fallbackIcon?: React.ReactNode;
  /**
   * 没有内嵌封面时**完全不渲染**（返回 null）。
   *
   * 列表里用这个：一排首字母色块比没有更难认，而且颜色是哈希出来的，
   * 跟歌本身没有任何关系，只会让人以为是某种状态标记。
   */
  hideWhenEmpty?: boolean;
}) {
  const cover = useLocalCover(
    song?.filepath,
    song ? { name: song.title, artist: song.artist, album: "album" in song ? song.album : "" } : undefined
  );
  const title = song?.title ?? "";

  // 加载中不闪、确认没有才彻底不渲染
  if (hideWhenEmpty && !cover.loading && !cover.url) return null;

  return (
    <Avatar
      className={cn("overflow-hidden", rounded, className)}
      style={{ width: size, height: size }}
    >
      <AvatarImage src={cover.url} alt={title} />
      <AvatarFallback seed={title} icon={fallbackIcon}>
        {title}
      </AvatarFallback>
    </Avatar>
  );
}
