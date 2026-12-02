import { For, Show, type Accessor } from "solid-js";
import { CandidateDetails } from "./fallback-order";
import type { RepoSetting, RepoSettingsConfigured, RepoSettingsEdits, RepoSettingsEffective, RepoSettingsReload } from "./wire";

export const EFFORT_LEVELS = ["low", "medium", "high", "xhigh", "max"];
export const SETTINGS_TIMEOUT_MS = 10_000;

export interface EditorState {
  dirty: Accessor<boolean>;
  saving: Accessor<boolean>;
  focus: () => HTMLElement | undefined;
}

export interface Notice {
  message: string;
  error?: boolean;
  needsRefresh?: boolean;
}

const TEST_MUTANT = import.meta.env.MODE === "test" ? import.meta.env.VITE_BOSUN_WEB_MUTANT : undefined;

export function legacyPreset(setting: RepoSetting) {
  return !!setting.value && setting.source.endsWith(" (no preset label)");
}

export function defaultPresetLabel(setting: RepoSetting) {
  if (!setting.value) return "No shared default configured";
  return legacyPreset(setting) ? `Legacy automatic preset (${setting.value})` : `Shared preset (${setting.value})`;
}

export function reloadMessage(reload: RepoSettingsReload) {
  switch (reload.type) {
    case "effective": return "Active in the daemon.";
    case "pending": return "Daemon reload pending.";
    case "refused": return "The daemon kept its previous policy after rejecting the reload.";
    case "superseded": return "A newer configuration replaced this revision.";
  }
}

export interface SettingsDraft {
  preset: string | null;
  model: string | null;
  effort: string | null;
  fallback: string[] | null;
  priority: string | null;
  budget_eqv: string | null;
  budget_wall_s: string | null;
  verdict_timeout_s: string | null;
  auto_pause: boolean | null;
}

export function toDraft(configured?: RepoSettingsConfigured | null): SettingsDraft {
  return {
    preset: configured?.preset ?? null,
    model: configured?.model ?? null,
    effort: configured?.effort ?? null,
    fallback: configured?.fallback ?? null,
    priority: configured?.priority?.toString() ?? null,
    budget_eqv: configured?.budget_eqv ?? null,
    budget_wall_s: configured?.budget_wall_s ?? null,
    verdict_timeout_s: configured?.verdict_timeout_s ?? null,
    auto_pause: configured?.auto_pause ?? null,
  };
}

function sameValue(a: SettingsDraft[keyof SettingsDraft], b: SettingsDraft[keyof SettingsDraft]) {
  return a === b || (Array.isArray(a) && Array.isArray(b) && a.length === b.length && a.every((item, i) => item === b[i]));
}

export function draftChanged(base: SettingsDraft, draft: SettingsDraft) {
  return (Object.keys(base) as (keyof SettingsDraft)[]).some((key) => !sameValue(base[key], draft[key]));
}

export function rebaseDraft(base: SettingsDraft, draft: SettingsDraft, next: SettingsDraft): SettingsDraft {
  const keep = <K extends keyof SettingsDraft>(key: K) => sameValue(base[key], draft[key]) ? next[key] : draft[key];
  return {
    preset: keep("preset"), model: keep("model"), effort: keep("effort"), fallback: keep("fallback"),
    priority: keep("priority"), budget_eqv: keep("budget_eqv"), budget_wall_s: keep("budget_wall_s"),
    verdict_timeout_s: keep("verdict_timeout_s"), auto_pause: keep("auto_pause"),
  };
}

export function toEdits(base: SettingsDraft, draft: SettingsDraft): RepoSettingsEdits {
  function edit<K extends keyof SettingsDraft, V>(key: K, convert: (value: NonNullable<SettingsDraft[K]>) => V) {
    const value = draft[key];
    if (sameValue(value, base[key])) return undefined;
    return value === null ? { type: "inherit" } as const : { type: "set", value: convert(value) } as const;
  }
  const keep = <T,>(value: T) => value;
  const decimal = (value: string) => BigInt(value).toString();
  return {
    preset: edit("preset", keep), model: edit("model", keep), effort: edit("effort", keep),
    fallback: edit("fallback", keep), priority: edit("priority", Number), budget_eqv: edit("budget_eqv", decimal),
    budget_wall_s: edit("budget_wall_s", decimal), verdict_timeout_s: edit("verdict_timeout_s", decimal),
    auto_pause: edit("auto_pause", keep),
  };
}

export type FieldErrors = Partial<Record<keyof SettingsDraft, string>>;

export function validateDraft(base: SettingsDraft, draft: SettingsDraft, presets: readonly string[], primary?: string): FieldErrors {
  const errors: FieldErrors = {};
  if (draft.preset !== null && !presets.includes(draft.preset)) errors.preset = "Choose a preset available for this identity.";
  if (draft.model !== null && draft.model !== base.model && !/^[a-z0-9][a-z0-9_.@+\[\]-]*$/i.test(draft.model)) {
    errors.model = "Enter a model ID starting with a letter or digit. Use letters, digits, underscores, dots, @, +, hyphens or brackets.";
  }
  if (draft.effort !== null && !EFFORT_LEVELS.includes(draft.effort)) errors.effort = "Choose an effort level.";
  if (draft.fallback !== null) {
    if (!primary) errors.fallback = "Choose a primary preset to set a repository fallback order.";
    else if (draft.fallback.includes(primary)) errors.fallback = `Remove the primary preset (${primary}) from the fallbacks.`;
    else if (draft.fallback.some((preset) => !presets.includes(preset))) errors.fallback = "Remove presets that are unavailable for this identity.";
  }
  const maxPriority = 4_294_967_295n;
  const maxWide = 18_446_744_073_709_551_615n;
  if (invalidNumber(draft.priority, 0n, maxPriority)) errors.priority = "Enter a whole number from 0 to 4,294,967,295.";
  for (const key of ["budget_eqv", "budget_wall_s", "verdict_timeout_s"] as const) {
    if (invalidNumber(draft[key], 1n, maxWide)) errors[key] = "Enter a whole number from 1 to 18,446,744,073,709,551,615.";
  }
  return errors;
}

function invalidNumber(text: string | null, min: bigint, max: bigint) {
  if (text === null) return false;
  if (!/^[0-9]+$/.test(text)) return true;
  const number = BigInt(text);
  return number < min || number > max;
}

export function Policy(props: {
  configured?: RepoSettingsConfigured | null;
  effective: RepoSettingsEffective;
}) {
  const modelPolicy = () => {
    const rule = props.configured;
    if (!rule) return "Unavailable";
    // Mutant (`mutant_follow_defaults_displays_override_as_inherited`): hide explicit repository choices.
    if (TEST_MUTANT !== "mutant_follow_defaults_displays_override_as_inherited") {
      if (rule.preset != null) return `Explicit repository preset (${rule.preset})`;
      if (rule.model != null) return `Explicit repository model (${rule.model})`;
    }
    return "Inherited";
  };
  const activePolicy = () => {
    const { preset, model } = props.effective;
    if (preset.value && preset.source.includes(" (`repo.")) return `Repository preset (${preset.value})`;
    if (!preset.value && model.value && model.source.startsWith("`repo.")) return `Repository model (${model.value})`;
    return defaultPresetLabel(preset);
  };
  // Keep configured absence distinct from an invalid or unreadable configuration.
  const configuredLabel = (value: string | number | boolean | null | undefined) => props.configured
    ? value == null ? "Inherited" : display(value)
    : "Unavailable";
  const fallbackLabel = () => {
    const rule = props.configured;
    if (!rule) return "Unavailable";
    if (rule.fallback == null) return "Inherited";
    return rule.fallback.length ? rule.fallback.join(" → ") : "None (explicit)";
  };

  return (
    <dl class="repo-policy">
      <div>
        <dt>Model policy</dt>
        <dd>
          <span class="repo-configured">Configured · {modelPolicy()}</span>
          <p>{activePolicy()}</p>
        </dd>
      </div>
      <PolicyValue label="Primary preset" effective={props.effective.preset} missing="None" />
      <PolicyValue label="Provider" effective={props.effective.provider} />
      <PolicyValue label="Model" effective={props.effective.model} />
      <PolicyValue label="Effort" configured={configuredLabel(props.configured?.effort)} effective={props.effective.effort} />
      <div>
        <dt>Fallback order</dt>
        <dd>
          <span class="repo-configured">Configured · {fallbackLabel()}</span>
          <Show when={props.effective.fallback.value.length} fallback={<p>None</p>}>
            <ol class="repo-candidates"><For each={props.effective.fallback.value}>{(candidate) => (
              <li>{candidate.preset} <CandidateDetails candidate={candidate} /></li>
            )}</For></ol>
          </Show>
          <span class="repo-source">{sourceLabel(props.effective.fallback.source)}</span>
        </dd>
      </div>
      <PolicyValue label="Scheduling priority" configured={configuredLabel(props.configured?.priority)} effective={props.effective.priority} />
      <PolicyValue label="Token budget (eqv)" configured={configuredLabel(props.configured?.budget_eqv)} effective={props.effective.budget_eqv} missing="No limit" />
      <PolicyValue label="Wall-clock budget (seconds)" configured={configuredLabel(props.configured?.budget_wall_s)} effective={props.effective.budget_wall_s} missing="No limit" />
      <PolicyValue label="Verdict timeout (seconds)" configured={configuredLabel(props.configured?.verdict_timeout_s)} effective={props.effective.verdict_timeout_s} />
      <PolicyValue label="Auto-pause" configured={configuredLabel(props.configured?.auto_pause)} effective={props.effective.auto_pause} />
    </dl>
  );
}

function display(value: string | number | boolean) {
  return typeof value === "boolean" ? value ? "Enabled" : "Disabled" : value;
}

function sourceLabel(source: string) {
  return `Source · ${source.replaceAll("`", "")}`;
}

function PolicyValue(props: {
  label: string;
  configured?: string | number;
  effective: { value?: string | number | boolean | null; source: string };
  missing?: string;
}) {
  return (
    <div>
      <dt>{props.label}</dt>
      <dd>
        <Show when={props.configured !== undefined}><span class="repo-configured">Configured · {props.configured}</span></Show>
        <p>{props.effective.value == null ? props.missing ?? "Provider default" : display(props.effective.value)}</p>
        <span class="repo-source">{sourceLabel(props.effective.source)}</span>
      </dd>
    </div>
  );
}
