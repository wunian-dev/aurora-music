import { motion } from "framer-motion";
import { cn } from "@/lib/utils";

/** shadcn/ui 风格 Switch —— 受控、可用键盘操作、带禁用态 */
export function Switch({
  checked,
  onCheckedChange,
  disabled,
  className,
  label,
}: {
  checked: boolean;
  onCheckedChange(v: boolean): void;
  disabled?: boolean;
  className?: string;
  label?: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={() => onCheckedChange(!checked)}
      className={cn(
        "relative inline-flex h-[22px] w-[38px] shrink-0 items-center rounded-full",
        "transition-colors duration-200 ease-soft outline-none",
        "focus-visible:ring-2 focus-visible:ring-[var(--accent-soft)]",
        "disabled:opacity-45 disabled:pointer-events-none",
        checked
          ? "bg-[linear-gradient(180deg,var(--accent),var(--accent-deep))]"
          : "bg-[rgba(120,126,180,0.28)]",
        className
      )}
    >
      <motion.span
        layout
        transition={{ type: "spring", stiffness: 520, damping: 34 }}
        className={cn(
          "absolute h-[17px] w-[17px] rounded-full bg-white shadow-[0_2px_6px_-1px_rgba(30,32,80,0.45)]",
          checked ? "left-[18px]" : "left-[3px]"
        )}
      />
    </button>
  );
}
