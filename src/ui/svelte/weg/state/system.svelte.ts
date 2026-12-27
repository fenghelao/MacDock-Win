import { type PhysicalMonitor, SeelenWegSide } from "@seelen-ui/lib/types";
import { currentMonitorId, monitors, mousePos } from "./getters.svelte.ts";

let lastMonitor: PhysicalMonitor | undefined;

const _currentMonitor = $derived.by((): PhysicalMonitor => {
  const found = monitors.value.find((m) => m.id === currentMonitorId);
  if (found) {
    lastMonitor = found;
    return found;
  }
  if (lastMonitor) return lastMonitor;
  if (monitors.value[0]) return monitors.value[0];
  return {
    id: currentMonitorId,
    name: "",
    rect: { left: 0, top: 0, right: 1920, bottom: 1080 },
    scaleFactor: 1,
    isPrimary: true,
  } as PhysicalMonitor;
});

const THRESHOLD = 2;
function inRange(value: number, origin: number) {
  return value >= origin - THRESHOLD && value <= origin + THRESHOLD;
}

const _mouseAtEdge = $derived.by((): SeelenWegSide | null => {
  const box = _currentMonitor.rect;
  const x = mousePos.value.x;
  const y = mousePos.value.y;

  const isOutHorizontally = x < box.left || x > box.right;
  if (!isOutHorizontally) {
    if (inRange(y, box.top)) return SeelenWegSide.Top;
    if (inRange(y, box.bottom - 1)) return SeelenWegSide.Bottom;
  }

  const isOutVertically = y < box.top || y > box.bottom;
  if (!isOutVertically) {
    if (inRange(x, box.left)) return SeelenWegSide.Left;
    if (inRange(x, box.right - 1)) return SeelenWegSide.Right;
  }

  return null;
});

class SystemState {
  get currentMonitor() {
    return _currentMonitor;
  }

  get mouseAtEdge(): SeelenWegSide | null {
    return _mouseAtEdge;
  }
}

export const systemState = new SystemState();
