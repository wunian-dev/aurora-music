import { AnimatePresence, motion } from "framer-motion";
import { Check, ChevronDown } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { cn } from "@/lib/utils";
import { useEscLayer } from "@/lib/escStack";

export interface SelectOption<T extends string> {
  value: T;
  label: string;
  hint?: string;
  disabled?: boolean;
}

/**
 * shadcn/ui 风格 Select。
 *
 * 下拉通过 portal 挂到 body（fixed 定位）：不会被 Dialog 的 overflow 裁剪，
 * 空间不足时自动向上翻；Esc 只关下拉自身（消费事件阻止冒泡关外层 Dialog）。
 */
export function Select<T extends string>({
  value,
  options,
  onChange,
  placeholder = "请选择",
  className,
  disabled,
  width = 168,
}: {
  value: T | null;
  options: SelectOption<T>[];
  onChange(v: T): void;
  placeholder?: string;
  className?: string;
  disabled?: boolean;
  width?: number;
}) {
  const [open, setOpen] = useState(false);
  const [menuPos, setMenuPos] = useState<{ left: number; top?: number; bottom?: number; width: number; maxH: number } | null>(null);
  const [activeIdx, setActiveIdx] = useState(-1);
  const ref = useRef<HTMLDivElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const btnRef = useRef<HTMLButtonElement>(null);
  const current = options.find((o) => o.value === value);
  useEscLayer(open, () => { setOpen(false); btnRef.current?.focus(); });

  useLayoutEffect(() => {
    if (!open) return;
    const place = () => {
      const btn = btnRef.current;
      if (!btn) return;
      const r = btn.getBoundingClientRect();
      const vw = window.innerWidth;
      const vh = window.innerHeight;
      const w = Math.max(r.width, width);
      const left = Math.max(8, Math.min(r.left, vw - w - 8));
      const estH = Math.min(280, options.length * 36 + 12);
      const spaceBelow = vh - r.bottom - 8;
      const spaceAbove = r.top - 8;
      const flipUp = spaceBelow < Math.min(estH, 160) && spaceAbove > spaceBelow;
      const maxH = Math.max(96, flipUp ? spaceAbove - 4 : spaceBelow - 4);
      setMenuPos(
        flipUp
          ? { left, bottom: vh - r.top + 4, width: w, maxH }
          : { left, top: r.bottom + 4, width: w, maxH }
      );
    };
    place();
    window.addEventListener("resize", place);
    window.addEventListener("scroll", place, true);
    return () => {
      window.removeEventListener("resize", place);
      window.removeEventListener("scroll", place, true);
    };
  }, [open, options.length, width]);

  useEffect(() => {
    if (!open) return;
    const idx = options.findIndex((o) => o.value === value && !o.disabled);
    setActiveIdx(idx);
    const onDown = (e: MouseEvent) => {
      const t = e.target as Node;
      if (ref.current?.contains(t) || menuRef.current?.contains(t)) return;
      setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return;

      const enabled = options.map((o, i) => ({ o, i })).filter((x) => !x.o.disabled);
      if (enabled.length === 0) return;
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        e.stopImmediatePropagation();
        const pos = enabled.findIndex((x) => x.i === activeIdx);
        const nextPos =
          e.key === "ArrowDown"
            ? pos < 0 ? 0 : (pos + 1) % enabled.length
            : pos < 0 ? enabled.length - 1 : (pos - 1 + enabled.length) % enabled.length;
        const nextIdx = enabled[nextPos].i;
        setActiveIdx(nextIdx);
        menuRef.current?.querySelector<HTMLElement>(`[data-opt-idx="${nextIdx}"]`)?.scrollIntoView({ block: "nearest" });
      } else if (e.key === "Enter" && activeIdx >= 0) {
        const o = options[activeIdx];
        if (o && !o.disabled) {
          e.preventDefault();
          e.stopImmediatePropagation();
          onChange(o.value);
          setOpen(false);
          btnRef.current?.focus();
        }
      }
    };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [open, options, value, activeIdx, onChange]);

  return (
    <div ref={ref} className={cn("relative", className)} style={{ width }}>
      <button
        ref={btnRef}
        type="button"
        disabled={disabled}
        aria-haspopup="listbox"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
        onKeyDown={(e) => {
          if (open || disabled) return;
          if (e.key === "ArrowDown" || e.key === "ArrowUp") {
            e.preventDefault();
            setOpen(true);
          }
        }}
        className={cn(
          "flex h-8 w-full items-center justify-between gap-2 rounded-[10px] px-2.5",
          "bg-white/70 text-[11.5px] font-semibold text-ink ring-1 ring-white/80",
          "transition-colors hover:bg-white/90 outline-none",
          "focus-visible:ring-2 focus-visible:ring-[var(--accent-soft)]",
          "disabled:opacity-45 disabled:pointer-events-none"
        )}
      >
        <span className={cn("truncate", !current && "text-ink-3 font-medium")}>
          {current?.label ?? placeholder}
        </span>
        <ChevronDown
          size={13}
          strokeWidth={2.4}
          className={cn("shrink-0 text-ink-3 transition-transform", open && "rotate-180")}
        />
      </button>

      {typeof document !== "undefined" &&
        createPortal(
          <AnimatePresence>
            {open && menuPos && (
              <motion.div
                ref={menuRef}
                role="listbox"
                initial={{ opacity: 0, scale: 0.98 }}
                animate={{ opacity: 1, scale: 1 }}
                exit={{ opacity: 0, scale: 0.98 }}
                transition={{ duration: 0.14, ease: [0.22, 1, 0.36, 1] }}
                style={{
                  left: menuPos.left,
                  top: menuPos.top,
                  bottom: menuPos.bottom,
                  width: menuPos.width,
                  maxHeight: menuPos.maxH,
                }}
                className={cn(
                  "fixed z-[10000] overflow-y-auto rounded-[12px]",
                  "select-menu border border-white/70 bg-[rgba(255,255,255,0.97)] p-1 shadow-[0_24px_48px_-24px_rgba(30,32,80,0.55)]"
                )}
              >
                {options.map((o, idx) => {
                  const active = o.value === value;
                  return (
                    <button
                      key={o.value}
                      type="button"
                      data-opt-idx={idx}
                      disabled={o.disabled}
                      onMouseEnter={() => setActiveIdx(idx)}
                      onClick={() => {
                        onChange(o.value);
                        setOpen(false);
                        btnRef.current?.focus();
                      }}
                      className={cn(
                        "flex w-full items-center gap-2 rounded-[8px] px-2 py-[7px] text-left",
                        "text-[11.5px] transition-colors",
                        o.disabled
                          ? "cursor-not-allowed text-ink-3/60"
                          : active || activeIdx === idx
                            ? "bg-[var(--accent-soft)] font-semibold text-accent-deep"
                            : "font-medium text-ink-2 hover:bg-white/80 hover:text-ink"
                      )}
                    >
                      <span className="flex min-w-0 flex-1 items-baseline truncate">
                        {o.label}
                        {o.hint && (
                          <span className="ml-1 text-[10px] font-normal text-ink-3">{o.hint}</span>
                        )}
                      </span>
                      {active && <Check size={12} strokeWidth={2.8} className="shrink-0" />}
                    </button>
                  );
                })}
              </motion.div>
            )}
          </AnimatePresence>,
          document.body
        )}
    </div>
  );
}
