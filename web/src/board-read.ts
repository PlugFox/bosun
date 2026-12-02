import { batch, createEffect, createSignal, onCleanup, type Accessor } from "solid-js";
import { boardRpc, readSubject, RpcFailure, type ReadMethod } from "./rpc";
import type { BoardRpc } from "./wire";

const REFRESH_MS = 30_000;
const REQUEST_TIMEOUT_MS = 10_000;
const FIRST_RETRY_MS = 5_000;
const MAX_RETRY_MS = 60_000;

export interface ReadScope {
  token: string;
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
) {
  const subject = readSubject(method);
  const [snapshot, setSnapshot] = createSignal<{
    result: BoardRpc[Method]["result"];
    updatedAt: Date;
  }>();
  const [error, setError] = createSignal<string>();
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
      setError(message);
    }

    async function read() {
      if (document.visibilityState !== "visible") return;
      const controller = new AbortController();
      request = controller;
      timeout = window.setTimeout(() => {
        if (!finish(controller)) return;
        controller.abort();
        failed(`The ${subject} request timed out.`);
      }, REQUEST_TIMEOUT_MS);
      try {
        const result = await boardRpc(scope.token, method, typeof query === "function" ? query() : query, controller.signal);
        if (!finish(controller)) return;
        scope.acceptToken();
        retryDelay = FIRST_RETRY_MS;
        if (scope.poll !== false) poll = window.setTimeout(read, REFRESH_MS);
        batch(() => {
          setSnapshot({ result, updatedAt: new Date() });
          setError(undefined);
        });
      } catch (failure) {
        if (!finish(controller)) return;
        if (failure instanceof RpcFailure && failure.unauthorized) {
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
    retry: () => setAttempt((value) => value + 1),
  };
}
