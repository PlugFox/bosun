const DRAG_DISTANCE = 6;
const SCROLL_EDGE = 64;

export function startsPointerDrag(event: PointerEvent) {
  return event.isPrimary && event.button === 0;
}

export function passedDragThreshold(start: { x: number; y: number }, event: PointerEvent) {
  return Math.hypot(event.clientX - start.x, event.clientY - start.y) >= DRAG_DISTANCE;
}

export function verticalDropSide(row: Element, y: number) {
  const bounds = row.getBoundingClientRect();
  return y < bounds.top + bounds.height / 2 ? "before" : "after";
}

export function verticalDragStep(key: string) {
  return key === "ArrowUp" ? -1 : key === "ArrowDown" ? 1 : 0;
}

export function isDragPickupKey(event: KeyboardEvent) {
  return event.key === " " && !event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey;
}

export function scrollDragViewport(x: number, y: number, top = 0) {
  const height = window.innerHeight;
  if (x < 0 || x > window.innerWidth || y < 0 || y > height) return false;
  const edge = Math.min(SCROLL_EDGE, (height - top) / 4);
  if (edge <= 0) return false;
  const distance = Math.max(0, y - height + edge) - Math.min(edge, Math.max(0, top + edge - y));
  if (!distance) return false;
  window.scrollBy(0, Math.sign(distance) * Math.ceil(Math.abs(distance) / 4));
  return true;
}
