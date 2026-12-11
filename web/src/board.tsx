import { batch, createEffect, createMemo, createSignal, createUniqueId, For, onCleanup, onMount, Show, type Accessor } from "solid-js";
import { DeliveryTrends, formatEqv, ModelChart, usageEqv, UsageTrends } from "./analytics-charts";
import { createBoardDrag, placementSource, samePlacementRow } from "./board-drag";
import { createBoardPages, createBoardRead, createRead, type PageQuery, type ReadScope } from "./board-read";
import { Dashboard } from "./dashboard";
import { DashboardDialog as CardDialog, DiscardPrompt, preventUnload } from "./dialog";
import { Notifications } from "./notifications";
import { parseProgressHash, Progress, progressHash, RECENT_VERIFICATIONS, waitLabel, type ObservedRepository } from "./progress";
import { cleanupHash, modelDefaultsHash, Repositories, type RequestLeave } from "./repositories";
import {
  dashboardHash, filterHash, parseFilterHash, scopeName, type AnalyticsRange, type DeferRoute, type FilterRoute, type FilterView, type ViewFilters,
} from "./routes";
import { boardRpc, boardWrite, HistoryConflict, openBoardSession, RpcFailure, WriteFailure, type DashboardConnection, type WriteMethod } from "./rpc";
import type {
  AccountLimit, BoardRpc, CardBlockerNode, CardDetail, CardListRow, CardPageRow,
  CleanupEntry, CleanupReason, CleanupRefusal, DeliveryBucket, DeliveryProfile, DeliverySample, LintFinding, Overview, Pace,
  ReflectAttempt, ReflectDelivery, ReflectDeliveryGroup, ReflectGroup, TimelineAttemptState,
  TimelineVerificationResult, TokenSums, UsageReport,
} from "./wire";

const TEST_MUTANT = import.meta.env.MODE === "test" ? import.meta.env.VITE_BOSUN_WEB_MUTANT : undefined;
// Mutant (`mutant_run_board_column_order`): restore the old order with Attention last.
const COLUMNS = TEST_MUTANT === "mutant_run_board_column_order"
  ? ["Backlog", "Ready", "In progress", "Verify", "Done", "Needs you"]
  : ["Backlog", "Ready", "Needs you", "In progress", "Verify", "Done"];
const WIDE_BOARD = "(min-width: 72rem)";
const WRITE_TIMEOUT_MS = 10_000;
const CONNECTION_KEY = "bosun.dashboard.connection";
const PAGE_SIZE = 50;
// Mutant (`mutant_run_board_done_unbounded`): let the board exceed the recent completion limit.
const RECENT_DONE = TEST_MUTANT === "mutant_run_board_done_unbounded" ? 100 : 50;
const MATCHING_DONE = "matching Done";

function columnLabel(column: string) {
  if (column === "Needs you") return "Attention";
  if (column === "In progress") return "Running";
  return column;
}

type SubmitWrite = <Method extends WriteMethod>(
  method: Method, params: BoardRpc[Method]["params"], saved?: () => void, intent?: AbortSignal,
  prepare?: () => boolean,
) => Promise<BoardRpc[Method]["result"] | undefined>;

interface HistoryAction {
  params: BoardRpc["card.archive"]["params"];
  title: string;
  trigger: HTMLButtonElement;
}

interface ConnectionActions extends Pick<ReadScope, "rejectToken" | "acceptToken"> {
  connection: DashboardConnection;
  disconnect: () => void;
}

function storedConnection(): DashboardConnection | undefined {
  try {
    const raw = localStorage.getItem(CONNECTION_KEY);
    if (raw) {
      const value: Partial<DashboardConnection> | null = JSON.parse(raw);
      if (typeof value?.identity === "string" && value.identity.trim()
        && typeof value.token === "string" && value.token.trim()) {
        return { identity: value.identity, token: value.token };
      }
    }
  } catch {
    // Disabled or corrupt storage leaves the regular sign-in form available.
  }
}

function rememberConnection(connection?: DashboardConnection) {
  try {
    if (connection) localStorage.setItem(CONNECTION_KEY, JSON.stringify(connection));
    else localStorage.removeItem(CONNECTION_KEY);
  } catch {
    // A browser that blocks storage can still connect for the current page.
  }
}

interface DetailVisit {
  card: number;
  trigger?: HTMLElement;
}

type ApplyRoute = (update?: () => void) => void;
type RequestRoute = (card: number | undefined, apply: ApplyRoute, defer?: DeferRoute, trigger?: HTMLElement) => void;
type UpdateFilters = (filters: ViewFilters, mode?: "push" | "replace") => void;

interface RoutedFilters {
  scopedRoute: Accessor<FilterRoute | undefined>;
  updateFilters: UpdateFilters;
}

interface RoutePosition {
  trail: string;
  index: number;
}

type VisitedViews = Partial<Record<FilterView, ViewFilters>>;

function rememberView(views: VisitedViews, route: FilterRoute | undefined): VisitedViews {
  if (!route) return views;
  const { view, repo, column, archived, label, range, provider } = route;
  const updated = { ...views, [view]: { repo, column, archived, label, range, provider } };
  // The two reports share their repository and date scope.
  if (view === "usage") updated["run-analysis"] = { repo, range };
  if (view === "run-analysis") updated.usage = { repo, range, provider: views.usage?.provider };
  return updated;
}

function routePosition(): RoutePosition | undefined {
  return window.history.state?.bosunRoute;
}

function routeUrl(hash: string) {
  return `${window.location.origin}${window.location.pathname}${hash}`;
}

function writeRouteEntry(hash: string, position: RoutePosition, mode: "push" | "replace") {
  window.history[mode === "push" ? "pushState" : "replaceState"]({ bosunRoute: position }, "", routeUrl(hash));
}

function cardFromHash(hash: string) {
  // Mutant (`mutant_run_dialog_loses_card_hash`): treat a direct card link as a plain board route.
  if (TEST_MUTANT === "mutant_run_dialog_loses_card_hash") return;
  return parseProgressHash(hash)?.card ?? parseFilterHash(hash, COLUMNS)?.card;
}

function cleanupRepoFromHash(hash: string) {
  if (!hash.startsWith("#cleanup/")) return;
  try {
    return decodeURIComponent(hash.slice("#cleanup/".length));
  } catch {
    return "";
  }
}

export function BoardApp() {
  const restored = storedConnection();
  const [connection, setConnection] = createSignal<DashboardConnection | undefined>(restored);
  const [rejected, setRejected] = createSignal<{ identity: string; message: string }>();
  const initialHash = dashboardHash(window.location.hash, COLUMNS);
  let position = routePosition() ?? { trail: crypto.randomUUID(), index: 0 };
  writeRouteEntry(initialHash, position, "replace");
  const [hash, setHash] = createSignal(initialHash);
  const scopedRoute = createMemo(() => parseFilterHash(hash(), COLUMNS));
  const [visitedViews, setVisitedViews] = createSignal(rememberView({}, scopedRoute()));
  const viewHref = (view: FilterView) => filterHash({ ...visitedViews()[view], view });
  const [lastProgressRepo, setLastProgressRepo] = createSignal(parseProgressHash(hash())?.repo);
  let traversal: { position: RoutePosition; hash: string; complete: () => void } | undefined;
  let requestRoute: RequestRoute | undefined;
  let leaveRepositories: RequestLeave | undefined;
  let pageHeading!: HTMLHeadingElement;
  const progressRoute = createMemo(() => parseProgressHash(hash()));
  const progressRepo = createMemo(() => progressRoute()?.repo);
  const showModelDefaults = () => hash() === modelDefaultsHash;
  const route = createMemo(() => {
    const filtered = scopedRoute();
    if (filtered) return filtered.view;
    if (progressRoute()) return "progress";
    if (hash() === "#notifications") return "notifications";
    if (hash() === "#cleanup" || hash().startsWith("#cleanup/")) return "cleanup";
    if (hash() === "#repositories" || showModelDefaults()) return "repositories";
    return "board";
  });
  const boardActive = () => route() === "board";
  const dashboardActive = () => route() === "dashboard";
  const historyActive = () => route() === "history";
  const workspaceActive = () => boardActive() || historyActive();
  const progressCardActive = () => !!progressRoute() && cardFromHash(hash()) !== undefined;
  function setRouteHash(next: string, mode: "push" | "replace", destination?: RoutePosition) {
    if (mode === "push" && next === hash() && next === window.location.hash) return;
    position = destination ?? (mode === "push" ? { ...position, index: position.index + 1 } : position);
    writeRouteEntry(next, position, mode);
    setHash(next);
    setVisitedViews((previous) => rememberView(previous, scopedRoute()));
    const repo = parseProgressHash(next)?.repo;
    if (repo) setLastProgressRepo(repo);
  }
  const updateFilters: UpdateFilters = (filters, mode = "push") => {
    const current = scopedRoute();
    if (current && window.location.hash === hash()) setRouteHash(filterHash({ ...current, ...filters }), mode);
  };
  function navigateHash(requested: string, external = false, trigger?: HTMLElement) {
    const next = dashboardHash(requested, COLUMNS);
    const current = hash();
    let destination = external ? routePosition() : undefined;
    if (external && !destination) destination = { trail: crypto.randomUUID(), index: 0 };
    if (next === current && (external || route() === "repositories")) {
      if (external && (requested !== current || window.location.search || destination?.trail !== position.trail
        || destination?.index !== position.index)) setRouteHash(next, "replace", destination);
      return;
    }
    const delta = destination?.trail === position.trail ? destination.index - position.index : 0;
    let deferred = false;
    let reinstated = false;
    const apply: ApplyRoute = (update) => {
      const commit = () => {
        const previousView = route();
        const previousDefaults = showModelDefaults();
        batch(() => {
          setRouteHash(next, external && !reinstated ? "replace" : "push", reinstated ? undefined : destination);
          update?.();
        });
        if (cardFromHash(next) === undefined && (previousView !== route() || previousDefaults !== showModelDefaults())) {
          queueMicrotask(() => { if (hash() === next) pageHeading.focus(); });
        }
      };
      if (deferred && destination) {
        traversal = { position: destination, hash: requested, complete: commit };
        window.history.go(delta);
      } else commit();
    };
    // A popstate has already moved the browser. Undo a guarded traversal before showing
    // the prompt, then replay it on discard so both directions of history remain intact.
    const defer: DeferRoute | undefined = external ? (prompt) => {
      if (delta) {
        deferred = true;
        traversal = { position, hash: current, complete: () => prompt?.() };
        window.history.go(-delta);
      } else {
        destination = { trail: crypto.randomUUID(), index: 0 };
        writeRouteEntry(next, destination, "replace");
        position = destination;
        setRouteHash(current, "push");
        reinstated = true;
        prompt?.();
      }
    } : undefined;
    const proceed = () => requestRoute ? requestRoute(cardFromHash(next), apply, defer, trigger) : apply();
    if (leaveRepositories) leaveRepositories(proceed, defer);
    else proceed();
  }
  function followRoute(event: MouseEvent & { currentTarget: HTMLAnchorElement }) {
    if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    navigateHash(event.currentTarget.hash, false, progressRoute() ? event.currentTarget : undefined);
  }
  const updateRoute = (event: Event) => {
    const next = window.location.hash;
    const here = routePosition();
    if (traversal) {
      if (next !== traversal.hash || here?.trail !== traversal.position.trail || here.index !== traversal.position.index) return;
      const { complete } = traversal;
      traversal = undefined;
      complete();
      return;
    }
    // Native fragment navigation creates an entry outside pushState. Index it before
    // guarding the transition so declining the edit leaves its destination on Forward.
    if (event.isTrusted && next !== hash()
      && (!here || (here.trail === position.trail && here.index === position.index))) {
      writeRouteEntry(dashboardHash(next, COLUMNS), { ...position, index: position.index + 1 }, "replace");
    }
    navigateHash(window.location.hash, true);
  };
  window.addEventListener("hashchange", updateRoute);
  window.addEventListener("popstate", updateRoute);
  onCleanup(() => {
    window.removeEventListener("hashchange", updateRoute);
    window.removeEventListener("popstate", updateRoute);
  });

  return (
    <>
      <header class="dashboard-header">
        <div class="dashboard-header-inner">
          <span class="wordmark">Bosun</span>
          <Show when={connection()}>
            <nav class="dashboard-nav" aria-label="Main navigation">
              <a href={viewHref("dashboard")} data-view="dashboard" onClick={followRoute} aria-current={dashboardActive() ? "page" : undefined}>Dashboard</a>
              <a href={viewHref("board")} data-view="board" onClick={followRoute} aria-current={boardActive() ? "page" : undefined}>Kanban</a>
              <a href={progressHash(lastProgressRepo())} onClick={followRoute} aria-current={progressRoute() ? "page" : undefined}>Progress</a>
              <a href="#notifications" onClick={followRoute} aria-current={route() === "notifications" ? "page" : undefined}>Notifications</a>
              <a href={viewHref("history")} data-view="history" onClick={followRoute} aria-current={historyActive() ? "page" : undefined}>History</a>
              <a href="#repositories" onClick={followRoute} aria-current={route() === "repositories" ? "page" : undefined}>Repositories</a>
              <a href={viewHref("usage")} data-view="usage" onClick={followRoute} aria-current={route() === "usage" ? "page" : undefined}>Usage</a>
              <a href={viewHref("run-analysis")} data-view="run-analysis" onClick={followRoute} aria-current={route() === "run-analysis" ? "page" : undefined}>Run analysis</a>
              <a href="#cleanup" onClick={followRoute} aria-current={route() === "cleanup" ? "page" : undefined}>Cleanup</a>
            </nav>
          </Show>
        </div>
      </header>
      <main>
        <h1 ref={pageHeading} tabindex="-1">{dashboardActive() ? "Dashboard" : boardActive() ? "Kanban" : progressRoute() ? "Progress" : historyActive() ? "Done history" : route() === "usage" ? "Usage"
          : route() === "notifications" ? "Notifications" : route() === "cleanup" ? "Workspace cleanup"
          : showModelDefaults() ? "Model defaults" : route() === "repositories" ? "Repositories" : "Run analysis"}</h1>
        <Show when={connection()} keyed fallback={
          <ConnectionForm
            rejected={rejected()}
            connect={(value) => batch(() => {
              setRejected(undefined);
              setConnection(value);
            })}
          />
        }>
          {(current) => {
            const [visible, setVisible] = createSignal(document.visibilityState === "visible");
            const [observedRepo, setObservedRepo] = createSignal<ObservedRepository>();
            const updateVisibility = () => setVisible(document.visibilityState === "visible");
            document.addEventListener("visibilitychange", updateVisibility);
            onCleanup(() => document.removeEventListener("visibilitychange", updateVisibility));

            let remembered = current === restored;
            const acceptToken = () => {
              if (!remembered) {
                rememberConnection(current);
                remembered = true;
              }
            };
            const disconnect = () => {
              rememberConnection();
              batch(() => {
                setVisitedViews(rememberView({}, scopedRoute()));
                setLastProgressRepo(undefined);
                setConnection(undefined);
              });
            };
            const rejectToken = (message: string) => batch(() => {
              setRejected({ identity: current.identity, message });
              disconnect();
            });
            const actions = { connection: current, disconnect, acceptToken, rejectToken };
            const routeFilters = { scopedRoute, updateFilters };
            const analytics = createAnalyticsFilters(routeFilters);
            return (
              <>
                <Show when={dashboardActive()}>
                  <Dashboard {...actions} visible={visible} route={scopedRoute} updateFilters={updateFilters} />
                </Show>
                <div hidden={!workspaceActive() && !progressCardActive()}>
                  <Board {...actions} {...routeFilters} viewHref={viewHref}
                    active={workspaceActive} visible={() => visible() && (workspaceActive() || progressCardActive())} history={historyActive}
                    progressReturnHash={progressRoute() ? progressHash(progressRepo()) : undefined}
                    progressRepo={progressRepo()} timelineRequested={progressRoute()?.timeline}
                    initialCard={cardFromHash(hash())} setRouteHash={setRouteHash}
                    followRoute={followRoute}
                    registerRoute={(handler) => requestRoute = handler}
                    focusPage={() => pageHeading.focus()} />
                </div>
                <Show when={progressRoute()}>
                  <Progress {...actions} visible={() => visible() && !progressCardActive()}
                    repo={progressRepo()} followRoute={followRoute} observeRepo={setObservedRepo}
                    chooseRepo={(repo, replace) => {
                      if (replace) setRouteHash(progressHash(repo), "replace");
                      else navigateHash(progressHash(repo));
                    }} />
                </Show>
                <Show when={route() === "notifications"}>
                  <Notifications {...actions} visible={visible} observedRepo={observedRepo()} followRoute={followRoute} />
                </Show>
                <Show when={route() === "repositories"}>
                  <Repositories {...actions} showModelDefaults={showModelDefaults()} visible={visible} followRoute={followRoute}
                    preferredRepo={observedRepo()?.repo} registerLeave={(handler) => leaveRepositories = handler} />
                </Show>
                <Show when={route() === "usage"}>
                  <Usage {...actions} filters={analytics} visible={visible} />
                </Show>
                <Show when={route() === "run-analysis"}>
                  <RunAnalysis {...actions} filters={analytics} visible={visible} />
                </Show>
                <Show when={route() === "cleanup"}>
                  <Cleanup {...actions} visible={visible} requestedRepo={cleanupRepoFromHash(hash())}
                    chooseRepo={(repo) => navigateHash(cleanupHash(repo))} />
                </Show>
              </>
            );
          }}
        </Show>
      </main>
    </>
  );
}

function ConnectionForm(props: {
  rejected?: { identity: string; message: string };
  connect: (connection: DashboardConnection) => void;
}) {
  let identityField!: HTMLInputElement;
  let tokenField!: HTMLInputElement;
  onMount(() => tokenField.focus());

  return (
    <form class="connection" autocomplete="off" onSubmit={(event) => {
      event.preventDefault();
      const identity = identityField.value.trim();
      const token = tokenField.value.trim();
      if (!identity || !token) return;
      tokenField.value = "";
      props.connect({ identity, token });
    }}>
      <Show when={props.rejected}>{(rejected) => <p role="alert">{rejected().message}</p>}</Show>
      <label>
        Identity
        <input ref={identityField} value={props.rejected?.identity ?? "personal"} required />
      </label>
      <label>
        Web bearer token
        <input ref={tokenField} type="password" required />
      </label>
      <button type="submit">{props.rejected ? "Retry" : "Connect"}</button>
    </form>
  );
}

function Board(props: ConnectionActions & RoutedFilters & {
  active: () => boolean;
  visible: ReadScope["visible"];
  history: () => boolean;
  initialCard?: number;
  progressReturnHash?: string;
  progressRepo?: string;
  timelineRequested?: boolean;
  setRouteHash: (hash: string, mode: "push" | "replace") => void;
  viewHref: (view: FilterView) => string;
  followRoute: (event: MouseEvent & { currentTarget: HTMLAnchorElement }) => void;
  registerRoute: (handler?: RequestRoute) => void;
  focusPage: () => void;
}) {
  const { identity, token } = props.connection;

  const [revision, setRevision] = createSignal(0);
  const refresh = () => setRevision((value) => value + 1);
  const [repositories, setRepositories] = createSignal<string[]>();
  const routeRepo = createMemo(() => props.scopedRoute()?.repo);
  const repo = createMemo(() => {
    const name = routeRepo();
    return props.active() && name && repositories()?.includes(name) ? name : "";
  });
  const [query, setQuery] = createSignal("");
  const [historyQuery, setHistoryQuery] = createSignal("");
  const label = createMemo(() => props.scopedRoute()?.label);
  // A bookmarked run read uses its repository while the catalog is still loading.
  const pageRepo = () => label() ? routeRepo() : repo() || undefined;
  const [labelInput, setLabelInput] = createSignal(label() ?? "");
  createEffect(() => {
    props.history();
    setLabelInput(label() ?? "");
  });
  const archived = createMemo(() => !!props.scopedRoute()?.archived);
  const columnChoice = createMemo(() => props.scopedRoute()?.column);
  const returnHash = () => props.progressReturnHash ?? filterHash({ ...props.scopedRoute()!, card: undefined });
  const detailHash = (card: number, omitLabel = false) => {
    if (props.progressReturnHash) return `${props.progressReturnHash}/card-${card}`;
    const view = props.history() ? "history" : "board";
    // Mutant (`mutant_follow_filter_drops_on_card_open`): opening a card loses its view filters.
    if (TEST_MUTANT === "mutant_follow_filter_drops_on_card_open") return filterHash({ view, card });
    const hash = filterHash({ ...props.scopedRoute(), view, card, repo: repo() || undefined, label: omitLabel ? undefined : label() });
    // Mutant (`mutant_follow_filter_persists_sensitive_scope`): serialize tab-local text in a card link.
    if (TEST_MUTANT === "mutant_follow_filter_persists_sensitive_scope") {
      const text = props.history() ? historyQuery() : query();
      if (text) return `${hash}${hash.includes("?") ? "&" : "?"}search=${encodeURIComponent(text)}`;
    }
    return hash;
  };
  const viewport = window.matchMedia(WIDE_BOARD);
  const [compact, setCompact] = createSignal(!viewport.matches);
  const [compactCards, setCompactCards] = createSignal(false);
  const [dragColumn, setDragColumn] = createSignal<string>();
  const status = () => dragColumn() ?? columnChoice() ?? (compact() ? COLUMNS[0] : "");
  const initialCard = props.initialCard;
  const [visits, setVisits] = createSignal<DetailVisit[]>(initialCard === undefined ? [] : [{ card: initialCard }]);
  const activeVisit = () => visits().at(-1);
  const selected = () => activeVisit()?.card;
  const [draft, setDraft] = createSignal<CardDraft>();
  const creating = () => draft()?.kind === "new";
  const dialogOpen = () => creating() || selected() !== undefined;
  const [pending, setPending] = createSignal<{ apply: () => void; focus?: HTMLElement }>();
  const [historyAction, setHistoryAction] = createSignal<HistoryAction>();
  const [historyNotice, setHistoryNotice] = createSignal<WriteNotice>();
  const [busy, setBusy] = createSignal(false);
  const [feedback, setFeedback] = createSignal<WriteNotice>();
  const [uncertainCreate, setUncertainCreate] = createSignal(false);
  const [rejectedAccess, setRejectedAccess] = createSignal<string>();
  const scope: ReadScope = {
    connection: props.connection, revision, visible: () => props.visible() && !rejectedAccess(),
    acceptToken: () => { if (!rejectedAccess()) props.acceptToken(); }, rejectToken,
  };
  const lifetime = new AbortController();
  let hasSession = false;
  let dialog: HTMLDialogElement | undefined;
  let lastDialogFocus: HTMLElement | undefined;
  let rootTrigger: HTMLElement | undefined;
  let keepButton!: HTMLButtonElement;
  let cancelArchive!: HTMLButtonElement;
  let filter!: HTMLSelectElement;
  let search!: HTMLInputElement;
  let historySearch!: HTMLInputElement;
  let runLabelField!: HTMLInputElement;
  let statusControl: HTMLSelectElement | undefined;
  const columnHeadings = new Map<string, HTMLHeadingElement>();
  onMount(() => { if (props.active() && !dialogOpen()) filter.focus(); });
  props.registerRoute((card, apply, defer, trigger) => {
    const previousProgressRepo = props.progressRepo;
    requestLeave(() => apply(() => {
      cancelHistoryAction();
      if (card === undefined) closeDialog();
      else if (card !== selected() || props.progressRepo !== previousProgressRepo) showCard(card, trigger);
      else if (draft()) endEdit();
    }), defer);
  });
  onCleanup(() => {
    props.registerRoute();
    lifetime.abort();
  });

  createEffect(() => {
    if (pending()) keepButton.focus();
  });

  createEffect(() => {
    if (historyAction()) cancelArchive.focus();
  });

  createEffect(() => {
    if (draft()?.dirty() || (dialogOpen() && busy())) preventUnload();
  });

  function focusColumn() {
    if (props.history()) {
      historySearch.focus();
      return;
    }
    const control = compact() ? statusControl : columnHeadings.get(status() || COLUMNS[0]);
    (control?.isConnected ? control : filter).focus();
  }

  function rejectToken(message: string) {
    if (!draft()) {
      props.rejectToken(message);
      return;
    }
    // A rejected credential cannot authorize another write. Keep the form available until dismissal.
    rememberConnection();
    batch(() => {
      setRejectedAccess(message);
      setFeedback({ error: message, findings: [] });
    });
  }

  function finishRejectedConnection() {
    const message = rejectedAccess();
    if (message) props.rejectToken(message);
  }

  function focusDialog(target?: HTMLElement) {
    if (!dialog?.open) return;
    if (target && dialog.contains(target) && !target.closest("[hidden]") && !target.matches(":disabled")) target.focus();
    else dialog.querySelector<HTMLElement>("[data-dialog-initial]:not([hidden] *)")?.focus();
  }

  function requestLeave(apply: () => void, defer?: DeferRoute) {
    if (dialogOpen() && busy()) {
      defer?.();
      return;
    }
    // Mutant (`mutant_run_dialog_discards_dirty`): take the same path as a clean dialog.
    if (draft()?.dirty() && TEST_MUTANT !== "mutant_run_dialog_discards_dirty") {
      const prompt = () => setPending({ apply, focus: pending()?.focus ?? lastDialogFocus });
      if (defer) defer(prompt);
      else prompt();
    } else {
      apply();
    }
  }

  function keepEditing() {
    const focus = pending()?.focus;
    setPending(undefined);
    focusDialog(focus ?? dialog?.querySelector<HTMLElement>(".editor input") ?? undefined);
  }

  function discardChanges() {
    const transition = pending();
    if (!transition) return;
    setPending(undefined);
    transition.apply();
  }

  function closeDialog(focusHistory = false) {
    if (!dialogOpen()) return;
    const trigger = focusHistory ? undefined : rootTrigger;
    rootTrigger = undefined;
    batch(() => {
      setDraft(undefined);
      setVisits([]);
      setFeedback(undefined);
      setHistoryAction(undefined);
    });
    finishRejectedConnection();
    queueMicrotask(() => {
      if (!filter.isConnected || dialogOpen()) return;
      if (trigger?.isConnected && !trigger.closest("[hidden]") && !trigger.matches(":disabled")) trigger.focus();
      else if (props.active()) focusColumn();
      else if (props.progressReturnHash) props.focusPage();
    });
  }

  function dismissDialog() {
    if (historyAction()) {
      cancelHistoryAction();
      return;
    }
    if (pending()) {
      keepEditing();
      return;
    }
    requestLeave(() => {
      if (selected() !== undefined) props.setRouteHash(returnHash(), "replace");
      closeDialog();
    });
  }

  function cancelHistoryAction() {
    const action = historyAction();
    if (!action || busy()) return;
    setHistoryAction(undefined);
    queueMicrotask(() => {
      if (!historyAction()) focusDialog(action.trigger);
    });
  }

  async function confirmHistoryAction() {
    const action = historyAction();
    if (!action || busy()) return;
    await write("card.archive", action.params, () => finishHistoryAction({
      message: action.params.archived ? "Card archived." : "Card restored to Done.", findings: [],
    }));
    if (historyAction() === action) cancelHistoryAction();
  }

  function finishHistoryAction(notice: WriteNotice) {
    props.setRouteHash(returnHash(), "replace");
    closeDialog(true);
    setHistoryNotice(notice);
    history.retry();
  }

  function changeBoardFilters(filters: ViewFilters, resetSearch = false, focus?: HTMLElement) {
    requestLeave(() => batch(() => {
      if (selected() !== undefined) props.setRouteHash(returnHash(), "replace");
      closeDialog();
      setFeedback(undefined);
      setDragColumn(undefined);
      const inHistory = props.history();
      if (resetSearch) {
        (inHistory ? setHistoryQuery : setQuery)("");
        setLabelInput("");
      }
      props.updateFilters(filters);
      const control = resetSearch ? (inHistory ? historySearch : search) : focus;
      if (control) queueMicrotask(() => control.focus());
    }));
  }

  function showCard(card: number, trigger?: HTMLElement) {
    if (rejectedAccess()) {
      finishRejectedConnection();
      return;
    }
    rootTrigger = trigger;
    batch(() => {
      setDraft(undefined);
      setFeedback(undefined);
      setVisits([{ card }]);
    });
  }

  function openCard(card: number, trigger: HTMLButtonElement) {
    if (selected() === card) return;
    requestLeave(() => batch(() => {
      props.setRouteHash(detailHash(card), dialogOpen() ? "replace" : "push");
      showCard(card, trigger);
    }));
  }

  function endEdit() {
    batch(() => {
      setDraft(undefined);
      setFeedback(undefined);
    });
    finishRejectedConnection();
    queueMicrotask(() => focusDialog(dialog?.querySelector<HTMLElement>(".preview:not([hidden]) .edit-card") ?? undefined));
  }

  function openDependency(card: number, trigger: HTMLElement) {
    if (card === selected()) return;
    // Mutant (`mutant_web_dependency_visible_only`): refuse IDs outside the visible list.
    if (TEST_MUTANT === "mutant_web_dependency_visible_only"
      && !columns.some((column) => (!compact() || column.name === status()) && column.ids().includes(card))) return;
    requestLeave(() => batch(() => {
      setDraft(undefined);
      setFeedback(undefined);
      setVisits((previous) => [...previous, { card, trigger }]);
      // Mutant (`mutant_more_blocker_chain_drops_filter`): following a blocker loses the run label.
      props.setRouteHash(detailHash(card, TEST_MUTANT === "mutant_more_blocker_chain_drops_filter"), "replace");
      finishRejectedConnection();
    }));
  }

  function backToPreviousCard() {
    requestLeave(() => batch(() => {
      const trigger = activeVisit()?.trigger;
      setDraft(undefined);
      setFeedback(undefined);
      setVisits((previous) => previous.slice(0, -1));
      const card = selected();
      if (card !== undefined) props.setRouteHash(detailHash(card), "replace");
      finishRejectedConnection();
      queueMicrotask(() => focusDialog(trigger));
    }));
  }

  function updateViewport() {
    const focused = document.activeElement;
    setCompact(!viewport.matches);
    if (!dialogOpen() && focused?.closest("[hidden]")) focusColumn();
  }

  viewport.addEventListener("change", updateViewport);
  onCleanup(() => viewport.removeEventListener("change", updateViewport));

  const writeSignal = () => AbortSignal.any([lifetime.signal, AbortSignal.timeout(WRITE_TIMEOUT_MS)]);
  const write: SubmitWrite = async (method, params, saved, intent, prepare) => {
    if (busy()) return;
    setBusy(true);
    setFeedback(undefined);
    let submitted = false;
    try {
      if (!hasSession) {
        const signal = writeSignal();
        await openBoardSession(token, intent ? AbortSignal.any([signal, intent]) : signal);
        if (intent?.aborted) return;
        hasSession = true;
      }
      if (intent?.aborted || prepare?.() === false) return;
      submitted = true;
      const result = await boardWrite(props.connection, method, params, writeSignal());
      if (lifetime.signal.aborted || intent?.aborted) return;
      if (method === "card.place") return result;
      batch(() => {
        saved?.();
        if (method === "card.archive") return;
        refresh();
        if ("warnings" in result && result.warnings.length) {
          setFeedback({ findings: result.warnings });
        }
      });
      return result;
    } catch (failure) {
      if (lifetime.signal.aborted) return;
      if (failure instanceof RpcFailure && failure.unauthorized) {
        rejectToken(failure.message);
      } else if (intent?.aborted) {
        return;
      } else if (failure instanceof WriteFailure) {
        if (failure.sessionExpired) hasSession = false;
        if (method === "card.new" && failure.outcomeUnknown) setUncertainCreate(true);
        const notice = { error: failure.message, findings: failure.findings };
        if (method === "card.archive" && submitted && (failure instanceof HistoryConflict || failure.outcomeUnknown)) {
          batch(() => finishHistoryAction(notice));
        } else setFeedback(notice);
      } else {
        if (method === "card.new") setUncertainCreate(true);
        setFeedback({ error: "The write outcome is unknown. Refresh the board before submitting again.", findings: [] });
      }
    } finally {
      if (!lifetime.signal.aborted) batch(() => {
        if (submitted && method === "card.place") list.retry();
        setBusy(false);
      });
    }
  };

  const term = createMemo(() => query().trim());
  const historyTerm = createMemo(() => historyQuery().trim());
  // Mutant (`mutant_web_search_partial_id`): fetch candidates for a partial numeric match.
  const partialId = createMemo(() => TEST_MUTANT === "mutant_web_search_partial_id"
    ? /^(?:c-)?(\d+)$/i.exec(term())?.[1] : undefined);
  const boardQueries = createMemo(() => {
    const filters = { identity, repo: pageRepo(), search: partialId() ? undefined : term() || undefined, label: label() };
    const queries: PageQuery[] = COLUMNS.map((column) => column === "Done"
      ? { key: column, params: { ...(filters.label ? filters : { identity }), column, limit: RECENT_DONE, include_repositories: true }, paged: false }
      : { key: column, params: { ...filters, column, limit: PAGE_SIZE } });
    // The usual Done column intersects repository and search matches with the recent window.
    if (!filters.label && (filters.repo || filters.search)) {
      queries.push({ key: MATCHING_DONE, params: { ...filters, column: "Done", limit: RECENT_DONE }, paged: false });
    }
    return queries;
  });
  const list = createBoardPages({ ...scope, visible: () => scope.visible() && props.active() && !props.history() }, boardQueries);
  const historyQueries = createMemo(() => [{
    key: "history", params: {
      identity, column: archived() ? undefined : "Done", archived: archived() || undefined,
      repo: pageRepo(), search: historyTerm() || undefined, label: label(), limit: PAGE_SIZE, include_repositories: true,
    },
  }]);
  const history = createBoardPages({ ...scope, visible: () => scope.visible() && props.history() }, historyQueries);
  createEffect(() => {
    historyQueries();
    setHistoryNotice(undefined);
  });
  const historyPage = () => history.page("history");
  const historyIds = createMemo(() => historyPage()?.rows.map((row) => row.card) ?? []);
  const historyCards = createMemo(() => new Map(historyPage()?.rows.map((row) => [row.card, row])));
  const cards = createMemo(() => {
    const matching = list.page(MATCHING_DONE);
    const matchedIds = matching ? new Set(matching.rows.map((row) => row.card)) : undefined;
    const current = new Map<number, CardPageRow>();
    for (const name of COLUMNS) {
      const page = list.page(name);
      if (!page) continue;
      for (const row of name === "Done" ? page.rows.slice(0, RECENT_DONE) : page.rows) {
        if (name !== "Done" || !matchedIds || matchedIds.has(row.card)) current.set(row.card, row);
      }
    }
    return current;
  });
  const [allCards, setAllCards] = createSignal<ReadonlyMap<number, CardListRow>>(new Map());
  const columns = COLUMNS.map((name) => ({
    name,
    // A card can move between two independent column reads. Render its chosen row once.
    ids: createMemo(() => (list.page(name)?.rows ?? [])
      .filter((row) => cards().get(row.card) === row && (!partialId() || String(row.card).includes(partialId()!)))
      .map((row) => row.card)),
    total: () => (name === "Done" ? list.page(MATCHING_DONE) : undefined)?.total ?? list.page(name)?.total ?? 0,
  }));
  const dragScope = () => props.active() && scope.visible() && !props.history() && !dialogOpen()
    ? boardQueries() : undefined;
  const [placementFocus, setPlacementFocus] = createSignal<{
    scope: PageQuery[];
    snapshot?: Date;
    card: number;
    column: string;
    trigger: HTMLButtonElement;
    recovery?: boolean;
  }>();
  let dragSurface!: HTMLDivElement;
  let cancelPlacement!: HTMLButtonElement;

  function focusPlacement(card: number, column: string, trigger: HTMLButtonElement, recovery = false) {
    const scope = dragScope();
    queueMicrotask(() => {
      if (!scope || scope !== dragScope()) return;
      const heading = columnHeadings.get(status() || column);
      const fallback = compact() && statusControl && !statusControl.disabled ? statusControl : heading ?? filter;
      const focused = document.activeElement;
      if (focused !== document.body && focused !== trigger && focused !== statusControl
        && focused !== heading && !focused?.closest(".drag-controls, .placement-confirmation")) return;
      const button = dragSurface.querySelector<HTMLButtonElement>(
        `[data-drop-column]:not([hidden]) [data-drop-card="${card}"] > .card:enabled`,
      );
      (button ?? fallback).focus();
      if (recovery) {
        if (button) drag.announce("");
        else {
          const label = fallback === statusControl ? "the Status filter" : fallback === filter ? "the Repository filter"
            : `the ${heading?.textContent?.trim()} column heading`;
          drag.announce(`Focus is on ${label}.`);
        }
      }
    });
  }

  function recoverPlacement(card: number, column: string, trigger: HTMLButtonElement) {
    // Mutant (`mutant_next_web_drag_loses_focus_after_conflict`): leave focus on the discarded gesture.
    if (TEST_MUTANT === "mutant_next_web_drag_loses_focus_after_conflict") return;
    const scope = dragScope();
    if (!scope) return;
    setPlacementFocus({ scope, snapshot: list.updatedAt(), card, column, trigger, recovery: true });
    focusPlacement(card, column, trigger, true);
  }

  createEffect(() => {
    const pending = placementFocus();
    if (!pending) return;
    if (pending.scope !== dragScope()) setPlacementFocus(undefined);
    else if (pending.snapshot !== list.updatedAt()) {
      setPlacementFocus(undefined);
      focusPlacement(pending.card, pending.column, pending.trigger, pending.recovery);
    } else if (list.error()) {
      focusPlacement(pending.card, pending.column, pending.trigger, pending.recovery);
    }
  });

  const drag = createBoardDrag({
    scope: dragScope,
    enabled: () => !!list.data() && !list.loading() && !list.error() && !busy(),
    compact, setStatus: setDragColumn, label: columnLabel,
    row: (card) => cards().get(card),
    rows: (name) => (columns.find((column) => column.name === name)?.ids() ?? []).map((card) => cards().get(card)!),
    hasMore: (name) => !!list.page(name)?.next_cursor,
    loadMore: (name) => {
      if (!list.canLoadMore(name) || list.pageError(name)) return false;
      void list.loadMore(name);
      return true;
    },
    observe: async (row, intent) => {
      const signal = AbortSignal.any([intent, writeSignal()]);
      const detail = await boardRpc(props.connection, "card.show", { identity, card: row.card }, signal);
      signal.throwIfAborted();
      if (!samePlacementRow(row, detail) || !detail.placement_guard || detail.archived_ms != null
        || detail.closed_ms != null || detail.link?.state === "closed"
        || (detail.state && !["ready", "cancelled", "needs_you"].includes(detail.state))) {
        throw new Error(`C-${row.card} changed or is unavailable for placement.`);
      }
      return detail.placement_guard;
    },
    preview: (request, intent) => boardRpc(props.connection, "card.ready_preview", { identity, ...request },
      AbortSignal.any([intent, writeSignal()])),
    readFailed: (failure, source, trigger) => {
      if (failure instanceof RpcFailure && failure.unauthorized) rejectToken(failure.message);
      else {
        const reason = failure instanceof Error && failure.name === "Error"
          ? failure.message : "Could not verify the card or anchor.";
        setFeedback({ error: `${reason} Wait for the board to refresh, then start the move again.`, findings: [] });
        recoverPlacement(source.card, source.column, trigger);
        list.retry();
      }
    },
    save: async (request, intent, trigger, prepare) => {
      const scope = dragScope();
      if (!scope) return false;
      const result = await write("card.place", { identity, ...request }, undefined, intent, prepare);
      if (!result || intent.aborted) return false;
      const column = request.column;
      setPlacementFocus({ scope, snapshot: list.updatedAt(), card: request.card, column, trigger });
      if (compact() || columnChoice()) props.updateFilters({ column }, "replace");
      focusPlacement(request.card, column, trigger);
      setFeedback({ message: `Placed C-${request.card} in ${request.column}.`, findings: result.warnings });
      return true;
    },
    recover: recoverPlacement,
    focus: focusPlacement,
  });
  const filteredColumn = () => compact() ? status() : drag.active() ? undefined : columnChoice();
  const columnVisible = (name: string) => !filteredColumn() || name === filteredColumn();
  const partialDestination = () => {
    const name = drag.target()?.column;
    return name && list.page(name)?.next_cursor ? columns.find((column) => column.name === name) : undefined;
  };
  const shown = createMemo(() => columns.reduce((count, column) =>
    columnVisible(column.name) ? count + column.ids().length : count, 0));
  const available = createMemo(() => columns.reduce((count, column) =>
    columnVisible(column.name) ? count + column.total() : count, 0));

  createEffect(() => {
    const names = (props.history() ? historyPage() : list.page("Done"))?.repositories;
    if (names) setRepositories(names.filter(scopeName));
  });
  createEffect(() => {
    const name = props.scopedRoute()?.repo;
    const names = repositories();
    if (props.active() && name && names && !names.includes(name)) props.updateFilters({ repo: undefined }, "replace");
  });
  createEffect(() => {
    columnChoice();
    repo();
    props.active();
    setDragColumn(undefined);
  });
  createEffect(() => {
    if (!repo() && !term() && !label() && list.data()) setAllCards(cards());
  });

  function dependencyRow(card: number) {
    const current = props.history() ? historyCards().get(card) : cards().get(card);
    if (current || !repo()) return current;
    // Only use the last board-wide snapshot for rows outside the current repository.
    const known = allCards().get(card);
    return known?.repo === repo() ? undefined : known;
  }

  function clearSearch() {
    setQuery("");
    search.focus();
  }

  return (
    <>
      <div class="toolbar board-toolbar" classList={{ "kanban-toolbar": !props.history() }} hidden={!props.active()}>
        <div class="board-filters">
          <label>
            Repository
            <select ref={filter} value={repo()} disabled={busy()} onChange={(event) => {
              const value = event.currentTarget.value;
              event.currentTarget.value = repo();
              changeBoardFilters({ repo: value || undefined });
            }}>
              <option value="">All repositories</option>
              <For each={repositories()}>{(name) => <option value={name} selected={name === repo()}>{name}</option>}</For>
            </select>
          </label>
          <label class="status-picker" hidden={props.history()}>
            Status
            <select ref={statusControl} value={status()} disabled={busy()} onChange={(event) => {
              const value = event.currentTarget.value;
              event.currentTarget.value = status();
              if (drag.active()) drag.cancel();
              changeBoardFilters({ column: value || undefined });
            }}>
              <Show when={!compact()}><option value="" selected={!status()}>All columns</option></Show>
              <For each={columns}>{(column) => (
                <option value={column.name} selected={column.name === status()}>{columnLabel(column.name)}{list.data() ? ` (${column.total()})` : ""}</option>
              )}</For>
            </select>
          </label>
          <label class="kanban-search-filter" hidden={props.history()}>
            Search cards
            <input ref={search} type="search" placeholder="Title, C-12, or 12" value={query()}
              onInput={(event) => setQuery(event.currentTarget.value)} />
          </label>
          <Show when={props.history()}>
            <label>
              Search history
              <input ref={historySearch} type="search" placeholder="Title, C-12, or 12" value={historyQuery()}
                onInput={(event) => setHistoryQuery(event.currentTarget.value)} />
            </label>
            <label class="archive-filter">
              <input type="checkbox" checked={archived()} disabled={busy()} onChange={(event) => {
                const value = event.currentTarget.checked;
                event.currentTarget.checked = archived();
                changeBoardFilters({ archived: value });
              }} />
              Archived
            </label>
          </Show>
          <form class="run-label-filter" onSubmit={(event) => {
            event.preventDefault();
            changeBoardFilters({ label: labelInput() || undefined }, false, runLabelField);
          }}>
            <label>
              Run label
              <input ref={runLabelField} type="text" value={labelInput()} disabled={busy()}
                onInput={(event) => setLabelInput(event.currentTarget.value)} />
            </label>
            <button type="submit" disabled={busy()}>Apply label</button>
            <Show when={label()}>
              <button type="button" disabled={busy()}
                onClick={() => changeBoardFilters({ label: undefined }, false, runLabelField)}>Clear label</button>
            </Show>
          </form>
        </div>
        <div class="board-actions">
          <Show when={props.scopedRoute()?.repo || columnChoice() || label() || (props.history() ? archived() || historyQuery() : query())}>
            <button type="button" disabled={busy()}
              onClick={() => changeBoardFilters({ repo: undefined, column: undefined, archived: undefined, label: undefined }, true)}>
              {props.history() ? "Reset history filters" : "Reset filters"}
            </button>
          </Show>
          <button class="primary-action" type="button" aria-haspopup="dialog" hidden={props.history()} disabled={busy() || creating()}
            onClick={(event) => {
              const trigger = event.currentTarget;
              requestLeave(() => batch(() => {
                if (rejectedAccess()) { finishRejectedConnection(); return; }
                if (selected() !== undefined) props.setRouteHash(returnHash(), "replace");
                rootTrigger = trigger;
                setVisits([]);
                setFeedback(undefined);
                setUncertainCreate(false);
                setDraft(newDraft("new", { title: "", body: "", repo: repo() }));
              }));
            }}>New card</button>
          <span class="refresh-control">
            {/* Mutant (`mutant_run_board_refresh_name`): drop the icon button's accessible name. */}
            <button class="icon-button" type="button" disabled={busy()} onClick={refresh}
              aria-label={TEST_MUTANT === "mutant_run_board_refresh_name" ? undefined
                : props.history() ? "Refresh history" : "Refresh board"}>
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"
                stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <path d="M20 10a8 8 0 0 0-13.7-4.7L4 8m0-5v5h5m-5 6a8 8 0 0 0 13.7 4.7L20 16m0 5v-5h-5" />
              </svg>
            </button>
            <span class="refresh-tooltip" aria-hidden="true">{props.history() ? "Refresh history" : "Refresh board"}</span>
          </span>
        </div>
        <div class="board-account">
          <span class="identity">Identity <strong>{identity}</strong></span>
          <button type="button" disabled={busy()} onClick={() => requestLeave(() => {
            if (selected() !== undefined) props.setRouteHash(returnHash(), "replace");
            props.disconnect();
          })}>Change connection</button>
        </div>
      </div>

      <Show when={props.active() && !dialogOpen()}><WriteFeedback notice={feedback()} /></Show>

      <div class="board-layout" classList={{
        compact: compact(), filtered: !!filteredColumn(), dragging: !!drag.active(), "compact-cards": compactCards(),
      }} hidden={!props.active() || props.history()}
        ref={(element) => { dragSurface = element; drag.surface(element); }}
        on:lostpointercapture={drag.lostCapture}>
        <div class="board-list">
          <span id="placement-instructions" class="sr-only">
            Space picks up the card. Use Up and Down to position it, Left and Right to change columns,
            Home and End to reach the first and last loaded slots, Enter or Space to drop, and Escape to cancel.
          </span>
          <Show when={drag.active()}>
            <div class="drag-controls" tabindex="-1" ref={drag.controls} aria-label="Card placement">
              <p>
                <strong>Moving #{drag.active()?.source.card}</strong>
                <Show when={partialDestination()}>{(column) => (
                  <span class="drag-count">{" · "}{column().ids().length} of {column().total()} loaded</span>
                )}</Show>
                <Show when={drag.active()?.keyboard}>
                  {" · "}Arrow keys to move, Enter to drop, Esc to cancel
                </Show>
              </p>
              <p class="drag-destination" aria-hidden="true">
                {drag.target() ? drag.describe(drag.target()!) : drag.announcement()}
              </p>
              <Show when={compact()}>
                <div class="drag-tabs" role="group" aria-label="Drop destinations">
                  <For each={columns}>{(column) => (
                    <span data-drag-tab={column.name} aria-disabled={!drag.permits(column.name)}
                      classList={{ "drop-allowed": drag.permits(column.name), "drop-denied": !drag.permits(column.name),
                        "drop-hover": drag.hovered() === column.name, "current-destination": status() === column.name }}>
                      {columnLabel(column.name)}
                    </span>
                  )}</For>
                </div>
              </Show>
            </div>
          </Show>
          <div class="board-summary">
            <Show when={list.data()}>
              <p class="shown-count" role="status">Showing {shown()} of {available()} {available() === 1 ? "card" : "cards"}</p>
              <button class="card-density" type="button" aria-pressed={compactCards()} aria-controls="kanban-columns"
                disabled={busy() || !!drag.active()} onClick={() => setCompactCards(!compactCards())}>Compact cards</button>
            </Show>
            <ReadStatus updatedAt={list.updatedAt()} error={list.error()} retry={list.retry} />
            <PageRestart state={list.restart()} loading={list.loading()} />
          </div>
          <Show when={list.data()} fallback={
            <Show when={!list.error()}><p role="status">Loading board…</p></Show>
          }>
            <Show when={shown() === 0 && !drag.active()}>
              <div class="empty-results">
                <p>{term() || label() ? "No matching cards." : "No cards to show."}</p>
                <Show when={term()}><button type="button" onClick={clearSearch}>Clear search</button></Show>
                <a href={props.viewHref("history")} onClick={props.followRoute}>Search history</a>
              </div>
            </Show>
            <div id="kanban-columns" class="columns" role="region" aria-label="Board columns">
              <For each={columns}>{(column) => {
                const slug = column.name.toLowerCase().replaceAll(" ", "-");
                const heading = `column-${slug}`;
                const destination = () => drag.target();
                const showRecent = () => column.name === "Verify" && repo() && !column.total() && !drag.active();
                return (
                  <section class="column" aria-labelledby={heading} data-column={slug} data-drop-column={column.name}
                    classList={{
                      "selected-column": status() === column.name,
                      "drop-allowed": drag.permits(column.name),
                      "drop-denied": !!drag.active() && !drag.permits(column.name),
                      "drop-hover": drag.hovered() === column.name,
                      "drop-destination": destination()?.column === column.name,
                    }} hidden={!columnVisible(column.name)}>
                    <div class="column-header">
                      <h2 id={heading} tabindex="-1" ref={(element) => columnHeadings.set(column.name, element)}>
                        {columnLabel(column.name)}
                      </h2>
                      <span class="column-count">{column.ids().length} of {column.total()}</span>
                    </div>
                    <Show when={(!compact() || drag.active() || showRecent()) && !column.ids().length}>
                      <p class="column-empty" classList={{
                        "drop-empty": destination()?.column === column.name && destination()?.type === "top",
                      }}>No cards<Show when={showRecent()}>
                        {" · "}<a href={progressHash(repo())} onClick={props.followRoute}>{RECENT_VERIFICATIONS}</a>
                      </Show></p>
                    </Show>
                    <ul class="column-cards" hidden={!column.ids().length}>
                      <For each={column.ids()}>{(card) => {
                        const row = () => cards().get(card);
                        const hasGrip = placementSource(column.name);
                        const indicator = () => {
                          const placement = destination();
                          return placement?.column === column.name && "anchor" in placement && placement.anchor.card === card && placement.type;
                        };
                        return (
                          <li class="card-item" data-drop-card={card} classList={{
                            "drag-source": drag.active()?.source.card === card,
                            "drop-before": indicator() === "before", "drop-after": indicator() === "after",
                          }}>
                            <button class="card" classList={{ "can-drag": hasGrip }} type="button"
                              aria-haspopup="dialog" aria-pressed={selected() === card} disabled={busy()}
                              aria-labelledby={`card-${card}-heading`}
                              aria-describedby={`card-${card}-context${hasGrip ? " placement-instructions" : ""}`}
                              aria-keyshortcuts={hasGrip ? "Space" : undefined}
                              onPointerDown={(event) => drag.pointerDown(event, row())}
                              onKeyDown={(event) => drag.pickUpKey(event, row())}
                              onClick={(event) => openCard(card, event.currentTarget)}>
                              <span class="card-heading" id={`card-${card}-heading`}>
                                <span class="card-id">#{card}</span>{" "}{row()?.title}
                              </span>
                              <span class="card-context" id={`card-${card}-context`}>
                                <span class="card-repository">{row()?.repo ?? "Inbox"}</span>{" "}
                                <CardLabels labels={row()?.labels ?? []} />
                              </span>
                              <Show when={hasGrip}><span class="drag-grip" aria-hidden="true" title="Drag to place">⠿</span></Show>
                            </button>
                          </li>
                        );
                      }}</For>
                    </ul>
                    {column.name === "Done" ? (
                      <a class="history-link" href={props.viewHref("history")} onClick={props.followRoute}>View Done history</a>
                    ) : (
                      <PageActions label={columnLabel(column.name)} pages={list} pageKey={column.name} />
                    )}
                  </section>
                );
              }}</For>
            </div>
          </Show>
        </div>
        <div class="sr-only drag-announcement" role="status" aria-atomic="true">{drag.announcement()}</div>
      </div>
      <Show when={props.history()}>
        <section class="done-history" aria-label="History results">
          <WriteFeedback notice={historyNotice()} />
          <div class="board-summary">
            <Show when={historyPage()}>{(page) => (
              <p class="shown-count" role="status">Showing {historyIds().length} of {page().total} {page().total === 1 ? "card" : "cards"}</p>
            )}</Show>
            <ReadStatus updatedAt={history.updatedAt()} error={history.error()} retry={history.retry} />
            <PageRestart state={history.restart()} loading={history.loading()} />
          </div>
          <Show when={historyPage()} fallback={
            <Show when={!history.error()}><p role="status">Loading history…</p></Show>
          }>
            <Show when={historyIds().length} fallback={
              <div class="empty-results">
                <p>{historyTerm() || label() ? "No matching cards." : archived() ? "No archived cards." : "No completed cards."}</p>
                <a href={props.viewHref("board")} onClick={props.followRoute}>Back to board</a>
              </div>
            }>
              <ul class="column-cards">
                <For each={historyIds()}>{(card) => {
                  const row = () => historyCards().get(card)!;
                  return (
                    <li class="card-item">
                      <button class="card" type="button" aria-haspopup="dialog" aria-pressed={selected() === card} disabled={busy()}
                        aria-labelledby={`history-card-${card}-heading`} aria-describedby={`history-card-${card}-context`}
                        onClick={(event) => openCard(card, event.currentTarget)}>
                        <span class="card-heading" id={`history-card-${card}-heading`}>
                          <span class="card-id">#{card}</span>{" "}{row().title}
                        </span>
                        <span class="card-context" id={`history-card-${card}-context`}>
                          {row().repo ?? "Inbox"}{archived() ? ` · ${columnLabel(row().column)} · Archived` : ""}
                          <CardLabels labels={row().labels} />
                        </span>
                      </button>
                    </li>
                  );
                }}</For>
              </ul>
            </Show>
            <PageActions label="history" pages={history} pageKey="history" />
          </Show>
        </section>
      </Show>
      <Show when={props.active() && drag.confirmation()}>
        <CardDialog label="placement-heading" description="placement-description" dismiss={drag.cancel}
          initialFocus={() => cancelPlacement.focus()}>
          <div class="placement-confirmation">
            <h2 id="placement-heading">Move to Ready?</h2>
            <p id="placement-description">{drag.describe(drag.confirmation()!)}</p>
            <Show when={drag.preview()} fallback={<p role="status">Loading Ready preview…</p>}>
              {(preview) => <>
                <p><strong>C-{preview().card} {preview().title}</strong> · {preview().repo}</p>
                <dl class="run-facts">
                  <dt>Primary preset</dt><dd>{preview().preset ?? "Unavailable"}</dd>
                  <dt>Provider</dt><dd>{preview().provider ?? "Unavailable"}</dd>
                  <dt>Model</dt><dd>{preview().model ?? "Unavailable"}</dd>
                  <dt>Effort</dt><dd>{preview().effort ?? "Unavailable"}</dd>
                  <dt>Wall cap</dt><dd>{preview().wall_seconds == null ? "Unavailable" : `${preview().wall_seconds} s`}</dd>
                  <dt>Token cap</dt><dd>{preview().token_eqv == null ? "Unavailable" : `${preview().token_eqv} eqv`}</dd>
                </dl>
                <p>The primary preset is the configured choice. The run may use a fallback, and turn settings may differ.</p>
                <Show when={preview().findings.length || preview().unresolved_dependencies.length}>
                  <ul class="ready-preview-reasons" aria-label="Known admission reasons">
                    <For each={preview().findings}>{(finding) =>
                      <li><strong>{finding.severity === "warning" ? "Warning" : "Error"}</strong> · {finding.message}</li>
                    }</For>
                    <For each={preview().unresolved_dependencies}>{(card) =>
                      <li>Unresolved dependency C-{card}</li>
                    }</For>
                  </ul>
                </Show>
                <Show when={preview().reasons_truncated}><p>Some reasons were shortened or omitted.</p></Show>
              </>}
            </Show>
            <div class="card-actions">
              <button ref={cancelPlacement} type="button" onClick={drag.cancel}>Cancel</button>
              <button class="primary-action" type="button" disabled={!drag.preview()} onClick={drag.confirm}>Confirm move to Ready</button>
            </div>
          </div>
        </CardDialog>
      </Show>

      <Show when={dialogOpen()}>
        <CardDialog element={(value) => dialog = value} dismiss={dismissDialog} focused={(target) => {
          if (!pending() && !historyAction()) lastDialogFocus = target;
        }}
          label={pending() ? "discard-heading" : historyAction() ? "history-action-heading" : "card-dialog-heading"}
          description={pending() ? "discard-description" : historyAction() ? "history-action-description" : undefined}
          initialFocus={focusDialog}>
          <div hidden={!!pending() || !!historyAction()}>
            <Show when={creating() && draft()}>
              {(creation) => (
                <>
                  <div class="dialog-header">
                    <h2 id="card-dialog-heading">New card</h2>
                    <button type="button" disabled={busy()} onClick={dismissDialog}>Close</button>
                  </div>
                  <WriteFeedback notice={feedback()} />
                  <CardEditor label="Create in Backlog" draft={creation()} busy={busy()} initialFocus
                    fieldsLocked={uncertainCreate()} saveBlocked={!!rejectedAccess()} cancel={dismissDialog}
                    save={({ title, body, repo }) => {
                      void write("card.new", {
                        identity, title, body, repo: repo?.trim() || undefined, request_key: creation().requestKey,
                      }, closeDialog);
                    }} />
                </>
              )}
            </Show>
            <For each={visits()}>{(visit) => {
              const active = () => visit === activeVisit();
              return (
                <CardPreview
                  scope={scope}
                  identity={identity} card={visit.card} href={routeUrl(detailHash(visit.card))} active={active()} busy={busy()}
                  timelineRepo={props.progressRepo} timelineRequested={active() && props.timelineRequested}
                  placeFromBoard={props.active() && !props.history() && cards().has(visit.card)}
                  historyArchived={props.active() && props.history() && visits().length === 1 ? archived() : undefined}
                  startHistoryAction={(detail, guard, trigger) => setHistoryAction({
                    params: { identity, card: detail.card, archived: !archived(), guard }, title: detail.title, trigger,
                  })}
                  draft={active() ? draft() : undefined} feedback={active() ? feedback() : undefined}
                  saveBlocked={!!rejectedAccess()} write={write}
                  startEdit={(detail) => {
                    setFeedback(undefined);
                    setDraft(newDraft("edit", { title: detail.title, body: detail.body }));
                  }}
                  cancelEdit={() => requestLeave(endEdit)} endEdit={endEdit}
                  close={dismissDialog} back={visit.trigger ? backToPreviousCard : undefined}
                  dependencyRow={dependencyRow} openDependency={openDependency}
                  dependencyHref={(card) => routeUrl(detailHash(card))}
                />
              );
            }}</For>
          </div>
          <Show when={historyAction()}>{(action) => (
            <div class="placement-confirmation" aria-busy={busy()}>
              <h2 id="history-action-heading">{action().params.archived ? "Archive card?" : "Restore card to Done?"}</h2>
              <p id="history-action-description">
                #{action().params.card} {action().title} will {action().params.archived
                  ? "move to Archived. You can restore it from that view." : "return to Done history."}
              </p>
              <div class="card-actions">
                <button ref={cancelArchive} type="button" aria-disabled={busy()} onClick={cancelHistoryAction}>Cancel</button>
                <button class="primary-action" type="button" aria-disabled={busy()} onClick={() => void confirmHistoryAction()}>
                  {action().params.archived ? "Confirm archive" : "Confirm restore"}
                </button>
              </div>
            </div>
          )}</Show>
          <Show when={pending()}>
            <DiscardPrompt keepButton={(button) => keepButton = button} keep={keepEditing} discard={discardChanges} />
          </Show>
        </CardDialog>
      </Show>
    </>
  );
}

function PageRestart(props: { state?: "pending" | "complete"; loading: boolean }) {
  return <Show when={props.state === "complete" || (props.state === "pending" && props.loading)}>
    <p role="status">{props.state === "pending" ? "The board changed. Reloading the first pages…" : "The board changed. Pagination restarted."}</p>
  </Show>;
}

function PageActions(props: { label: string; pages: ReturnType<typeof createBoardPages>; pageKey: string }) {
  const page = () => props.pages.page(props.pageKey);
  const loading = () => props.pages.loadingMore(props.pageKey);
  return (
    <Show when={page()?.next_cursor || (page()?.pageCount ?? 0) > 1}>
      <div class="page-actions">
        <Show when={props.pages.pageError(props.pageKey)}>{(error) => <p role="alert">{error()}</p>}</Show>
        <button type="button" aria-label={page()?.next_cursor ? `Load more ${props.label}` : `All ${props.label} cards shown`}
          aria-disabled={!props.pages.canLoadMore(props.pageKey)}
          onClick={() => void props.pages.loadMore(props.pageKey)}>
          {loading() ? "Loading…" : !page()?.next_cursor ? "All cards shown" : "Load more"}
        </button>
      </div>
    </Show>
  );
}

function CardLabels(props: { labels: string[] }) {
  return (
    <Show when={props.labels.length}>
      <span class="card-labels">
        <For each={props.labels}>{(label) => <span class="card-label">{label}</span>}</For>
      </span>
    </Show>
  );
}

function Cleanup(props: ConnectionActions & {
  visible: ReadScope["visible"];
  requestedRepo?: string;
  chooseRepo: (repo: string) => void;
}) {
  const { identity } = props.connection;
  const params = { identity };
  const scope = {
    connection: props.connection, visible: props.visible, revision: () => 0, poll: false,
    acceptToken: props.acceptToken, rejectToken: props.rejectToken,
  };
  const overview = createBoardRead(scope, "status.overview", () => params);
  const repos = createMemo(() => overview.data()?.repos.map(({ repo }) => repo) ?? []);
  const selected = () => props.requestedRepo ?? repos()[0];
  const available = () => repos().find((repo) => repo === selected());

  return (
    <div class="cleanup">
      <div class="toolbar">
        <Show when={repos().length > 0}>
          <label>
            Repository
            <select class="cleanup-repository" value={available() ?? ""} onChange={(event) => props.chooseRepo(event.currentTarget.value)}>
              <Show when={!available()}><option value="" disabled>Repository unavailable</option></Show>
              <For each={repos()}>{(repo) => <option value={repo}>{repo}</option>}</For>
            </select>
          </label>
        </Show>
        <span class="identity">Identity <strong>{identity}</strong></span>
        <button type="button" onClick={props.disconnect}>Change connection</button>
      </div>
      <Show when={!overview.data()}>
        <ReadStatus error={overview.error()} retry={overview.retry} />
        <Show when={!overview.error()}><p role="status">Loading repositories…</p></Show>
      </Show>
      <Show when={overview.data() && !available()}>
        <p>{props.requestedRepo !== undefined ? "This repository is unavailable in the connected identity."
          : "No repositories are served for this identity."}</p>
      </Show>
      <Show when={available()} keyed>{(repo) => <CleanupRepository {...props} repo={repo} />}</Show>
    </div>
  );
}

const cleanupReasons: Record<CleanupReason, string> = {
  clean_merged: "Clean and merged", stale_admin: "Stale Git admin entry", empty_quarantine: "Empty quarantine directory",
  active: "Active work", retained: "Retained work", leased: "Active lease", dirty: "Local changes or extra files",
  unmerged: "Unmerged changes", outside_root: "Outside the workspace boundary", unresolved: "Ownership or state could not be verified",
};

function cleanupRefusal(reason: CleanupRefusal) {
  switch (reason.type) {
    case "confirmation_required": return "Removal requires explicit confirmation.";
    case "candidate_changed": return "This candidate changed or is no longer available.";
    case "protected": return `The candidate is protected. ${cleanupReasons[reason.reason]}.`;
    case "unsupported_platform": return "Removal is unavailable on the daemon's platform.";
    default: return "The daemon could not remove this candidate.";
  }
}

function cleanupSizes(entries: CleanupEntry[], countUnknown: boolean) {
  const known = entries.flatMap(({ bytes }) => bytes == null && !countUnknown ? [] : [bytes ?? Number.NaN]);
  return { bytes: known.reduce((total, bytes) => total + bytes, 0), unknown: entries.length - known.length };
}

function cleanupAge(age?: number | null) {
  if (age == null) return "Unknown";
  const unit = ([[86_400_000, "d"], [3_600_000, "h"], [60_000, "min"]] as const)
    .find(([duration]) => age >= duration);
  return unit ? `${Math.floor(age / unit[0])} ${unit[1]}` : `${Math.floor(age / 1000)} s`;
}

function CleanupRepository(props: ConnectionActions & { visible: ReadScope["visible"]; repo: string }) {
  const { identity, token } = props.connection;
  const repo = props.repo;
  const params = { identity, repo };
  const inventory = createBoardRead({
    connection: props.connection, visible: props.visible, revision: () => 0, poll: false,
    acceptToken: props.acceptToken, rejectToken: props.rejectToken,
  }, "cleanup.inventory", () => params);
  const [sort, setSort] = createSignal("path");
  const [preview, setPreview] = createSignal<{ entry: CleanupEntry; id: string; trigger: HTMLButtonElement }>();
  const [removalExpired, setRemovalExpired] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const [failure, setFailure] = createSignal<string>();
  const [notice, setNotice] = createSignal("");
  const [selection, setSelection] = createSignal<ReadonlyMap<string, string>>(new Map());
  const [planExpired, setPlanExpired] = createSignal(false);
  const [showPlan, setShowPlan] = createSignal(false);
  const [copyStatus, setCopyStatus] = createSignal("");
  const [invalidInventory, setInvalidInventory] = createSignal<Date>();
  let operation: AbortController | undefined;
  let hasSession = false;
  let active = true;
  let refreshButton!: HTMLButtonElement;
  let cancelButton!: HTMLButtonElement;
  let reinspectButton!: HTMLButtonElement;
  let status!: HTMLParagraphElement;
  onCleanup(() => {
    active = false;
    operation?.abort();
  });

  const supported = () => inventory.data()?.apply_supported === true;
  const entries = () => inventory.data()?.entries ?? [];
  const sorted = createMemo(() => {
    const order = sort();
    if (order === "path") return entries();
    const value = (entry: CleanupEntry) => (order === "age" ? entry.age_ms : entry.bytes) ?? -1;
    return [...entries()].sort((a, b) => value(b) - value(a));
  });
  const candidateId = (entry: CleanupEntry) => supported() && !entry.protected
    && entry.kind === "quarantined_directory" && entry.reason === "empty_quarantine" ? entry.candidate_id : undefined;
  const planCandidateId = (entry: CleanupEntry) => {
    // Mutant (`mutant_follow_cleanup_includes_protected`): accept an ID advertised on a protected entry.
    if (TEST_MUTANT === "mutant_follow_cleanup_includes_protected" && entry.protected) return entry.candidate_id;
    return candidateId(entry);
  };
  const eligible = createMemo(() => new Map(entries().flatMap((entry) => {
    const id = planCandidateId(entry);
    return id ? [[entry.path, id] as const] : [];
  })));
  const selectedEntries = createMemo(() => entries().filter((entry) => {
    const id = planCandidateId(entry);
    return id && id === selection().get(entry.path);
  }));
  // Mutant (`mutant_follow_cleanup_sums_unknown`): include unmeasured selections in the byte sum.
  const planSizes = createMemo(() => cleanupSizes(selectedEntries(), TEST_MUTANT === "mutant_follow_cleanup_sums_unknown"));
  // Mutant (`mutant_next_cleanup_counts_unknown_bytes`): include unmeasured candidates in the repository byte sum.
  const repoSizes = createMemo(() => cleanupSizes(
    entries().filter(planCandidateId), TEST_MUTANT === "mutant_next_cleanup_counts_unknown_bytes",
  ));
  const exclusions = createMemo(() => {
    const groups = new Map<string, CleanupEntry[]>();
    for (const entry of entries()) {
      if (planCandidateId(entry)) continue;
      const reason = !entry.protected && entry.reason === "empty_quarantine"
        ? supported() ? "No verified removal candidate" : "Removal unavailable on this daemon"
        : cleanupReasons[entry.reason];
      const group = groups.get(reason) ?? [];
      group.push(entry);
      groups.set(reason, group);
    }
    return [...groups];
  });
  const needsRefresh = () => !!inventory.error()
    || (invalidInventory() !== undefined && invalidInventory() === inventory.updatedAt());
  const ready = () => active && props.visible() && !inventory.loading() && !needsRefresh();
  const currentPreview = () => {
    const selected = preview();
    return !!selected && entries().some((entry) => entry.path === selected.entry.path && candidateId(entry) === selected.id);
  };
  const previewReady = () => ready() && !removalExpired() && currentPreview();
  const canConfirm = () => previewReady() && !busy();
  const canRefresh = () => !inventory.loading() && !busy();
  const previewIssue = () => failure() ?? (removalExpired() ? "This removal preview has expired." : "");
  const reinspection = `Refresh the inventory for ${repo} and open a new removal preview.`;

  createEffect(() => {
    if (inventory.loading()) setCopyStatus("");
    const stale = needsRefresh();
    if (preview() && (stale || !currentPreview())) setRemovalExpired(true);
    const ids = selection();
    if (ids.size && (stale || [...ids].some(([path, id]) => eligible().get(path) !== id))) {
      batch(() => {
        setSelection(new Map());
        setPlanExpired(true);
        setShowPlan(false);
        setCopyStatus("");
      });
    }
  });

  createEffect(() => {
    if (preview() && removalExpired() && !busy()) reinspectButton.focus();
  });

  function toggleEntry(path: string, id: string, checked: boolean) {
    if (!ready() || busy() || eligible().get(path) !== id) return;
    const next = new Map(selection());
    if (checked) next.set(path, id);
    else next.delete(path);
    batch(() => {
      setSelection(next);
      setPlanExpired(false);
      setCopyStatus("");
      if (!next.size) setShowPlan(false);
    });
  }

  const canReview = () => ready() && !busy() && selectedEntries().length > 0;
  const planText = () => {
    const { bytes, unknown } = planSizes();
    return [
      `Cleanup plan for ${repo} (${identity})`,
      `Last refreshed ${inventory.updatedAt()?.toISOString()}`,
      `Selected entries: ${selectedEntries().length}`,
      `Known reclaimable bytes (recorded): ${bytes}`,
      `Selected entries with unknown size: ${unknown}`,
      ...selectedEntries().map(({ path, bytes }) => `- ${path} (${bytes == null ? "unknown size" : `${bytes} B`})`),
      "",
      "Exclusions",
      ...(exclusions().length ? exclusions().map(([reason, group]) => `- ${reason}: ${group.length}`) : ["None"]),
    ].join("\n");
  };

  async function copyPlan() {
    if (!canReview() || !showPlan()) return;
    const ids = selection();
    const refreshedAt = inventory.updatedAt();
    let message: string;
    try {
      await navigator.clipboard.writeText(planText());
      message = "Cleanup plan copied.";
    } catch {
      message = "Could not copy the plan. Select the preview text to copy it manually.";
    }
    if (canReview() && showPlan() && ids === selection() && refreshedAt === inventory.updatedAt()) setCopyStatus(message);
  }

  function refreshInventory() {
    if (canRefresh()) inventory.retry();
  }

  function dismiss(refresh = false) {
    if (busy()) return;
    const selected = preview();
    const expired = removalExpired();
    batch(() => {
      if (expired && selected) setNotice(`${selected.entry.path}. ${previewIssue()}${refresh ? "" : ` ${reinspection}`}`);
      setPreview(undefined);
      if (refresh) refreshInventory();
    });
    queueMicrotask(() => {
      if (!active) return;
      const trigger = selected?.trigger;
      (!expired && trigger?.isConnected && !trigger.disabled ? trigger : refreshButton).focus();
    });
  }

  function expireInventory() {
    setRemovalExpired(true);
    setInvalidInventory(inventory.updatedAt());
  }

  async function confirm() {
    const selected = preview();
    if (!selected || !canConfirm()) return;
    const controller = new AbortController();
    operation = controller;
    const requestSignal = () => AbortSignal.any([controller.signal, AbortSignal.timeout(WRITE_TIMEOUT_MS)]);
    let applyStarted = false;
    setBusy(true);
    setFailure(undefined);
    try {
      if (!hasSession) {
        await openBoardSession(token, requestSignal());
        if (controller.signal.aborted) return;
        hasSession = true;
      }
      if (preview() !== selected || !previewReady()) return;
      applyStarted = true;
      const result = await boardWrite(props.connection, "cleanup.apply", {
        identity, repo, candidate_id: selected.id, confirm: true,
      }, requestSignal());
      if (controller.signal.aborted) return;
      if (result.type === "refused") {
        batch(() => {
          setFailure(cleanupRefusal(result.reason));
          // Mutant (`mutant_next_cleanup_reuses_rejected_preview`): allow another confirmation of the refused preview.
          if (TEST_MUTANT !== "mutant_next_cleanup_reuses_rejected_preview") expireInventory();
        });
        return;
      }
      batch(() => {
        setPreview(undefined);
        setNotice(result.recorded ? `Removed ${selected.entry.path}.`
          : `Removed ${selected.entry.path}. The daemon could not update the cleanup ledger.`);
        inventory.updateData((data) => ({
          ...data,
          entries: data.entries.filter((entry) => entry.path !== selected.entry.path || entry.candidate_id !== selected.id),
        }));
        inventory.retry();
      });
      status.focus();
    } catch (error) {
      if (controller.signal.aborted) return;
      if (error instanceof RpcFailure && error.unauthorized) {
        props.rejectToken(error.message);
        return;
      }
      const sessionExpired = error instanceof WriteFailure && error.sessionExpired;
      if (sessionExpired) hasSession = false;
      batch(() => {
        setFailure(error instanceof WriteFailure ? error.message : "Could not remove this candidate.");
        if (applyStarted && !sessionExpired) expireInventory();
      });
    } finally {
      if (!controller.signal.aborted) {
        operation = undefined;
        setBusy(false);
        if (preview() && !removalExpired()) cancelButton.focus();
      }
    }
  }

  return (
    <>
      <div class="toolbar">
        <button ref={refreshButton} type="button" aria-disabled={!canRefresh()} onClick={refreshInventory}>Refresh inventory</button>
        <label>
          Sort by
          <select class="cleanup-sort" value={sort()} onChange={(event) => setSort(event.currentTarget.value)}>
            <option value="path">Path</option>
            <option value="age">Oldest first</option>
            <option value="size">Largest recorded size first</option>
          </select>
        </label>
      </div>
      <p ref={status} class="cleanup-outcome" role="status" aria-atomic="true" tabindex="-1">{notice()}</p>
      <ReadStatus updatedAt={inventory.updatedAt()} updatedLabel="Last refreshed" error={inventory.error()} retry={inventory.retry} />
      <Show when={inventory.data()} fallback={
        <Show when={!inventory.error()}><p role="status">Loading inventory for {repo}…</p></Show>
      }>
        <p>{supported() ? "This release can remove verified empty quarantine directories only. Worktrees and Git admin entries are read-only."
          : "Inventory is read-only here. Removal of verified empty quarantine directories requires a Windows daemon with cleanup apply support."}</p>
        <section class="usage-panel" aria-label={`Cleanup inventory for ${repo}`}>
          <h2 id="cleanup-inventory-heading">Workspace leftovers in {repo}</h2>
          <dl class="repo-policy cleanup-repo-sizes">
            <div><dt>Known reclaimable bytes (recorded)</dt><dd>{repoSizes().bytes} B</dd></div>
            <div><dt>Eligible entries with unknown size</dt><dd>{repoSizes().unknown}</dd></div>
          </dl>
          <h3>Cleanup plan</h3>
          <dl class="repo-policy cleanup-plan-sizes" aria-live="polite" aria-atomic="true">
            <div><dt>Selected eligible entries</dt><dd>{selectedEntries().length} of {eligible().size}</dd></div>
            <div><dt>Known reclaimable bytes (recorded)</dt><dd>{planSizes().bytes} B</dd></div>
            <div><dt>Selected entries with unknown size</dt><dd>{planSizes().unknown}</dd></div>
          </dl>
          <p>Recorded sizes come from the ledger. Removing an empty directory frees only its filesystem allocation.</p>
          <p role="status">
            {inventory.loading() ? "Refreshing inventory…"
              : needsRefresh() ? "Plan expired. Refresh the inventory to review current candidates."
              : planExpired() ? "Plan expired. Review the refreshed inventory and select entries again."
              : eligible().size ? "Select eligible entries to prepare a read-only plan." : "No entries are eligible for the plan."}
          </p>
          <div class="toolbar">
            <button type="button" aria-expanded={showPlan() && ready()} aria-controls={showPlan() && ready() ? "cleanup-plan-preview" : undefined}
              disabled={!canReview()} onClick={() => {
                setCopyStatus("");
                setShowPlan(!showPlan());
              }}>{showPlan() ? "Hide plan preview" : "View plan preview"}</button>
          </div>
          <Show when={showPlan() && ready()}>
            <div id="cleanup-plan-preview" class="cleanup-plan-preview">
              <label for="cleanup-plan-text">Read-only plan preview</label>
              <textarea id="cleanup-plan-text" rows="8" readOnly value={planText()} />
              <button type="button" disabled={!canReview()} onClick={() => void copyPlan()}>Copy plan</button>
              <p role="status">{copyStatus()}</p>
            </div>
          </Show>
          <Show when={entries().length > 0} fallback={<p>No workspace leftovers found.</p>}>
            <table class="cleanup-entries" aria-labelledby="cleanup-inventory-heading" role="table">
              <thead role="rowgroup"><tr role="row">
                <th scope="col" role="columnheader">Path</th>
                <th scope="col" role="columnheader">Assessment</th>
                <th scope="col" role="columnheader">Recorded size</th>
                <th scope="col" role="columnheader">Age</th>
                <th scope="col" role="columnheader">Removal</th>
              </tr></thead>
              <tbody role="rowgroup"><For each={sorted()}>{(entry) => (
                <tr role="row">
                  <th scope="row" role="rowheader" class="cleanup-entry-path">
                    <Show when={planCandidateId(entry)} fallback={entry.path}>
                      {(id) => <label class="cleanup-selection">
                        <input type="checkbox" aria-label={`Include ${entry.path} in cleanup plan`}
                          checked={selection().get(entry.path) === id()} disabled={!ready() || busy()}
                          onChange={(event) => toggleEntry(entry.path, id(), event.currentTarget.checked)} />
                        <span>{entry.path}</span>
                      </label>}
                    </Show>
                  </th>
                  <td role="cell" class="cleanup-entry-assessment">
                    {entry.protected ? "Protected" : candidateId(entry) ? "Eligible" : "Read-only"} · {cleanupReasons[entry.reason]}
                  </td>
                  <td role="cell">
                    <span class="cleanup-entry-label" aria-hidden="true">Recorded size</span>
                    <span>{entry.bytes == null ? "Unknown" : formatBytes(entry.bytes)}</span>
                  </td>
                  <td role="cell">
                    <span class="cleanup-entry-label" aria-hidden="true">Age</span>
                    {cleanupAge(entry.age_ms)}
                  </td>
                  <td role="cell" class="cleanup-entry-action">
                    <Show when={candidateId(entry)}>
                      {(id) => <button type="button" disabled={!ready() || busy()}
                        aria-label={`Preview removal of ${entry.path}`} onClick={(event) => {
                          const trigger = event.currentTarget;
                          batch(() => {
                            setFailure(undefined);
                            setRemovalExpired(false);
                            setNotice("");
                            setPreview({ entry, id: id(), trigger });
                          });
                        }}>Preview removal</button>}
                    </Show>
                  </td>
                </tr>
              )}</For></tbody>
            </table>
          </Show>
          <h3>Excluded from the plan</h3>
          <Show when={exclusions().length} fallback={<p>No entries excluded.</p>}>
            <For each={exclusions()}>{([reason, group]) => (
              <details class="cleanup-exclusion">
                <summary>{reason} ({group.length})</summary>
                <ul><For each={group}>{(entry) => <li>{entry.path}</li>}</For></ul>
              </details>
            )}</For>
          </Show>
        </section>
      </Show>
      <Show when={preview()} keyed>{({ entry }) => (
        <CardDialog label="cleanup-preview-heading" description="cleanup-preview-description"
          dismiss={() => dismiss()} initialFocus={() => cancelButton.focus()}>
          <h2 id="cleanup-preview-heading">{removalExpired() ? "Removal preview expired" : "Remove this empty quarantine directory?"}</h2>
          <p id="cleanup-preview-description">{removalExpired() ? reinspection : `Confirm permanent removal of this directory from ${repo}.`}</p>
          <dl class="repo-policy">
            <div class="cleanup-preview-path"><dt>Path</dt><dd>{entry.path}</dd></div>
            <div><dt>Age</dt><dd>{cleanupAge(entry.age_ms)}</dd></div>
            <div><dt>Recorded size</dt><dd>{entry.bytes == null ? "Unknown" : formatBytes(entry.bytes)}</dd></div>
          </dl>
          <p class="cleanup-preview-issue" role="alert">{previewIssue()}</p>
          <div class="card-actions">
            <button ref={cancelButton} type="button" disabled={busy()} onClick={() => dismiss()}>
              {removalExpired() ? "Close preview" : "Cancel"}
            </button>
            <Show when={removalExpired()}>
              <button ref={reinspectButton} type="button" disabled={busy()} onClick={() => dismiss(true)}>Refresh this repository</button>
            </Show>
            <button type="button" hidden={removalExpired()} disabled={!canConfirm()} onClick={() => void confirm()}>
              {busy() ? "Removing…" : "Confirm removal"}
            </button>
          </div>
        </CardDialog>
      )}</Show>
    </>
  );
}

function formatBytes(bytes: number) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 ** 2) return `${number.format(bytes / 1024)} KiB`;
  if (bytes < 1024 ** 3) return `${number.format(bytes / 1024 ** 2)} MiB`;
  return `${number.format(bytes / 1024 ** 3)} GiB`;
}

function ReadStatus(props: { updatedAt?: Date; updatedLabel?: string; error?: string; retry: () => void }) {
  return (
    <>
      <Show when={props.updatedAt}>{(updatedAt) => (
        <p class="read-updated">{props.updatedLabel ?? "Last updated"} <time datetime={updatedAt().toISOString()}>{updatedAt().toLocaleString()}</time></p>
      )}</Show>
      <Show when={props.error}>{(message) => (
        <div class="read-error">
          <p role="alert">{message()}{props.updatedAt ? " Showing stale data." : ""}</p>
          <button type="button" onClick={props.retry}>Retry</button>
        </div>
      )}</Show>
    </>
  );
}

const RANGE_MS: Record<AnalyticsRange, number> = { "24h": 86_400_000, "7d": 604_800_000 };
const number = new Intl.NumberFormat("en", { maximumFractionDigits: 2 });
const utc = new Intl.DateTimeFormat("en", {
  dateStyle: "medium", timeStyle: "medium", timeZone: "UTC", hourCycle: "h23",
});

function createAnalyticsFilters({ scopedRoute, updateFilters }: RoutedFilters) {
  const [repositories, setRepositories] = createSignal<string[]>();
  const [providers, setProviders] = createSignal<string[]>();
  const route = createMemo(() => {
    const current = scopedRoute();
    if (current?.view === "usage" || current?.view === "run-analysis") return current;
  });
  const range = createMemo(() => route()?.range ?? "24h");
  const repo = createMemo(() => {
    const name = route()?.repo;
    return name && repositories()?.includes(name) ? name : "";
  });
  const provider = createMemo(() => {
    const name = route()?.provider;
    return name && providers()?.includes(name) ? name : "";
  });
  createEffect(() => {
    const current = route();
    const names = repositories();
    const transcriptProviders = providers();
    if (!current) return;
    const removeRepo = current.repo && names && !names.includes(current.repo);
    const removeProvider = current.provider && transcriptProviders && !transcriptProviders.includes(current.provider);
    if (removeRepo || removeProvider) updateFilters({
      repo: removeRepo ? undefined : current.repo,
      provider: removeProvider ? undefined : current.provider,
    }, "replace");
  });
  return {
    route, range, repo, provider, updateFilters, repositories, providers,
    acceptRepositories: (names: string[]) => setRepositories(names.filter(scopeName)),
    acceptProviders: (names: string[]) => setProviders((previous) => Array.from(new Set([
      ...(previous ?? []), ...names.filter(scopeName),
    ])).sort()),
    removeRepository: (name: string) => setRepositories((previous) => previous?.filter((item) => item !== name)),
  };
}

type AnalyticsFilters = ReturnType<typeof createAnalyticsFilters>;

function Usage(props: ConnectionActions & {
  visible: ReadScope["visible"];
  filters: AnalyticsFilters;
}) {
  const { identity } = props.connection;
  const [revision, setRevision] = createSignal(0);
  const transcriptProviders = () => props.filters.providers() ?? [];
  const scope: ReadScope = { connection: props.connection, visible: props.visible, revision, acceptToken: props.acceptToken, rejectToken: props.rejectToken };
  const usage = createBoardRead(scope, "tokens.usage", () => {
    const duration = RANGE_MS[props.filters.range()];
    const repo = props.filters.repo() || undefined;
    const provider = props.filters.provider() || undefined;
    return () => {
      const to_ms = Date.now();
      return { identity, from_ms: to_ms - duration, to_ms, repo, provider };
    };
  }, props.filters.removeRepository);
  const pace = createBoardRead(scope, "tokens.pace", () => ({ identity }));
  const status = createBoardRead(scope, "status.overview", () => ({ identity }));
  const accounts = () => status.data()?.accounts ?? [];
  const providers = createMemo(() => Array.from(new Set([
    ...transcriptProviders(),
    ...accounts().map((account) => account.provider),
  ])).sort());

  createEffect(() => {
    const data = usage.data();
    if (!data) return;
    batch(() => {
      props.filters.acceptRepositories(data.repositories);
      props.filters.acceptProviders([
        ...(data.transcript_providers ?? []),
        ...(data.provider_rows ?? []).map((row) => row.provider),
      ]);
    });
  });

  return (
    <div class="usage">
      <div class="toolbar">
        <AnalyticsScope filters={props.filters} />
        <label>
          Provider
          <select value={props.filters.provider()} onChange={(event) => props.filters.updateFilters({ provider: event.currentTarget.value || undefined })}>
            <option value="">All providers</option>
            <For each={transcriptProviders()}>{(provider) => <option value={provider} selected={provider === props.filters.provider()}>{provider}</option>}</For>
          </select>
        </label>
        <button type="button" onClick={() => setRevision((value) => value + 1)}>Refresh usage</button>
        <span class="identity">Identity <strong>{identity}</strong></span>
        <button type="button" onClick={props.disconnect}>Change connection</button>
      </div>

      <section class="usage-panel" aria-labelledby="usage-breakdown">
        <h2 id="usage-breakdown">Local transcript usage</h2>
        <ReadStatus updatedAt={usage.updatedAt()} error={usage.error()} retry={usage.retry} />
        <Show when={usage.data()} fallback={<Show when={!usage.error()}><p role="status">Loading transcript usage…</p></Show>}>
          {(data) => <UsageBreakdown data={data()} providers={transcriptProviders()} />}
        </Show>
      </section>

      <section class="usage-panel" aria-labelledby="usage-pace">
        <h2 id="usage-pace">Today’s pace</h2>
        <ReadStatus updatedAt={pace.updatedAt()} error={pace.error()} retry={pace.retry} />
        <Show when={pace.data()} fallback={<Show when={!pace.error()}><p role="status">Loading pace…</p></Show>}>
          {(data) => <UsagePace pace={data()} />}
        </Show>
      </section>

      <section class="usage-panel" aria-labelledby="usage-limits">
        <h2 id="usage-limits">Provider limits</h2>
        <ReadStatus updatedAt={status.updatedAt()} error={status.error()} retry={status.retry} />
        <Show when={status.data()} fallback={<Show when={!status.error()}><p role="status">Loading provider limits…</p></Show>}>
          {(data) => <ProviderLimits status={data()} providers={providers()} />}
        </Show>
      </section>
    </div>
  );
}

function AnalyticsScope(props: { filters: AnalyticsFilters }) {
  return (
    <>
      <label>
        Time range
        <select value={props.filters.range()} onChange={(event) => props.filters.updateFilters({ range: event.currentTarget.value as AnalyticsRange })}>
          <option value="24h">Last 24 hours</option>
          <option value="7d">Last 7 days</option>
        </select>
      </label>
      <label>
        Repository
        <select value={props.filters.repo()} onChange={(event) => props.filters.updateFilters({ repo: event.currentTarget.value || undefined })}>
          <option value="">All repositories</option>
          <For each={props.filters.repositories()}>{(name) => <option value={name} selected={name === props.filters.repo()}>{name}</option>}</For>
        </select>
      </label>
      <Show when={props.filters.route()?.repo || props.filters.route()?.provider || props.filters.range() !== "24h"}>
        <button type="button" onClick={() => props.filters.updateFilters({ repo: undefined, range: undefined, provider: undefined })}>
          Reset report filters
        </button>
      </Show>
    </>
  );
}

function RunAnalysis(props: ConnectionActions & {
  visible: ReadScope["visible"];
  filters: AnalyticsFilters;
}) {
  const { identity } = props.connection;
  const [revision, setRevision] = createSignal(0);
  const [selectedGroup, setSelectedGroup] = createSignal<string>();
  const [selectedAttempt, setSelectedAttempt] = createSignal<string>();
  const scope: ReadScope = { connection: props.connection, visible: props.visible, revision, acceptToken: props.acceptToken, rejectToken: props.rejectToken };
  const report = createBoardRead(scope, "reflect.get", () => {
    const duration = RANGE_MS[props.filters.range()];
    const repo = props.filters.repo() || undefined;
    return () => {
      const to_ms = Date.now();
      return { identity, repo, from_ms: to_ms - duration, to_ms };
    };
  }, props.filters.removeRepository);
  const groups = createMemo(() => report.data()?.groups ?? []);
  const group = createMemo(() => groups().find((value) => groupKey(value) === selectedGroup()) ?? groups()[0]);
  const wallMax = createMemo(() => groups().reduce((max, value) => Math.max(max, value.wall_ms), 1));

  createEffect(() => {
    const data = report.data();
    if (data) props.filters.acceptRepositories(data.repositories);
  });

  function selectGroup(key?: string) {
    setSelectedGroup(key);
    setSelectedAttempt(undefined);
  }

  createEffect(() => {
    props.filters.repo();
    props.filters.range();
    selectGroup();
  });

  return (
    <div class="usage run-analysis">
      <div class="toolbar">
        <AnalyticsScope filters={props.filters} />
        <button type="button" onClick={() => setRevision((value) => value + 1)}>Refresh run analysis</button>
        <span class="identity">Identity <strong>{identity}</strong></span>
        <button type="button" onClick={props.disconnect}>Change connection</button>
      </div>

      <Show when={report.data()}>
        {(data) => <ExecutionProfiles groups={data().delivery_groups ?? []} />}
      </Show>
      <Show when={report.data()?.delivery}>
        {(delivery) => <DeliveryMetrics data={delivery()} bins={report.data()?.delivery_buckets} />}
      </Show>
      <section class="usage-panel" aria-labelledby="run-attempts">
        <h2 id="run-attempts">Attempts by repository and provider</h2>
        <ReadStatus updatedAt={report.updatedAt()} error={report.error()} retry={report.retry} />
        <Show when={report.data()} fallback={<Show when={!report.error()}><p role="status">Loading run analysis…</p></Show>}>
          {(data) => (
            <>
              <p>Attempt starts from <UtcTime ms={data().from_ms} precise /> to <UtcTime ms={data().to_ms} precise /> (end exclusive).</p>
              <p>Items attempted are distinct within each group.</p>
              <Show when={groups().length} fallback={<p>No attempts with a recorded run started in this range.</p>}>
                <div class="usage-scroll" role="region" aria-label="Attempt groups table" tabIndex={0}>
                  <table class="run-table">
                    <caption>Coverage and wall time by group</caption>
                    <thead><tr>
                      <th scope="col">Repository / first provider</th><th scope="col">Items attempted</th>
                      <th scope="col">Attempts</th><th scope="col">Timed attempts</th><th scope="col">Missing timing</th>
                      <th scope="col">Wall time</th>
                    </tr></thead>
                    <tbody><For each={groups()}>{(entry) => (
                      <tr>
                        <th scope="row"><button type="button" aria-pressed={group() === entry} aria-controls="run-group-detail"
                          onClick={() => batch(() => selectGroup(groupKey(entry)))}>{groupLabel(entry)}</button></th>
                        <td>{number.format(entry.items)}</td><td>{number.format(entry.attempts)}</td>
                        <td>{number.format(entry.timed_attempts)} / {number.format(entry.attempts)}</td>
                        <td>{number.format(entry.attempts - entry.timed_attempts)}</td>
                        <td><Show when={entry.timed_attempts} fallback="Unavailable">
                          <WallBar ms={entry.wall_ms} max={wallMax()} />
                        </Show></td>
                      </tr>
                    )}</For></tbody>
                  </table>
                </div>
              </Show>
            </>
          )}
        </Show>
      </section>
      <Show when={group()}>
        {(entry) => <RunGroup group={entry()} selectedAttempt={selectedAttempt()} selectAttempt={setSelectedAttempt} />}
      </Show>
    </div>
  );
}

function profileLabel(profile: DeliveryProfile) {
  if (profile.type === "mixed") return "Mixed profiles";
  const { provider, model, effort, preset } = profile;
  if (provider == null && model == null && effort == null && preset == null) return "Unknown profile";
  return `${provider ?? "Unknown provider"} / ${model ?? "Unknown model"} · ${effort ?? "Unknown"} effort · ${preset ?? "Unknown"} preset`;
}

function ExecutionProfiles(props: { groups: ReflectDeliveryGroup[] }) {
  return (
    <section class="usage-panel" aria-labelledby="execution-profiles">
      <h2 id="execution-profiles">Execution profiles</h2>
      <Show when={props.groups.length} fallback={<p>No execution profile samples in this range.</p>}>
        <p id="execution-profile-windows">First verdicts use the end time of each card’s earliest recorded verdict. Verified Done and cost use the completion time. Both are counted within the selected range.</p>
        <div class="usage-scroll" role="region" aria-label="Execution profiles table" tabIndex={0}>
          <table class="profile-table" aria-describedby="execution-profile-windows">
            <caption>Delivery by repository and recorded profile</caption>
            <thead><tr>
              <th scope="col">Repository / profile</th>
              <th scope="col">First-verdict successes / recorded</th>
              <th scope="col">Verified Done</th>
              <th scope="col">Known-cost samples</th>
              <th scope="col">Median input-equivalent tokens per verified completion</th>
            </tr></thead>
            <tbody><For each={props.groups}>{(group) => {
              // Mutant (`mutant_next_web_profile_uses_completion_denominator`): divide first-verdict successes by verified completions.
              const total = TEST_MUTANT === "mutant_next_web_profile_uses_completion_denominator"
                ? group.completed : group.first_verdicts.total;
              const cost = group.eqv_per_completed_card;
              // Mutant (`mutant_next_web_profile_treats_missing_as_zero`): display missing cost as a measured zero.
              const median = cost.median ?? (TEST_MUTANT === "mutant_next_web_profile_treats_missing_as_zero" ? 0 : null);
              return (
                <tr>
                  <th scope="row">{group.repo.name ?? group.repo.path}<span>{profileLabel(group.profile)}</span></th>
                  <td><div class="profile-bar">
                    <span>{number.format(group.first_verdicts.passed)} / {number.format(total)}</span>
                    <Show when={total > 0}>
                      <meter min={0} max={total} value={group.first_verdicts.passed} aria-hidden="true" />
                    </Show>
                  </div></td>
                  <td>{number.format(group.completed)}</td>
                  <td><div class="profile-bar">
                    <span>{number.format(cost.samples)} / {number.format(group.completed)}</span>
                    <Show when={group.completed > 0}>
                      <meter min={0} max={group.completed} value={cost.samples} aria-hidden="true" />
                    </Show>
                  </div></td>
                  <td>{formatEqv(median)}</td>
                </tr>
              );
            }}</For></tbody>
          </table>
        </div>
      </Show>
    </section>
  );
}

function DeliveryMetrics(props: { data: ReflectDelivery; bins?: DeliveryBucket[] | null }) {
  const showTime = (sample: DeliverySample) => sample.median == null ? "Unavailable" : wallTime(sample.median);
  const showTokens = (sample?: DeliverySample) => sample?.median == null ? "Unavailable" : number.format(sample.median);
  const retryShare = () => props.data.completed ? 100 * props.data.retried / props.data.completed : undefined;
  return (
    <section class="usage-panel" aria-labelledby="delivery-metrics">
      <h2 id="delivery-metrics">Completed cards</h2>
      <p>Cards with a successful Done transition in the selected range. Times and tokens are medians for the cards with recorded data.</p>
      <dl class="usage-stats">
        <div><dt>Completed</dt><dd>{number.format(props.data.completed)}</dd></div>
        <div>
          <dt>Cards with multiple attempts</dt>
          <dd>{retryShare() == null ? "Unavailable" : `${number.format(retryShare()!)}%`}</dd>
        </div>
        <For each={[
          { label: "Ready to first claim", value: showTime(props.data.queue_ms), coverage: props.data.queue_ms.samples },
          { label: "Agent time", value: showTime(props.data.agent_ms), coverage: props.data.agent_ms.samples },
          { label: "Checks time", value: showTime(props.data.checks_ms), coverage: props.data.checks_ms.samples },
          { label: "Recorded tokens per card", value: showTokens(props.data.tokens), coverage: props.data.tokens.samples },
          { label: "Eqv tokens per acceptance item", value: showTokens(props.data.eqv_per_acceptance_item), coverage: props.data.eqv_per_acceptance_item?.samples ?? 0 },
        ]}>{(metric) => (
          <div><dt>{metric.label}</dt><dd>{metric.value}</dd><small>{metric.coverage} / {props.data.completed} cards</small></div>
        )}</For>
      </dl>
      <Show when={props.bins}>{(bins) => <DeliveryTrends bins={bins()} />}</Show>
    </section>
  );
}

function groupKey(group: ReflectGroup) {
  return JSON.stringify([group.repo.path, group.provider]);
}

function groupLabel(group: ReflectGroup) {
  return `${group.repo.name ?? group.repo.path} / ${group.provider}`;
}

function attemptKey(attempt: ReflectAttempt) {
  return JSON.stringify([attempt.item, attempt.attempt]);
}

function wallTime(ms: number) {
  return `${number.format(ms)} ms`;
}

function WallBar(props: { ms: number; max: number }) {
  return <div class="wall-bar"><span>{wallTime(props.ms)}</span><meter min={0} max={props.max} value={props.ms} aria-hidden="true" /></div>;
}

function RunGroup(props: {
  group: ReflectGroup;
  selectedAttempt?: string;
  selectAttempt: (key?: string) => void;
}) {
  const group = () => props.group;
  const attempt = () => group().slowest.find((value) => attemptKey(value) === props.selectedAttempt);
  const eqv = (value: number | null) => value === null ? "Unavailable" : `${number.format(value)} eqv`;
  return (
    <section id="run-group-detail" class="usage-panel" aria-labelledby="run-group-heading">
      <h2 id="run-group-heading">{groupLabel(group())}</h2>
      <dl class="usage-stats">
        <div><dt>Wall time in timed attempts</dt><dd>{group().timed_attempts ? wallTime(group().wall_ms) : "Unavailable"}</dd></div>
        <div><dt>Parked time outside wall time</dt><dd>{group().timed_attempts ? wallTime(group().parked_ms) : "Unavailable"}</dd></div>
        <div><dt>Median eqv per attempt with stored messages</dt><dd>{eqv(group().tokens?.eqv_per_attempt_median ?? null)}</dd></div>
      </dl>
      <Show when={group().timed_attempts} fallback={<p>No stored attempt timings in this group.</p>}>
        <div class="usage-scroll" role="region" aria-label="Attempt time split table" tabIndex={0}>
          <table>
            <caption>Wall time split by outermost step</caption>
            <thead><tr>
              <th scope="col">Step</th><th scope="col">Total</th><th scope="col">Timed samples</th>
              <th scope="col">Median per sample</th><th scope="col">P90 per sample</th>
            </tr></thead>
            <tbody>
              <For each={group().steps}>{(step) => (
                <tr><th scope="row">{step.step}</th><td>{wallTime(step.total_ms)}</td><td>{number.format(step.attempts)}</td>
                  <td>{wallTime(step.median_ms)}</td><td>{wallTime(step.p90_ms)}</td></tr>
              )}</For>
              <tr><th scope="row">Outside steps</th><td>{wallTime(group().other_ms)}</td><td colSpan={3}>—</td></tr>
            </tbody>
          </table>
        </div>
        <p>Each step sample totals its spans within one attempt. The median is the lower middle sample and p90 uses nearest rank.</p>
        <div class="usage-scroll" role="region" aria-label="Slowest attempts table" tabIndex={0}>
          <table class="run-table">
            <caption>Slowest timed attempts</caption>
            <thead><tr><th scope="col">Item</th><th scope="col">Attempt</th><th scope="col">Wall time</th></tr></thead>
            <tbody><For each={group().slowest}>{(entry) => (
              <tr>
                <th scope="row"><button type="button" aria-label={`${entry.item}, attempt ${entry.attempt}`}
                  aria-expanded={attempt() === entry} aria-controls="run-attempt-detail"
                  onClick={() => props.selectAttempt(attempt() === entry ? undefined : attemptKey(entry))}>{entry.item}</button></th>
                <td>{entry.attempt}</td><td><WallBar ms={entry.wall_ms} max={Math.max(1, group().slowest[0].wall_ms)} /></td>
              </tr>
            )}</For></tbody>
          </table>
        </div>
        <section id="run-attempt-detail" hidden={!attempt()} aria-labelledby="run-attempt-heading">
          <Show when={attempt()}>{(entry) => (
            <>
              <h3 id="run-attempt-heading">{entry().item} · Attempt {entry().attempt}</h3>
              <dl class="usage-stats">
                <div><dt>Wall time</dt><dd>{wallTime(entry().wall_ms)}</dd></div>
                <div><dt>Session time</dt><dd>{wallTime(entry().session_ms)}</dd></div>
                <div><dt>Verdict time</dt><dd>{wallTime(entry().verdict_ms)}</dd></div>
                <div><dt>Attempt eqv</dt><dd>{eqv(entry().eqv ?? null)}</dd></div>
              </dl>
            </>
          )}</Show>
        </section>
      </Show>
      <h3>Session tool figures</h3>
      <Show when={group().session} fallback={<p>Unavailable{group().session_reason ? ` · ${group().session_reason}` : ""}</p>}>
        {(session) => (
          <>
            <dl class="usage-stats">
              <div><dt>Tool time</dt><dd>{wallTime(session().tools_ms)}</dd></div>
              <div><dt>Model time</dt><dd>{wallTime(session().model_ms)}</dd></div>
              <div><dt>Subagent time (may overlap)</dt><dd>{wallTime(session().subagent_ms)}</dd></div>
              <div><dt>{group().provider === "codex" ? "Untimed or unmatched tool records" : "Calls missing result time"}</dt><dd>{number.format(session().untimed_calls)}</dd></div>
            </dl>
          </>
        )}
      </Show>
    </section>
  );
}

function UtcTime(props: { ms: number; precise?: boolean }) {
  const iso = () => new Date(props.ms).toISOString();
  return <time datetime={iso()}>{props.precise ? iso() : `${utc.format(props.ms)} UTC`}</time>;
}

function UsageBreakdown(props: { data: UsageReport; providers: string[] }) {
  const summary = () => props.data.summary;
  const rows = createMemo(() => props.data.provider_rows ?? props.data.rows.map((row) => ({ ...row, provider: "Provider unavailable" })));
  const missing = () => props.data.provider_rows == null ? [] :
    (props.data.provider ? [props.data.provider] : props.providers)
      .filter((provider) => !rows().some((row) => row.provider === provider));

  return (
    <>
      <p>
        From <UtcTime ms={summary().from_ms!} /> (inclusive) to <UtcTime ms={summary().to_ms!} /> (exclusive).
      </p>
      <p>Raw counts cover recorded messages. Eqv measures priced usage in input-equivalent tokens of <strong>{summary().reference_model}</strong>.</p>
      <Show when={rows().length > 0} fallback={<p>No local transcript usage recorded in this range.</p>}>
        <ModelChart rows={rows()} eqv={usageEqv(summary().total)} time={{ from_ms: summary().from_ms!, to_ms: summary().to_ms! }} />
      </Show>
      <Show when={rows().length > 0 || missing().length > 0}>
        <div class="usage-scroll" role="region" aria-label="Transcript usage table" tabIndex={0}>
          <table>
            <caption>Usage by provider and model</caption>
            <thead><tr>
              <th scope="col">Provider</th><th scope="col">Model</th><th scope="col">Messages</th>
              <th scope="col">Input tokens</th><th scope="col">Output tokens</th><th scope="col">Cache read tokens</th>
              <th scope="col">Cache write tokens (5m)</th><th scope="col">Cache write tokens (1h)</th>
              <th scope="col">Eqv</th><th scope="col">Unpriced messages</th>
            </tr></thead>
            <tbody>
              <For each={rows()}>{(row) => (
                <tr><td>{row.provider}</td><th scope="row">{row.model}</th><TokenCells sums={row.sums} /></tr>
              )}</For>
              <For each={missing()}>{(provider) => (
                <tr><th scope="row">{provider}</th><td colSpan={9}>No local transcript usage recorded in this range.</td></tr>
              )}</For>
            </tbody>
            <Show when={rows().length > 0}>
              <tfoot><tr><th scope="row" colSpan={2}>Total recorded</th><TokenCells sums={summary().total} /></tr></tfoot>
            </Show>
          </table>
        </div>
      </Show>
      <UsageTrends bins={props.data.buckets} />
    </>
  );
}

function TokenCells(props: { sums: TokenSums }) {
  const sums = () => props.sums;
  return (
    <>
      <td>{number.format(sums().messages)}</td>
      <td>{number.format(sums().input)}</td>
      <td>{number.format(sums().output)}</td>
      <td>{number.format(sums().cache_read)}</td>
      <td>{number.format(sums().cache_write_5m)}</td>
      <td>{number.format(sums().cache_write_1h)}</td>
      <td>{formatEqv(usageEqv(sums()))}</td>
      <td>{number.format(sums().unpriced_messages)}</td>
    </>
  );
}

function UsagePace(props: { pace: Pace }) {
  const pace = () => props.pace;
  const recent = createMemo(() => {
    const bucketMinutes = Math.max(1, pace().bucket_ms) / 60_000;
    const count = Math.max(1, Math.round(5 / bucketMinutes));
    const buckets = pace().buckets.slice(-count);
    const minutes = Math.max(1, buckets.length) * bucketMinutes;
    return { minutes, rate: buckets.reduce((sum, eqv) => sum + eqv, 0) / minutes };
  });
  const bucketEnd = (index: number) => pace().now_ms + 1 - (pace().buckets.length - 1 - index) * pace().bucket_ms;

  return (
    <>
      <p>Priced local transcript usage, in eqv of <strong>{pace().reference_model}</strong>. Updated <UtcTime ms={pace().now_ms} />.</p>
      <dl class="usage-stats">
        <div><dt>Today since daemon local midnight</dt><dd>{number.format(pace().today_eqv)} eqv</dd></div>
        <Show when={pace().buckets.length > 0}>
          <div><dt>Recent pace ({number.format(recent().minutes)} min)</dt><dd>{number.format(recent().rate)} eqv/min</dd></div>
        </Show>
      </dl>
      <Show when={pace().reference} fallback={<p>No daily budget configured.</p>}>
        {(reference) => <p>
          Configured daily budget {number.format(BigInt(reference().daily_eqv))} eqv, of which {number.format(BigInt(reference().reserve_eqv))} eqv is reserved.
          Run cap {number.format(BigInt(reference().cap_eqv))} eqv. Reference pace {number.format(reference().eqv_per_minute)} eqv/min until <UtcTime ms={pace().reset_ms} />.
        </p>}
      </Show>
      <Show when={pace().buckets.length > 0}>
        <details>
          <summary>Recent usage buckets</summary>
          <div class="usage-scroll" role="region" aria-label="Recent usage buckets table" tabIndex={0}>
            <table>
              <caption>Priced local transcript usage per bucket</caption>
              <thead><tr><th scope="col">From (inclusive)</th><th scope="col">To (exclusive)</th><th scope="col">Eqv</th></tr></thead>
              <tbody>
                <For each={pace().buckets}>{(eqv, index) => (
                  <tr>
                    <th scope="row"><UtcTime ms={bucketEnd(index()) - pace().bucket_ms} /></th>
                    <td><UtcTime ms={bucketEnd(index())} /></td><td>{number.format(eqv)}</td>
                  </tr>
                )}</For>
              </tbody>
            </table>
          </div>
        </details>
      </Show>
    </>
  );
}

function ProviderLimits(props: { status: Overview; providers: string[] }) {
  return (
    <Show when={props.providers.length > 0} fallback={<p>No provider limit sample reported.</p>}>
      <div class="provider-limits">
        <For each={props.providers}>{(provider) => (
          <ProviderLimit provider={provider} account={props.status.accounts?.find((account) => account.provider === provider)} now={props.status.now_ms} />
        )}</For>
      </div>
    </Show>
  );
}

function ProviderLimit(props: { provider: string; account?: AccountLimit; now: number }) {
  const reserve = () => props.account?.reserve;
  const reported = () => reserve()?.reported;
  const windows = () => (props.account?.windows ?? []).filter((window) => window.source === "reported");

  return (
    <section>
      <h3>{props.provider}</h3>
      <Show when={reported()} fallback={<Show when={windows().length === 0}><p>No provider limit sample reported.</p></Show>}>
        {(sample) => (
          <Show when={(sample().reset_ms ?? sample().observed_ms + sample().window_minutes * 60_000) > props.now}
            fallback={<p>Stale {sample().window_minutes}-minute limit sample, observed <UtcTime ms={sample().observed_ms} />.</p>}>
            <p>
              Reported use {number.format(sample().used_pct)}% of the {sample().window_minutes}-minute window.
              Observed <UtcTime ms={sample().observed_ms} />.
              <Show when={sample().reset_ms != null}> Resets <UtcTime ms={sample().reset_ms!} />.</Show>
            </p>
          </Show>
        )}
      </Show>
      <For each={windows()}>{(window) => (
        <p>
          {window.reset_ms > props.now ? "Reported at limit" : "Stale limit observation"} ({window.kind.replaceAll("_", " ")}).
          Reset <UtcTime ms={window.reset_ms} />.
        </p>
      )}</For>
      <Show when={props.account?.held_until_ms != null && props.account.held_until_ms > props.now}>
        <p>Limit hold until <UtcTime ms={props.account!.held_until_ms!} />.</p>
      </Show>
      <Show when={reserve()}>{(data) => <p>Configured reserve {number.format(data().share_pct)}%.</p>}</Show>
    </section>
  );
}

interface WriteNotice {
  message?: string;
  error?: string;
  findings: LintFinding[];
}

function WriteFeedback(props: { notice?: WriteNotice }) {
  return (
    <Show when={props.notice}>
      {(notice) => (
        <div class="write-feedback" role={notice().error ? "alert" : "status"}>
          <Show when={notice().error}>{(message) => <p>{message()}</p>}</Show>
          <Show when={notice().message}>{(message) => <p>{message()}</p>}</Show>
          <Show when={notice().findings.length}>
            <ul>
              <For each={notice().findings}>{(finding) => (
                <li><strong>{finding.severity}</strong>{" "}{finding.message}</li>
              )}</For>
            </ul>
          </Show>
        </div>
      )}
    </Show>
  );
}

function CardPreview(props: {
  scope: ReadScope;
  identity: string;
  card: number;
  href: string;
  active: boolean;
  busy: boolean;
  placeFromBoard: boolean;
  historyArchived?: boolean;
  timelineRepo?: string;
  timelineRequested?: boolean;
  startHistoryAction: (detail: CardDetail, guard: string, trigger: HTMLButtonElement) => void;
  draft?: CardDraft;
  feedback?: WriteNotice;
  saveBlocked: boolean;
  write: SubmitWrite;
  startEdit: (detail: CardDetail) => void;
  cancelEdit: () => void;
  endEdit: () => void;
  close: () => void;
  back?: () => void;
  dependencyRow: (card: number) => CardListRow | undefined;
  openDependency: (card: number, trigger: HTMLElement) => void;
  dependencyHref: (card: number) => string;
}) {
  const params = { identity: props.identity, card: props.card };
  const preview = createBoardRead({ ...props.scope, visible: () => props.scope.visible() && props.active },
    "card.show", () => params);
  const [timelineOpen, setTimelineOpen] = createSignal(!!props.timelineRequested);
  const timelineRepo = () => props.timelineRepo && (props.timelineRequested ? props.timelineRepo : preview.data()?.repo);
  const timelineId = createUniqueId();
  createEffect(() => { if (props.timelineRequested) setTimelineOpen(true); });
  const [confirmReady, setConfirmReady] = createSignal(false);
  let heading!: HTMLHeadingElement;
  onMount(() => heading.focus());
  createEffect(() => {
    const detail = preview.data();
    if (!detail?.repo || detail.column === "Ready" || (props.placeFromBoard && placementSource(detail.column))) {
      setConfirmReady(false);
    }
  });

  function move(column: "Backlog" | "Ready") {
    setConfirmReady(false);
    void props.write("card.move", { ...params, column });
  }

  return (
    <section class="preview" hidden={!props.active}>
      <div class="dialog-header">
        <div>
          <h2 id={props.active ? "card-dialog-heading" : undefined} ref={heading} tabindex="-1" data-dialog-initial>
            #{props.card}{" "}{preview.data()?.title}
          </h2>
          <a class="card-link" href={props.href}>Card link</a>
        </div>
        <div class="card-actions">
          <Show when={props.back}>
            <button type="button" disabled={props.busy} onClick={() => props.back?.()}>Back to previous card</button>
          </Show>
          <button type="button" disabled={props.busy} onClick={props.close}>Close</button>
        </div>
      </div>
      <WriteFeedback notice={props.feedback} />
      <ReadStatus updatedAt={preview.updatedAt()} error={preview.error()} retry={preview.retry} />
      <Show when={preview.data()} fallback={
        <Show when={!preview.error()}><p role="status">Loading card…</p></Show>
      }>
        {(detail) => (
          <>
            <Show when={detail().run}>
              {(run) => (
                <dl class="run-facts">
                  <Show when={run().attempt > 0}><dt>Current attempt</dt><dd>{run().attempt}</dd></Show>
                  <Show when={run().last_verdict}>
                    {(verdict) => <><dt>Last verdict</dt><dd>{verdict().result} (attempt {verdict().attempt})</dd></>}
                  </Show>
                  <Show when={run().needs_you_reason}>
                    {(reason) => <><dt>Attention</dt><dd>{reason().replaceAll("_", " ")}</dd></>}
                  </Show>
                </dl>
              )}
            </Show>
            <Show when={timelineRepo()}>
              <button type="button" aria-expanded={timelineOpen()} aria-controls={timelineId}
                onClick={() => setTimelineOpen(!timelineOpen())}>Attempt timeline</button>
              <div id={timelineId} hidden={!timelineOpen()}>
                <Show when={props.active && timelineOpen() && timelineRepo()} keyed>{(repo) => (
                  <CardAttemptTimeline scope={props.scope} repo={repo} card={props.card} />
                )}</Show>
              </div>
            </Show>
            <Show when={props.draft} fallback={
              <div class="card-actions">
                <Show when={props.historyArchived !== undefined && detail().column === "Done"
                  && (detail().state == null || ["done", "cancelled", "needs_you"].includes(detail().state!))
                  && props.historyArchived === (detail().archived_ms != null) && detail().placement_guard}>
                  {(guard) => (
                    <button type="button" disabled={props.busy || confirmReady()} onClick={(event) =>
                      props.startHistoryAction(detail(), guard(), event.currentTarget)}>
                      {props.historyArchived ? "Restore card" : "Archive card"}
                    </button>
                  )}
                </Show>
                <button class="edit-card" type="button" disabled={props.busy || confirmReady()} onClick={() => props.startEdit(detail())}>
                  Edit card
                </button>
                <Show when={detail().column !== "Ready" && detail().repo
                  && !(props.placeFromBoard && placementSource(detail().column))}>
                  <Show when={confirmReady()} fallback={
                    <button type="button" disabled={props.busy} onClick={() => setConfirmReady(true)}>
                      Move to Ready
                    </button>
                  }>
                    <div class="card-actions" role="group" aria-label="Confirm move to Ready">
                      <p>Moving to Ready makes this card eligible to run.</p>
                      <button type="button" disabled={props.busy} onClick={() => move("Ready")}>
                        Confirm move to Ready
                      </button>
                      <button type="button" disabled={props.busy} onClick={() => setConfirmReady(false)}>
                        Cancel
                      </button>
                    </div>
                  </Show>
                </Show>
                <Show when={detail().column !== "Backlog" && !(props.placeFromBoard && placementSource(detail().column))}>
                  <button type="button" disabled={props.busy || confirmReady()} onClick={() => move("Backlog")}>
                    Move to Backlog
                  </button>
                </Show>
              </div>
            }>
              {(editing) => (
                <CardEditor label="Save changes" draft={editing()} busy={props.busy} saveBlocked={props.saveBlocked}
                  cancel={props.cancelEdit} save={({ title, body }) => {
                    void props.write("card.edit", { ...params, title, body }, props.endEdit);
                  }} />
              )}
            </Show>
            <CardContent card={detail()} busy={props.busy} dependencyRow={props.dependencyRow}
              openDependency={props.openDependency} dependencyHref={props.dependencyHref}
              scope={props.scope} identity={props.identity} />
          </>
        )}
      </Show>
    </section>
  );
}

const attemptState: Record<TimelineAttemptState, string> = {
  running: "Running", waiting: "Waiting", pending: "Pending", passed: "Passed",
  passed_on_repeat: "Passed on repeat", failed: "Attempt failed", timed_out: "Timed out", stopped: "Stopped",
};
const timelineVerification: Record<TimelineVerificationResult, string> = {
  pass: "Passed", fail: "Failed", timeout: "Timed out", unready: "Not ready",
  pending: "Pending", incomplete: "Incomplete",
};

function CardAttemptTimeline(props: { scope: ReadScope; repo: string; card: number }) {
  const params = { identity: props.scope.connection.identity, repo: props.repo, card: props.card };
  const read = createRead(props.scope, () => params, async (query, signal) => {
    const result = await boardRpc(props.scope.connection, "card.attempt_timeline", query, signal);
    if (result.repo !== query.repo || result.card !== query.card || !Array.isArray(result.attempts)) {
      throw new RpcFailure("The daemon returned a timeline outside the selected card.");
    }
    return result;
  }, "attempt timeline");
  const duration = (ms?: number | null) => ms == null ? "Unavailable" : wallTime(ms);

  return (
    <div class="card-attempt-timeline">
      <Show when={read.error()}>{(error) => (
        <p class="read-error" role="alert">{error()} <button type="button" onClick={read.retry}>Retry timeline</button></p>
      )}</Show>
      <Show when={read.data()} fallback={<Show when={!read.error()}><p role="status">Loading attempt timeline…</p></Show>}>
        {(data) => (
          <Show when={data().attempts.length} fallback={<p>No recorded attempts.</p>}>
            <div class="usage-scroll" role="region" aria-label="Attempt timeline table" tabIndex={0}>
              <table>
                <caption>Attempt timeline for {props.repo} #{props.card}</caption>
                <thead><tr>
                  <th scope="col">Attempt</th><th scope="col">Started (UTC)</th><th scope="col">State</th>
                  <th scope="col">Agent time</th><th scope="col">Resource wait</th><th scope="col">Parked wait</th>
                  <th scope="col">Short verification total</th><th scope="col">Verification runs</th>
                </tr></thead>
                <tbody><For each={data().attempts}>{(entry) => (
                  <tr>
                    <th scope="row">{entry.attempt}</th>
                    <td><UtcTime ms={entry.started_ms} precise /></td>
                    <td>{attemptState[entry.state]}</td>
                    <td>{duration(entry.session_ms)}</td><td>{duration(entry.resource_wait_ms)}</td>
                    <td>{duration(entry.parked_ms)}</td><td>{duration(entry.verdict_ms)}</td>
                    <td><Show when={entry.verifications.length} fallback="None recorded">
                      <Show when={entry.older_verifications}><span>Earlier runs omitted</span></Show>
                      <ul><For each={entry.verifications}>{(run) => (
                        <li>Run {run.run} · {timelineVerification[run.result]} · {duration(run.duration_ms)}</li>
                      )}</For></ul>
                    </Show></td>
                  </tr>
                )}</For></tbody>
              </table>
            </div>
            <Show when={data().older_attempts}><p>Earlier attempts omitted.</p></Show>
          </Show>
        )}
      </Show>
    </div>
  );
}

interface DraftFields {
  title: string;
  body: string;
  repo?: string;
}

type CardDraft = ReturnType<typeof newDraft>;

function newDraft(kind: "new" | "edit", initial: DraftFields) {
  const [fields, setFields] = createSignal(initial);
  return {
    kind, fields,
    requestKey: kind === "new" ? crypto.randomUUID().replaceAll("-", "") : undefined,
    change: (key: keyof DraftFields, value: string) => setFields((previous) => ({ ...previous, [key]: value })),
    dirty: () => {
      const current = fields();
      return current.title !== initial.title || current.body !== initial.body || current.repo !== initial.repo;
    },
  };
}

function CardEditor(props: {
  label: string;
  draft: CardDraft;
  busy: boolean;
  saveBlocked: boolean;
  fieldsLocked?: boolean;
  initialFocus?: boolean;
  cancel: () => void;
  save: (fields: DraftFields) => void;
}) {
  const fields = () => props.draft.fields();
  const readOnly = () => props.busy || !!props.fieldsLocked;
  let titleField!: HTMLInputElement;
  onMount(() => titleField.focus());
  return (
    <form class="editor" aria-label={props.label} aria-busy={props.busy} onSubmit={(event) => {
      event.preventDefault();
      if (!props.busy && !props.saveBlocked) props.save(fields());
    }}>
      <label>Title <input ref={titleField} value={fields().title} required readOnly={readOnly()}
        data-dialog-initial={props.initialFocus ? "" : undefined} onInput={(event) => props.draft.change("title", event.currentTarget.value)} /></label>
      <label>Body <textarea value={fields().body} rows={6} readOnly={readOnly()}
        onInput={(event) => props.draft.change("body", event.currentTarget.value)} /></label>
      <Show when={props.draft.kind === "new"}>
        <label>Repository (optional) <input value={fields().repo} readOnly={readOnly()}
          onInput={(event) => props.draft.change("repo", event.currentTarget.value)} /></label>
      </Show>
      <div class="card-actions">
        <button type="submit" disabled={props.busy || props.saveBlocked}>{props.label}</button>
        <button type="button" disabled={props.busy} onClick={props.cancel}>Cancel</button>
      </div>
    </form>
  );
}

interface BlockerLinks {
  busy: boolean;
  href: (card: number) => string;
  openCard: (card: number, trigger: HTMLElement) => void;
}

function BlockerChainSection(props: BlockerLinks & { scope: ReadScope; identity: string; card: CardDetail }) {
  const [expanded, setExpanded] = createSignal(false);
  const contentId = createUniqueId();
  const repo = createMemo(() => props.card.repo);
  const params = createMemo(() => ({ identity: props.identity, card: props.card.card, repo: repo() }));
  const chain = createBoardRead({
    ...props.scope, visible: () => expanded() && props.scope.visible(), poll: false,
  }, "card.blocker_chain", params);

  return (
    <div class="blocker-chain">
      <button type="button" aria-expanded={expanded()} aria-controls={contentId}
        onClick={() => setExpanded(!expanded())}>Blocking chain</button>
      <div id={contentId} hidden={!expanded()}>
        <ReadStatus error={chain.error()} updatedAt={chain.error() ? chain.updatedAt() : undefined} retry={chain.retry} />
        <Show when={chain.data()} fallback={
          <Show when={expanded() && !chain.error()}><p role="status">Loading blocking chain…</p></Show>
        }>
          {(result) => (
            <>
              <Show when={result().blockers.length} fallback={<p>No dependencies recorded.</p>}>
                <BlockerNodes nodes={result().blockers} busy={props.busy} href={props.href} openCard={props.openCard} />
              </Show>
              <Show when={result().truncated}><p class="card-meta">More dependencies beyond the display limit.</p></Show>
            </>
          )}
        </Show>
      </div>
    </div>
  );
}

function BlockerNodes(props: BlockerLinks & { nodes: CardBlockerNode[] }) {
  return (
    <ul>
      <For each={props.nodes}>{(node) => (
        <li>
          <Show when={node.target} fallback={`#${node.card} · ${node.status === "missing" ? "Missing" : "Cross-repository"}`}>
            {(target) => (
              <>
                <a href={props.href(node.card)} aria-disabled={props.busy || undefined} onClick={(event) => {
                  if (props.busy) {
                    event.preventDefault();
                    return;
                  }
                  if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
                  event.preventDefault();
                  props.openCard(node.card, event.currentTarget);
                }}>#{node.card} {target().title}</a>
                {" · "}{columnLabel(target().column)}
                {node.status === "archived" ? " · Archived" : ""}
                {target().wait ? ` · ${waitLabel[target().wait!]}` : ""}
              </>
            )}
          </Show>
          {node.revisit === "cycle" ? " · Cycle" : node.revisit === "repeated" ? " · Repeated" : ""}
          <Show when={node.blockers.length}>
            <BlockerNodes nodes={node.blockers} busy={props.busy} href={props.href} openCard={props.openCard} />
          </Show>
        </li>
      )}</For>
    </ul>
  );
}

function CardContent(props: {
  card: CardDetail;
  busy: boolean;
  scope: ReadScope;
  identity: string;
  dependencyRow: (card: number) => CardListRow | undefined;
  openDependency: (card: number, trigger: HTMLElement) => void;
  dependencyHref: (card: number) => string;
}) {
  const issue = () => props.card.link?.issue ?? props.card.issue;
  const href = createMemo(() => {
    try {
      const url = new URL(issue() ?? "");
      if ((url.protocol === "https:" || url.protocol === "http:") && !url.username && !url.password) {
        return url.href;
      }
    } catch {
      // A malformed issue reference can still be displayed as text.
    }
  });

  return (
    <>
      <p class="card-meta">
        {props.card.repo ?? "Inbox"} · <strong>{columnLabel(props.card.column)}</strong>{props.card.archived_ms != null ? " · Archived" : ""}
      </p>
      <Show when={props.card.item || props.card.migrated_from}>
        <dl class="run-facts">
          <Show when={props.card.item}>{(item) => <><dt>Item</dt><dd>{item()}</dd></>}</Show>
          <Show when={props.card.migrated_from}>{(old) => <><dt>Imported from</dt><dd>{old()}</dd></>}</Show>
        </dl>
      </Show>
      <CardLabels labels={props.card.labels} />
      <div class="card-blockers" classList={{ "has-blockers": props.card.blocked_by.length > 0 }}>
        <h3>Blocked by</h3>
        <Show when={props.card.blocked_by.length > 0} fallback={<p>None recorded</p>}>
          <ul class="dependencies">
            <For each={props.card.blocked_by}>{(card) => {
              const label = () => {
                const row = props.dependencyRow(card);
                return row ? `#${card} ${row.title} · ${columnLabel(row.column)}` : `#${card} · Status unavailable`;
              };
              return (
                <li>
                  <button type="button" disabled={props.busy} onClick={(event) => props.openDependency(card, event.currentTarget)}>
                    {label()}
                  </button>
                </li>
              );
            }}</For>
          </ul>
          <BlockerChainSection scope={props.scope} identity={props.identity} card={props.card}
            busy={props.busy} href={props.dependencyHref} openCard={props.openDependency} />
        </Show>
      </div>
      <p class="card-text">{props.card.body}</p>
      <Show when={props.card.note}>{(note) => <p class="card-text">{note()}</p>}</Show>
      <Show when={issue()}>
        {(reference) => (
          <>
            <h3>Linked issue</h3>
            <Show when={props.card.link}>
              {(link) => (
                <>
                  <p class="card-text">{link().title}</p>
                  <p class="card-meta">{link().state} · {link().role === "closes" ? "Closes" : "References"}</p>
                </>
              )}
            </Show>
            <p class="card-text">
              <Show when={href()} fallback={reference()}>
                {(url) => <a href={url()} target="_blank" rel="noopener noreferrer">{reference()}</a>}
              </Show>
            </p>
          </>
        )}
      </Show>
      <Show when={props.card.journal.length > 0 || props.card.daemon_comments.length > 0}>
        <h3>Comments</h3>
        <For each={props.card.journal}>{(entry) => (
          <div class="comment">
            <strong>{entry.author}</strong>
            <p class="card-text">{entry.body}</p>
          </div>
        )}</For>
        <For each={props.card.daemon_comments}>{(entry) => (
          <div class="comment"><p class="card-text">{entry.body}</p></div>
        )}</For>
      </Show>
      <Show when={props.card.history.length > 0}>
        <h3>History</h3>
        <ol class="card-history">
          <For each={props.card.history}>{(entry) => (
            <li>
              <strong>{entry.kind.replaceAll("_", " ")}</strong> · {entry.actor} · <UtcTime ms={entry.at_ms} precise />
              <Show when={entry.detail_json && entry.detail_json !== "{}"}>
                <p class="card-text">{entry.detail_json}</p>
              </Show>
            </li>
          )}</For>
        </ol>
      </Show>
    </>
  );
}
