/** Smooth falloff from the pointer to the edge of the magnification radius. */
export function getDockIconGrowth(distance: number, radius: number, maxGrowth: number): number {
  if (radius <= 0) return 0;
  const progress = Math.min(1, Math.abs(distance) / radius);
  return maxGrowth * (1 + Math.cos(Math.PI * progress)) / 2;
}
