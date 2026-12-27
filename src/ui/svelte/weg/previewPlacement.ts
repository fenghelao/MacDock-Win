import { type Rect, SeelenWegSide } from "@seelen-ui/lib/types";

export interface PreviewPlacementInput {
  origin: { x: number; y: number };
  dpr: number;
  dockSide: SeelenWegSide;
  itemRect: Rect;
  iconRect?: Rect | null;
  taskbarRect?: Rect | null;
  gapCssPx?: number;
}

export interface PreviewPlacement {
  desiredPosition: { x: number; y: number };
  anchorRect: Rect;
}

/**
 * Computes physical-pixel anchor and popup placement that clears both the Dock
 * container edge and any magnified icon rising into the Dock headroom.
 * Works with negative coordinates on secondary monitors and fractional DPI.
 */
export function computePreviewPlacement({
  origin,
  dpr,
  dockSide,
  itemRect,
  iconRect,
  taskbarRect,
  gapCssPx = 4,
}: PreviewPlacementInput): PreviewPlacement {
  const toPhysical = (n: number) => Math.round(n * dpr);

  const unionLeft = Math.min(itemRect.left, iconRect?.left ?? Infinity);
  const unionTop = Math.min(itemRect.top, iconRect?.top ?? Infinity);
  const unionRight = Math.max(itemRect.right, iconRect?.right ?? -Infinity);
  const unionBottom = Math.max(itemRect.bottom, iconRect?.bottom ?? -Infinity);

  const anchorRect: Rect = {
    left: origin.x + toPhysical(unionLeft),
    top: origin.y + toPhysical(unionTop),
    right: origin.x + toPhysical(unionRight),
    bottom: origin.y + toPhysical(unionBottom),
  };

  const centerX = origin.x + toPhysical((itemRect.left + itemRect.right) / 2);
  const centerY = origin.y + toPhysical((itemRect.top + itemRect.bottom) / 2);

  switch (dockSide) {
    case SeelenWegSide.Bottom: {
      const topEdge = Math.min(unionTop, taskbarRect?.top ?? Infinity);
      anchorRect.top = origin.y + toPhysical(topEdge);
      return {
        desiredPosition: { x: centerX, y: origin.y + toPhysical(topEdge - gapCssPx) },
        anchorRect,
      };
    }
    case SeelenWegSide.Top: {
      const bottomEdge = Math.max(unionBottom, taskbarRect?.bottom ?? -Infinity);
      anchorRect.bottom = origin.y + toPhysical(bottomEdge);
      return {
        desiredPosition: { x: centerX, y: origin.y + toPhysical(bottomEdge + gapCssPx) },
        anchorRect,
      };
    }
    case SeelenWegSide.Left: {
      const rightEdge = Math.max(unionRight, taskbarRect?.right ?? -Infinity);
      anchorRect.right = origin.x + toPhysical(rightEdge);
      return {
        desiredPosition: { x: origin.x + toPhysical(rightEdge + gapCssPx), y: centerY },
        anchorRect,
      };
    }
    case SeelenWegSide.Right: {
      const leftEdge = Math.min(unionLeft, taskbarRect?.left ?? Infinity);
      anchorRect.left = origin.x + toPhysical(leftEdge);
      return {
        desiredPosition: { x: origin.x + toPhysical(leftEdge - gapCssPx), y: centerY },
        anchorRect,
      };
    }
  }
}
