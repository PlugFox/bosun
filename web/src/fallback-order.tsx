import { createEffect, createSignal, For, onCleanup, onMount, untrack } from "solid-js";
import { isDragPickupKey, passedDragThreshold, scrollDragViewport, startsPointerDrag, verticalDragStep, verticalDropSide } from "./drag";
import type { RepoSettingsCandidate } from "./wire";

interface Move {
  preset: string;
  from: number;
  to?: number;
}

export function CandidateDetails(props: { candidate: RepoSettingsCandidate }) {
  return <span class="repo-source">{props.candidate.provider} / {props.candidate.model}
    {props.candidate.effort ? ` / ${props.candidate.effort}` : ""}</span>;
}

export function FallbackOrder(props: {
  order: string[];
  presets: RepoSettingsCandidate[];
  primary?: string;
  disabled: boolean;
  change: (order: string[]) => void;
}) {
  const [move, setMove] = createSignal<Move>();
  const [announcement, announce] = createSignal("");
  const handles = new Map<string, HTMLButtonElement>();
  let pointer: { id: number; preset: string; x: number; y: number } | undefined;
  let point: PointerEvent | undefined;
  let scrollFrame: number | undefined;
  let list!: HTMLOListElement;
  let add!: HTMLSelectElement;

  const available = () => props.presets.filter(({ preset }) => preset !== props.primary && !props.order.includes(preset));
  function focus(preset?: string) {
    queueMicrotask(() => (preset ? handles.get(preset) : add)?.focus());
  }

  function finish(commit: boolean, restore: boolean) {
    const id = pointer?.id;
    pointer = undefined;
    point = undefined;
    if (scrollFrame !== undefined) window.cancelAnimationFrame(scrollFrame);
    scrollFrame = undefined;
    if (id !== undefined && list.hasPointerCapture?.(id)) list.releasePointerCapture(id);
    const drag = move();
    if (!drag) return;
    setMove(undefined);
    if (commit && drag.to !== undefined && drag.from !== drag.to) {
      const order = props.order.slice();
      order.splice(drag.from, 1);
      order.splice(drag.to, 0, drag.preset);
      props.change(order);
      announce(`Moved ${drag.preset} to position ${drag.to + 1}.`);
    } else announce("Move canceled.");
    if (restore) focus(drag.preset);
  }

  function target(to?: number) {
    const drag = move();
    if (!drag || drag.to === to) return;
    setMove({ ...drag, to });
    if (to !== undefined) announce(`${drag.preset}, position ${to + 1} of ${props.order.length}.`);
  }

  createEffect(() => {
    props.order;
    props.primary;
    props.disabled;
    untrack(() => finish(false, false));
  });

  function keyDown(event: KeyboardEvent, preset: string) {
    if (pointer || event.defaultPrevented || props.disabled) return;
    const drag = move();
    if (!drag && isDragPickupKey(event) && props.order.length > 1) {
      event.preventDefault();
      if (event.repeat) return;
      const from = props.order.indexOf(preset);
      setMove({ preset, from, to: from });
      announce(`Picked up ${preset}, position ${from + 1} of ${props.order.length}.`);
    } else if (drag?.preset === preset) {
      const step = verticalDragStep(event.key);
      if (step) {
        event.preventDefault();
        const next = Math.min(props.order.length - 1, Math.max(0, (drag.to ?? drag.from) + step));
        target(next);
        list.children[next]?.scrollIntoView?.({ block: "nearest" });
      } else if (event.key === "Enter" || isDragPickupKey(event)) {
        event.preventDefault();
        if (!event.repeat) finish(true, true);
      } else if (event.key === "Tab") finish(false, false);
    }
  }

  function hitTest(event: PointerEvent) {
    const drag = move();
    if (!drag) return;
    const hit = document.elementFromPoint?.(event.clientX, event.clientY);
    if (!hit || !list.contains(hit)) return target();
    const row = hit.closest<HTMLElement>("[data-fallback-preset]");
    if (!row) {
      const next = Array.from(list.children).findIndex((item) => event.clientY < item.getBoundingClientRect().top);
      const slot = next === -1 ? props.order.length : next;
      return target(slot > drag.from ? slot - 1 : slot);
    }
    const index = props.order.indexOf(row.dataset.fallbackPreset!);
    const slot = index + (verticalDropSide(row, event.clientY) === "after" ? 1 : 0);
    target(slot > drag.from ? slot - 1 : slot);
  }

  function pointerMove(event: PointerEvent) {
    if (!pointer || pointer.id !== event.pointerId) return;
    if (!move()) {
      if (!passedDragThreshold(pointer, event)) return;
      const { preset, id } = pointer;
      const from = props.order.indexOf(preset);
      list.setPointerCapture?.(id);
      setMove({ preset, from });
      announce(`Picked up ${preset}.`);
      scrollFrame = window.requestAnimationFrame(scroll);
    }
    event.preventDefault();
    point = event;
    hitTest(event);
  }

  function scroll() {
    if (!point) return;
    if (scrollDragViewport(point.clientX, point.clientY)) hitTest(point);
    scrollFrame = window.requestAnimationFrame(scroll);
  }

  function pointerUp(event: PointerEvent) {
    if (pointer?.id !== event.pointerId) return;
    if (move()) {
      event.preventDefault();
      hitTest(event);
    }
    finish(true, true);
  }

  function pointerCancel(event: PointerEvent) {
    if (pointer?.id === event.pointerId) finish(false, true);
  }

  onMount(() => {
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || (!pointer && !move())) return;
      event.preventDefault();
      finish(false, true);
    };
    const blur = () => finish(false, false);
    window.addEventListener("pointermove", pointerMove, { passive: false });
    window.addEventListener("pointerup", pointerUp);
    window.addEventListener("pointercancel", pointerCancel);
    window.addEventListener("keydown", escape);
    window.addEventListener("blur", blur);
    onCleanup(() => {
      finish(false, false);
      window.removeEventListener("pointermove", pointerMove);
      window.removeEventListener("pointerup", pointerUp);
      window.removeEventListener("pointercancel", pointerCancel);
      window.removeEventListener("keydown", escape);
      window.removeEventListener("blur", blur);
    });
  });

  return (
    <>
      <p id="fallback-sort-help" class="repo-source">Drag a handle, or press Space to pick up, use the arrow keys, then press Enter to drop. Escape cancels.</p>
      <ol ref={list} class="fallback-order" aria-label="Fallback priority" on:lostpointercapture={pointerCancel}>
        <For each={props.order}>{(preset, index) => {
          onCleanup(() => handles.delete(preset));
          const edge = () => {
            const drag = move();
            return drag?.to === index() && drag.from !== index() ? (drag.from < index() ? "after" : "before") : undefined;
          };
          return (
            <li data-fallback-preset={preset} data-drop-edge={edge()} on:focusout={(event) => {
              if (!pointer && move()?.preset === preset && !event.currentTarget.contains(event.relatedTarget as Node)) finish(false, false);
            }}>
              <button type="button" class="fallback-grip" ref={(button) => handles.set(preset, button)}
                aria-label={`Reorder ${preset}`} aria-describedby="fallback-sort-help" aria-pressed={move()?.preset === preset}
                disabled={props.order.length < 2 || props.disabled}
                on:keydown={(event) => keyDown(event, preset)}
                onPointerDown={(event) => {
                  if (!pointer && !move() && props.order.length > 1 && !props.disabled && startsPointerDrag(event)) {
                    pointer = { id: event.pointerId, preset, x: event.clientX, y: event.clientY };
                  }
                }}><span aria-hidden="true">⠿</span></button>
              <span>{preset}<For each={props.presets.filter((item) => item.preset === preset)}>
                {(candidate) => <CandidateDetails candidate={candidate} />}
              </For></span>
              <button type="button" aria-label={`Remove ${preset}`} disabled={props.disabled} onClick={() => {
                const position = index();
                const order = props.order.filter((item) => item !== preset);
                props.change(order);
                focus(order.length > 1 ? order[position] ?? order.at(-1) : undefined);
              }}>Remove</button>
            </li>
          );
        }}</For>
      </ol>
      <label class="repo-control">
        Add fallback preset
        <select ref={add} disabled={!available().length || props.disabled} onChange={(event) => {
          const preset = event.currentTarget.value;
          if (!preset) return;
          event.currentTarget.value = "";
          props.change([...props.order, preset]);
          if (props.order.length > 1) focus(preset);
        }}>
          <option value="">Choose a preset</option>
          <For each={available()}>{({ preset, provider, model }) => <option value={preset}>{preset} · {provider} / {model}</option>}</For>
        </select>
      </label>
      <p class="sr-only" role="status">{announcement()}</p>
    </>
  );
}
