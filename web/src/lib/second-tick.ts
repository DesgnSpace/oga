// Re-renders a running clock once a second, and rests while the window is hidden.

import { useEffect, useState } from "react";
import { useWindowVisible } from "@/lib/window-visibility";

export function useSecondTick(ticking: boolean): void {
  const visible = useWindowVisible();
  const [, setTick] = useState(0);
  useEffect(() => {
    if (!ticking || !visible) return;
    const timer = setInterval(() => setTick((tick) => tick + 1), 1_000);
    return () => clearInterval(timer);
  }, [ticking, visible]);
}
