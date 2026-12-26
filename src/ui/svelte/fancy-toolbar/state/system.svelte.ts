import { type AllSeelenCommandReturns, invoke, SeelenCommand } from "@seelen-ui/lib";
import { FancyToolbarSide } from "@seelen-ui/lib/types";
import { currentMonitorId, monitors, mousePos, virtualDesktop } from "./getters.svelte.ts";

export { virtualDesktop };

const CASE_FAN_REFRESH_MS = 3_000;
type CaseFanStatus = AllSeelenCommandReturns[SeelenCommand.GetCaseFanStatus];
let caseFanStatus = $state.raw<CaseFanStatus | null>(null);

const _currentMonitor = $derived.by(() => {
  const monitor = monitors.value.find((m) => m.id === currentMonitorId);
  if (!monitor) {
    throw new Error("Current monitor not found");
  }
  return monitor;
});

const THRESHOLD = 2;
function inRange(value: number, origin: number) {
  return value >= origin - THRESHOLD && value <= origin + THRESHOLD;
}

const _mouseAtEdge = $derived.by((): FancyToolbarSide | null => {
  const box = _currentMonitor.rect;
  const x = mousePos.value[0];
  const y = mousePos.value[1];

  const isOutHorizontally = x < box.left || x > box.right;
  if (!isOutHorizontally) {
    if (inRange(y, box.top)) return FancyToolbarSide.Top;
    if (inRange(y, box.bottom - 1)) return FancyToolbarSide.Bottom;
  }

  return null;
});

class SystemState {
  get currentMonitor() {
    return _currentMonitor;
  }

  get mouseAtEdge(): FancyToolbarSide | null {
    return _mouseAtEdge;
  }

  get caseFanStatus() {
    return caseFanStatus;
  }

  monitorCaseFan(): () => void {
    let active = true;
    let timer: number | undefined;

    async function refresh() {
      let status: CaseFanStatus | null = null;
      try {
        status = await invoke(SeelenCommand.GetCaseFanStatus);
      } catch {
        // CPU usage remains available when the desktop service is unavailable.
      }
      if (active) {
        caseFanStatus = status;
        timer = window.setTimeout(refresh, CASE_FAN_REFRESH_MS);
      }
    }

    void refresh();
    return () => {
      active = false;
      window.clearTimeout(timer);
      caseFanStatus = null;
    };
  }
}

export const systemState = new SystemState();
