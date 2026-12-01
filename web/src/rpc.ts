import type { BoardRpc } from "./wire";

export class RpcFailure extends Error {
  constructor(message: string, readonly unauthorized = false) {
    super(message);
  }
}

let nextId = 0;

export async function boardRpc<Method extends keyof BoardRpc>(
  token: string,
  method: Method,
  params: BoardRpc[Method]["params"],
  signal: AbortSignal,
): Promise<BoardRpc[Method]["result"]> {
  const id = ++nextId;
  const response = await fetch("/rpc", {
    method: "POST",
    credentials: "omit",
    mode: "same-origin",
    redirect: "error",
    cache: "no-store",
    headers: {
      Authorization: `Bearer ${token}`,
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ jsonrpc: "2.0", id, method, params }),
    signal,
  });
  if (response.status === 401) {
    throw new RpcFailure("The web token was rejected. Enter a valid token and retry.", true);
  }
  if (!response.ok) {
    throw new RpcFailure("Could not read from the board.");
  }

  const reply: {
    jsonrpc?: unknown;
    id?: unknown;
    error?: { code?: unknown };
    result?: BoardRpc[Method]["result"];
  } = await response.json();
  if (reply?.jsonrpc === "2.0" && reply.id === id) {
    if (reply.error?.code === -32001) {
      throw new RpcFailure("The daemon does not serve this identity.");
    }
    if (reply.error?.code === -32005) {
      throw new RpcFailure("The requested card could not be found.");
    }
    if (!reply.error && reply.result != null) {
      return reply.result;
    }
  }
  throw new RpcFailure("Could not read from the board.");
}
