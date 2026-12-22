import { useEffect } from "react";
import { setNotchSize, type HoverRect, type NotchSpace } from "../lib/api";

/**
 * Resizes the window to the given TARGET size.
 *
 * We used to measure the panel's real height with a ResizeObserver. Once the
 * panel's height itself started animating, that broke: every frame produced
 * a new measurement, every measurement meant an IPC call + `setFrame`, and
 * since the window trailed a frame or two behind the CSS, the panel's bottom
 * edge clipped throughout the growth.
 *
 * Now the caller computes the target size and it stays FIXED for the whole
 * animation: the window jumps to its final size once, and the visible growth
 * happens entirely in CSS. The window's excess is transparent, so it's invisible.
 */
export function useNotchAutosize(
  width: number,
  height: number,
  hover: HoverRect,
  /**
   * Windows only: the part of the window that is painted and clickable, and
   * where to put the answer (the room the panel is laid out in).
   */
  windows?: {
    region: HoverRect;
    spring: boolean;
    expanded: boolean;
    onSpace: (space: NotchSpace) => void;
  },
) {
  const region = windows?.region;
  const onSpace = windows?.onSpace;
  const spring = windows?.spring;
  const expanded = windows?.expanded;
  const regionLeft = region ? Math.round(region.left) : 0;
  const regionWidth = region ? Math.round(region.width) : 0;
  const regionHeight = region ? Math.round(region.height) : 0;
  const { left, width: hoverWidth, height: hoverHeight } = hover;
  useEffect(() => {
    if (width <= 0 || height <= 0) return;
    void setNotchSize(
      Math.round(width),
      Math.round(height),
      {
        left: Math.round(left),
        width: Math.round(hoverWidth),
        height: Math.round(hoverHeight),
      },
      region && {
        left: Math.round(region.left),
        width: Math.round(region.width),
        height: Math.round(region.height),
      },
      spring,
      expanded,
    )
      .then((space) => onSpace?.(space))
      .catch(() => {
        // The window may be closing; this gets retried on the next measurement.
      });
    // `hover` is rebuilt on every render, so we depend on its FIELDS -- an
    // object identity dep would fire an IPC call per render. `onSpace` is a
    // state setter and stable.
  }, [
    width,
    height,
    left,
    hoverWidth,
    hoverHeight,
    regionLeft,
    regionWidth,
    regionHeight,
    spring,
    expanded,
  ]);
}
