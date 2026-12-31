import { useState } from "react";

interface InkSwitchProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
  disabled?: boolean;
  label?: string;
  describedBy?: string;
}

/**
 * Elastic ink-drop toggle switch inspired by UI Moments ("Ink Switch").
 * Stretching thumb on press + smooth ink fill transition on toggle.
 */
export function InkSwitch({
  checked,
  onChange,
  disabled = false,
  label,
  describedBy,
}: InkSwitchProps) {
  const [pressed, setPressed] = useState(false);

  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      aria-describedby={describedBy}
      disabled={disabled}
      onPointerDown={() => !disabled && setPressed(true)}
      onPointerUp={() => setPressed(false)}
      onPointerLeave={() => setPressed(false)}
      onPointerCancel={() => setPressed(false)}
      onClick={() => !disabled && onChange(!checked)}
      className={`mira-spring-transition relative inline-flex h-6 w-11 shrink-0 cursor-pointer items-center overflow-hidden rounded-full border p-0.5 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-blue-500 disabled:cursor-not-allowed disabled:opacity-50 ${
        checked
          ? "border-blue-600/80 bg-blue-600 dark:border-blue-500 dark:bg-blue-500"
          : "border-[var(--mira-border-strong)] bg-slate-300/75 dark:bg-white/12"
      }`}
      style={{
        transition: "background-color 240ms var(--ease-out-expo), border-color 240ms ease",
      }}
    >
      {/* Ink flood layer */}
      <span
        aria-hidden
        className="mira-spring-transition pointer-events-none absolute inset-0 rounded-full bg-blue-600 dark:bg-blue-500"
        style={{
          transform: checked ? "scale(1)" : "scale(0.2)",
          opacity: checked ? 1 : 0,
          transformOrigin: checked ? "22% 50%" : "78% 50%",
          transition:
            "transform 320ms var(--ease-spring), opacity 220ms ease",
        }}
      />

      {/* Elastic thumb */}
      <span
        aria-hidden
        className="mira-spring-transition relative z-10 block h-4.5 rounded-full bg-white shadow-[0_1px_4px_rgba(15,23,42,0.28)]"
        style={{
          width: pressed ? 23 : 18,
          transform: checked
            ? `translateX(${pressed ? 15 : 20}px)`
            : "translateX(0px)",
          transition:
            "transform 320ms var(--ease-spring), width 160ms var(--ease-tactile)",
        }}
      />
    </button>
  );
}
