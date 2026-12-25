export interface AccentTheme {
  key: string;
  name: string;
  accent: string;
  deep: string;
  soft: string;
  glow: string;
  hueA: number;
  hueB: number;
  /** 封面/极光渐变的三色 */
  art: [string, string, string];
  /**
   * 黑白灰主题：为 true 时，`index.css` 里的 `[data-accent="mono"]` 覆盖块
   * 会把画布 / 玻璃 / 文字 / 边线 / 极光饱和度整套换成灰阶。
   * 其他主题不动这些令牌（保持原先的浅紫玻璃拟态）。
   */
  mono?: boolean;
  /**
   * 暗黑主题：为 true 时 `index.css` 里的 `[data-accent="night"]` 覆盖块
   * 会把画布 / 玻璃 / 文字 / 边线 / 极光整套换成深色系（深灰黑 + 冷紫强调）。
   */
  dark?: boolean;
}

/**
 * 主题顺序（2026-12-15 用户指定，设置页 4 列 × 2 行）：
 *   梦幻紫  雾蓝    翡翠绿  黑白灰
 *   烈焰红  暖纸    深海蓝  尊贵金
 * 顺序只影响渲染顺序，key / 色值不动。
 */
export const ACCENTS: AccentTheme[] = [
  {
    key: "aurora",
    name: "梦幻紫",
    accent: "#6E5BF0",
    deep: "#4B3BC4",
    soft: "rgba(110,91,240,0.13)",
    glow: "rgba(110,91,240,0.55)",
    hueA: 250,
    hueB: 214,
    art: ["#B7A9FF", "#7C63F5", "#4B3BC4"],
  },
  {
    // 雾蓝：冷灰蓝画布 + 靛青强调。像阴天 / 莫兰迪蓝灰，安静克制。
    // 整块画布 / 文字 / 玻璃阴影都在 index.css 的 [data-accent="slate"] 里覆盖。
    key: "slate",
    name: "雾蓝",
    accent: "#3B5B8C",
    deep: "#26406B",
    soft: "rgba(59,91,140,0.13)",
    glow: "rgba(59,91,140,0.5)",
    hueA: 220,
    hueB: 200,
    art: ["#BCCDE3", "#5C7BA8", "#26406B"],
  },
  {
    key: "mint",
    name: "翡翠绿",
    accent: "#11A67F",
    deep: "#0A6E55",
    soft: "rgba(17,166,127,0.13)",
    glow: "rgba(17,166,127,0.5)",
    hueA: 163,
    hueB: 190,
    art: ["#A5EBD6", "#3EC7A0", "#0A6E55"],
  },
  {
    // 黑白灰极简：结构/毛玻璃不变，只换色（画布、玻璃、极光、强调色全变灰阶）。
    // 真正的整套令牌覆盖在 index.css 的 [data-accent="mono"] 里。
    key: "mono",
    name: "黑白灰",
    accent: "#050505",
    deep: "#000000",
    soft: "rgba(0,0,0,0.14)",
    glow: "rgba(0,0,0,0.5)",
    hueA: 0,
    hueB: 0,
    art: ["#cfcfcf", "#5c5c5c", "#111111"],
    mono: true,
  },
  {
    key: "sunset",
    name: "烈焰红",
    accent: "#F0435C",
    deep: "#B71F35",
    soft: "rgba(240,67,92,0.13)",
    glow: "rgba(240,67,92,0.5)",
    hueA: 350,
    hueB: 22,
    art: ["#FFB3BE", "#F4566B", "#B71F35"],
  },
  {
    // 暖纸：暖米黄画布 + 焦糖棕强调。像旧书页 / 咖啡馆的暖调。
    // 整块画布 / 文字 / 玻璃阴影都在 index.css 的 [data-accent="warm"] 里覆盖。
    key: "warm",
    name: "暖纸",
    accent: "#A3672E",
    deep: "#7A4A1C",
    soft: "rgba(163,103,46,0.14)",
    glow: "rgba(163,103,46,0.5)",
    hueA: 32,
    hueB: 48,
    art: ["#F0DCC0", "#C9965A", "#7A4A1C"],
  },
  {
    key: "ocean",
    name: "深海蓝",
    accent: "#2F6BF3",
    deep: "#1B45B8",
    soft: "rgba(47,107,243,0.13)",
    glow: "rgba(47,107,243,0.5)",
    hueA: 222,
    hueB: 196,
    art: ["#A9C4FF", "#4C7BF0", "#1B45B8"],
  },
  {
    key: "gold",
    name: "尊贵金",
    accent: "#C08A2E",
    deep: "#8E5F12",
    soft: "rgba(192,138,46,0.14)",
    glow: "rgba(192,138,46,0.5)",
    hueA: 38,
    hueB: 54,
    art: ["#F2DCA9", "#D8A845", "#8E5F12"],
  },
  {
    // 暗黑（2026-12-16 新增）：深灰黑画布 + 冷紫强调。整套令牌覆盖在 index.css 的
    // [data-accent="night"] 里；和 mono 一样「只换颜色，不动结构」。
    key: "night",
    name: "暗黑",
    accent: "#8B7BFF",
    deep: "#6A58E8",
    soft: "rgba(139,123,255,0.16)",
    glow: "rgba(139,123,255,0.45)",
    hueA: 252,
    hueB: 222,
    art: ["#3A3F63", "#5B54B8", "#1C1E2E"],
    dark: true,
  },
];

export const ACCENT_MAP = Object.fromEntries(ACCENTS.map((a) => [a.key, a]));

export function applyAccent(key: string) {
  const theme = ACCENT_MAP[key] ?? ACCENTS[0];
  const root = document.documentElement;
  root.style.setProperty("--accent", theme.accent);
  root.style.setProperty("--accent-deep", theme.deep);
  root.style.setProperty("--accent-soft", theme.soft);
  root.style.setProperty("--accent-glow", theme.glow);
  root.style.setProperty("--hue-a", String(theme.hueA));
  root.style.setProperty("--hue-b", String(theme.hueB));
  // 极光色团饱和度：mono 主题归零（变纯灰），其他主题恢复默认 90。
  // 必须显式写回去 —— 从 mono 切到别的主题时，不能让 0 残留。
  root.style.setProperty("--blob-sat", theme.mono ? "0" : "90");
  root.dataset.accent = theme.key;
  return theme;
}

