import { batch, createEffect, createMemo, createSignal, For, on, onCleanup, onMount, Show } from "solid-js";
import { createBoardRead, type ReadScope } from "./board-read";
import { boardWrite, openBoardSession, RpcFailure, WriteFailure, type WriteMethod } from "./rpc";
import type {
  AccountLimit, BoardRpc, CardDetail, CardListRow, CardRankColumn, CardRankGuard, CardRankPosition,
  DeliverySample, LintFinding, Overview, Pace, ReflectAttempt, ReflectDelivery, ReflectGroup, TokensByModel, TokenSums,
} from "./wire";

const TEST_MUTANT = import.meta.env.MODE === "test" ? import.meta.env.VITE_BOSUN_WEB_MUTANT : undefined;
// Mutant (`mutant_run_board_column_order`): restore the old order with Attention last.
const COLUMNS = TEST_MUTANT === "mutant_run_board_column_order"
  ? ["Backlog", "Ready", "In progress", "Verify", "Done", "Needs you"]
  : ["Backlog", "Ready", "Needs you", "In progress", "Verify", "Done"];
const WIDE_BOARD = "(min-width: 72rem)";
const WRITE_TIMEOUT_MS = 10_000;
const CONNECTION_KEY = "bosun.dashboard.connection";

function columnLabel(column: string) {
  if (column === "Needs you") return "Attention";
  if (column === "In progress") return "Running";
  return column;
}

type SubmitWrite = <Method extends WriteMethod>(
  method: Method, params: BoardRpc[Method]["params"], saved?: () => void,
) => Promise<void>;

interface Connection {
  identity: string;
  token: string;
}

interface ConnectionActions extends Pick<ReadScope, "rejectToken" | "acceptToken"> {
  connection: Connection;
  disconnect: () => void;
}

function storedConnection(): Connection | undefined {
  try {
    const raw = localStorage.getItem(CONNECTION_KEY);
    if (raw) {
      const value: Partial<Connection> | null = JSON.parse(raw);
      if (typeof value?.identity === "string" && value.identity.trim()
        && typeof value.token === "string" && value.token.trim()) {
        return { identity: value.identity, token: value.token };
      }
    }
  } catch {
    // Disabled or corrupt storage leaves the regular sign-in form available.
  }
}

function rememberConnection(connection?: Connection) {
  try {
    if (connection) localStorage.setItem(CONNECTION_KEY, JSON.stringify(connection));
    else localStorage.removeItem(CONNECTION_KEY);
  } catch {
    // A browser that blocks storage can still connect for the current page.
  }
}

interface DetailVisit {
  card: number;
  trigger?: HTMLButtonElement;
  heading?: HTMLHeadingElement;
}

export function BoardApp() {
  const restored = storedConnection();
  const [connection, setConnection] = createSignal<Connection | undefined>(restored);
  const [rejected, setRejected] = createSignal<{ identity: string; message: string }>();
  const [hash, setHash] = createSignal(window.location.hash);
  const route = () => {
    if (hash() === "#usage") return "usage";
    if (hash() === "#run-analysis") return "run-analysis";
    if (hash() === "#cleanup") return "cleanup";
    return "board";
  };
  const linkedCard = createMemo(() => {
    const match = /^#card-([1-9][0-9]*)$/.exec(hash());
    if (match) {
      const card = Number(match[1]);
      if (Number.isSafeInteger(card)) return card;
    }
  });
  const clearCardLink = () => {
    if (linkedCard() === undefined) return;
    window.history.replaceState(window.history.state, "", "#board");
    setHash("#board");
  };
  const updateRoute = () => setHash(window.location.hash);
  const boardActive = () => route() === "board";
  window.addEventListener("hashchange", updateRoute);
  onCleanup(() => window.removeEventListener("hashchange", updateRoute));

  return (
    <>
      <header class="dashboard-header">
        <div class="dashboard-header-inner">
          <span class="wordmark">Bosun</span>
          <Show when={connection()}>
            <nav class="dashboard-nav" aria-label="Dashboard">
              <a href="#board" aria-current={boardActive() ? "page" : undefined}>Board</a>
              <a href="#usage" aria-current={route() === "usage" ? "page" : undefined}>Usage</a>
              <a href="#run-analysis" aria-current={route() === "run-analysis" ? "page" : undefined}>Run analysis</a>
              <a href="#cleanup" aria-current={route() === "cleanup" ? "page" : undefined}>Cleanup</a>
            </nav>
          </Show>
        </div>
      </header>
      <main>
        <h1>{boardActive() ? "Board" : route() === "usage" ? "Usage"
          : route() === "cleanup" ? "Workspace cleanup" : "Run analysis"}</h1>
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
              setConnection(undefined);
            };
            const rejectToken = (message: string) => batch(() => {
              setRejected({ identity: current.identity, message });
              disconnect();
            });
            const actions = { connection: current, disconnect, acceptToken, rejectToken };
            const [range, setRange] = createSignal<AnalyticsRange>("24h");
            return (
              <>
                <div hidden={!boardActive()}>
                  <Board {...actions}
                    active={boardActive} visible={() => visible() && boardActive()}
                    linkedCard={linkedCard} clearCardLink={clearCardLink} />
                </div>
                <Show when={route() === "usage"}>
                  <Usage {...actions}
                    visible={visible} range={range()} setRange={setRange} />
                </Show>
                <Show when={route() === "run-analysis"}>
                  <RunAnalysis {...actions} visible={visible} />
                </Show>
                <Show when={route() === "cleanup"}>
                  <Cleanup {...actions} visible={visible} />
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
  connect: (connection: Connection) => void;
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

function Board(props: ConnectionActions & {
  active: () => boolean;
  visible: ReadScope["visible"];
  linkedCard: () => number | undefined;
  clearCardLink: () => void;
}) {
  const { identity, token } = props.connection;

  const [revision, setRevision] = createSignal(0);
  const refresh = () => setRevision((value) => value + 1);
  const scope: ReadScope = { token, visible: props.visible, revision, acceptToken: props.acceptToken, rejectToken: props.rejectToken };
  const [repo, setRepo] = createSignal("");
  const [repositories, setRepositories] = createSignal<string[]>([]);
  const [query, setQuery] = createSignal("");
  const viewport = window.matchMedia(WIDE_BOARD);
  const [compact, setCompact] = createSignal(!viewport.matches);
  const [status, setStatus] = createSignal(COLUMNS[0]);
  // Inactive previews retain the exact button that opened the next dependency.
  const [visits, setVisits] = createSignal<DetailVisit[]>([]);
  const activeVisit = () => visits().at(-1);
  const selected = () => activeVisit()?.card;
  const mobileDetail = () => compact() && selected() !== undefined;
  const [creating, setCreating] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const [feedback, setFeedback] = createSignal<{ message?: string; error?: string; findings: LintFinding[] }>();
  const lifetime = new AbortController();
  let hasSession = false;
  let selectedButton: HTMLButtonElement | undefined;
  let filter!: HTMLSelectElement;
  let search!: HTMLInputElement;
  let statusControl: HTMLSelectElement | undefined;
  const columnHeadings = new Map<string, HTMLHeadingElement>();
  onMount(() => { if (props.active()) filter.focus(); });
  onCleanup(() => lifetime.abort());

  createEffect(on(props.linkedCard, (card, previous) => {
    if (card !== undefined) {
      selectedButton = undefined;
      setFeedback(undefined);
      setVisits([{ card }]);
    } else if (previous !== undefined && visits()[0]?.card === previous) {
      setVisits([]);
    }
  }));

  function focusColumn() {
    const control = compact() ? statusControl : columnHeadings.get(status());
    (control?.isConnected ? control : filter).focus();
  }

  function closeDetail() {
    setVisits([]);
    props.clearCardLink();
    if (selectedButton?.isConnected && !selectedButton.closest("[hidden]")) {
      selectedButton.focus();
    } else {
      focusColumn();
    }
    selectedButton = undefined;
  }

  function changeRepo(value: string) {
    batch(() => {
      setVisits([]);
      props.clearCardLink();
      selectedButton = undefined;
      setFeedback(undefined);
      setRepo(value);
    });
  }

  function openDependency(card: number, trigger: HTMLButtonElement) {
    // Mutant (`mutant_web_dependency_visible_only`): refuse IDs outside the visible list.
    if (TEST_MUTANT === "mutant_web_dependency_visible_only"
      && !columns.some((column) => (!compact() || column.name === status()) && column.ids().includes(card))) return;
    batch(() => {
      setFeedback(undefined);
      setVisits((previous) => [...previous, { card, trigger }]);
    });
  }

  function backToPreviousCard() {
    const trigger = activeVisit()?.trigger;
    batch(() => {
      setFeedback(undefined);
      setVisits((previous) => previous.slice(0, -1));
    });
    if (trigger?.isConnected && !trigger.closest("[hidden]")) trigger.focus();
    else activeVisit()?.heading?.focus();
  }

  function updateViewport() {
    const focused = document.activeElement;
    setCompact(!viewport.matches);
    if (focused?.closest("[hidden]")) {
      if (mobileDetail()) activeVisit()?.heading?.focus();
      else focusColumn();
    }
  }

  viewport.addEventListener("change", updateViewport);
  onCleanup(() => viewport.removeEventListener("change", updateViewport));

  const writeSignal = () => AbortSignal.any([lifetime.signal, AbortSignal.timeout(WRITE_TIMEOUT_MS)]);
  const write: SubmitWrite = async (method, params, saved) => {
    if (busy()) return;
    setBusy(true);
    setFeedback(undefined);
    try {
      if (!hasSession) {
        await openBoardSession(token, writeSignal());
        hasSession = true;
      }
      const result = await boardWrite(token, method, params, writeSignal());
      if (lifetime.signal.aborted) return;
      batch(() => {
        saved?.();
        if (method !== "card.rank") refresh();
        if ("warnings" in result && result.warnings.length) {
          setFeedback({ findings: result.warnings });
        }
      });
    } catch (failure) {
      if (lifetime.signal.aborted) return;
      if (failure instanceof RpcFailure && failure.unauthorized) {
        props.rejectToken(failure.message);
      } else if (failure instanceof WriteFailure) {
        if (failure.sessionExpired) hasSession = false;
        setFeedback({ error: failure.message, findings: failure.findings });
      } else {
        setFeedback({ error: "The write outcome is unknown. Refresh the board before submitting again.", findings: [] });
      }
    } finally {
      if (!lifetime.signal.aborted) setBusy(false);
    }
  };

  const params = createMemo(() => ({ identity, repo: repo() || undefined }));
  const list = createBoardRead(scope, "card.list", params);
  const [rankRefresh, setRankRefresh] = createSignal<{
    snapshot?: Date;
    column: CardRankColumn;
    trigger?: HTMLButtonElement;
  }>();
  const canRank = () => !busy() && !rankRefresh() && !list.error();
  const [drag, setDrag] = createSignal<{ card: number; column: CardRankColumn }>();
  const [dropTarget, setDropTarget] = createSignal<{ card: number; position: CardRankPosition }>();

  createEffect(() => {
    const pending = rankRefresh();
    const snapshot = list.updatedAt();
    if (!pending || !snapshot || pending.snapshot === snapshot) return;
    setRankRefresh(undefined);
    queueMicrotask(() => {
      if (!pending.trigger || document.activeElement !== document.body || !props.active() || mobileDetail()) return;
      if (pending.trigger.isConnected && !pending.trigger.closest("[hidden]")) {
        pending.trigger.focus();
      } else if (compact()) {
        focusColumn();
      } else {
        columnHeadings.get(pending.column)?.focus();
      }
    });
  });

  async function reorder(card: number, guard: CardRankGuard, trigger?: HTMLButtonElement) {
    if (!canRank() || card === guard.anchor) return;
    await write("card.rank", { identity, card, guard }, () => {
      setFeedback({ message: `Moved C-${card} in ${guard.column}.`, findings: [] });
    });
    if (lifetime.signal.aborted) return;
    batch(() => {
      setRankRefresh({ snapshot: list.updatedAt(), column: guard.column, trigger });
      refresh();
    });
  }

  function clearDrag() {
    setDrag(undefined);
    setDropTarget(undefined);
  }

  function dropGuard(event: DragEvent, row: HTMLElement, column: CardRankColumn | undefined, ids: number[], anchor: number) {
    const source = drag();
    if (!source || !column || source.column !== column || source.card === anchor || !canRank()) return;
    const bounds = row.getBoundingClientRect();
    const position = event.clientY < bounds.top + bounds.height / 2 ? "before" : "after";
    const from = ids.indexOf(source.card);
    const to = ids.indexOf(anchor);
    if (from < 0 || to === from + (position === "before" ? 1 : -1)) return;
    return { column, anchor, position } satisfies CardRankGuard;
  }

  const rows = createMemo(() => {
    const result = list.data();
    return Array.isArray(result) ? result : result?.cards;
  });
  const cards = createMemo(() => new Map(rows()?.map((row) => [row.card, row])));
  const [allCards, setAllCards] = createSignal<ReadonlyMap<number, CardListRow>>(new Map());
  const term = createMemo(() => query().trim().toLowerCase());
  const matchingRows = createMemo(() => {
    const text = term();
    const id = /^(?:c-)?(\d+)$/.exec(text)?.[1];
    const current = rows() ?? [];
    if (id !== undefined) {
      // Mutant (`mutant_web_search_partial_id`): C-12 also matches C-123.
      if (TEST_MUTANT === "mutant_web_search_partial_id") {
        return current.filter((row) => String(row.card).includes(id));
      }
      return current.filter((row) => String(row.card) === id);
    }
    return text ? current.filter((row) => row.title.toLowerCase().includes(text)) : current;
  });
  const columns = COLUMNS.map((name) => ({
    name,
    ids: createMemo(() => matchingRows().filter((row) => row.column === name).map((row) => row.card)),
  }));
  const shown = createMemo(() => columns.reduce((count, column) =>
    compact() && column.name !== status() ? count : count + column.ids().length, 0));
  const available = createMemo(() => {
    const current = rows() ?? [];
    return compact() ? current.filter((row) => row.column === status()).length : current.length;
  });

  createEffect(() => {
    if (repo()) return;
    const all = rows();
    if (!all) return;
    setAllCards(cards());
    const names = all.flatMap((row) => row.repo ? [row.repo] : []);
    setRepositories([...new Set(names)].sort((a, b) => a.localeCompare(b)));
  });

  function dependencyRow(card: number) {
    const current = cards().get(card);
    if (current || !repo()) return current;
    // Only use the last board-wide snapshot for rows outside the current repository.
    const known = allCards().get(card);
    return known?.repo === repo() ? undefined : known;
  }

  function clearEmptyResults() {
    if (term()) {
      setQuery("");
    } else {
      batch(() => {
        if (repo()) changeRepo("");
        setStatus(allCards().values().next().value?.column ?? COLUMNS[0]);
      });
    }
    search.focus();
  }

  return (
    <>
      <div class="toolbar board-toolbar" hidden={mobileDetail()}>
        <div class="board-filters">
          <label>
            Repository
            <select ref={filter} value={repo()} disabled={busy()}
              onChange={(event) => changeRepo(event.currentTarget.value)}>
              <option value="">All repositories</option>
              <For each={repositories()}>{(name) => <option value={name}>{name}</option>}</For>
            </select>
          </label>
          <label>
            Search cards
            <input ref={search} type="search" placeholder="Title, C-12, or 12" value={query()}
              onInput={(event) => setQuery(event.currentTarget.value)} />
          </label>
        </div>
        <div class="board-actions">
          <button class="primary-action" type="button" disabled={busy() || creating()} onClick={() => {
            setFeedback(undefined);
            setCreating(true);
          }}>New card</button>
          <span class="refresh-control">
            {/* Mutant (`mutant_run_board_refresh_name`): drop the icon button's accessible name. */}
            <button class="icon-button" type="button" disabled={busy()} onClick={refresh}
              aria-label={TEST_MUTANT === "mutant_run_board_refresh_name" ? undefined : "Refresh board"}>
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"
                stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <path d="M20 10a8 8 0 0 0-13.7-4.7L4 8m0-5v5h5m-5 6a8 8 0 0 0 13.7 4.7L20 16m0 5v-5h-5" />
              </svg>
            </button>
            <span class="refresh-tooltip" aria-hidden="true">Refresh board</span>
          </span>
        </div>
        <div class="board-account">
          <span class="identity">Identity <strong>{identity}</strong></span>
          <button type="button" disabled={busy()} onClick={props.disconnect}>Change connection</button>
        </div>
      </div>

      <Show when={feedback()}>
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
      <Show when={creating()}>
        <div hidden={mobileDetail()}>
          <CardEditor
            label="Create in Backlog"
            repo={repo()}
            busy={busy()}
            cancel={() => setCreating(false)}
            save={(title, body, repository) => {
              void write("card.new", { identity, title, body, repo: repository }, () => setCreating(false));
            }}
          />
        </div>
      </Show>

      <div class="board-layout" classList={{ compact: compact(), "with-detail": selected() !== undefined }}>
        <div class="board-list" hidden={mobileDetail()}>
          <Show when={rows()}>
            <label class="status-picker" hidden={!compact()}>
              Status
              <select ref={statusControl} value={status()} onChange={(event) => setStatus(event.currentTarget.value)}>
                <For each={columns}>{(column) => (
                  <option value={column.name}>{columnLabel(column.name)} ({column.ids().length})</option>
                )}</For>
              </select>
            </label>
          </Show>
          <div class="board-summary">
            <Show when={rows()}>
              <p class="shown-count" role="status">Showing {shown()} of {available()} {available() === 1 ? "card" : "cards"}</p>
            </Show>
            <ReadStatus updatedAt={list.updatedAt()} error={list.error()} retry={list.retry} />
          </div>
          <Show when={rows()} fallback={
            <Show when={!list.error()}><p role="status">Loading board…</p></Show>
          }>
            <Show when={shown() === 0}>
              <div class="empty-results">
                <p>{term() ? "No matching cards." : "No cards to show."}</p>
                <Show when={term() || repo() || (compact() && allCards().size)}>
                  <button type="button" disabled={busy() && !term()} onClick={clearEmptyResults}>
                    {term() ? "Clear search" : "Reset filters"}
                  </button>
                </Show>
              </div>
            </Show>
            <div class="columns" role="region" aria-label="Board columns">
              <For each={columns}>{(column) => {
                const slug = column.name.toLowerCase().replaceAll(" ", "-");
                const heading = `column-${slug}`;
                const rankColumn = column.name === "Backlog" || column.name === "Ready" ? column.name : undefined;
                return (
                  <section class="column" aria-labelledby={heading} data-column={slug}
                    classList={{ "selected-column": status() === column.name }} hidden={compact() && status() !== column.name}>
                    <div class="column-header">
                      <h2 id={heading} tabindex="-1" ref={(element) => columnHeadings.set(column.name, element)}>
                        {columnLabel(column.name)}
                      </h2>
                      <span class="column-count" aria-hidden="true">{column.ids().length}</span>
                    </div>
                    <Show when={rankColumn && (repo() || term()) && column.ids().length === 1}>
                      <p class="order-hint">Show more cards in this column to reorder.</p>
                    </Show>
                    <Show when={!compact() && !column.ids().length}>
                      <p class="column-empty">No cards</p>
                    </Show>
                    <ul class="column-cards" hidden={!column.ids().length}>
                      <For each={column.ids()}>{(card, index) => (
                        <li class="card-item" classList={{
                          "drop-before": dropTarget()?.card === card && dropTarget()?.position === "before",
                          "drop-after": dropTarget()?.card === card && dropTarget()?.position === "after",
                        }}
                          onDragOver={(event) => {
                            const guard = dropGuard(event, event.currentTarget, rankColumn, column.ids(), card);
                            if (!guard) {
                              if (dropTarget()?.card === card) setDropTarget(undefined);
                              return;
                            }
                            event.preventDefault();
                            if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
                            setDropTarget({ card, position: guard.position });
                          }}
                          onDragLeave={(event) => {
                            if (event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget)) return;
                            if (dropTarget()?.card === card) setDropTarget(undefined);
                          }}
                          onDrop={(event) => {
                            const source = drag();
                            const guard = dropGuard(event, event.currentTarget, rankColumn, column.ids(), card);
                            clearDrag();
                            if (!source || !guard) return;
                            event.preventDefault();
                            void reorder(source.card, guard);
                          }}>
                          <button class="card" type="button" aria-pressed={selected() === card} disabled={busy()}
                            aria-labelledby={`card-${card}-heading`} aria-describedby={`card-${card}-context`}
                            draggable={!!rankColumn && column.ids().length > 1 && canRank()}
                            onDragStart={(event) => {
                              if (!rankColumn || !canRank() || column.ids().length < 2) {
                                event.preventDefault();
                                return;
                              }
                              setDrag({ card, column: rankColumn });
                              if (event.dataTransfer) {
                                event.dataTransfer.effectAllowed = "move";
                                event.dataTransfer.setData("text/plain", "card");
                              }
                            }}
                            onDragEnd={clearDrag}
                            onClick={(event) => batch(() => {
                              if (selected() !== card) setFeedback(undefined);
                              selectedButton = event.currentTarget;
                              setStatus(column.name);
                              if (selected() !== card || visits().length > 1) {
                                batch(() => {
                                  if (props.linkedCard() !== card) props.clearCardLink();
                                  setVisits([{ card }]);
                                });
                              }
                            })}>
                            <span class="card-heading" id={`card-${card}-heading`}>
                              <span class="card-id">#{card}</span>{" "}{cards().get(card)?.title}
                            </span>
                            <span class="card-context" id={`card-${card}-context`}>
                              {cards().get(card)?.repo ?? "Inbox"}
                              <CardLabels labels={cards().get(card)?.labels ?? []} />
                            </span>
                          </button>
                          {rankColumn && (
                            <div class="rank-actions" role="group" aria-label={`Order C-${card}`}>
                              <For each={["before", "after"] as const}>{(position) => {
                                const up = position === "before";
                                const anchor = () => column.ids()[index() + (up ? -1 : 1)];
                                return (
                                  <button type="button" aria-disabled={!canRank() || anchor() === undefined}
                                    onClick={(event) => {
                                      const neighbor = anchor();
                                      if (neighbor === undefined) return;
                                      const trigger = event.currentTarget;
                                      void reorder(card, { column: rankColumn, anchor: neighbor, position },
                                        document.activeElement === trigger ? trigger : undefined);
                                    }}>
                                    {up ? "Move up" : "Move down"}
                                  </button>
                                );
                              }}</For>
                            </div>
                          )}
                        </li>
                      )}</For>
                    </ul>
                  </section>
                );
              }}</For>
            </div>
          </Show>
        </div>
        <For each={visits()}>{(visit) => {
          const active = () => visit === activeVisit();
          return (
            <CardPreview
              scope={{ ...scope, visible: () => scope.visible() && active() }}
              identity={identity}
              card={visit.card}
              active={active()}
              busy={busy()}
              write={write}
              closeLabel={visit.trigger ? "Back to previous card" : compact() ? "Back to board" : "Close detail"}
              headingRef={(element) => visit.heading = element}
              close={visit.trigger ? backToPreviousCard : closeDetail}
              dependencyRow={dependencyRow}
              openDependency={openDependency}
            />
          );
        }}</For>
      </div>
    </>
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

function Cleanup(props: ConnectionActions & { visible: ReadScope["visible"] }) {
  const { identity, token } = props.connection;
  const inventory = createBoardRead({
    token, visible: props.visible, revision: () => 0, poll: false,
    acceptToken: props.acceptToken, rejectToken: props.rejectToken,
  }, "cleanup.inventory", () => ({ identity }));
  const entries = () => inventory.data()?.entries ?? [];
  const eligible = () => entries().filter((entry) => !entry.protected);
  const knownBytes = () => eligible().reduce((sum, entry) => sum + (entry.bytes ?? 0), 0);
  const unknownSize = () => eligible().filter((entry) => entry.bytes == null).length;

  return (
    <>
      <div class="toolbar">
        <button type="button" onClick={inventory.retry}>Refresh inventory</button>
        <span class="identity">Identity <strong>{identity}</strong></span>
        <button type="button" onClick={props.disconnect}>Change connection</button>
      </div>
      <ReadStatus updatedAt={inventory.updatedAt()} error={inventory.error()} retry={inventory.retry} />
      <Show when={inventory.data()} fallback={
        <Show when={!inventory.error()}><p role="status">Loading inventory…</p></Show>
      }>
        <Show when={entries().length > 0} fallback={<p>No workspace leftovers found.</p>}>
          <section class="usage-panel">
            <p>Known reclaimable size: {formatBytes(knownBytes())}.
              <Show when={unknownSize() > 0}> Unknown size: {unknownSize()}.</Show>
            </p>
            <div class="usage-scroll">
              <table>
                <caption>Workspace leftovers</caption>
                <thead><tr>
                  <th scope="col">Repository</th><th scope="col">Path</th>
                  <th scope="col">Assessment</th><th scope="col">Recorded size</th>
                </tr></thead>
                <tbody><For each={entries()}>{(entry) => (
                  <tr>
                    <th scope="row">{entry.repo}</th><td>{entry.path}</td>
                    <td>{entry.protected ? "Protected" : "Candidate"} · {entry.reason.replaceAll("_", " ")}</td>
                    <td>{entry.bytes == null ? "Unknown" : formatBytes(entry.bytes)}</td>
                  </tr>
                )}</For></tbody>
              </table>
            </div>
          </section>
        </Show>
      </Show>
    </>
  );
}

function formatBytes(bytes: number) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 ** 2) return `${number.format(bytes / 1024)} KiB`;
  if (bytes < 1024 ** 3) return `${number.format(bytes / 1024 ** 2)} MiB`;
  return `${number.format(bytes / 1024 ** 3)} GiB`;
}

function ReadStatus(props: { updatedAt?: Date; error?: string; retry: () => void }) {
  return (
    <>
      <Show when={props.updatedAt}>{(updatedAt) => (
        <p class="read-updated">Last updated <time datetime={updatedAt().toISOString()}>{updatedAt().toLocaleString()}</time></p>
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

type AnalyticsRange = "24h" | "7d";
const RANGE_MS: Record<AnalyticsRange, number> = { "24h": 86_400_000, "7d": 604_800_000 };
const number = new Intl.NumberFormat("en", { maximumFractionDigits: 2 });
const utc = new Intl.DateTimeFormat("en", {
  dateStyle: "medium", timeStyle: "medium", timeZone: "UTC", hourCycle: "h23",
});

function Usage(props: ConnectionActions & {
  visible: ReadScope["visible"];
  range: AnalyticsRange;
  setRange: (range: AnalyticsRange) => void;
}) {
  const { identity, token } = props.connection;
  const [revision, setRevision] = createSignal(0);
  const scope: ReadScope = { token, visible: props.visible, revision, acceptToken: props.acceptToken, rejectToken: props.rejectToken };
  const usage = createBoardRead(scope, "tokens.by_model", () => {
    const duration = RANGE_MS[props.range];
    return () => {
      const to_ms = Date.now();
      return { identity, from_ms: to_ms - duration, to_ms };
    };
  });
  const pace = createBoardRead(scope, "tokens.pace", () => ({ identity }));
  const status = createBoardRead(scope, "status.overview", () => ({ identity }));
  const accounts = () => status.data()?.accounts ?? [];
  const providers = createMemo(() => Array.from(new Set([
    ...(usage.data()?.transcript_providers ?? []),
    ...(usage.data()?.provider_rows ?? []).map((row) => row.provider),
    ...accounts().map((account) => account.provider),
  ])).sort());

  return (
    <div class="usage">
      <div class="toolbar">
        <label>
          Transcript range
          <AnalyticsRangeSelect range={props.range} setRange={props.setRange} />
        </label>
        <button type="button" onClick={() => setRevision((value) => value + 1)}>Refresh usage</button>
        <span class="identity">Identity <strong>{identity}</strong></span>
        <button type="button" onClick={props.disconnect}>Change connection</button>
      </div>

      <section class="usage-panel" aria-labelledby="usage-breakdown">
        <h2 id="usage-breakdown">Local transcript usage</h2>
        <ReadStatus updatedAt={usage.updatedAt()} error={usage.error()} retry={usage.retry} />
        <Show when={usage.data()} fallback={<Show when={!usage.error()}><p role="status">Loading transcript usage…</p></Show>}>
          {(data) => <UsageBreakdown data={data()} providers={providers()} />}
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

function AnalyticsRangeSelect(props: { range: AnalyticsRange; setRange: (range: AnalyticsRange) => void }) {
  return (
    <select value={props.range} onChange={(event) => props.setRange(event.currentTarget.value as AnalyticsRange)}>
      <option value="24h">Last 24 hours</option>
      <option value="7d">Last 7 days</option>
    </select>
  );
}

function RunAnalysis(props: ConnectionActions & {
  visible: ReadScope["visible"];
}) {
  const { identity, token } = props.connection;
  const [revision, setRevision] = createSignal(0);
  const [range, setRange] = createSignal<AnalyticsRange>("24h");
  const [repo, setRepo] = createSignal("");
  const [repositories, setRepositories] = createSignal<string[]>([]);
  const [selectedGroup, setSelectedGroup] = createSignal<string>();
  const [selectedAttempt, setSelectedAttempt] = createSignal<string>();
  const scope: ReadScope = { token, visible: props.visible, revision, acceptToken: props.acceptToken, rejectToken: props.rejectToken };
  const report = createBoardRead(scope, "reflect.get", () => {
    const duration = RANGE_MS[range()];
    const repository = repo() || undefined;
    return () => {
      const to_ms = Date.now();
      return { identity, repo: repository, from_ms: to_ms - duration, to_ms };
    };
  });
  const groups = createMemo(() => report.data()?.groups ?? []);
  const group = createMemo(() => groups().find((value) => groupKey(value) === selectedGroup()) ?? groups()[0]);
  const wallMax = createMemo(() => groups().reduce((max, value) => Math.max(max, value.wall_ms), 1));

  createEffect(() => {
    const data = report.data();
    if (data) setRepositories(data.repositories);
  });

  function selectGroup(key?: string) {
    setSelectedGroup(key);
    setSelectedAttempt(undefined);
  }

  return (
    <div class="usage run-analysis">
      <div class="toolbar">
        <label>
          Repository
          <select value={repo()} onChange={(event) => batch(() => {
            selectGroup();
            setRepo(event.currentTarget.value);
          })}>
            <option value="">All repositories</option>
            <For each={repositories()}>{(name) => <option value={name}>{name}</option>}</For>
          </select>
        </label>
        <label>
          Time range
          <AnalyticsRangeSelect range={range()} setRange={(value) => batch(() => {
            selectGroup();
            setRange(value);
          })} />
        </label>
        <button type="button" onClick={() => setRevision((value) => value + 1)}>Refresh run analysis</button>
        <span class="identity">Identity <strong>{identity}</strong></span>
        <button type="button" onClick={props.disconnect}>Change connection</button>
      </div>

      <Show when={report.data()?.delivery}>
        {(delivery) => <DeliveryMetrics data={delivery()} />}
      </Show>
      <section class="usage-panel" aria-labelledby="run-attempts">
        <h2 id="run-attempts">Attempts by repository and provider</h2>
        <ReadStatus updatedAt={report.updatedAt()} error={report.error()} retry={report.retry} />
        <Show when={report.data()} fallback={<Show when={!report.error()}><p role="status">Loading run analysis…</p></Show>}>
          {(data) => (
            <>
              <p>Attempt starts from <UtcTime ms={data().from_ms} precise /> to <UtcTime ms={data().to_ms} precise /> (end exclusive).</p>
              <p>Items attempted are distinct within each group. The Done count for this period is unavailable.</p>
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

function DeliveryMetrics(props: { data: ReflectDelivery }) {
  const showTime = (sample: DeliverySample) => sample.median == null ? "Unavailable" : wallTime(sample.median);
  const showTokens = (sample: DeliverySample) => sample.median == null ? "Unavailable" : number.format(sample.median);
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
        ]}>{(metric) => (
          <div><dt>{metric.label}</dt><dd>{metric.value}</dd><small>{metric.coverage} / {props.data.completed} cards</small></div>
        )}</For>
      </dl>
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

function UsageBreakdown(props: { data: TokensByModel; providers: string[] }) {
  const summary = () => props.data.summary;
  const rows = createMemo(() => props.data.provider_rows ?? props.data.rows.map((row) => ({ ...row, provider: "Provider unavailable" })));
  const missing = () => props.data.provider_rows == null ? [] :
    props.providers.filter((provider) => !rows().some((row) => row.provider === provider));
  const chartMax = () => rows().reduce((max, row) => Math.max(max, row.sums.eqv), 1);

  return (
    <>
      <p>
        From <UtcTime ms={summary().from_ms!} /> (inclusive) to <UtcTime ms={summary().to_ms!} /> (exclusive).
      </p>
      <p>Raw counts cover recorded messages. Eqv measures priced usage in input-equivalent tokens of <strong>{summary().reference_model}</strong>.</p>
      <Show when={rows().length > 0} fallback={<p>No local transcript usage recorded in this range.</p>}>
        <figure class="usage-chart">
          <figcaption>Weighted usage by model · Total {number.format(summary().total.eqv)} eqv</figcaption>
          <ul>
            <For each={rows()}>{(row) => {
              const label = `${row.provider} / ${row.model}`;
              const value = `${number.format(row.sums.eqv)} eqv`;
              return (
                <li>
                  <span>{label}</span>
                  <meter min={0} max={chartMax()} value={row.sums.eqv} aria-label={`${label}, weighted usage`} aria-valuetext={value} />
                  <span>{value}</span>
                </li>
              );
            }}</For>
          </ul>
        </figure>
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
      <td>{number.format(sums().eqv)}</td>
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

function CardPreview(props: {
  scope: ReadScope;
  identity: string;
  card: number;
  active: boolean;
  busy: boolean;
  write: SubmitWrite;
  closeLabel: string;
  headingRef: (element: HTMLHeadingElement) => void;
  close: () => void;
  dependencyRow: (card: number) => CardListRow | undefined;
  openDependency: (card: number, trigger: HTMLButtonElement) => void;
}) {
  const params = { identity: props.identity, card: props.card };
  const preview = createBoardRead(props.scope, "card.show", () => params);
  const [editing, setEditing] = createSignal(false);
  const [confirmReady, setConfirmReady] = createSignal(false);
  let heading!: HTMLHeadingElement;
  onMount(() => heading.focus());
  createEffect(() => {
    const detail = preview.data();
    if (!detail?.repo || detail.column === "Ready") setConfirmReady(false);
  });

  function move(column: "Backlog" | "Ready") {
    setConfirmReady(false);
    void props.write("card.move", { ...params, column });
  }

  return (
    <section class="preview" hidden={!props.active} aria-labelledby={props.active ? "preview-heading" : undefined}>
      <div class="preview-header">
        <div>
          <h2 id={props.active ? "preview-heading" : undefined} ref={(element) => {
            heading = element;
            props.headingRef(element);
          }} tabindex="-1">
            #{props.card}{" "}{preview.data()?.title}
          </h2>
          <a class="card-link" href={`#card-${props.card}`}>Card link</a>
        </div>
        <button type="button" disabled={props.busy} onClick={props.close}>{props.closeLabel}</button>
      </div>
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
            <Show when={editing()} fallback={
              <div class="card-actions">
                <button type="button" disabled={props.busy || confirmReady()} onClick={() => setEditing(true)}>
                  Edit card
                </button>
                <Show when={detail().column !== "Ready" && detail().repo}>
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
                <Show when={detail().column !== "Backlog"}>
                  <button type="button" disabled={props.busy || confirmReady()} onClick={() => move("Backlog")}>
                    Move to Backlog
                  </button>
                </Show>
              </div>
            }>
              <CardEditor
                label="Save changes"
                title={detail().title}
                body={detail().body}
                busy={props.busy}
                cancel={() => setEditing(false)}
                save={(title, body) => {
                  void props.write("card.edit", { ...params, title, body }, () => setEditing(false));
                }}
              />
            </Show>
            <CardContent card={detail()} busy={props.busy} dependencyRow={props.dependencyRow}
              openDependency={props.openDependency} />
          </>
        )}
      </Show>
    </section>
  );
}

function CardEditor(props: {
  label: string;
  title?: string;
  body?: string;
  repo?: string;
  busy: boolean;
  cancel: () => void;
  save: (title: string, body: string, repo?: string) => void;
}) {
  // Seed the form once. The inputs keep their draft while the server snapshot updates.
  const { title, body, repo } = props;
  let titleField!: HTMLInputElement;
  let bodyField!: HTMLTextAreaElement;
  let repoField: HTMLInputElement | undefined;
  onMount(() => titleField.focus());
  return (
    <form class="editor" aria-label={props.label} aria-busy={props.busy} onSubmit={(event) => {
      event.preventDefault();
      if (!props.busy) props.save(titleField.value, bodyField.value, repoField?.value.trim() || undefined);
    }}>
      <label>Title <input ref={titleField} value={title ?? ""} required disabled={props.busy} /></label>
      <label>Body <textarea ref={bodyField} value={body ?? ""} rows={6} disabled={props.busy} /></label>
      <Show when={repo !== undefined}>
        <label>Repository (optional) <input ref={repoField} value={repo} disabled={props.busy} /></label>
      </Show>
      <div class="card-actions">
        <button type="submit" disabled={props.busy}>{props.label}</button>
        <button type="button" disabled={props.busy} onClick={props.cancel}>Cancel</button>
      </div>
    </form>
  );
}

function CardContent(props: {
  card: CardDetail;
  busy: boolean;
  dependencyRow: (card: number) => CardListRow | undefined;
  openDependency: (card: number, trigger: HTMLButtonElement) => void;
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
    </>
  );
}
