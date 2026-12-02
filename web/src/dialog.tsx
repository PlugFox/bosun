import { onCleanup, onMount, type ParentProps } from "solid-js";

export function DashboardDialog(props: ParentProps<{
  element?: (dialog?: HTMLDialogElement) => void;
  label: string;
  description?: string;
  initialFocus: () => void;
  focused?: (target: HTMLElement) => void;
  dismiss: () => void;
}>) {
  let dialog!: HTMLDialogElement;
  let pointerOnBackdrop = false;
  onMount(() => {
    props.element?.(dialog);
    dialog.showModal();
    props.initialFocus();
  });
  onCleanup(() => {
    dialog.close();
    props.element?.();
  });

  function keyDown(event: KeyboardEvent) {
    if (event.defaultPrevented) return;
    if (event.key === "Escape") {
      event.preventDefault();
      props.dismiss();
      return;
    }
    if (event.key !== "Tab") return;
    const stops = Array.from(dialog.querySelectorAll<HTMLElement>(
      "a[href], button, input, textarea, select, summary, [tabindex]",
    )).filter((element) => element.tabIndex >= 0 && !element.matches(":disabled, input[type=hidden]")
      && !element.closest("[hidden]"));
    const index = stops.findIndex((element) => element === document.activeElement);
    if (index === -1 || (event.shiftKey ? index === 0 : index === stops.length - 1)) {
      event.preventDefault();
      (event.shiftKey ? stops.at(-1) : stops[0])?.focus();
    }
  }

  return (
    <dialog ref={dialog} class="card-dialog" aria-modal="true"
      aria-labelledby={props.label} aria-describedby={props.description}
      on:keydown={keyDown} on:cancel={(event) => { event.preventDefault(); props.dismiss(); }}
      on:focusin={(event) => {
        if (event.target !== dialog && event.target instanceof HTMLElement) props.focused?.(event.target);
      }}
      onPointerDown={(event) => pointerOnBackdrop = event.target === dialog}
      onClick={(event) => {
        if (event.target === dialog && (pointerOnBackdrop || event.detail === 0)) props.dismiss();
        pointerOnBackdrop = false;
      }}>
      <div class="dialog-content">{props.children}</div>
    </dialog>
  );
}

export function DiscardPrompt(props: {
  keepButton: (button: HTMLButtonElement) => void;
  keep: () => void;
  discard: () => void;
}) {
  return (
    <div class="discard-prompt">
      <h2 id="discard-heading">Discard unsaved changes?</h2>
      <p id="discard-description">Your changes will be lost if you leave this form.</p>
      <div class="card-actions">
        <button ref={props.keepButton} type="button" onClick={props.keep}>Keep editing</button>
        <button type="button" onClick={props.discard}>Discard changes</button>
      </div>
    </div>
  );
}

export function preventUnload() {
  const preventLoss = (event: BeforeUnloadEvent) => { event.preventDefault(); };
  window.addEventListener("beforeunload", preventLoss);
  onCleanup(() => window.removeEventListener("beforeunload", preventLoss));
}
