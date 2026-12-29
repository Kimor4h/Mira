import type { ButtonHTMLAttributes, ReactNode } from "react";

type Variant = "primary" | "secondary" | "danger" | "ghost";
type Size = "sm" | "md";

interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: Variant;
  size?: Size;
  icon?: ReactNode;
}

const VARIANT_CLASSES: Record<Variant, string> = {
  primary:
    "bg-blue-600 text-white hover:bg-blue-700 active:bg-blue-800 shadow-xs dark:bg-blue-500 dark:hover:bg-blue-600",
  secondary:
    "bg-[var(--mira-surface-subtle)] text-[var(--mira-text)] border border-[var(--mira-border-strong)] hover:bg-slate-100 dark:hover:bg-white/10",
  danger:
    "bg-rose-600/10 text-rose-600 border border-rose-500/25 hover:bg-rose-600/15 dark:text-rose-400",
  ghost:
    "text-[var(--mira-text-secondary)] hover:bg-slate-200/60 dark:hover:bg-white/8",
};

const SIZE_CLASSES: Record<Size, string> = {
  sm: "h-8 px-3 text-xs rounded-xl gap-1.5",
  md: "h-9 px-4 text-[13px] rounded-xl gap-2",
};

export function Button({
  variant = "secondary",
  size = "md",
  icon,
  children,
  className = "",
  disabled,
  type = "button",
  ...rest
}: ButtonProps) {
  return (
    <button
      type={type}
      disabled={disabled}
      className={`mira-pressable inline-flex cursor-pointer items-center justify-center font-medium disabled:cursor-not-allowed disabled:opacity-50 ${VARIANT_CLASSES[variant]} ${SIZE_CLASSES[size]} ${className}`}
      {...rest}
    >
      {icon && <span className="inline-flex shrink-0 items-center">{icon}</span>}
      {children}
    </button>
  );
}
