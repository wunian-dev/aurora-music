import { useEffect, useRef } from "react";

/**
 * 全局 Esc 层级栈（LIFO）：按浮层**实际打开顺序**入栈，按一次 Esc 只关闭最上层。
 *
 * 为什么不能靠各自 window.addEventListener("keydown") + stopImmediatePropagation：
 * 外层 Dialog 通常比内层 Select 更早打开、更早注册监听，window 按注册顺序触发
 * 会让 Dialog 先消费 Esc（后开的下拉还没收到事件就被连带关掉）。
 * 统一栈 + 捕获阶段单一监听：后开的 Select / 历史菜单 / 二级菜单永远排在栈顶。
 */
interface EscLayer {
  id: symbol;
  close: () => void;
}

const stack: EscLayer[] = [];
let installed = false;

function onKey(e: KeyboardEvent) {
  if (e.key !== "Escape" || stack.length === 0) return;
  // 已经被更内层组件消费的 Esc 不重复处理
  if (e.defaultPrevented) return;
  const top = stack[stack.length - 1];
  e.preventDefault();
  e.stopPropagation();
  e.stopImmediatePropagation();
  top.close();
}

function ensureInstalled() {
  if (installed || typeof window === "undefined") return;
  installed = true;
  window.addEventListener("keydown", onKey, { capture: true });
}

/**
 * 命令式压栈（非 React 组件管理的临时浮层用，例如开场预览幕布）。
 * 返回释放函数；重复调用释放安全（幂等）。
 */
export function pushEscLayer(onClose: () => void): () => void {
  ensureInstalled();
  const closeRef = { current: onClose };
  const layer: EscLayer = { id: Symbol("esc-layer"), close: () => closeRef.current() };
  stack.push(layer);
  let released = false;
  return () => {
    if (released) return;
    released = true;
    const i = stack.indexOf(layer);
    if (i >= 0) stack.splice(i, 1);
  };
}

/** 组件 hook：open 变 true 时把本层压栈（排到当前已开浮层之上），关闭时出栈 */
export function useEscLayer(open: boolean, onClose: () => void) {
  const closeRef = useRef(onClose);
  closeRef.current = onClose;
  useEffect(() => {
    if (!open) return;
    return pushEscLayer(() => closeRef.current());
  }, [open]);
}
