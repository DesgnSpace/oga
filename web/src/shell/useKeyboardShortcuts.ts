import { useEffect } from "react";
import { hasDesktopBridge } from "@/bridge";

interface KeyboardShortcutHandlers {
  onFindTask: () => void;
  onBack: () => void;
  onForward: () => void;
  onSettings: () => void;
  onUsage: () => void;
  onRefresh: () => void;
  onToggleSidebar: () => void;
}

export function isTextField(target: EventTarget | null): boolean {
  return target instanceof HTMLInputElement
    || target instanceof HTMLTextAreaElement
    || target instanceof HTMLSelectElement
    || (target instanceof HTMLElement && target.isContentEditable);
}

export function useKeyboardShortcuts({ onFindTask, onBack, onForward, onSettings, onUsage, onRefresh, onToggleSidebar }: KeyboardShortcutHandlers): void {
  useEffect(() => {
    if (hasDesktopBridge()) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (!(event.metaKey || event.ctrlKey) || event.altKey) return;

      const key = event.key.toLowerCase();
      const allowedInTextField = key === "," || key === "k" || key === "b";
      if (isTextField(event.target) && !allowedInTextField) return;

      let action: (() => void) | undefined;
      switch (key) {
        case "k":
          // Holding the keys must not open and close the dialog over and over.
          action = event.repeat ? () => {} : onFindTask;
          break;
        case "b":
          action = onToggleSidebar;
          break;
        case "[":
          action = onBack;
          break;
        case "]":
          action = onForward;
          break;
        case ",":
          action = onSettings;
          break;
        case "u":
          if (event.shiftKey) action = onUsage;
          break;
        case "r":
          if (hasDesktopBridge()) action = onRefresh;
          break;
      }
      if (!action) return;
      event.preventDefault();
      action();
    };

    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [onFindTask, onBack, onForward, onRefresh, onSettings, onUsage, onToggleSidebar]);
}
