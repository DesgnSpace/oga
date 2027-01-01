// A task's run time, counting up each second while a run is active.

import { taskDuration } from "@/lib/format";
import { useSecondTick } from "@/lib/second-tick";

export function LiveDuration({ durationMs, runningSince, running }: {
  durationMs: number | undefined;
  runningSince: string | undefined;
  running: boolean;
}) {
  useSecondTick(running && runningSince !== undefined);
  return <>{taskDuration(durationMs, runningSince, running)}</>;
}
