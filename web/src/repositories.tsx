import { batch, createEffect, createMemo, createSignal, createUniqueId, For, on, onCleanup, Show, type Accessor } from "solid-js";
import { createBoardRead } from "./board-read";
import { DashboardDialog, DiscardPrompt, preventUnload } from "./dialog";
import { FallbackOrder } from "./fallback-order";
import { ModelDefaults } from "./model-defaults";
import { dateOf, ObservedTime, progressHash } from "./progress";
import {
  defaultPresetLabel, draftChanged, EFFORT_LEVELS, legacyPreset, Policy, rebaseDraft, reloadMessage, SETTINGS_TIMEOUT_MS,
  toDraft, toEdits, validateDraft, type EditorState, type Notice, type SettingsDraft,
} from "./repo-policy";
import { boardRpc, boardWrite, openBoardSession, RepoSettingsFailure, RpcFailure, WriteFailure, type DashboardConnection } from "./rpc";
import type { DeferRoute } from "./routes";
import type { RepoSettingsEditParams, RepoSettingsPreview, RepoSettingsView } from "./wire";

const TEST_MUTANT = import.meta.env.MODE === "test" ? import.meta.env.VITE_BOSUN_WEB_MUTANT : undefined;

export type RequestLeave = (apply: () => void, defer?: DeferRoute) => void;
type FollowRoute = (event: MouseEvent & { currentTarget: HTMLAnchorElement }) => void;
export const modelDefaultsHash = "#repositories/model-defaults";

export function cleanupHash(repo: string) {
  return `#cleanup/${encodeURIComponent(repo)}`;
}

export function Repositories(props: {
  connection: DashboardConnection;
  preferredRepo?: string;
  showModelDefaults: boolean;
  visible: Accessor<boolean>;
  acceptToken: () => void;
  rejectToken: (message: string) => void;
  disconnect: () => void;
  registerLeave: (handler?: RequestLeave) => void;
  followRoute: FollowRoute;
}) {
  const { identity } = props.connection;
  const [repo, setRepo] = createSignal("");
  const [denied, setDenied] = createSignal<string>();
  const [editor, setEditor] = createSignal<EditorState>();
  const [pending, setPending] = createSignal<{ apply: () => void; focus?: HTMLElement }>();
  let keepButton!: HTMLButtonElement;
  let repoHeading: HTMLHeadingElement | undefined;
  const scope = {
    connection: props.connection, visible: () => props.visible() && !denied(), revision: () => 0, poll: false,
    acceptToken: props.acceptToken, rejectToken,
  };
  // Overview lists the served repositories, including those with no cards yet.
  const identityParams = { identity };
  const overview = createBoardRead({ ...scope, visible: () => scope.visible() && !props.showModelDefaults },
    "status.overview", () => identityParams);
  const repositories = createMemo(() => overview.data()?.repos.map(({ repo }) => repo) ?? []);
  const query = createMemo(() => ({ identity, repo: props.showModelDefaults ? "" : repo() }));
  const settings = createBoardRead({ ...scope, visible: () => scope.visible() && !props.showModelDefaults && !!repo() },
    "repo.settings.get", query);

  createEffect(() => {
    const names = repositories();
    if (!repo() && names.length) {
      const preferred = props.preferredRepo;
      setRepo(preferred && names.includes(preferred) ? preferred : names[0]);
    }
  });
  createEffect(() => {
    if (editor()?.dirty() || editor()?.saving()) preventUnload();
  });

  function rejectToken(message: string) {
    if (editor()?.dirty()) setDenied(message);
    else props.rejectToken(message);
  }

  function requestLeave(apply: () => void, defer?: DeferRoute) {
    if (editor()?.saving()) {
      defer?.();
    } else if (editor()?.dirty()) {
      const active = document.activeElement;
      const prompt = () => setPending({ apply, focus: pending()?.focus ?? editor()?.focus() ?? (active instanceof HTMLElement ? active : undefined) });
      if (defer) defer(prompt);
      else prompt();
    } else apply();
  }

  props.registerLeave((apply, defer) => requestLeave(() => {
    apply();
    const message = denied();
    if (message) props.rejectToken(message);
  }, defer));
  onCleanup(() => props.registerLeave());

  function keepEditing() {
    const focus = pending()?.focus;
    setPending(undefined);
    queueMicrotask(() => {
      if (focus?.isConnected && !focus.matches(":disabled")) focus.focus();
      if (document.activeElement !== focus) {
        const heading = props.showModelDefaults ? document.getElementById("model-defaults-active") : repoHeading;
        heading?.focus();
      }
    });
  }

  function selectRepo(name: string, trigger: HTMLElement) {
    if (name === repo() || !repositories().includes(name)) return;
    requestLeave(() => {
      setRepo(name);
      queueMicrotask(() => trigger.focus());
    });
  }

  const view = () => {
    const data = settings.data();
    return data?.repo === repo() ? data : undefined;
  };

  return (
    <div class="repositories">
      <div class="toolbar">
        <span class="identity">Identity <strong>{identity}</strong></span>
        <Show when={props.showModelDefaults} fallback={<a href={modelDefaultsHash} onClick={props.followRoute}>Model defaults</a>}>
          <a href="#repositories" onClick={props.followRoute}>Repository policies</a>
        </Show>
        <button type="button" disabled={editor()?.saving()} onClick={() => requestLeave(props.disconnect)}>Change connection</button>
      </div>
      <Show when={denied()}><p role="alert" class="repo-error">{denied()}</p></Show>
      <Show when={props.showModelDefaults}>
        <ModelDefaults scope={scope} identity={identity} denied={() => !!denied()} register={setEditor} />
      </Show>
      <Show when={!props.showModelDefaults}>
        <Show when={overview.error()}>
          <div class="read-error" role="alert"><p>{overview.error()}</p><button type="button" onClick={overview.retry}>Retry repository list</button></div>
        </Show>
        <Show when={!overview.data() && !overview.error() && !denied()}><p role="status">Loading repositories…</p></Show>
        <Show when={overview.data()}>
          <Show when={repositories().length} fallback={<p>No repositories are served for this identity.</p>}>
            <div class="repo-layout">
              <nav class="repo-picker-wide" aria-label="Select repository">
                <ul><For each={repositories()}>{(name) => (
                  <li><button type="button" aria-pressed={repo() === name} disabled={!!denied() || editor()?.saving()}
                    onClick={(event) => selectRepo(name, event.currentTarget)}>{name}</button></li>
                )}</For></ul>
              </nav>
              <label class="repo-picker-narrow repo-control">
                Repository
                <select value={repo()} disabled={!!denied() || editor()?.saving()} onChange={(event) => {
                  const select = event.currentTarget;
                  const name = select.value;
                  select.value = repo();
                  selectRepo(name, select);
                }}><For each={repositories()}>{(name) => <option value={name}>{name}</option>}</For></select>
              </label>
              <Show when={repo()} keyed>{(name) => (
                <section class="repo-detail" aria-labelledby="repository-heading">
                  <div class="repo-panel-heading">
                    <h2 ref={(heading) => repoHeading = heading} id="repository-heading" tabindex="-1">{name}</h2>
                    <div class="card-actions">
                      <a href={progressHash(name)} onClick={props.followRoute}>Progress</a>
                      <a href={cleanupHash(name)} onClick={props.followRoute}>Workspace cleanup</a>
                    </div>
                  </div>
                  <Show when={settings.error()}>
                    <div class="read-error" role="alert"><p>{settings.error()}</p>
                      <Show when={!view()}><button type="button" onClick={settings.retry}>Retry settings</button></Show>
                    </div>
                  </Show>
                  <Show when={view()} fallback={<Show when={!settings.error() && !denied()}><p role="status">Loading settings…</p></Show>}>
                    {(current) => <RepoEditor view={current} connection={props.connection} denied={() => !!denied()} loading={settings.loading}
                      register={setEditor} rejectToken={rejectToken} refresh={settings.retry}
                      update={settings.updateData} followRoute={props.followRoute} />}
                  </Show>
                </section>
              )}</Show>
            </div>
          </Show>
        </Show>
      </Show>
      <Show when={pending()}>
        <DashboardDialog label="discard-heading" description="discard-description" dismiss={keepEditing} initialFocus={() => keepButton.focus()}>
          <DiscardPrompt keepButton={(button) => keepButton = button} keep={keepEditing} discard={() => {
            const transition = pending();
            setPending(undefined);
            transition?.apply();
          }} />
        </DashboardDialog>
      </Show>
    </div>
  );
}

function RepoEditor(props: {
  view: Accessor<RepoSettingsView>;
  connection: DashboardConnection;
  denied: Accessor<boolean>;
  loading: Accessor<boolean>;
  register: (state?: EditorState) => void;
  rejectToken: (message: string) => void;
  refresh: () => void;
  update: (update: (view: RepoSettingsView) => RepoSettingsView) => void;
  followRoute: FollowRoute;
}) {
  const [base, setBase] = createSignal(toDraft(props.view().configured));
  const [draft, setDraft] = createSignal(base());
  const [notice, setNotice] = createSignal<Notice>();
  const [preview, setPreview] = createSignal<{ request: RepoSettingsEditParams; result: RepoSettingsPreview }>();
  const [validating, setValidating] = createSignal(false);
  const [preparing, setPreparing] = createSignal(false);
  const [saving, setSaving] = createSignal(false);
  let hasSession = false;
  let lastFocus: HTMLElement | undefined;
  let operation: AbortController | undefined;
  let form!: HTMLFormElement;
  let feedback!: HTMLDivElement;
  const dirty = createMemo(() => draftChanged(base(), draft()));
  const presets = createMemo(() => props.view().presets.map(({ preset }) => preset));
  const inheritedPreset = () => {
    const setting = props.view().identity_default;
    return draft().model === null || legacyPreset(setting) ? setting.value ?? undefined : undefined;
  };
  const primary = () => draft().preset ?? inheritedPreset();
  const errors = createMemo(() => validateDraft(base(), draft(), presets(), primary()));
  const locked = () => saving() || props.denied() || !props.view().configured;
  const cannotSubmit = () => locked() || props.loading() || preparing() || notice()?.needsRefresh || !dirty();

  props.register({ dirty, saving, focus: () => lastFocus });
  onCleanup(() => {
    operation?.abort();
    props.register();
  });

  createEffect(on(props.view, (view, previous) => {
    if (view.revision !== previous?.revision) clearPreview();
    if (!view.configured) return;
    const next = toDraft(view.configured);
    batch(() => {
      setDraft(rebaseDraft(base(), draft(), next));
      setBase(next);
      if (notice()?.needsRefresh) setNotice(undefined);
    });
  }, { defer: true }));

  function clearPreview() {
    if (preparing()) {
      operation?.abort();
      operation = undefined;
      setPreparing(false);
    }
    setPreview(undefined);
  }

  function change<Key extends keyof SettingsDraft>(key: Key, value: SettingsDraft[Key]) {
    batch(() => {
      clearPreview();
      if (!notice()?.needsRefresh) setNotice(undefined);
      setDraft((current) => ({ ...current, [key]: value }));
    });
  }

  function refresh() {
    clearPreview();
    props.refresh();
  }

  function report(failure: unknown, fallback: string) {
    if (failure instanceof RpcFailure && failure.unauthorized) {
      props.rejectToken(failure.message);
      return;
    }
    if (failure instanceof WriteFailure && failure.sessionExpired) hasSession = false;
    setNotice({
      error: true,
      message: failure instanceof RpcFailure || failure instanceof WriteFailure ? failure.message : fallback,
      needsRefresh: (failure instanceof RepoSettingsFailure && failure.kind !== "invalid")
        || (failure instanceof WriteFailure && failure.outcomeUnknown),
    });
  }

  function requestSignal(controller: AbortController) {
    return AbortSignal.any([controller.signal, AbortSignal.timeout(SETTINGS_TIMEOUT_MS)]);
  }

  async function prepare() {
    if (cannotSubmit()) return;
    setValidating(true);
    setNotice(undefined);
    if (Object.keys(errors()).length) {
      form.querySelector<HTMLElement>("[aria-invalid=true]:not([disabled])")?.focus();
      return;
    }
    const { identity, repo, revision } = props.view();
    const request = { identity, repo, revision, edits: toEdits(base(), draft()) };
    const controller = new AbortController();
    operation = controller;
    setPreparing(true);
    try {
      const result = await boardRpc(props.connection, "repo.settings.preview", request, requestSignal(controller));
      if (controller.signal.aborted) return;
      setPreview({ request, result });
      feedback.querySelector<HTMLElement>("h3")?.focus();
    } catch (failure) {
      if (!controller.signal.aborted) report(failure, "Could not preview repository settings.");
    } finally {
      if (!controller.signal.aborted) {
        operation = undefined;
        setPreparing(false);
      }
    }
  }

  async function save() {
    const reviewed = preview();
    if (!reviewed || cannotSubmit()) return;
    const { request, result } = reviewed;
    const controller = new AbortController();
    operation = controller;
    setSaving(true);
    setNotice(undefined);
    try {
      if (!hasSession) {
        await openBoardSession(props.connection.token, requestSignal(controller));
        if (controller.signal.aborted) return;
        hasSession = true;
      }
      // Mutant (`mutant_run_repo_ui_saves_implicit_order`): save inherited order after reviewing an explicit order.
      const applied = await boardWrite(props.connection, "repo.settings.apply",
        TEST_MUTANT === "mutant_run_repo_ui_saves_implicit_order" && request.edits.fallback
          ? { ...request, edits: { ...request.edits, fallback: { type: "inherit" } } }
          : request, requestSignal(controller));
      if (controller.signal.aborted) return;
      if (applied.reload.type === "superseded") {
        setPreview(undefined);
        setNotice({ message: "A newer configuration replaced this save. Read settings again and review your edits.", error: true, needsRefresh: true });
        return;
      }
      batch(() => {
        const saved = toDraft(result.configured);
        setDraft(saved);
        setBase(saved);
        setPreview(undefined);
        setValidating(false);
        setNotice({ message: `Settings saved for ${applied.repo}.` });
        props.update((view) => ({
          ...view, revision: applied.revision, configured: result.configured,
          effective: applied.reload.type === "effective" ? result.effective : view.effective,
          reload: applied.reload, restart_pending: applied.restart_pending,
        }));
        props.refresh();
      });
      feedback.focus();
    } catch (failure) {
      if (!controller.signal.aborted) {
        if (failure instanceof RepoSettingsFailure || (failure instanceof WriteFailure && failure.outcomeUnknown)) setPreview(undefined);
        report(failure, "Could not save repository settings.");
      }
    } finally {
      if (!controller.signal.aborted) {
        operation = undefined;
        setSaving(false);
      }
    }
  }

  const error = (key: keyof SettingsDraft) => validating() ? errors()[key] : undefined;
  const inheritOrder = () => {
    const configured = props.view().configured?.fallback;
    if (configured) return configured.filter((preset) => preset !== primary());
    const effective = preview()?.result.effective ?? props.view().effective;
    return effective.preset.value === primary() ? effective.fallback.value.map(({ preset }) => preset) : [];
  };

  return (
    <>
      <section class="usage-panel" aria-labelledby="current-repo-policy">
        <div class="repo-panel-heading">
          <h3 id="current-repo-policy">Current policy</h3>
          <button type="button" disabled={saving() || props.loading() || props.denied()} onClick={refresh}>Refresh settings</button>
        </div>
        <p role="status">{reloadMessage(props.view().reload)}
          <Show when={props.loading()}> Refreshing settings…</Show>
          <Show when={props.view().restart_pending}> Some repository changes need a daemon restart.</Show>
        </p>
        <Show when={!props.view().configured}>
          <p class="repo-error" role="alert">The configuration file failed validation. The daemon is showing the last active policy.</p>
        </Show>
        <p>Preset labels and contract overrides apply per claim. <a href={modelDefaultsHash} onClick={props.followRoute}>Shared model defaults</a></p>
        <Policy configured={props.view().configured} effective={props.view().effective} />
      </section>
      <PostBatchSettings view={props.view()} followRoute={props.followRoute} />
      <section class="usage-panel" aria-labelledby="repository-status">
        <h3 id="repository-status">Repository status</h3>
        <dl class="repo-policy">
          <div><dt>Landing</dt><dd>{landingLabel(props.view().landing.type)} · <a href="#run-analysis" onClick={props.followRoute}>Run analysis</a></dd></div>
          <div><dt>Worktrees</dt><dd>{props.view().worktree_enabled ? "Enabled" : "Disabled"}</dd></div>
          <div><dt>Identity notification channels</dt><dd>{props.view().notification_channels_configured ? "Configured" : "None configured"}
            {" · "}<a href="#board" onClick={props.followRoute}>Board activity</a></dd></div>
        </dl>
      </section>
      <form ref={form} class="usage-panel repo-form" aria-labelledby="edit-repo-policy" novalidate
        on:focusin={(event) => { if (event.target instanceof HTMLElement) lastFocus = event.target; }}
        onSubmit={(event) => { event.preventDefault(); void prepare(); }}>
        <h3 id="edit-repo-policy">Edit policy</h3>
        <fieldset disabled={locked()}>
          <legend>Primary and fallbacks</legend>
          <div class="repo-inputs">
            <label class="repo-control">
              Primary preset
              <select value={draft().preset ?? ""} aria-invalid={!!error("preset")} aria-describedby={error("preset") ? "preset-error" : undefined}
                onChange={(event) => change("preset", event.currentTarget.value || null)}>
                <option value="" selected={draft().preset === null}>Inherit · {draft().model !== null && !inheritedPreset()
                  ? "Repository model" : defaultPresetLabel(props.view().identity_default)}</option>
                <For each={props.view().presets}>{({ preset, provider, model }) => (
                  <option value={preset} selected={draft().preset === preset}>{preset} · {provider} / {model}</option>
                )}</For>
              </select>
              <FieldError id="preset-error" message={error("preset")} />
            </label>
            <OverrideInput label="Model" value={draft().model} error={error("model")}
              initial={() => props.view().effective.model.value ?? ""} change={(value) => change("model", value)} />
            <label class="repo-control">
              Effort
              <select value={draft().effort ?? ""} aria-invalid={!!error("effort")} aria-describedby={error("effort") ? "effort-error" : undefined}
                onChange={(event) => change("effort", event.currentTarget.value || null)}>
                <option value="">Inherit</option>
                <For each={EFFORT_LEVELS}>{(level) => <option value={level}>{level}</option>}</For>
              </select>
              <FieldError id="effort-error" message={error("effort")} />
            </label>
          </div>
          <label class="repo-control">
            Fallback policy
            <select value={draft().fallback === null ? "inherit" : "custom"} aria-invalid={!!error("fallback")}
              aria-describedby={error("fallback") ? "fallback-error" : undefined}
              onChange={(event) => change("fallback", event.currentTarget.value === "custom" ? inheritOrder() : null)}>
              <option value="inherit">Inherit preset order</option>
              <option value="custom">Set repository order</option>
            </select>
            <FieldError id="fallback-error" message={error("fallback")} />
          </label>
          <Show when={draft().fallback !== null}>
            <Show when={!draft().fallback?.length}><p class="repo-source">No fallback presets. This explicitly disables fallback.</p></Show>
            <FallbackOrder order={draft().fallback ?? []} presets={props.view().presets} primary={primary()} disabled={locked()}
              change={(order) => change("fallback", order)} />
          </Show>
        </fieldset>
        <fieldset disabled={locked()}>
          <legend>Scheduling and limits</legend>
          <div class="repo-inputs">
            <OverrideInput label="Scheduling priority" value={draft().priority} error={error("priority")} numeric
              initial={() => String(props.view().effective.priority.value)} change={(value) => change("priority", value)} />
            <OverrideInput label="Token budget (eqv)" value={draft().budget_eqv} error={error("budget_eqv")} numeric
              initial={() => props.view().effective.budget_eqv.value ?? ""} change={(value) => change("budget_eqv", value)} />
            <OverrideInput label="Wall-clock budget (seconds)" value={draft().budget_wall_s} error={error("budget_wall_s")} numeric
              initial={() => props.view().effective.budget_wall_s.value ?? ""} change={(value) => change("budget_wall_s", value)} />
            <OverrideInput label="Verdict timeout (seconds)" value={draft().verdict_timeout_s} error={error("verdict_timeout_s")} numeric
              initial={() => props.view().effective.verdict_timeout_s.value} change={(value) => change("verdict_timeout_s", value)} />
            <label class="repo-control">
              Auto-pause
              <select value={draft().auto_pause === null ? "inherit" : String(draft().auto_pause)} onChange={(event) => {
                const value = event.currentTarget.value;
                change("auto_pause", value === "inherit" ? null : value === "true");
              }}>
                <option value="inherit">Inherit</option><option value="true">Enabled</option><option value="false">Disabled</option>
              </select>
            </label>
          </div>
        </fieldset>
        <div ref={feedback} tabindex="-1" class="repo-feedback">
          <Show when={notice()}>{(message) => (
            <p role={message().error ? "alert" : "status"} classList={{ "repo-error": !!message().error }}>{message().message}</p>
          )}</Show>
          <Show when={preview()}>{(reviewed) => (
            <section class="repo-preview" aria-labelledby="repo-preview-heading">
              <h3 id="repo-preview-heading" tabindex="-1">Preview for {reviewed().result.repo}</h3>
              <Show when={reviewed().result.restart_pending}><p>Some repository changes need a daemon restart.</p></Show>
              <Policy configured={reviewed().result.configured} effective={reviewed().result.effective} />
            </section>
          )}</Show>
        </div>
        <div class="card-actions">
          <button type="submit" disabled={cannotSubmit()}>{preparing() ? "Previewing…" : "Preview changes"}</button>
          <button class="primary-action" type="button" disabled={!preview() || cannotSubmit()} onClick={() => void save()}>
            {saving() ? "Saving…" : "Save changes"}
          </button>
          <Show when={dirty() && !saving()}><span role="status">Unsaved changes</span></Show>
        </div>
      </form>
    </>
  );
}

function OverrideInput(props: {
  label: string;
  value: string | null;
  error?: string;
  numeric?: boolean;
  initial: () => string;
  change: (value: string | null) => void;
}) {
  const id = createUniqueId();
  return (
    <div class="repo-control">
      <span id={`${id}-label`}>{props.label}</span>
      <label class="repo-override">
        <input type="checkbox" checked={props.value !== null} aria-label={`Override ${props.label}`}
          onChange={(event) => props.change(event.currentTarget.checked ? props.initial() : null)} />
        {props.value === null ? "Inherited" : "Repository value"}
      </label>
      <Show when={props.value !== null}>
        <input type="text" aria-labelledby={`${id}-label`} value={props.value ?? ""} inputmode={props.numeric ? "numeric" : undefined}
          spellcheck={false} aria-invalid={!!props.error} aria-describedby={props.error ? `${id}-error` : undefined}
          onInput={(event) => props.change(event.currentTarget.value)} />
        <FieldError id={`${id}-error`} message={props.error} />
      </Show>
    </div>
  );
}

function FieldError(props: { id: string; message?: string }) {
  return <Show when={props.message}><span id={props.id} class="repo-error">{props.message}</span></Show>;
}

function PostBatchSettings(props: { view: RepoSettingsView; followRoute: FollowRoute }) {
  const recipe = () => props.view.post_batch;
  const configured = () => recipe().configured;
  return (
    <section class="usage-panel" aria-labelledby="post-batch-settings">
      <div class="repo-panel-heading">
        <h3 id="post-batch-settings">Post-batch verification</h3>
        <a href={progressHash(props.view.repo)} onClick={props.followRoute}>Exact-tip status in Progress</a>
      </div>
      <Show when={props.view.reload.type !== "effective"}>
        <p role="status">{reloadMessage(props.view.reload)}</p>
      </Show>
      <dl class="repo-policy">
        <div>
          <dt>Configuration file</dt>
          <dd>{configured() == null ? "Unavailable" : configured() ? "Configured" : "Not configured"}
            <Show when={recipe().configured_timeout_s}>{(seconds) => <> · {seconds()} s timeout</>}</Show>
          </dd>
        </div>
        <div>
          <dt>Daemon snapshot</dt>
          <dd>{recipe().active ? "Active" : "Inactive"}
            <Show when={recipe().active_timeout_s}>{(seconds) => <> · {seconds()} s timeout</>}</Show>
          </dd>
        </div>
        <div>
          <dt>Last successful reload</dt>
          <dd><ObservedTime date={dateOf(recipe().last_successful_reload_ms)} fallback="None observed" /></dd>
        </div>
      </dl>
    </section>
  );
}

function landingLabel(mode: RepoSettingsView["landing"]["type"]) {
  switch (mode) {
    case "local": return "Local";
    case "merge": return "Merge";
    case "pr": return "Pull request";
  }
}
