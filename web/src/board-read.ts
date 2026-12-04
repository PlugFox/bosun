import { batch, createEffect, createSignal, onCleanup, untrack, type Accessor } from "solid-js";
import { boardRpc, PageChanged, readSubject, ReportRepositoryUnavailable, RpcFailure, type DashboardConnection, type ReadMethod } from "./rpc";
import type { BoardRpc, CardPage, CardPageParams, CardPageRow } from "./wire";

const REFRESH_MS = 30_000;
const REQUEST_TIMEOUT_MS = 10_000;
const FIRST_RETRY_MS = 5_000;
const MAX_RETRY_MS = 60_000;

export interface ReadScope {
  connection: DashboardConnection;
  visible: Accessor<boolean>;
  revision: Accessor<number>;
  acceptToken: () => void;
  rejectToken: (message: string) => void;
  poll?: boolean;
}

export function createBoardRead<Method extends ReadMethod>(
  scope: ReadScope,
  method: Method,
  params: Accessor<BoardRpc[Method]["params"] | (() => BoardRpc[Method]["params"])>,
  onMissingRepo?: (repo: string) => void,
) {
  return createRead(scope, params, async (query, signal) => {
    try {
      return await boardRpc(scope.connection, method, typeof query === "function" ? query() : query, signal);
    } catch (failure) {
      if (!signal.aborted && failure instanceof ReportRepositoryUnavailable) onMissingRepo?.(failure.repo);
      throw failure;
    }
  }, readSubject(method));
}

export function createRead<Query, Result>(
  scope: ReadScope,
  params: Accessor<Query>,
  load: (query: Query, signal: AbortSignal, previous?: Result) => Promise<Result>,
  subject = "board",
) {
  const [snapshot, setSnapshot] = createSignal<{
    result: Result;
    updatedAt: Date;
  }>();
  const [error, setError] = createSignal<string>();
  const [loading, setLoading] = createSignal(false);
  const [attempt, setAttempt] = createSignal(0);
  let previous: ReturnType<typeof params> | undefined;

  createEffect(() => {
    const query = params();
    if (query !== previous) {
      setSnapshot(undefined);
      setError(undefined);
      previous = query;
    }
    attempt();
    scope.revision();
    if (!scope.visible()) return;

    let request: AbortController | undefined;
    let poll: number | undefined;
    let timeout: number | undefined;
    let retryDelay = FIRST_RETRY_MS;
    onCleanup(() => {
      window.clearTimeout(poll);
      window.clearTimeout(timeout);
      const controller = request;
      request = undefined;
      controller?.abort();
      setLoading(false);
    });

    // The first completion owns the outcome. A timed-out or superseded request may still settle.
    function finish(controller: AbortController) {
      if (request !== controller) return false;
      request = undefined;
      window.clearTimeout(timeout);
      return true;
    }

    function failed(message: string) {
      poll = window.setTimeout(read, retryDelay);
      retryDelay = Math.min(retryDelay * 2, MAX_RETRY_MS);
      batch(() => {
        setLoading(false);
        setError(message);
      });
    }

    async function read() {
      if (document.visibilityState !== "visible") return;
      const controller = new AbortController();
      request = controller;
      setLoading(true);
      timeout = window.setTimeout(() => {
        if (!finish(controller)) return;
        controller.abort();
        failed(`The ${subject} request timed out.`);
      }, REQUEST_TIMEOUT_MS);
      try {
        const result = await untrack(() => load(query, controller.signal, snapshot()?.result));
        // Mutant (`mutant_run_repo_ui_uses_stale_repo`): let a superseded repository read replace the current snapshot.
        if (!finish(controller)
          && !(subject === "repository settings" && TEST_MUTANT === "mutant_run_repo_ui_uses_stale_repo")
          // Mutant (`mutant_follow_progress_displays_stale_repo`): let old progress replace the current snapshot.
          && !(subject === "progress" && TEST_MUTANT === "mutant_follow_progress_displays_stale_repo")) return;
        scope.acceptToken();
        retryDelay = FIRST_RETRY_MS;
        if (scope.poll !== false) poll = window.setTimeout(read, REFRESH_MS);
        batch(() => {
          setSnapshot({ result, updatedAt: new Date() });
          setError(undefined);
          setLoading(false);
        });
      } catch (failure) {
        if (!finish(controller)) return;
        controller.abort();
        if (failure instanceof RpcFailure && failure.unauthorized) {
          setLoading(false);
          scope.rejectToken(failure.message);
          return;
        }
        failed(failure instanceof RpcFailure ? failure.message : `Could not read ${subject === "board" ? "from the board" : `${subject} from the daemon`}.`);
      }
    }

    void read();
  });

  return {
    data: () => snapshot()?.result,
    updatedAt: () => snapshot()?.updatedAt,
    error,
    loading,
    updateData: (update: (data: Result) => Result) => setSnapshot((current) =>
      current && { ...current, result: update(current.result) }),
    retry: () => setAttempt((value) => value + 1),
  };
}

const TEST_MUTANT = import.meta.env.MODE === "test" ? import.meta.env.VITE_BOSUN_WEB_MUTANT : undefined;

export interface PageQuery {
  key: string;
  params: CardPageParams;
  paged?: boolean;
}

interface LoadedPage extends CardPage {
  pageCount: number;
}

interface Extension {
  request?: AbortController;
  timeout?: number;
  error?: string;
}

function mergeRows(rows: CardPageRow[], more: CardPageRow[]) {
  const cards = new Map(rows.map((row) => [row.card, row]));
  for (const row of more) cards.set(row.card, row);
  return [...cards.values()];
}

export function createBoardPages(scope: ReadScope, queries: Accessor<PageQuery[]>) {
  const [extensions, setExtensions] = createSignal(new Map<string, Extension>());
  const [restart, setRestart] = createSignal<"pending" | "complete">();

  function setExtension(key: string, extension: Extension | undefined) {
    setExtensions((current) => {
      const next = new Map(current);
      if (extension) next.set(key, extension);
      else next.delete(key);
      return next;
    });
  }

  function cancelExtensions() {
    setExtensions((current) => {
      for (const entry of current.values()) {
        window.clearTimeout(entry.timeout);
        entry.request?.abort();
      }
      return new Map();
    });
  }

  createEffect(() => {
    queries();
    setRestart(undefined);
  });
  createEffect(() => {
    scope.visible();
    onCleanup(cancelExtensions);
  });

  async function readPage(query: PageQuery, signal: AbortSignal, count: number): Promise<LoadedPage> {
    let page = await boardRpc(scope.connection, "card.page", query.params, signal);
    const repositories = page.repositories;
    const rows = [...page.rows];
    let pageCount = 1;
    while (query.paged !== false && pageCount < count && page.next_cursor) {
      signal.throwIfAborted();
      const cursor = page.next_cursor;
      page = await boardRpc(scope.connection, "card.page", { ...query.params, cursor }, signal);
      rows.push(...page.rows);
      pageCount++;
      if (page.next_cursor === cursor) page = { ...page, next_cursor: undefined };
    }
    return { ...page, rows: mergeRows([], rows), repositories, pageCount };
  }

  const read = createRead(scope, queries, async (current, signal, previous?: Map<string, LoadedPage>) => {
    cancelExtensions();

    async function readColumns(existing?: Map<string, LoadedPage>) {
      const wave = new AbortController();
      const request = AbortSignal.any([signal, wave.signal]);
      try {
        const pages = await Promise.all(current.map(async (query) =>
          [query.key, await readPage(query, request, existing?.get(query.key)?.pageCount ?? 1)] as const));
        return new Map(pages);
      } catch (failure) {
        wave.abort();
        throw failure;
      }
    }

    let pages: Map<string, LoadedPage>;
    try {
      pages = await readColumns(restart() === "pending" ? undefined : previous);
    } catch (failure) {
      if (!(failure instanceof PageChanged) || signal.aborted) throw failure;
      setRestart("pending");
      pages = await readColumns();
    }
    signal.throwIfAborted();
    if (restart() === "pending") setRestart("complete");
    return pages;
  });

  function canLoadMore(key: string) {
    return !!read.data()?.get(key)?.next_cursor && !read.loading() && !extensions().get(key)?.request
      && scope.visible() && restart() !== "pending";
  }

  async function loadMore(key: string) {
    if (!canLoadMore(key)) return;
    const query = queries().find((entry) => entry.key === key);
    const cursor = read.data()?.get(key)?.next_cursor;
    if (!cursor || !query || query.paged === false) return;

    const request = new AbortController();
    setRestart(undefined);
    const timeout = window.setTimeout(() => {
      if (extensions().get(key)?.request !== request) return;
      setExtension(key, { error: "Loading more cards timed out." });
      request.abort();
    }, REQUEST_TIMEOUT_MS);
    setExtension(key, { request, timeout });
    try {
      const page = await boardRpc(scope.connection, "card.page", { ...query.params, cursor }, request.signal);
      // Mutant (`mutant_run_board_accepts_stale_page`): append a page after its query has been replaced.
      if (extensions().get(key)?.request !== request && TEST_MUTANT !== "mutant_run_board_accepts_stale_page") return;
      batch(() => {
        setExtension(key, undefined);
        read.updateData((pages) => {
          const base = pages.get(key);
          if (!base) return pages;
          return new Map(pages).set(key, {
            ...base, rows: mergeRows(base.rows, page.rows), total: page.total,
            next_cursor: page.next_cursor === cursor ? undefined : page.next_cursor,
            pageCount: base.pageCount + 1,
          });
        });
      });
    } catch (failure) {
      if (extensions().get(key)?.request !== request) return;
      batch(() => {
        if (failure instanceof PageChanged) {
          setRestart("pending");
          read.retry();
        } else if (failure instanceof RpcFailure && failure.unauthorized) {
          scope.rejectToken(failure.message);
        } else {
          setExtension(key, { error: failure instanceof RpcFailure ? failure.message : "Could not load more cards." });
        }
      });
    } finally {
      window.clearTimeout(timeout);
    }
  }

  return {
    ...read,
    page: (key: string) => read.data()?.get(key),
    loadMore,
    canLoadMore,
    loadingMore: (key: string) => !!extensions().get(key)?.request,
    pageError: (key: string) => extensions().get(key)?.error,
    restart,
  };
}
