/**
 * 自绘奖杯 SVG（替代 emoji 🏆）：
 * 三档材质 —— silver（银）/ gold（金）/ platinum（铂金），渐变 + 高光 + 缎带彩带。
 * 纯 SVG 不依赖图片资源，任意尺寸清晰。
 *
 * 用法：<TrophyArt tier="silver" size={88} ribbons />
 */
export type TrophyTier = "silver" | "gold" | "platinum";

interface Palette {
  /** 杯身主渐变（亮→暗） */
  body: [string, string, string];
  /** 杯口/杯缘高光 */
  rim: [string, string];
  /** 双耳（手柄）颜色 */
  ear: [string, string];
  /** 底座渐变 */
  base: [string, string];
  /** 底座描边 */
  baseStroke: string;
  /** 杯身描边 */
  stroke: string;
  /** 高光条颜色 */
  shine: string;
  /** 底座铭牌颜色 */
  plate: string;
  plateText: string;
  /** 彩带（ribbon）颜色数组 */
  ribbons: string[];
  /** 外发光 */
  glow: string;
}

const PALETTES: Record<TrophyTier, Palette> = {
  silver: {
    body: ["#FFFFFF", "#E3E8F0", "#AEB8C8"],
    rim: ["#FFFFFF", "#C9D2DF"],
    ear: ["#F4F7FB", "#B4BECF"],
    base: ["#DDE3EC", "#9AA5B8"],
    baseStroke: "#8E98AA",
    stroke: "#8E98AA",
    shine: "#FFFFFF",
    plate: "#F8FAFD",
    plateText: "#5B6578",
    ribbons: ["#B8C2D2", "#E7ECF4", "#95A1B5"],
    glow: "rgba(180,192,214,0.55)",
  },
  gold: {
    body: ["#FFF3C4", "#F2C64B", "#B87E14"],
    rim: ["#FFF8DC", "#E0A82E"],
    ear: ["#FFE08A", "#C8911F"],
    base: ["#E8B63A", "#8A5C0E"],
    baseStroke: "#7A4F08",
    stroke: "#8A5C0E",
    shine: "#FFFBE6",
    plate: "#FFF7D6",
    plateText: "#6B4A08",
    ribbons: ["#F2C64B", "#F0435C", "#FFE08A", "#6E5BF0", "#FFFFFF"],
    glow: "rgba(242,198,75,0.62)",
  },
  platinum: {
    // 铂金改「极光」调：白→极光青→极光紫，比单纯冷银对比强、更鲜艳
    body: ["#FFFFFF", "#7BE8FF", "#5B6BF5"],
    rim: ["#E6FBFF", "#8FE9FF"],
    ear: ["#E8FDFF", "#9C8CFF"],
    base: ["#BFEBFF", "#7C6BF0"],
    baseStroke: "#4A4FB0",
    stroke: "#3F47A8",
    shine: "#FFFFFF",
    plate: "#F2F7FF",
    plateText: "#3F47A8",
    ribbons: ["#7ED6FF", "#C7B7FF", "#FFE08A", "#8FE3FF", "#FFFFFF"],
    glow: "rgba(120,200,255,0.72)",
  },
};

export function TrophyArt({
  tier,
  size = 88,
  ribbons = true,
  className,
}: {
  tier: TrophyTier;
  size?: number;
  /** 是否带彩带（达成动画用 true；列表小图标可 false） */
  ribbons?: boolean;
  className?: string;
}) {
  const p = PALETTES[tier];
  const uid = `${tier}-${size}`;
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 120 120"
      fill="none"
      className={className}
      style={{ filter: `drop-shadow(0 12px 18px ${p.glow})` }}
      aria-hidden
    >
      <defs>
        <linearGradient id={`${uid}-body`} x1="20" y1="10" x2="100" y2="96" gradientUnits="userSpaceOnUse">
          <stop offset="0" stopColor={p.body[0]} />
          <stop offset="0.45" stopColor={p.body[1]} />
          <stop offset="1" stopColor={p.body[2]} />
        </linearGradient>
        <linearGradient id={`${uid}-rim`} x1="28" y1="14" x2="92" y2="26" gradientUnits="userSpaceOnUse">
          <stop offset="0" stopColor={p.rim[0]} />
          <stop offset="1" stopColor={p.rim[1]} />
        </linearGradient>
        <linearGradient id={`${uid}-ear`} x1="10" y1="30" x2="40" y2="60" gradientUnits="userSpaceOnUse">
          <stop offset="0" stopColor={p.ear[0]} />
          <stop offset="1" stopColor={p.ear[1]} />
        </linearGradient>
        <linearGradient id={`${uid}-base`} x1="30" y1="86" x2="90" y2="112" gradientUnits="userSpaceOnUse">
          <stop offset="0" stopColor={p.base[0]} />
          <stop offset="1" stopColor={p.base[1]} />
        </linearGradient>

        {/* 彩带：两条飘带从底座两侧垂下 */}
        <linearGradient id={`${uid}-rib1`} x1="20" y1="70" x2="52" y2="118" gradientUnits="userSpaceOnUse">
          <stop offset="0" stopColor={p.ribbons[0]} />
          <stop offset="1" stopColor={p.ribbons[2]} />
        </linearGradient>
        <linearGradient id={`${uid}-rib2`} x1="100" y1="70" x2="68" y2="118" gradientUnits="userSpaceOnUse">
          <stop offset="0" stopColor={p.ribbons[1]} />
          <stop offset="1" stopColor={p.ribbons[3]} />
        </linearGradient>
      </defs>

      {/* 底部彩带（在奖杯后面） */}
      {ribbons && (
        <g opacity="0.95">
          <path
            d="M46 78 C34 86 22 96 14 112 L22 114 C29 101 39 92 50 85 Z"
            fill={`url(#${uid}-rib1)`}
            stroke={p.ribbons[0]}
            strokeWidth="1"
          />
          <path
            d="M74 78 C86 86 98 96 106 112 L98 114 C91 101 81 92 70 85 Z"
            fill={`url(#${uid}-rib2)`}
            stroke={p.ribbons[1]}
            strokeWidth="1"
          />
        </g>
      )}

      {/* 双耳（手柄） */}
      <path
        d="M24 28 C10 30 8 44 14 53 C19 60 28 62 34 62"
        fill="none"
        stroke={`url(#${uid}-ear)`}
        strokeWidth="7"
        strokeLinecap="round"
      />
      <path
        d="M96 28 C110 30 112 44 106 53 C101 60 92 62 86 62"
        fill="none"
        stroke={`url(#${uid}-ear)`}
        strokeWidth="7"
        strokeLinecap="round"
      />

      {/* 杯身 */}
      <path
        d="M26 16 L94 16 C98 42 86 66 64 76 L56 76 C34 66 22 42 26 16 Z"
        fill={`url(#${uid}-body)`}
        stroke={p.stroke}
        strokeWidth="2"
      />
      {/* 杯口（椭圆高光） */}
      <ellipse cx="60" cy="17" rx="34" ry="7" fill={`url(#${uid}-rim)`} stroke={p.stroke} strokeWidth="1.5" />
      {/* 杯身高光条 */}
      <path
        d="M40 22 C38 38 43 52 52 62"
        fill="none"
        stroke={p.shine}
        strokeWidth="4"
        strokeLinecap="round"
        opacity="0.85"
      />
      <path
        d="M72 24 C76 36 74 48 69 56"
        fill="none"
        stroke={p.shine}
        strokeWidth="1.6"
        strokeLinecap="round"
        opacity="0.5"
      />

      {/* 杯座连接柱 */}
      <rect x="55" y="74" width="10" height="10" rx="2" fill={p.base[0]} stroke={p.stroke} strokeWidth="1.5" />
      {/* 底座 */}
      <rect x="34" y="84" width="52" height="9" rx="3" fill={`url(#${uid}-base)`} stroke={p.baseStroke} strokeWidth="1.5" />
      <rect x="28" y="93" width="64" height="13" rx="4" fill={`url(#${uid}-base)`} stroke={p.baseStroke} strokeWidth="1.5" />
      {/* 底座铭牌 */}
      <rect x="42" y="96" width="36" height="7" rx="2.5" fill={p.plate} opacity="0.92" />
      <circle cx="49.5" cy="99.5" r="1.2" fill={p.plateText} opacity="0.7" />
      <rect x="54" y="98.7" width="18" height="1.6" rx="0.8" fill={p.plateText} opacity="0.55" />
    </svg>
  );
}

/** 段位稀有度 → 材质 */
const PAL_LIGHT: Record<TrophyTier, string> = {
  silver: "from-[#F4F7FB] to-[#C3CCDB]",
  gold: "from-[#FFF3C4] to-[#D9A321]",
  platinum: "from-[#E6FBFF] to-[#7C6BF0]",
};

/** 小号的奖杯徽章（详情卡/列表用，可复用同一 SVG） */
export function TrophyBadge({ tier, size = 28 }: { tier: TrophyTier; size?: number }) {
  return (
    <span
      className={`inline-flex items-center justify-center rounded-full bg-gradient-to-br ${PAL_LIGHT[tier]} shadow-[0_6px_14px_-8px_rgba(30,32,80,0.6)]`}
      style={{ width: size + 10, height: size + 10 }}
    >
      <TrophyArt tier={tier} size={size} ribbons={false} />
    </span>
  );
}
