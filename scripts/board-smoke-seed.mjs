// Seed only the disposable databases migrated by board-smoke.ps1. History needs
// terminal run records that operator-facing card commands cannot create.
import { mkdirSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";
import { DatabaseSync } from "node:sqlite";

const [kind, root, now, base] = process.argv.slice(2);
if (!/^(history|cleanup)$/.test(kind) || !root || !/^bosun-board-smoke-[0-9a-f]{32}$/.test(basename(root))) {
  throw new Error("Expected a disposable board smoke fixture.");
}
const day = 86_400_000;
const old = Number(now) - 6 * day;
const recent = Number(now) - 2 * day;
const database = new DatabaseSync(join(root, "primary.db"));
if (kind === "cleanup") {
  // The startup recovery sweep normally clears quarantines. Introduce this one
  // after recovery, with the disposable repository paused for the whole check.
  const branch = "bosun/demo-1";
  const quarantine = join(root, "worktrees", "demo-1");
  mkdirSync(quarantine);
  writeFileSync(`${quarantine}.quarantined`,
    `This worktree could not be removed and is quarantined: fixture\nbranch: ${branch}\nbase: ${base}\n`);
  database.prepare(`
    INSERT INTO worktree (item_id, path, branch, base_sha, kind, state, created_ms, ended_ms)
    SELECT id, ?, ?, ?, 'item', 'quarantined', ?, ? FROM item WHERE item_key = 'demo#1'
  `).run(quarantine, branch, base, old, old);
  database.close();
  process.exit(0);
}
const repo = database.prepare("SELECT id FROM repo WHERE name = 'demo'").get().id;
const card = database.prepare(`
  INSERT INTO card (card_key, repo, title, title_folded, body, column_name, rank, origin,
                    completed_ms, created_ms, updated_ms)
  VALUES (?, 'demo', ?, ?, ?, ?, ?, ?, ?, ?, ?)
`);
const item = database.prepare(`
  INSERT INTO item (item_key, repo_id, card_key, state, outcome, attempt_number, seq,
                    attempts, spawns, runs, created_ms, updated_ms)
  VALUES (?, ?, ?, 'done', ?, ?, 3, ?, ?, ?, ?, ?) RETURNING id
`);
const transition = database.prepare(`
  INSERT INTO transition (transition_key, item_id, seq, attempt, from_state, to_state,
                          to_detail, cause, ts_ms)
  VALUES (?, ?, ?, ?, ?, ?, ?, 'board fixture', ?)
`);
const attempt = database.prepare(`
  INSERT INTO attempt (item_id, number, state, spawn, run, started_ms, ended_ms, effort, preset)
  VALUES (?, ?, ?, ?, ?, ?, ?, 'low', 'fast') RETURNING id
`);
const run = database.prepare(`
  INSERT INTO run (attempt_id, spawn, mode, provider, session_key, started_ms, ended_ms, exit)
  VALUES (?, ?, 'fresh', 'claude', ?, ?, ?, 'ok')
`);
const timing = database.prepare("INSERT INTO attempt_timing VALUES (?, 1500, ?)");
const verdict = database.prepare(`
  INSERT INTO verdict_run (attempt_id, run, command, started_ms, ended_ms, result, duration_ms)
  VALUES (?, ?, 'true', ?, ?, ?, 500)
`);
const steps = database.prepare(`
  INSERT INTO attempt_step (attempt_id, step, nested, spans, elapsed_ms, git)
  VALUES (?, 'session', 0, 1, 1000, 0), (?, 'verdict', 0, 1, 500, 0)
`);

database.exec("BEGIN");
try {
  if (!/^[0-9a-f]{40}$/.test(base)) throw new Error("Expected the historical fixture commit.");
  database.prepare(`
    INSERT INTO batch_check_record (repo_id, commit_sha, token, state, queued_ms, started_ms, ended_ms)
    VALUES (?, ?, 'historical-pass', 'passed', ?, ?, ?)
  `).run(repo, base, old - 1000, old - 500, old);
  database.prepare(`
    INSERT INTO notify_channel (name, kind, params, events, min_gap_ms, secret_entry, created_ms, changed_ms)
    VALUES ('fixture-bot', 'telegram', '{"chat":"101"}', '["repo_batch_result"]', 0, 'board-smoke-fixture', ?, ?)
  `).run(Number(now), Number(now));
  for (let id = 1; id <= 274; id++) {
    const end = id <= 137 ? old : recent;
    const start = end - 5_000;
    const title = `Completed fixture ${id}`;
    card.run(String(id), title, title.toLowerCase(), `Synthetic delivery ${id}.`, "done", id, "user", end, start, end);
    const tries = id === 1 ? 2 : 1;
    const key = `demo#${id}`;
    const row = item.get(key, repo, String(id), "pass", tries, tries, tries, tries, start - 250, end).id;
    transition.run(`${key}/t1`, row, 1, 0, "ready", "ready", null, start - 250);
    transition.run(`${key}/t2`, row, 2, 1, "ready", "claimed", null, start);
    transition.run(`${key}/t3`, row, 3, tries, "landing", "done", "pass", end);
    for (let number = 1; number <= tries; number++) {
      const began = start + (number - 1) * 2_000;
      const state = number === tries ? "pass" : "fail";
      const a = attempt.get(row, number, state, number, number, began, began + 1_500).id;
      run.run(a, number, `session-${id}-${number}`, began, began + 1_000);
      if (id <= 2) verdict.run(a, number, began + 1_000, began + 1_500, state);
      timing.run(a, began + 1_500);
      steps.run(a, a);
    }
  }
  card.run("275", "Manually closed fixture", "manually closed fixture", "Closed by the operator.", "done", 275, "user", recent, old, recent);
  const closed = item.get("demo#275", repo, "275", "user_closed", null, 0, 0, 0, old, recent).id;
  transition.run("demo#275/t3", closed, 3, 0, "ready", "done", "user_closed", recent);
  card.run("276", "Imported fixture", "imported fixture", "No recorded completion.", "done", 276, "import", null, old, old);
  database.prepare("UPDATE card SET labels_json = ? WHERE card_key = ?").run('["run:smoke"]', '1');
  database.prepare("UPDATE card SET labels_json = ? WHERE card_key = ?").run('["run:smoke-other"]', '2');
  // One recorded reference-model session gives Reports a priced row beside the
  // incomplete cohort. Its input-only sample is exactly 100 input-equivalent tokens.
  const model = database.prepare(`
    INSERT INTO model (provider, name) VALUES ('claude', 'claude-opus-5-5')
    ON CONFLICT (provider, name) DO UPDATE SET name = excluded.name RETURNING id
  `).get().id;
  const file = database.prepare(`
    INSERT INTO source_file (provider, file_key, path) VALUES ('claude', 'fixture-usage', ?) RETURNING id
  `).get(join(root, 'fixture-usage.jsonl')).id;
  const session = database.prepare(`
    INSERT INTO session (provider, session_key, kind) VALUES ('claude', 'session-2-1', 'run') RETURNING id
  `).get().id;
  database.prepare(`
    INSERT INTO message (provider, message_key, session_id, source_file_id, ts_ms, model_id, cwd, repo_id,
                         input_tokens, cache_write_5m_tokens, cache_write_1h_tokens, cache_read_tokens, output_tokens,
                         usage_json, parser_version)
    VALUES ('claude', 'fixture-cost', ?, ?, ?, ?, ?, ?, 100, 0, 0, 0, 0, '{}', 0)
  `).run(session, file, old - 4500, model, join(root, 'demo'), repo);
  for (let id = 277; id <= 327; id++) {
    const title = `Backlog fixture ${id}`;
    card.run(String(id), title, title.toLowerCase(), "An unstarted draft.", "backlog", id, "user", null, recent, recent);
  }

  database.exec("COMMIT");
} finally {
  database.close();
}
