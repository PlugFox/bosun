import { batch, createEffect, createMemo, createSignal, For, onCleanup, onMount, Show } from "solid-js";
import { createBoardRead, type ReadScope } from "./board-read";
import type { CardDetail } from "./wire";

const COLUMNS = ["Backlog", "Ready", "In progress", "Verify", "Done", "Needs you"];

interface Connection {
  identity: string;
  token: string;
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

  const scope: ReadScope = { token, visible, rejectToken: props.rejectToken };
  const [repo, setRepo] = createSignal("");
  const [repositories, setRepositories] = createSignal<string[]>([]);
  const [selected, setSelected] = createSignal<number>();
  let selectedButton: HTMLButtonElement | undefined;
  let filter!: HTMLSelectElement;
  onMount(() => filter.focus());

  const params = createMemo(() => ({ identity, repo: repo() || undefined }));
  const list = createBoardRead(scope, "card.list", params);
  const rows = createMemo(() => {
    const result = list.data();
    return Array.isArray(result) ? result : result?.cards;
  });
  const cards = createMemo(() => new Map(rows()?.map((row) => [row.card, row])));

  createEffect(() => {
    if (repo()) return;
    const all = rows();
    if (!all) return;
    const names = all.flatMap((row) => row.repo ? [row.repo] : []);
    setRepositories([...new Set(names)].sort((a, b) => a.localeCompare(b)));
  });

  return (
    <>
      <div class="toolbar">
        <label>
          Repository
          <select ref={filter} value={repo()} onChange={(event) => batch(() => {
            setSelected(undefined);
            selectedButton = undefined;
            setRepo(event.currentTarget.value);
          })}>
            <option value="">All repositories</option>
            <For each={repositories()}>{(name) => <option value={name}>{name}</option>}</For>
          </select>
        </label>
        <span class="identity">Identity <strong>{identity}</strong></span>
        <button type="button" onClick={props.disconnect}>Change connection</button>
      </div>

      <Show when={selected()} keyed>
        {(card) => (
          <CardPreview
            scope={scope}
            identity={identity}
            card={card}
            close={() => {
              setSelected(undefined);
              (selectedButton?.isConnected ? selectedButton : filter).focus();
              selectedButton = undefined;
            }}
          />
        )}
      </Show>

      <Show when={list.error()}>
        {(message) => <ReadError message={message()} retry={list.retry} />}
      </Show>
      <Show when={rows()} fallback={
        <Show when={!list.error()}><p role="status">Loading board…</p></Show>
      }>
        {(current) => (
          <div class="columns" role="region" aria-label="Board columns" tabindex="0">
            <For each={COLUMNS}>{(column) => {
              const ids = createMemo(() => current()
                .filter((row) => row.column === column)
                .map((row) => row.card));
              const heading = `column-${column.toLowerCase().replaceAll(" ", "-")}`;
              return (
                <section class="column" aria-labelledby={heading}>
                  <h2 id={heading}>{column}</h2>
                  <ul>
                    <For each={ids()}>{(card) => (
                      <li>
                        <button class="card" type="button" aria-pressed={selected() === card}
                          onClick={(event) => {
                            selectedButton = event.currentTarget;
                            setSelected(card);
                          }}>
                          <span class="card-id">#{card}</span>{" "}{cards().get(card)?.title}
                        </button>
                      </li>
                    )}</For>
                  </ul>
                </section>
              );
            }}</For>
          </div>
        )}
      </Show>
    </>
  );
}

function ReadError(props: { message: string; retry: () => void }) {
  return (
    <div class="read-error">
      <p role="alert">{props.message}</p>
      <button type="button" onClick={props.retry}>Retry</button>
    </div>
  );
}

function CardPreview(props: {
  scope: ReadScope;
  identity: string;
  card: number;
  close: () => void;
}) {
  const params = { identity: props.identity, card: props.card };
  const preview = createBoardRead(props.scope, "card.show", () => params);
  let heading!: HTMLHeadingElement;
  onMount(() => heading.focus());

  return (
    <section class="preview" aria-labelledby="preview-heading">
      <div class="preview-header">
        <h2 id="preview-heading" ref={heading} tabindex="-1">
          #{props.card}
          <Show when={preview.data()}>{(detail) => ` ${detail().title}`}</Show>
        </h2>
        <button type="button" onClick={props.close}>Close detail</button>
      </div>
      <Show when={preview.error()}>
        {(message) => <ReadError message={message()} retry={preview.retry} />}
      </Show>
      <Show when={preview.data()} fallback={
        <Show when={!preview.error()}><p role="status">Loading card…</p></Show>
      }>
        {(detail) => <CardContent card={detail()} />}
      </Show>
    </section>
  );
}

function CardContent(props: { card: CardDetail }) {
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
      <p class="card-meta">{props.card.repo ?? "Inbox"} · {props.card.column}</p>
      <p class="card-text">{props.card.body}</p>
      <Show when={props.card.note}>{(note) => <p class="card-text">{note()}</p>}</Show>
      <h3>Blocked by</h3>
      <Show when={props.card.blocked_by.length > 0} fallback={<p>None recorded</p>}>
        <p>{props.card.blocked_by.map((card) => `#${card}`).join(", ")}</p>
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
