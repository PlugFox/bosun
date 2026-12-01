import { batch, createEffect, createMemo, createSignal, For, onCleanup, onMount, Show } from "solid-js";
import { createBoardRead, type ReadScope } from "./board-read";
import { boardWrite, openBoardSession, WriteFailure, type WriteMethod } from "./rpc";
import type { BoardRpc, CardDetail, CardListRow, LintFinding } from "./wire";

const COLUMNS = ["Backlog", "Ready", "In progress", "Verify", "Done", "Needs you"];
const WIDE_BOARD = "(min-width: 72rem)";
const WRITE_TIMEOUT_MS = 10_000;
const TEST_MUTANT = import.meta.env.MODE === "test" ? import.meta.env.VITE_BOSUN_WEB_MUTANT : undefined;

type SubmitWrite = <Method extends WriteMethod>(
  method: Method, params: BoardRpc[Method]["params"], saved?: () => void,
) => Promise<void>;

interface Connection {
  identity: string;
  token: string;
}

interface DetailVisit {
  card: number;
  trigger?: HTMLButtonElement;
  heading?: HTMLHeadingElement;
}

export function BoardApp() {
  const [connection, setConnection] = createSignal<Connection>();
  const [rejected, setRejected] = createSignal<{ identity: string; message: string }>();

  return (
    <main>
      <h1>Bosun board</h1>
      <Show when={connection()} keyed fallback={
        <ConnectionForm
          rejected={rejected()}
          connect={(value) => batch(() => {
            setRejected(undefined);
            setConnection(value);
          })}
        />
      }>
        {(current) => (
          <Board
            connection={current}
            disconnect={() => setConnection(undefined)}
            rejectToken={(message) => batch(() => {
              setRejected({ identity: current.identity, message });
              setConnection(undefined);
            })}
          />
        )}
      </Show>
    </main>
  );
}

function ConnectionForm(props: {
  rejected?: { identity: string; message: string };
  connect: (connection: Connection) => void;
}) {
  let identityField!: HTMLInputElement;
  let tokenField!: HTMLInputElement;
  onMount(() => (props.rejected ? tokenField : identityField).focus());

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
        <input ref={identityField} value={props.rejected?.identity ?? ""} required />
      </label>
      <label>
        Web bearer token
        <input ref={tokenField} type="password" required />
      </label>
      <button type="submit">{props.rejected ? "Retry" : "Connect"}</button>
    </form>
  );
}

function Board(props: {
  connection: Connection;
  disconnect: () => void;
  rejectToken: ReadScope["rejectToken"];
}) {
  const { identity, token } = props.connection;
  const [visible, setVisible] = createSignal(document.visibilityState === "visible");
  const updateVisibility = () => setVisible(document.visibilityState === "visible");
  document.addEventListener("visibilitychange", updateVisibility);
  onCleanup(() => document.removeEventListener("visibilitychange", updateVisibility));

  const [revision, setRevision] = createSignal(0);
  const refresh = () => setRevision((value) => value + 1);
  const scope: ReadScope = { token, visible, revision, rejectToken: props.rejectToken };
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
  const [feedback, setFeedback] = createSignal<{ error?: string; findings: LintFinding[] }>();
  const lifetime = new AbortController();
  let hasSession = false;
  let selectedButton: HTMLButtonElement | undefined;
  let filter!: HTMLSelectElement;
  let search!: HTMLInputElement;
  let statusControl: HTMLSelectElement | undefined;
  const columnHeadings = new Map<string, HTMLHeadingElement>();
  onMount(() => filter.focus());
  onCleanup(() => lifetime.abort());

  function focusColumn() {
    const control = compact() ? statusControl : columnHeadings.get(status());
    (control?.isConnected ? control : filter).focus();
  }

  function closeDetail() {
    setVisits([]);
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
        refresh();
        if ("warnings" in result && result.warnings.length) {
          setFeedback({ findings: result.warnings });
        }
      });
    } catch (failure) {
      if (lifetime.signal.aborted) return;
      if (failure instanceof WriteFailure) {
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
      <div class="toolbar" hidden={mobileDetail()}>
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
        <button type="button" disabled={busy() || creating()} onClick={() => {
          setFeedback(undefined);
          setCreating(true);
        }}>New card</button>
        <button type="button" disabled={busy()} onClick={refresh}>Refresh board</button>
        <span class="identity">Identity <strong>{identity}</strong></span>
        <button type="button" disabled={busy()} onClick={props.disconnect}>Change connection</button>
      </div>

      <Show when={feedback()}>
        {(notice) => (
          <div class="write-feedback" role={notice().error ? "alert" : "status"}>
            <Show when={notice().error}>{(message) => <p>{message()}</p>}</Show>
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
          <ReadStatus updatedAt={list.updatedAt()} error={list.error()} retry={list.retry} />
          <Show when={rows()} fallback={
            <Show when={!list.error()}><p role="status">Loading board…</p></Show>
          }>
            <label class="status-picker" hidden={!compact()}>
              Status
              <select ref={statusControl} value={status()} onChange={(event) => setStatus(event.currentTarget.value)}>
                <For each={columns}>{(column) => (
                  <option value={column.name}>{column.name} ({column.ids().length})</option>
                )}</For>
              </select>
            </label>
            <p class="shown-count" role="status">Showing {shown()} of {available()} {available() === 1 ? "card" : "cards"}</p>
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
                const heading = `column-${column.name.toLowerCase().replaceAll(" ", "-")}`;
                return (
                  <section class="column" aria-labelledby={heading} hidden={compact() && status() !== column.name}>
                    <h2 id={heading} tabindex="-1" ref={(element) => columnHeadings.set(column.name, element)}>
                      {column.name}
                    </h2>
                    <ul>
                      <For each={column.ids()}>{(card) => (
                        <li>
                          <button class="card" type="button" aria-pressed={selected() === card} disabled={busy()}
                            onClick={(event) => batch(() => {
                              if (selected() !== card) setFeedback(undefined);
                              selectedButton = event.currentTarget;
                              setStatus(column.name);
                              if (selected() !== card || visits().length > 1) setVisits([{ card }]);
                            })}>
                            <span class="card-id">#{card}</span>{" "}{cards().get(card)?.title}
                          </button>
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
              scope={{ ...scope, visible: () => visible() && active() }}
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

function ReadStatus(props: { updatedAt?: Date; error?: string; retry: () => void }) {
  return (
    <>
      <Show when={props.updatedAt}>{(updatedAt) => (
        <p>Last updated <time datetime={updatedAt().toISOString()}>{updatedAt().toLocaleString()}</time></p>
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
        <h2 id={props.active ? "preview-heading" : undefined} ref={(element) => {
          heading = element;
          props.headingRef(element);
        }} tabindex="-1">
          #{props.card}{" "}{preview.data()?.title}
        </h2>
        <button type="button" disabled={props.busy} onClick={props.close}>{props.closeLabel}</button>
      </div>
      <ReadStatus updatedAt={preview.updatedAt()} error={preview.error()} retry={preview.retry} />
      <Show when={preview.data()} fallback={
        <Show when={!preview.error()}><p role="status">Loading card…</p></Show>
      }>
        {(detail) => (
          <>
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
      <p class="card-meta">{props.card.repo ?? "Inbox"} · {props.card.column}{props.card.archived_ms != null ? " · Archived" : ""}</p>
      <p class="card-text">{props.card.body}</p>
      <Show when={props.card.note}>{(note) => <p class="card-text">{note()}</p>}</Show>
      <h3>Blocked by</h3>
      <Show when={props.card.blocked_by.length > 0} fallback={<p>None recorded</p>}>
        <ul class="dependencies">
          <For each={props.card.blocked_by}>{(card) => {
            const label = () => {
              const row = props.dependencyRow(card);
              return row ? `#${card} ${row.title} · ${row.column}` : `#${card} · Status unavailable`;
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
