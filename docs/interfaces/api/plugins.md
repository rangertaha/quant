# API — Plugin configuration

> Part of the [API](index.md) section. See the [docs index](../../index.md).

## Plugin configuration

Plugin config is **settings plus secret-marked fields**, driven by a schema the
plugin declares. The API needs no per-plugin code — validation, storage
routing, and redaction all derive from the schema.

```rust
pub struct FieldSpec {
    pub name:        &'static str,
    pub kind:        FieldKind,   // String | Int | Bool | Duration | Enum | Secret
    pub required:    bool,
    pub default:     Option<Value>,
    pub apply:       Apply,       // Live | Reconnect | Restart
    pub description: &'static str,
}
```

Marking a field `Secret` is what routes it: stored in the `SecretStore` rather
than the config store, never returned by `GET`, redacted in logs.

```json
GET /plugins/coinbase
{
  "name": "coinbase",
  "kind": "DataSource+Broker",
  "enabled": true,
  "health": "connected",
  "config": {
    "base_url": "https://api.exchange.coinbase.com",
    "rate_limit_rps": 10,
    "ws_reconnect_backoff": "5s"
  },
  "secrets": {
    "api_key":    { "set": true,  "fingerprint": "sha256:ab12…", "updated_at": "…" },
    "api_secret": { "set": true,  "fingerprint": "sha256:cd34…", "updated_at": "…" },
    "passphrase": { "set": false }
  }
}
```

Fingerprints confirm *which* credential is loaded without exposing it — useful
when it is unclear whether the paper or live key is active.

### `apply` semantics

A rate limit can change live; a base URL or credential requires a reconnect.
The plugin declares this per field so the server knows whether to hot-apply or
cycle the adapter. Same problem as changing a warmed indicator's period, same
shape of answer.

| `apply` | Behavior |
|---|---|
| `Live` | Takes effect on next use |
| `Reconnect` | Adapter is cycled; open orders unaffected (venue-side state) |
| `Restart` | Requires a process restart; flagged in the response |

### Disable while in use

Disabling a venue plugin that running bots depend on is refused with
`PLUGIN.IN_USE`, unless the command carries `force: true` — which flattens and
stops the dependent bots first. Silently pulling a broker out from under live
positions is the failure this prevents.

```json
POST /commands
{ "action": "disable_plugin", "select": {"plugins": ["coinbase"]}, "force": false }
```

### Config changes are events

Applied through the event loop and appended to the log like any other command.
Non-secret values are logged in full; secret fields are logged by name and
fingerprint only, never by value.
