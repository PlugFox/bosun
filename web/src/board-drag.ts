import { batch, createEffect, createSignal, onCleanup, onMount, untrack } from "solid-js";
import { isDragPickupKey, passedDragThreshold, scrollDragViewport, startsPointerDrag, verticalDragStep, verticalDropSide } from "./drag";
import type { BoardRpc, CardPageRow, CardPlaceSource, CardRankColumn, CardReadyPreview } from "./wire";

const TEST_MUTANT = import.meta.env.MODE === "test" ? import.meta.env.VITE_BOSUN_WEB_MUTANT : undefined;
const PLANNING = ["Backlog", "Ready"] as const;

function planningColumn(column: string): column is CardRankColumn {
  return column === "Backlog" || column === "Ready";
}

export function placementSource(column: string): column is CardPlaceSource {
  return planningColumn(column) || column === "Needs you";
}

type Source = CardPageRow & { column: CardPlaceSource };
type Placement = { column: CardRankColumn } & (
  { type: "top" } | { type: "before" | "after"; anchor: CardPageRow }
);
type Request = Omit<BoardRpc["card.place"]["params"], "identity">;
type PreviewRequest = Omit<BoardRpc["card.ready_preview"]["params"], "identity">;
interface Operation {
  source: Source;
  trigger: HTMLButtonElement;
  controller: AbortController;
  guard: Promise<string | undefined>;
  keyboard: boolean;
}

interface BoardDragOptions {
  scope: () => object | undefined;
  enabled: () => boolean;
  compact: () => boolean;
  setStatus: (column?: string) => void;
  label: (column: string) => string;
  row: (card: number) => CardPageRow | undefined;
  rows: (column: CardRankColumn) => CardPageRow[];
  hasMore: (column: CardRankColumn) => boolean;
  loadMore: (column: CardRankColumn) => boolean;
  observe: (row: CardPageRow, signal: AbortSignal) => Promise<string>;
  preview: (request: PreviewRequest, signal: AbortSignal) => Promise<CardReadyPreview>;
  readFailed: (failure: unknown, source: Source, trigger: HTMLButtonElement) => void;
  save: (request: Request, signal: AbortSignal, trigger: HTMLButtonElement, prepare: () => boolean) => Promise<boolean>;
  recover: (card: number, column: string, trigger: HTMLButtonElement) => void;
  focus: (card: number, column: string, trigger: HTMLButtonElement) => void;
}

export function samePlacementRow(expected: CardPageRow, current?: CardPageRow) {
  return current?.card === expected.card && current.column === expected.column
    && current.rank === expected.rank && (current.repo ?? "") === (expected.repo ?? "");
}

function allowed(source: Source, column: string): column is CardRankColumn {
  return planningColumn(column) && (column !== "Ready" || source.column === "Ready" || !!source.repo);
}

function sameTarget(first?: Placement, second?: Placement) {
  if (first?.column !== second?.column || first?.type !== second?.type) return false;
  return first && "anchor" in first && second && "anchor" in second ? samePlacementRow(first.anchor, second.anchor) : true;
}

export function createBoardDrag(options: BoardDragOptions) {
  const [active, setActive] = createSignal<Operation>();
  const [target, setTarget] = createSignal<Placement>();
  const [hovered, setHovered] = createSignal<string>();
  const [confirmation, setConfirmation] = createSignal<Placement>();
  const [preview, setPreview] = createSignal<{ details: CardReadyPreview; request: Request }>();
  const [pending, setPending] = createSignal<Placement>();
  const [announcement, announce] = createSignal("");
  let operation: Operation | undefined;
  let candidate: { id: number; x: number; y: number; trigger: HTMLButtonElement; source: Source } | undefined;
  let point: { x: number; y: number } | undefined;
  let scrollFrame: number | undefined;
  let suppressClick = false;
  let surface: HTMLElement;
  let controls: HTMLElement | undefined;

  function canPickUp(row?: CardPageRow) {
    return !!row && placementSource(row.column) && !!options.scope() && options.enabled();
  }

  function permits(column: string) {
    const drag = active();
    return !!drag && allowed(drag.source, column);
  }

  function stopGesture() {
    const id = candidate?.id;
    candidate = undefined;
    point = undefined;
    if (scrollFrame !== undefined) window.cancelAnimationFrame(scrollFrame);
    scrollFrame = undefined;
    if (id !== undefined && surface?.hasPointerCapture?.(id)) surface.releasePointerCapture(id);
    batch(() => {
      setActive(undefined);
      setTarget(undefined);
      setHovered(undefined);
    });
  }

  function finish(message: string, restore: boolean) {
    const drag = operation;
    operation = undefined;
    drag?.controller.abort();
    batch(() => {
      stopGesture();
      setConfirmation(undefined);
      setPreview(undefined);
      setPending(undefined);
      options.setStatus();
      announce(message);
    });
    if (restore && drag) options.focus(drag.source.card, drag.source.column, drag.trigger);
  }

  createEffect(() => {
    options.scope();
    untrack(() => finish(operation ? "Move canceled." : "", false));
  });
  onCleanup(() => finish("", false));

  function failed(drag: Operation, failure: unknown) {
    if (drag.controller.signal.aborted) return;
    finish("", false);
    options.readFailed(failure, drag.source, drag.trigger);
  }

  function current(drag: Operation, placement?: Placement) {
    return samePlacementRow(drag.source, options.row(drag.source.card))
      // Mutant (`mutant_next_web_drag_places_against_stale_anchor`): keep an invalid preview through dispatch.
      && (TEST_MUTANT === "mutant_next_web_drag_places_against_stale_anchor" || !placement || !("anchor" in placement)
        || samePlacementRow(placement.anchor, options.row(placement.anchor.card)));
  }

  function changed(drag: Operation) {
    failed(drag, new Error("The card or anchor changed."));
  }

  createEffect(() => {
    const placement = pending() ?? target();
    if ((active() || placement) && operation && !current(operation, placement)) {
      untrack(() => { if (operation) changed(operation); });
    }
  });

  function pickUp(source: Source, trigger: HTMLButtonElement, keyboard: boolean) {
    const controller = new AbortController();
    const guard = options.observe(source, controller.signal).catch((failure) => {
      failed(drag, failure);
      return undefined;
    });
    const drag: Operation = { source, trigger, controller, keyboard, guard };
    operation = drag;
    batch(() => {
      setActive(drag);
      announce(`Picked up #${source.card} from ${options.label(source.column)}.`);
    });
    (keyboard ? controls : trigger)?.focus({ preventScroll: true });
  }

  function peers(column: CardRankColumn, source: Source) {
    return options.rows(column).filter((row) => row.card !== source.card);
  }

  function edge(column: CardRankColumn, row: CardPageRow | undefined, type: "before" | "after"): Placement {
    return row ? { column, type, anchor: row } : { column, type: "top" };
  }

  function describe(placement: Placement) {
    return "anchor" in placement
      ? `${options.label(placement.column)}, ${placement.type} #${placement.anchor.card} ${placement.anchor.title}.`
      : `${options.label(placement.column)}, at the top.`;
  }

  function showTarget(placement?: Placement, message = "Choose an insertion slot.") {
    const drag = active();
    if (!drag) return;
    if (!sameTarget(target(), placement)) setTarget(placement);
    if (!placement) announce(message);
    else {
      const partialTail = placement.type === "after" && options.hasMore(placement.column)
        && peers(placement.column, drag.source).at(-1)?.card === placement.anchor.card;
      announce(describe(placement) + (partialTail ? drag.keyboard
        ? " More cards are available. Press Down to load more." : " More cards are available." : ""));
    }
  }

  function hitTest(x: number, y: number): { column?: string; placement?: Placement; tab?: boolean; more?: boolean } {
    const source = active()?.source;
    if (!source) return {};
    const hit = document.elementFromPoint?.(x, y);
    const tab = hit?.closest<HTMLElement>("[data-drag-tab]");
    const section = hit?.closest<HTMLElement>("[data-drop-column]");
    const area = tab ?? section;
    const column = area && surface.contains(area) && !area.closest("[hidden]")
      ? tab?.dataset.dragTab ?? section?.dataset.dropColumn : undefined;
    if (!column || !allowed(source, column)) return { column };
    const rows = peers(column, source);
    if (tab) return { column, tab: true, placement: rows.length || column !== source.column
      ? edge(column, rows.at(-1), "after") : undefined };
    if (options.hasMore(column) && hit?.closest(".page-actions")) return { column, more: true };
    if (!rows.length && column === source.column) return { column };
    const item = hit?.closest<HTMLElement>("[data-drop-card]");
    if (item) {
      const row = rows.find(({ card }) => card === Number(item.dataset.dropCard));
      return { column, placement: row && edge(column, row, verticalDropSide(item, y)) };
    }
    // Gaps and column padding use the nearest loaded insertion edge.
    const next = Array.from(section!.querySelectorAll<HTMLElement>("[data-drop-card]")).find((element) =>
      Number(element.dataset.dropCard) !== source.card && y < element.getBoundingClientRect().top);
    return { column, placement: next
      ? edge(column, rows.find(({ card }) => card === Number(next.dataset.dropCard)), "before")
      : edge(column, rows.at(-1), "after") };
  }

  function previewAt(x: number, y: number) {
    const { column, placement, tab, more } = hitTest(x, y);
    setHovered(column);
    if (tab) options.setStatus(column);
    if (more && column && planningColumn(column)) options.loadMore(column);
    showTarget(placement, column
      ? more ? `More ${options.label(column)} cards below. Choose a card to place beside.`
        : `No placement in ${options.label(column)} at this location.`
      : undefined);
  }

  function dockBottom() {
    const bounds = controls?.getBoundingClientRect();
    return bounds && bounds.top <= 1 ? Math.max(0, bounds.bottom) : 0;
  }

  function scroll() {
    if (!point) return;
    const { x, y } = point;
    if (!targetTabAt(x, y) && scrollDragViewport(x, y, dockBottom())) previewAt(x, y);
    if (point) scrollFrame = window.requestAnimationFrame(scroll);
  }

  function targetTabAt(x: number, y: number) {
    return options.compact() && document.elementFromPoint?.(x, y)?.closest("[data-drag-tab]");
  }

  function pointerDown(event: PointerEvent & { currentTarget: HTMLButtonElement }, row?: CardPageRow) {
    if (!row || !placementSource(row.column) || !canPickUp(row) || operation || candidate
      || !startsPointerDrag(event)) return;
    // The grip owns touch gestures. The rest of the card can still start a vertical scroll.
    if (event.pointerType === "touch" && !(event.target as Element).closest(".drag-grip")) return;
    candidate = { id: event.pointerId, x: event.clientX, y: event.clientY, trigger: event.currentTarget,
      source: { ...row, column: row.column } };
  }

  function pointerMove(event: PointerEvent) {
    const start = candidate;
    if (!start || start.id !== event.pointerId) return;
    if (!active()) {
      if (!passedDragThreshold(start, event)) return;
      if (!canPickUp(start.source) || !samePlacementRow(start.source, options.row(start.source.card))) {
        stopGesture();
        return;
      }
      surface.setPointerCapture?.(start.id);
      pickUp(start.source, start.trigger, false);
      suppressClick = true;
      scrollFrame = window.requestAnimationFrame(scroll);
    }
    event.preventDefault();
    point = { x: event.clientX, y: event.clientY };
    previewAt(point.x, point.y);
  }

  function pointerUp(event: PointerEvent) {
    if (candidate?.id !== event.pointerId) return;
    if (active()) {
      event.preventDefault();
      // Commit only the slot already previewed under this pointer.
      if (sameTarget(target(), hitTest(event.clientX, event.clientY).placement)) drop();
      else finish("Move canceled. Choose an insertion slot and try again.", true);
    } else stopGesture();
  }

  function pointerCancel(event: PointerEvent) {
    if (candidate?.id === event.pointerId) finish(operation ? "Move canceled." : "", true);
  }

  function clickCapture(event: MouseEvent) {
    if (suppressClick && event.detail > 0) {
      event.preventDefault();
      event.stopPropagation();
      suppressClick = false;
    }
  }

  function pickUpKey(event: KeyboardEvent & { currentTarget: HTMLButtonElement }, row?: CardPageRow) {
    if (!isDragPickupKey(event) || !row || !placementSource(row.column) || !canPickUp(row) || operation || candidate) return;
    event.preventDefault();
    if (!event.repeat) pickUp({ ...row, column: row.column }, event.currentTarget, true);
  }

  function moveKey(event: KeyboardEvent) {
    if (event.defaultPrevented || !operation) return;
    if (event.key === "Escape" && (active() || pending())) {
      event.preventDefault();
      finish("Move canceled.", true);
      return;
    }
    const drag = active();
    if (!drag?.keyboard) return;
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      if (!event.repeat) drop();
      return;
    }
    if (event.key === "Tab") {
      finish("Move canceled.", true);
      return;
    }
    const current = target();
    const column = current?.column ?? drag.source.column;
    if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
      event.preventDefault();
      const index = column === "Needs you" ? PLANNING.length : PLANNING.indexOf(column);
      const candidates = event.key === "ArrowLeft" ? PLANNING.slice(0, index).reverse() : PLANNING.slice(index + 1);
      const next = candidates.find((candidate) => allowed(drag.source, candidate));
      if (next) {
        if (options.compact()) options.setStatus(next);
        const first = peers(next, drag.source)[0];
        if (next === drag.source.column && !first) {
          showTarget();
          announce(`Back in ${options.label(next)}.`);
        } else moveKeyboardTarget(edge(next, first, "before"));
      }
      return;
    }
    const step = verticalDragStep(event.key);
    if ((step || event.key === "Home" || event.key === "End") && planningColumn(column)) {
      event.preventDefault();
      const rows = peers(column, drag.source);
      if (event.key === "Home" || event.key === "End") {
        const anchor = event.key === "Home" ? rows[0] : rows.at(-1);
        if (anchor) moveKeyboardTarget(edge(column, anchor, event.key === "Home" ? "before" : "after"));
        return;
      }
      const index = current
        ? current.type === "top" ? 0
          : rows.findIndex(({ card }) => card === current.anchor.card) + (current.type === "after" ? 1 : 0)
        : options.rows(column).findIndex(({ card }) => card === drag.source.card);
      const anchor = rows[step < 0 ? index - 1 : index];
      if (anchor) moveKeyboardTarget(edge(column, anchor, step < 0 ? "before" : "after"));
      else if (step > 0 && options.loadMore(column)) announce(`Loading more ${options.label(column)} cards.`);
    }
  }

  function moveKeyboardTarget(placement: Placement) {
    batch(() => {
      setHovered(placement.column);
      showTarget(placement);
    });
    const selector = "anchor" in placement ? `[data-drop-card="${placement.anchor.card}"]`
      : `[data-drop-column="${placement.column}"]`;
    const element = surface.querySelector(selector);
    element?.scrollIntoView?.({ block: "nearest" });
    const bottom = dockBottom();
    if (element && bottom) {
      const top = element.getBoundingClientRect().top;
      if (top <= bottom) window.scrollBy(0, top - bottom - 4);
    }
  }

  function drop() {
    const drag = active();
    const placement = target();
    if (!drag || !placement) {
      finish("Move canceled. Choose a permitted placement.", true);
      return;
    }
    if (!current(drag, placement)) {
      changed(drag);
      return;
    }
    batch(() => {
      setPending(placement);
      stopGesture();
    });
    // Mutant (`mutant_run_drag_bypasses_ready_intent`): submit entry into Ready without asking.
    if (placement.column === "Ready" && drag.source.column !== "Ready"
      && TEST_MUTANT !== "mutant_run_drag_bypasses_ready_intent") {
      setConfirmation(placement);
      announce("");
      void loadPreview(drag, placement);
    } else void submit(drag, placement);
  }

  async function observePlacement(drag: Operation, placement: Placement): Promise<Request | undefined> {
    const anchor = "anchor" in placement ? placement.anchor : undefined;
    const [sourceGuard, anchorGuard] = await Promise.all([
      drag.guard, anchor && options.observe(anchor, drag.controller.signal),
    ]);
    if (drag.controller.signal.aborted || !sourceGuard) return;
    return {
      card: drag.source.card, source: drag.source.column, source_guard: sourceGuard, column: placement.column,
      // Mutant (`mutant_run_drag_uses_column_end`): replace a visible anchor with the end of the full column.
      target: TEST_MUTANT === "mutant_run_drag_uses_column_end" ? { type: "bottom" }
        : placement.type === "top" ? { type: "top" }
        : { type: placement.type, anchor: placement.anchor.card, guard: anchorGuard! },
    };
  }

  async function loadPreview(drag: Operation, placement: Placement) {
    try {
      const request = await observePlacement(drag, placement);
      if (!request) return;
      const signal = drag.controller.signal;
      const { card, source, source_guard, target } = request;
      const details = await options.preview({ card, source, source_guard, target }, signal);
      if (signal.aborted) return;
      if (details.card !== card || details.repo !== drag.source.repo || !details.guard) {
        throw new Error("The Ready preview does not match the selected card.");
      }
      setPreview({ details, request: { ...request, ready_preview_guard: details.guard } });
    } catch (failure) {
      failed(drag, failure);
    }
  }

  async function submit(drag: Operation, placement: Placement, prepared?: Request) {
    const { source, controller, trigger } = drag;
    setConfirmation(undefined);
    announce(`Placing #${source.card} in ${options.label(placement.column)}.`);
    try {
      const request = prepared ?? await observePlacement(drag, placement);
      if (!request || controller.signal.aborted) return;
      const saved = await options.save(request, controller.signal, trigger, () => {
        if (!current(drag, placement)) {
          changed(drag);
          return false;
        }
        setPending(undefined);
        return true;
      });
      if (controller.signal.aborted) return;
      finish("", false);
      if (!saved) options.recover(source.card, source.column, trigger);
    } catch (failure) {
      failed(drag, failure);
    }
  }

  onMount(() => {
    const newPointer = () => { if (!candidate) suppressClick = false; };
    const blur = () => {
      if (candidate || active()) finish(operation ? "Move canceled." : "", false);
    };
    window.addEventListener("pointerdown", newPointer, true);
    window.addEventListener("pointermove", pointerMove, { passive: false });
    window.addEventListener("pointerup", pointerUp);
    window.addEventListener("pointercancel", pointerCancel);
    window.addEventListener("keydown", moveKey);
    window.addEventListener("blur", blur);
    surface.addEventListener("click", clickCapture, true);
    onCleanup(() => {
      window.removeEventListener("pointerdown", newPointer, true);
      window.removeEventListener("pointermove", pointerMove);
      window.removeEventListener("pointerup", pointerUp);
      window.removeEventListener("pointercancel", pointerCancel);
      window.removeEventListener("keydown", moveKey);
      window.removeEventListener("blur", blur);
      surface.removeEventListener("click", clickCapture, true);
    });
  });

  return {
    active, target, hovered, confirmation, preview: () => preview()?.details, announcement, announce, describe, permits, pointerDown,
    lostCapture: (event: PointerEvent) => { if (event.target === surface) pointerCancel(event); },
    pickUpKey, surface: (element: HTMLElement) => { surface = element; },
    controls: (element: HTMLElement) => { controls = element; },
    confirm: () => {
      const placement = confirmation();
      const prepared = preview()?.request;
      if (operation && placement && prepared) void submit(operation, placement, prepared);
    },
    cancel: () => finish("Move canceled.", true),
  };
}
