// Shareable dashboard routes contain only view choices and an optional card ID.

export type FilterView = "board" | "history" | "usage" | "run-analysis";
export type AnalyticsRange = "24h" | "7d";
export type DeferRoute = (prompt?: () => void) => void;

export interface ViewFilters {
  repo?: string;
  column?: string;
  archived?: boolean;
  range?: AnalyticsRange;
  provider?: string;
}

export interface FilterRoute extends ViewFilters {
  view: FilterView;
  card?: number;
}

// Repository values are display names. A path is not a shareable name.
export function scopeName(value: string | null | undefined) {
  if (value && !/^(?:[a-z]:|\/|~\/)/i.test(value.trimStart()) && !/[\\\u0000-\u001f\u007f]/.test(value)) return value;
}

export function parseFilterHash(hash: string, columns: readonly string[]): FilterRoute | undefined {
  const question = hash.indexOf("?");
  const path = question === -1 ? hash : hash.slice(0, question);
  const params = new URLSearchParams(question === -1 ? "" : hash.slice(question + 1));
  const cardMatch = /^#(history\/)?card-([1-9][0-9]*)$/.exec(path);
  const number = Number(cardMatch?.[2]);
  const card = Number.isSafeInteger(number) ? number : undefined;
  const view = path === "#history" || cardMatch?.[1] ? "history"
    : path === "#usage" ? "usage" : path === "#run-analysis" ? "run-analysis"
    : cardMatch || path === "#board" || !path ? "board" : undefined;
  if (!view) return;
  const repo = scopeName(params.get("repo"));
  if (view === "board") {
    const column = params.get("column") ?? "";
    return { view, card, repo, column: columns.includes(column) ? column : undefined };
  }
  if (view === "history") return { view, card, repo, archived: params.get("archived") === "1" };
  return {
    view, repo, range: params.get("range") === "7d" ? "7d" : "24h",
    provider: view === "usage" ? scopeName(params.get("provider")) : undefined,
  };
}

export function filterHash({ view, card, repo, column, archived, range, provider }: FilterRoute) {
  const params = new URLSearchParams();
  const repositoryName = scopeName(repo);
  const providerName = scopeName(provider);
  if (repositoryName) params.set("repo", repositoryName);
  if (view === "board" && column) params.set("column", column);
  if (view === "history" && archived) params.set("archived", "1");
  if ((view === "usage" || view === "run-analysis") && range === "7d") params.set("range", range);
  if (view === "usage" && providerName) params.set("provider", providerName);
  const path = card === undefined ? `#${view}` : `#${view === "history" ? "history/" : ""}card-${card}`;
  return params.size ? `${path}?${params}` : path;
}

export function dashboardHash(hash: string, columns: readonly string[]) {
  const route = parseFilterHash(hash, columns);
  if (route) return hash ? filterHash(route) : "";
  // These routes use their existing path format and have no filter parameters.
  const path = hash.split("?", 1)[0];
  return /^(?:#notifications|#repositories(?:\/model-defaults)?|#cleanup(?:\/[^/]+)?|#progress(?:\/[^/]+(?:\/card-[1-9][0-9]*)?)?)$/.test(path)
    ? path : "#board";
}
