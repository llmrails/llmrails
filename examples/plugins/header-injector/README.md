# header-injector

A minimal llmrails plugin. Looks up the request's `x-tenant` header in a
config-provided lookup table and stamps an `x-tenant-class` header on
the response.

```
client request
  └─ x-tenant: acme
       │
       ▼
  llmrails gateway
       │
       ├─ header-injector reads config.tenant_classes["acme"] = "enterprise"
       │
       ▼
  proxied request continues, response gets:
       x-tenant-class: enterprise
```

## Build

```sh
rustup target add wasm32-unknown-unknown   # one-time
cargo build --target wasm32-unknown-unknown --release
```

The artifact lands at
`target/wasm32-unknown-unknown/release/header_injector.wasm`.

## Configure

Plugin `config` shape:

```json
{
  "tenant_classes": {
    "acme":    "enterprise",
    "globex":  "free",
    "initech": "trial"
  }
}
```

Tenants not in the map fall through unchanged. The header name
(`x-tenant`) is fixed in code — fork the plugin if you need a
different key.

## Deploy

See [`docs/guides/authoring-a-plugin.md`](../../../docs/guides/authoring-a-plugin.md)
for the curl-based register + upload flow.

## Behaviour summary

| Input | Decision |
|---|---|
| `x-tenant` matches a config entry | `mutate { set_headers: [["x-tenant-class", <class>]] }` |
| `x-tenant` missing or unknown | `continue` |
| envelope malformed | `continue` (zero-length output) |

Tested in the llmrails integration suite via the corresponding host
unit test in `crates/llmrails-plugin-wasm/tests/`.
