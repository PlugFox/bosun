import { createEffect, createSignal, onCleanup, type Accessor } from "solid-js";
import { boardRpc, RpcFailure } from "./rpc";
import type { BoardRpc } from "./wire";

const REFRESH_MS = 30_000;
const REQUEST_TIMEOUT_MS = 10_000;

export interface ReadScope {
  token: string;
  visible: Accessor<boolean>;
  revision: Accessor<number>;
  rejectToken: (message: string) => void;
}

export function createBoardRead<Method extends "card.list" | "card.show">(
  scope: ReadScope,
  method: Method,
  params: Accessor<BoardRpc[Method]["params"]>,
) {
  const [data, setData] = createSignal<BoardRpc[Method]["result"]>();
  const [error, setError] = createSignal<string>();
  const [attempt, setAttempt] = createSignal(0);
  let previous: BoardRpc[Method]["params"] | undefined;

  createEffect(() => {
    const query = params();
    if (query !== previous) {
      setData(undefined);
      setError(undefined);
      previous = query;
    }
    attempt();
    scope.revision();
    if (!scope.visible()) return;

    // Only the current read scope may publish a result or reject the connection.
    let active = true;
    let request: AbortController | undefined;
    let poll: number | undefined;
    let timeout: number | undefined;
    onCleanup(() => {
      active = false;
      window.clearTimeout(poll);
      window.clearTimeout(timeout);
      request?.abort();
    });

    async function read() {
      if (document.visibilityState !== "visible") return;
      const controller = new AbortController();
      request = controller;
      timeout = window.setTimeout(() => {
        controller.abort();
        setData(undefined);
        setError("The board request timed out.");
      }, REQUEST_TIMEOUT_MS);
      try {
        const result = await boardRpc(scope.token, method, query, controller.signal);
        if (!active || controller.signal.aborted) return;
        setData(() => result);
        setError(undefined);
        poll = window.setTimeout(read, REFRESH_MS);
      } catch (failure) {
        if (!active || controller.signal.aborted) return;
        if (failure instanceof RpcFailure && failure.unauthorized) {
          scope.rejectToken(failure.message);
          return;
        }
        setData(undefined);
        setError(failure instanceof RpcFailure ? failure.message : "Could not read from the board.");
      } finally {
        window.clearTimeout(timeout);
        request = undefined;
      }
    }

    void read();
  });

  return {
    data,
    error,
    retry: () => {
      setError(undefined);
      setAttempt((value) => value + 1);
    },
  };
}
