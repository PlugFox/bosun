import { batch, createEffect, createSignal, For, on, onCleanup, Show, type Accessor } from "solid-js";
import { createBoardRead, type ReadScope } from "./board-read";
import { CandidateDetails } from "./fallback-order";
import { defaultPresetLabel, reloadMessage, SETTINGS_TIMEOUT_MS, type EditorState, type Notice } from "./repo-policy";
import { boardWrite, openBoardSession, RepoSettingsFailure, RpcFailure, WriteFailure } from "./rpc";
import type { IdentityModelDefaultEditParams, IdentityModelDefaultPreview, IdentityModelDefaultView, RepoSettingsCandidate } from "./wire";

const TEST_MUTANT = import.meta.env.MODE === "test" ? import.meta.env.VITE_BOSUN_WEB_MUTANT : undefined;

export function ModelDefaults(props: {
  scope: ReadScope;
  identity: string;
  denied: Accessor<boolean>;
  register: (state?: EditorState) => void;
}) {
  const params = { identity: props.identity };
  const defaults = createBoardRead(props.scope, "identity.model_default.get", () => params);
  return (
    <>
      <Show when={defaults.error()}>
        <div class="read-error" role="alert"><p>{defaults.error()}</p>
          <Show when={!defaults.data()}><button type="button" onClick={defaults.retry}>Retry model defaults</button></Show>
        </div>
      </Show>
      <Show when={defaults.data()} fallback={
        <Show when={!defaults.error() && !props.denied()}><p role="status">Loading model defaults…</p></Show>
      }>{(view) => (
        <ModelDefaultsEditor view={view} scope={props.scope} identity={props.identity} register={props.register}
          denied={props.denied} loading={defaults.loading} refresh={defaults.retry} />
      )}</Show>
    </>
  );
}

function ModelDefaultsEditor(props: {
  view: Accessor<IdentityModelDefaultView>;
  scope: ReadScope;
  identity: string;
  register: (state?: EditorState) => void;
  denied: Accessor<boolean>;
  loading: Accessor<boolean>;
  refresh: () => void;
}) {
  const [choice, setChoice] = createSignal<string>();
  const [review, setReview] = createSignal<{ request: IdentityModelDefaultEditParams; result: IdentityModelDefaultPreview }>();
  const [notice, setNotice] = createSignal<Notice>();
  const [previewing, setPreviewing] = createSignal(false);
  const [saving, setSaving] = createSignal(false);
  let operation: AbortController | undefined;
  let hasSession = false;
  let selection!: HTMLSelectElement;
  let previewHeading: HTMLHeadingElement | undefined;
  const selected = () => choice() ?? props.view().configured ?? "";
  const dirty = () => choice() !== undefined;
  const available = () => props.view().presets.some(({ preset }) => preset === selected());
  const locked = () => saving() || props.denied() || !props.view().config_valid;
  const canSubmit = () => !locked() && !props.loading() && !previewing() && !notice()?.needsRefresh
    && dirty() && available() && selected() !== props.view().configured;

  props.register({ dirty, saving, focus: () => selection });
  onCleanup(() => {
    operation?.abort();
    props.register();
  });

  createEffect(on(props.view, (view) => {
    clearPreview();
    if (!view.config_valid) return;
    setNotice(undefined);
    if (view.reload.type === "effective" && choice() === view.configured && choice() === view.effective.value) {
      setChoice(undefined);
    }
  }, { defer: true }));

  function clearPreview() {
    if (previewing()) {
      operation?.abort();
      operation = undefined;
      setPreviewing(false);
    }
    setReview(undefined);
  }

  function refresh() {
    clearPreview();
    props.refresh();
  }

  function request(): IdentityModelDefaultEditParams {
    return {
      identity: props.identity, revision: props.view().revision,
      default_preset: { type: "set", value: selected() },
    };
  }

  async function withSession(signal: AbortSignal) {
    if (hasSession) return;
    await openBoardSession(props.scope.connection.token, signal);
    signal.throwIfAborted();
    hasSession = true;
  }

  function report(failure: unknown, fallback: string) {
    if (failure instanceof RpcFailure && failure.unauthorized) {
      props.scope.rejectToken(failure.message);
      return;
    }
    if (failure instanceof WriteFailure && failure.sessionExpired) hasSession = false;
    setNotice({
      message: failure instanceof RpcFailure || failure instanceof WriteFailure ? failure.message : fallback,
      error: true,
      needsRefresh: (failure instanceof RepoSettingsFailure && failure.kind !== "invalid")
        || (failure instanceof WriteFailure && failure.outcomeUnknown),
    });
  }

  async function preview() {
    if (!canSubmit()) return;
    const proposed = request();
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(SETTINGS_TIMEOUT_MS)]);
    operation = controller;
    batch(() => { setReview(undefined); setNotice(undefined); setPreviewing(true); });
    try {
      await withSession(signal);
      signal.throwIfAborted();
      const result = await boardWrite(props.scope.connection, "identity.model_default.preview", proposed, signal);
      if (controller.signal.aborted) return;
      if (result.configured !== selected()) throw new RpcFailure("The daemon returned a different model default choice.");
      setReview({ request: proposed, result });
      previewHeading?.focus();
    } catch (failure) {
      if (!controller.signal.aborted) report(failure, "Could not preview the model default.");
    } finally {
      if (!controller.signal.aborted) {
        operation = undefined;
        setPreviewing(false);
      }
    }
  }

  // Mutant (`mutant_follow_defaults_saves_without_preview`): submit the unreviewed choice.
  const saveRequest = () => review()?.request
    ?? (TEST_MUTANT === "mutant_follow_defaults_saves_without_preview" ? request() : undefined);

  async function save() {
    const reviewed = saveRequest();
    if (!reviewed || !canSubmit()) return;
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(SETTINGS_TIMEOUT_MS)]);
    operation = controller;
    batch(() => { setNotice(undefined); setSaving(true); });
    try {
      await withSession(signal);
      signal.throwIfAborted();
      const applied = await boardWrite(props.scope.connection, "identity.model_default.apply", reviewed, signal);
      if (controller.signal.aborted) return;
      setReview(undefined);
      if (applied.reload.type === "superseded") {
        setNotice({ message: "A newer configuration replaced this save. Refresh model defaults and preview your choice again.", error: true, needsRefresh: true });
        return;
      }
      setNotice(applied.reload.type === "refused"
        ? { message: "The selection was written to disk. The daemon rejected the reload and kept its previous default.", error: true }
        : { message: "The selection was saved to disk. " + (applied.reload.type === "pending"
          ? "Daemon reload pending." : "Refreshing the active default.") });
      props.refresh();
    } catch (failure) {
      if (!controller.signal.aborted) {
        if (!(failure instanceof WriteFailure && failure.sessionExpired)) setReview(undefined);
        report(failure, "Could not save the model default.");
      }
    } finally {
      if (!controller.signal.aborted) {
        operation = undefined;
        setSaving(false);
      }
    }
  }

  const active = () => props.view().presets.find(({ preset }) => preset === props.view().effective.value);

  return (
    <>
      <section class="usage-panel model-defaults" aria-labelledby="model-defaults-active">
        <div class="repo-panel-heading">
          <h2 id="model-defaults-active" tabindex="-1">Active default</h2>
          <button type="button" disabled={saving() || props.loading() || props.denied()} onClick={refresh}>Refresh model defaults</button>
        </div>
        <div>
          <strong>{defaultPresetLabel(props.view().effective)}</strong>
          <Show when={active()}>{(candidate) => <CandidateDetails candidate={candidate()} />}</Show>
          <span class="repo-source">Source · {props.view().effective.source.replaceAll("`", "")}</span>
        </div>
        <p role="status">{reloadMessage(props.view().reload)}
          <Show when={props.loading()}> Refreshing model defaults…</Show>
          <Show when={props.view().restart_pending}> Some identity changes need a daemon restart.</Show>
        </p>
        <Show when={!props.view().config_valid}>
          <p class="repo-error" role="alert">The file has no valid settings for this identity. Refresh after correcting the configuration.</p>
        </Show>
        <p>This default applies to qualifying claims for <strong>{props.identity}</strong>. Card preset labels and contract overrides apply per claim.</p>
      </section>
      <section class="usage-panel model-defaults" aria-labelledby="model-preset-catalog">
        <h2 id="model-preset-catalog">Available presets</h2>
        <Show when={props.view().presets.length} fallback={<p>No presets are available for this identity.</p>}>
          <dl class="repo-policy"><For each={props.view().presets}>{(candidate) => (
            <div>
              <dt>{candidate.preset}</dt>
              <dd><CandidateDetails candidate={candidate} /><PresetFallbacks order={props.view().fallbacks[candidate.preset] ?? []} /></dd>
            </div>
          )}</For></dl>
        </Show>
      </section>
      <form class="usage-panel repo-form model-defaults" aria-labelledby="edit-model-default"
        onSubmit={(event) => { event.preventDefault(); void preview(); }}>
        <h2 id="edit-model-default">Change shared default</h2>
        <label class="repo-control">
          Shared preset
          <select ref={selection} disabled={locked() || !props.view().presets.length}
            aria-invalid={dirty() && !available()} aria-describedby={dirty() && !available() ? "model-preset-unavailable" : undefined}
            onChange={(event) => batch(() => {
              const value = event.currentTarget.value;
              clearPreview();
              if (!notice()?.needsRefresh) setNotice(undefined);
              setChoice(value && value !== props.view().configured ? value : undefined);
            })}>
            <option value="" selected={!selected()} disabled={!!props.view().configured}>Choose a preset</option>
            <Show when={selected() && !available()}><option value={selected()} selected disabled>{selected()} (unavailable)</option></Show>
            <For each={props.view().presets}>{({ preset }) => <option value={preset} selected={selected() === preset}>{preset}</option>}</For>
          </select>
        </label>
        <Show when={dirty() && !available()}>
          <p id="model-preset-unavailable" role="alert" class="repo-error">Your selection is unavailable. Choose a preset from this identity’s catalog.</p>
        </Show>
        <Show when={notice()}>{(message) => (
          <p role={message().error ? "alert" : "status"} classList={{ "repo-error": !!message().error }}>{message().message}</p>
        )}</Show>
        <Show when={review()}>{(reviewed) => (
          <section class="repo-preview" aria-labelledby="model-default-preview">
            <h3 id="model-default-preview" ref={(heading) => previewHeading = heading} tabindex="-1">Preview for {props.identity}</h3>
            <div>
              <strong>{defaultPresetLabel(reviewed().result.effective)}</strong>
              <Show when={reviewed().result.candidate}>{(candidate) => <CandidateDetails candidate={candidate()} />}</Show>
              <PresetFallbacks order={reviewed().result.fallbacks} />
            </div>
            <div>
              <h4>Repositories with changed claim defaults</h4>
              <Show when={props.view().reload.type !== "effective"}>
                <p>The preview compares this selection with the saved configuration.</p>
              </Show>
              <Show when={reviewed().result.affected_repositories.length} fallback={<p>None</p>}>
                <ul class="repo-candidates"><For each={reviewed().result.affected_repositories}>{(repo) => <li>{repo}</li>}</For></ul>
              </Show>
            </div>
            <Show when={reviewed().result.restart_pending}><p>Some identity changes need a daemon restart.</p></Show>
          </section>
        )}</Show>
        <div class="card-actions">
          <button type="submit" disabled={!canSubmit()}>{previewing() ? "Previewing…" : "Preview model default"}</button>
          <button class="primary-action" type="button" disabled={!canSubmit() || !saveRequest()} onClick={() => void save()}>
            {saving() ? "Saving…" : "Save model default"}
          </button>
          <Show when={dirty() && selected() !== props.view().configured && !saving()}><span role="status">Unsaved changes</span></Show>
        </div>
      </form>
    </>
  );
}

function PresetFallbacks(props: { order: RepoSettingsCandidate[] }) {
  return (
    <>
      <span class="repo-configured">Fallback order</span>
      <Show when={props.order.length} fallback={<p>None</p>}>
        <ol class="repo-candidates"><For each={props.order}>{(fallback) => (
          <li>{fallback.preset} <CandidateDetails candidate={fallback} /></li>
        )}</For></ol>
      </Show>
    </>
  );
}
