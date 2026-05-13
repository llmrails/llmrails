# tenant-blocklist

An llmrails sample plugin that rejects requests whose `x-tenant` header
is on a config-provided list.

```
client request
  └─ x-tenant: banned-corp
       │
       ▼
  llmrails gateway
       │
       ├─ tenant-blocklist sees "banned-corp" in config.blocklist
       │
       ▼
  HTTP 403 with `tenant temporarily suspended`
```

This is the stateless counterpart to a rate-limiter. The plugin gets a
fresh linear memory on every invocation, so it cannot keep counters
in-process; what it *can* do is enforce any decision that derives
purely from the request + the operator-supplied config. Real
rate-limiting will land once the host exposes counter primitives.

## Build

```sh
rustup target add wasm32-unknown-unknown   # one-time
cargo build --target wasm32-unknown-unknown --release
```

Artifact: `target/wasm32-unknown-unknown/release/tenant_blocklist.wasm`.

## Configure

```json
{
  "blocklist": ["banned-corp", "test-tenant-shadow"],
  "reason": "tenant temporarily suspended",
  "status": 403
}
```

- `blocklist` — exact-match strings; lower-case headers please.
- `reason` — surfaced as the rejection reason and in event logs.
  Defaults to "tenant in blocklist".
- `status` — HTTP status code. Defaults to 403.

## Deploy

```sh
# Register the entity stub
curl -X POST http://localhost:3001/llmrails/admin/plugins \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -H "Content-Type: application/json" \
  -d @stub.json

# Upload the binary
curl -X POST http://localhost:3001/llmrails/admin/plugins/<id>/upload \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -F "file=@target/wasm32-unknown-unknown/release/tenant_blocklist.wasm"
```

See [the authoring guide](../../../docs/guides/authoring-a-plugin.md)
for the full deploy walkthrough.

## Behaviour summary

| Input | Decision |
|---|---|
| `x-tenant` matches an entry in `config.blocklist` | `reject { status, reason }` |
| `x-tenant` not on the list | `continue` |
| No `x-tenant` header | `continue` |
| Envelope malformed | `continue` (zero-length output) |
