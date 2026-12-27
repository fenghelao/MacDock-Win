/** Smooth falloff from the pointer to the edge of the magnification radius. */
export function getDockIconGrowth(distance: number, radius: number, maxGrowth: number): number {
  if (radius <= 0) return 0;
  const progress = Math.min(1, Math.abs(distance) / radius);
  return maxGrowth * (1 + Math.cos(Math.PI * progress)) / 2;
}

/** Frame-rate-independent exponential smoothing toward the target growth value. */
export function stepMagnificationValue(
  current: number,
  target: number,
  dtMs: number,
  smoothing = 0.38,
  epsilon = 0.002,
): number {
  const dt = Math.min(64, Math.max(1, dtMs));
  const alpha = 1 - Math.pow(1 - smoothing, dt / 16.6667);
  const next = current + (target - current) * alpha;
  if (target === 0 && next <= epsilon) return 0;
  if (Math.abs(next - target) <= epsilon) return target;
  return next;
}
