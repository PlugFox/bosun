import { render } from "solid-js/web";
import { expect, test, vi } from "vitest";
import { BoardApp } from "../src/board";
import type { CardPageParams, CardPageRow } from "../src/wire";

test("changes card density without reloading or reordering the selected column", async () => {
  const ready: CardPageRow[] = [
    { card: 27, title: "Review queue", column: "Ready", rank: 1, repo: "sample", labels: ["review"] },
    { card: 14, title: "Update fixtures", column: "Ready", rank: 2, repo: "sample", labels: ["fixtures"] },
  ];
  const fetchPages = vi.fn(async (_url: RequestInfo | URL, init: RequestInit) => {
    const { id, method, params } = JSON.parse(String(init.body)) as { id: number; method: string; params: CardPageParams };
    expect(method).toBe("card.page");
    const rows = params.column === "Ready" ? ready : [];
    return new Response(JSON.stringify({ jsonrpc: "2.0", id, result: { rows, total: rows.length, repositories: ["sample"] } }));
  });
  vi.stubGlobal("fetch", fetchPages);
  vi.stubGlobal("matchMedia", () => Object.assign(new EventTarget(), { matches: true }));
  const hash = "#board?column=Ready";
  window.history.replaceState(null, "", hash);
  localStorage.setItem("bosun.dashboard.connection", JSON.stringify({ identity: "sample", token: crypto.randomUUID() }));
  const host = document.createElement("div");
  document.body.append(host);
  const dispose = render(() => <BoardApp />, host);
  try {
    const cards = () => Array.from(host.querySelectorAll<HTMLButtonElement>(".column:not([hidden]) .card"));
    await vi.waitFor(() => expect(cards().map((card) => card.querySelector(".card-heading")?.textContent))
      .toEqual(["#27 Review queue", "#14 Update fixtures"]));
    const initialCards = cards();
    const reads = fetchPages.mock.calls.length;
    const density = host.querySelector<HTMLButtonElement>(".card-density")!;
    const board = host.querySelector(".board-layout")!;
    expect(density.getAttribute("aria-pressed")).toBe("false");

    density.focus();
    density.click();
    expect(density.getAttribute("aria-pressed")).toBe("true");
    expect(board.classList.contains("compact-cards")).toBe(true);
    expect(cards()[0]).toBe(initialCards[0]);
    expect(cards()[1]).toBe(initialCards[1]);
    expect(document.activeElement).toBe(density);
    expect(window.location.hash).toBe(hash);
    expect(fetchPages).toHaveBeenCalledTimes(reads);

    density.click();
    expect(density.getAttribute("aria-pressed")).toBe("false");
    expect(board.classList.contains("compact-cards")).toBe(false);
  } finally {
    dispose();
    host.remove();
    localStorage.clear();
    window.history.replaceState(null, "", window.location.pathname);
    vi.unstubAllGlobals();
  }
});
