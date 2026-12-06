import { CodeIcon, ICON_SIZE } from "@/ui/icons";

export function CodeGlyph({ size = ICON_SIZE.medium, className = "line-glyph" }: { size?: number; className?: string }) {
  return <CodeIcon size={size} className={className} />;
}
