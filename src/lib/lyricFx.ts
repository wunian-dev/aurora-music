/**
 * 「逐字入场」与「长音涟漪」的互斥状态管理（纯函数，无 React / store 依赖）。
 *
 * 为什么互斥：
 * - 逐字入场给字加 `.lyric-char-in`（animation ... both，forwards 永久保持
 *   `transform: translateY(0)` 与 `opacity: 1`）。CSS 动画（含保持态）在层叠规则里
 *   覆盖 JS 写的 `el.style.transform` / `el.style.opacity`；
 * - 长音涟漪恰恰是每帧通过这两个内联属性抬字，一开逐字入场涟漪就被 100% 吃掉。
 */

export const LYRIC_FX_ENTRANCE_KEY = "lyricFxEntrance";
export const LYRIC_FX_HELD_KEY = "lyricFxHeld";

export interface MotionFxState {
  entrance: boolean;
  held: boolean;
}

/**
 * 解析实际生效的互斥状态（组件展示和渲染都必须用它，不直接用原始存储值）：
 * - 缺省值两者均为 true 以兼容旧默认；若解析后同时为 true，固定让「长音涟漪」优先，
 *   保证升级后老用户默认能看到涟漪、且运行时绝不会两者同时开启。
 */
export function resolveMotionFx(entranceRaw: unknown, heldRaw: unknown): MotionFxState {
  const entrance = entranceRaw === undefined ? true : Boolean(entranceRaw);
  const held = heldRaw === undefined ? true : Boolean(heldRaw);
  if (entrance && held) return { entrance: false, held: true };
  return { entrance, held };
}

/**
 * 开关切换时计算两个设置键的目标值：
 * - 打开一个 → 另一个强制写 false（互斥写入，日后重读不会再双双为 true）；
 * - 关闭一个 → 只关它自己，另一个保持当前生效值不变（允许两个都关）。
 */
export function toggleMotionFx(
  kind: keyof MotionFxState,
  next: boolean,
  current: MotionFxState
): { lyricFxEntrance: boolean; lyricFxHeld: boolean } {
  if (!next) {
    return {
      lyricFxEntrance: kind === "entrance" ? false : current.entrance,
      lyricFxHeld: kind === "held" ? false : current.held,
    };
  }
  return {
    lyricFxEntrance: kind === "entrance",
    lyricFxHeld: kind === "held",
  };
}
