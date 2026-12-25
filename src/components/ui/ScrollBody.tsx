import { useEffect, useRef, useState, type ReactNode } from "react";
import { cn } from "@/lib/utils";

/**
 * 可滚动正文区 + 自绘常驻细滚动条。
 *
 * 为什么不靠浏览器自带滚动条：Chromium / WebView2 默认用 overlay 滚动条
 * （`offsetWidth - clientWidth === 0`），平时完全不现身，长表单看起来像被
 * 硬切断；而 `::-webkit-scrollbar` 在 overlay 模式下也会被忽略。所以自己量
 * `scrollHeight / clientHeight`，溢出时在右侧画一根 3px 的常驻滑块。
 *
 * `className` 作用在滚动容器上（内边距要放这里，滚到底部时底部留白才在）。
 */
export function ScrollBody({
  children,
  className,
}: {
  children: ReactNode;
  className?: string;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const [s, setS] = useState({ overflow: false, ratio: 1, top: 0 });

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const measure = () => {
      const range = el.scrollHeight - el.clientHeight;
      setS({
        overflow: range > 4,
        ratio: el.scrollHeight > 0 ? el.clientHeight / el.scrollHeight : 1,
        top: range > 0 ? el.scrollTop / range : 0,
      });
    };
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    const observed = new Set<Element>();
    const syncChildren = () => {
      for (const child of Array.from(el.querySelectorAll("*"))) {
        if (!observed.has(child)) {
          observed.add(child);
          ro.observe(child);
        }
      }
      measure();
    };
    syncChildren();
    // 不包额外 wrapper（保住调用方 space-y 等直接子选择器），改观察内部全部子元素尺寸变化
    const mo = new MutationObserver(syncChildren);
    mo.observe(el, { childList: true, subtree: true });
    el.addEventListener("scroll", measure, { passive: true });
    return () => {
      mo.disconnect();
      ro.disconnect();
      el.removeEventListener("scroll", measure);
    };
  }, []);

  const thumb = Math.max(12, s.ratio * 100);

  return (
    <div className="relative flex min-h-0 flex-1">
      <div ref={ref} className={cn("dialog-scroll min-h-0 flex-1 overflow-y-auto", className)}>
        {children}
      </div>
      {s.overflow && (
        <div className="pointer-events-none absolute bottom-2 right-1 top-2 w-[3px] rounded-full bg-[rgba(120,126,180,0.12)]">
          <div
            className="w-full rounded-full bg-[rgba(120,126,180,0.5)]"
            style={{
              height: `${thumb}%`,
              transform: `translateY(${(s.top * (100 - thumb)) / thumb * 100}%)`,
            }}
          />
        </div>
      )}
    </div>
  );
}
