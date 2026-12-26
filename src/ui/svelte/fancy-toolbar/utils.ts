import type { PluginId, ToolbarItem2 } from "@seelen-ui/lib/types";

const HOST_METRIC_IDS: readonly string[] = [
  "@default/memory-usage",
  "@default/cpu-usage",
  "@default/gpu-usage",
];

export function getHostMonitorAnchor(groups: Record<string, ToolbarItem2[]>): PluginId | undefined {
  const itemGroups = Object.values(groups);
  for (const id of HOST_METRIC_IDS) {
    const group = itemGroups.find((items) => items.some((item) => item === id));
    if (group) {
      return group.findLast((item): item is PluginId => typeof item === "string" && HOST_METRIC_IDS.includes(item));
    }
  }
  return undefined;
}

export function matchIds(tb: ToolbarItem2, id: string): boolean {
  if (typeof tb === "string") {
    return tb === id;
  }
  return tb.id === id;
}

export function styleToString(style: Record<string, any>): string | null {
  const entries = Object.entries(style);
  if (!entries.length) {
    return null;
  }
  return entries
    .filter(([, v]) => v !== null && v !== undefined)
    .map(([k, v]) => {
      const cssKey = k.replace(/([A-Z])/g, "-$1").toLowerCase();
      return `${cssKey}: ${v}`;
    })
    .join("; ");
}
