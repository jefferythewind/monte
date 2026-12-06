// Motion helpers shared by components: whether to animate at all, and the
// sliding indicator behind tabs and segmented controls.

import { useLayoutEffect, useRef, type RefObject } from "react";

export function reducedMotion(): boolean {
  return typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches;
}

/**
 * Keeps one indicator element under the selected item of a group. The
 * indicator moves with a single transform, so a change made while it is still
 * moving retargets from where it is. It appears without moving on the first
 * render and after a keyboard change, because a keyboard user is already
 * looking at the new item.
 */
export function useIndicator<T extends HTMLElement>(selector: string, key: unknown): RefObject<T | null> {
  const ref = useRef<T | null>(null);
  const keyboard = useRef(false);
  const placed = useRef(false);

  useLayoutEffect(() => {
    const root = ref.current;
    if (!root) return;
    const onKey = () => { keyboard.current = true; };
    const onPointer = () => { keyboard.current = false; };
    root.addEventListener("keydown", onKey);
    root.addEventListener("pointerdown", onPointer);
    return () => {
      root.removeEventListener("keydown", onKey);
      root.removeEventListener("pointerdown", onPointer);
    };
  }, []);

  useLayoutEffect(() => {
    const root = ref.current;
    if (!root) return;
    const place = (animate: boolean) => {
      const active = root.querySelector<HTMLElement>(selector);
      if (!active) {
        root.style.setProperty("--indicator-opacity", "0");
        return;
      }
      root.dataset.indicatorStill = animate ? "false" : "true";
      root.style.setProperty("--indicator-x", `${active.offsetLeft}px`);
      root.style.setProperty("--indicator-w", `${active.offsetWidth}px`);
      root.style.setProperty("--indicator-opacity", "1");
    };
    place(placed.current && !keyboard.current && !reducedMotion());
    placed.current = true;
    // Fonts loading or the container resizing move the items under it.
    if (typeof ResizeObserver !== "function") return;
    let first = true;
    const observer = new ResizeObserver(() => {
      // The first call only reports the size it already has.
      if (first) { first = false; return; }
      place(false);
    });
    observer.observe(root);
    return () => observer.disconnect();
  }, [selector, key]);

  return ref;
}
