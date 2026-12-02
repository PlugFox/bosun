# Repository settings API

The loopback dashboard endpoint accepts the following JSON-RPC methods at `POST /rpc`.
All three methods require the dashboard bearer token and identify an existing repo under
the selected identity. The daemon checks the live repository binding, the served registry,
and the binding on disk when the file is valid. Apply also requires the same-origin browser
session cookie from `POST /session`, the exact loopback `Origin`, a JSON content type and a
request ID. These methods are on dashboard HTTP only. See the [generated wire schema](../schema/bosun-api.schema.json).

| Method | Parameters | Result |
| --- | --- | --- |
| `repo.settings.get` | `identity`, `repo` | The file's `revision` and `configured` values, the `effective` defaults and sources, preset choices for this identity, and reload and read-only status |
| `repo.settings.preview` | `identity`, `repo`, `revision`, `edits` | The proposed configured and effective values and sources, with the base revision |
| `repo.settings.apply` | `identity`, `repo`, `revision`, `edits` | The saved revision and its reload status |

The wire edit keys map to these TOML keys under `[repo.<name>]`.

| Edit key | TOML key | Set value |
| --- | --- | --- |
| `preset` | `preset` | Label of a preset in the repository's identity |
| `model` | `model` | Provider model ID or alias beginning with an ASCII letter or digit. Further characters may be ASCII letters, digits, `_`, `.`, `@`, `+`, `-`, `[` and `]` |
| `effort` | `effort` | Effort supported by the existing config validator |
| `fallback` | `fallback` | Ordered list of distinct preset labels allowed by the config validator. An empty list disables fallback for the default preset |
| `priority` | `priority` | Non-negative 32-bit integer. Higher priorities claim first |
| `budget_eqv` | `budget.eqv` | Positive decimal string of input-equivalent tokens |
| `budget_wall_s` | `budget.wall` | Positive decimal string of wall-clock seconds |
| `verdict_timeout_s` | `verdict.timeout` | Positive decimal string of seconds |
| `auto_pause` | `auto_pause` | Boolean |

Supply `{"type":"set","value":...}` to set a key, or `{"type":"inherit"}` to remove it
and use normal config precedence. Omitted or null edit members leave the key alone. This sample
sets the priority and wall budget and lets the normal auto-pause default apply.

```json
{
  "identity": "sandbox",
  "repo": "demo",
  "revision": "<revision from repo.settings.get>",
  "edits": {
    "priority": { "type": "set", "value": 8 },
    "budget_wall_s": { "type": "set", "value": "1800" },
    "auto_pause": { "type": "inherit" }
  }
}
```

The `effective` section describes the defaults for a new card with no preset label or
contract overrides. It uses the claim resolver, including the implicit `medium` preset,
repository fallback order and global budget inheritance. Fallback candidates are shown in
selection order. Account holds and runner availability are evaluated at claim time. The
read-only status includes the effective landing mode, whether worktree mode is enabled and
whether the identity has any configured notification channels. Response fields are limited to
the settings and status described in the schema.

Preview validates the edits against the current revision without saving. To confirm the
preview, send its base revision with the same edits to apply. The revision is opaque and scoped
to the repository, identity and daemon instance. A change anywhere in the file invalidates
the revision. On `-32009`, read again and review the new state before retrying. A file that
fails validation has `configured: null` in get and causes preview or apply to return `-32010`.

Apply serializes dashboard writes, stages an owner-only temporary file in the config directory,
checks the original bytes again, and atomically replaces the configured regular file. The TOML
editor preserves unrelated keys and formatting where its round trip supports them. Removing a
key also removes comments attached to that key. The last check detects intervening disk edits
through that read. An external editor using its own replace operation can still race the final
rename.

The config watcher alone publishes runtime changes. Apply waits briefly for it to process the
saved revision. `reload.type` is `effective` when it has accepted that revision, `pending` while
acceptance is unconfirmed, `refused` when it kept the last good configuration, and `superseded`
when apply detects that newer bytes have replaced its save. A new read shows the latest file
revision and live defaults. `restart_pending` flags restart-only differences in the selected
repo's binding or identity, including an externally edited queue, checkout path or identity
credential configuration. The editable defaults take effect on the next applicable claim or
check. The daemon's existing in-flight config-change rules still apply.
