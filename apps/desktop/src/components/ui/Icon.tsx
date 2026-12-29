import type { LucideIcon, LucideProps } from "lucide-react";

export const ICON_STROKE_WIDTH = 1.85;

interface AppIconProps extends Omit<LucideProps, "ref"> {
  icon: LucideIcon;
}

/**
 * Thin wrapper around lucide-react icons to enforce consistent optical stroke weight
 * across the entire Mira desktop interface.
 */
export function AppIcon({
  icon: Icon,
  strokeWidth = ICON_STROKE_WIDTH,
  ...rest
}: AppIconProps) {
  return <Icon strokeWidth={strokeWidth} {...rest} />;
}
