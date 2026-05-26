---
title: 'OIDC Admin Authentication'
description: 'Single-sign-on for the llmrails admin surface via any OpenID Connect provider — Okta, Auth0, Keycloak, Cognito, Azure AD, Google. Silent token renewal, signed session cookies, groups claim propagated to Principal.'
---

The admin port (`:3001` by default) ships with two auth backends: a static `LLMRAILS_ADMIN_KEY` for headless / CI use, and an opt-in OpenID Connect flow for human operators. With OIDC enabled, browsers redirect to your IdP for login, sessions live in signed cookies, and access tokens silently renew so admins don't have to re-authenticate every working hour.

OIDC sits **next to** the static key — both work simultaneously. Headless tooling keeps using the admin key header; humans use OIDC.

## Enable the feature

OIDC is behind a Cargo feature flag:

```sh
cargo build --release --features oidc-admin
```

The published Docker image ships with `oidc-admin` on. If you're building your own binary, add the flag.

At runtime, the gateway looks for the five required env vars below. If any are missing, OIDC stays off and admin auth falls back to the static key path (with an INFO log). When all five are present, the OIDC routes mount under `/llmrails/admin/oidc/{login,callback,logout}`.

## Environment variables

| Variable | Required | Notes |
| :--- | :--- | :--- |
| `LLMRAILS_OIDC_ISSUER` | yes | IdP discovery URL. The gateway appends `/.well-known/openid-configuration`. |
| `LLMRAILS_OIDC_CLIENT_ID` | yes | Confidential-client id from the IdP. |
| `LLMRAILS_OIDC_CLIENT_SECRET` | yes | Paired client secret. |
| `LLMRAILS_OIDC_REDIRECT_URL` | yes | Absolute URL of the callback. Must point at `https://<your-gateway>/llmrails/admin/oidc/callback`. |
| `LLMRAILS_OIDC_SESSION_SECRET` | yes | HMAC-SHA256 signing key for the session cookie. **≥ 32 bytes** or boot fails. Generate with `openssl rand -hex 32`. |
| `LLMRAILS_OIDC_SCOPES` | no | Comma-separated. Defaults to `email,profile`. `openid` and `offline_access` are always added implicitly — `offline_access` is what enables refresh-token issuance. |
| `LLMRAILS_OIDC_GROUPS_CLAIM` | no | Override the id-token claim name (e.g. `cognito:groups`). Default probe order: `groups`, `cognito:groups`, `roles`. |

There is no YAML / etcd config surface for OIDC — env-only by design, because the secrets need to be available at boot before etcd is contacted.

## Login flow

```
operator browser
   │
   │  1. GET /llmrails/admin/oidc/login
   ▼
llmrails  ──► sets `llmrails_admin_oidc_pending` cookie (PKCE + CSRF + nonce)
              302 to IdP authorize URL
   │
   │  2. IdP auth
   ▼
IdP  ──────► 302 back to /llmrails/admin/oidc/callback?code&state
   │
   │  3. GET /llmrails/admin/oidc/callback
   ▼
llmrails  ──► verifies CSRF (constant-time), exchanges code+PKCE for tokens,
              verifies id-token signature + nonce, resolves local User by email,
              extracts groups, persists refresh state server-side,
              sets `llmrails_admin_session` cookie, 302 to /llmrails/admin
   │
   ▼
operator  ──► admin UI loads with session cookie
```

The pending cookie is HMAC-signed and cleared by `/callback` on both success and failure. The session cookie is also HMAC-signed (carries `sub`, `user_id`, `exp`, `groups`, `session_id`) — the refresh token itself never reaches the browser.

## Cookies

| Cookie | TTL | Purpose |
| :--- | :--- | :--- |
| `llmrails_admin_oidc_pending` | 10 min | Holds PKCE verifier + CSRF state + nonce between `/login` and `/callback`. |
| `llmrails_admin_session` | 12 h (sliding) | Authenticated session. Holds `session_id` referencing server-side refresh state. |

Both cookies are `HttpOnly; Secure; SameSite=Lax; Path=/`. The session cookie's `exp` slides forward on every silent renewal — an active admin stays logged in indefinitely; an idle one re-authenticates after 12 h.

## Silent token renewal

The gateway watches the access token's expiry timestamp on every authenticated request:

- **Renewal window:** 60 s. When the access token has ≤ 60 s left (or has already expired), the request path calls the IdP's `/token` with the stored refresh token before serving the response.
- **Debounce:** 5 s. A single session won't trigger more than one renewal per 5 s window, so a burst of admin requests doesn't fan-out token calls.
- **On success:** refresh token is rotated (most IdPs return a fresh one), server-side state is updated, the session cookie's `exp` slides forward by another 12 h, and the request proceeds.
- **Hard fail:** `invalid_grant` or `expired` from the IdP → server-side session state cleared, cookie cleared, request returns 401. The operator's next page-load goes through `/login`.
- **Soft fail:** network / IdP 5xx → the gateway keeps serving on the existing access token. Next request retries renewal.

## Groups → Principal

The id-token's `groups` claim (or whatever `LLMRAILS_OIDC_GROUPS_CLAIM` points at) gets lower-cased and propagated to `Principal.groups` on every authenticated request. Downstream policy code (audit log enrichment, custom plugins) can read this list.

The OIDC layer **does not** currently use groups to select an access profile. Profile selection runs off the local `User.access_profile_id` field — the `User` is matched by email on first login, and an operator wires `access_profile_id` separately via the admin API. A dangling `access_profile_id` fails **closed** (401) rather than falling through to default permissions.

## Logout

`GET /llmrails/admin/oidc/logout` clears the session cookie (`Max-Age=0`), drops the server-side refresh-state row, and 302s to `/`. It does **not** call the IdP's RP-initiated logout endpoint — the session is local-only. Operators who want IdP-side logout should call their IdP's logout URL after the local logout (or skip the local logout and let the next request fail closed on the dropped session).

## IdP-specific notes

| IdP | Notes |
| :--- | :--- |
| **Okta** | `LLMRAILS_OIDC_ISSUER=https://<your-okta-domain>/oauth2/default`. Default groups claim works (`groups`). |
| **Auth0** | `LLMRAILS_OIDC_ISSUER=https://<your-tenant>.auth0.com/`. Enable the "OpenID Connect" application type. Add a `groups` claim via a custom Auth0 Action. |
| **Keycloak** | `LLMRAILS_OIDC_ISSUER=https://<host>/realms/<realm>`. Default groups claim works if you enable the "groups" mapper on the client. |
| **AWS Cognito** | `LLMRAILS_OIDC_ISSUER=https://cognito-idp.<region>.amazonaws.com/<user-pool-id>`. Set `LLMRAILS_OIDC_GROUPS_CLAIM=cognito:groups` (Cognito emits groups under that key). |
| **Azure AD** | `LLMRAILS_OIDC_ISSUER=https://login.microsoftonline.com/<tenant-id>/v2.0`. Enable the "groups" claim in the app registration's token configuration. |
| **Google Workspace** | Google does not include groups in the id-token by default — set up a Cloud Directory API integration or use a custom JWT mapper. Without that, sessions log in but `Principal.groups` will be empty. |

Generic OIDC providers work as long as the issuer URL exposes a valid `/.well-known/openid-configuration` document.

## Operations checklist

- [ ] Reverse proxy terminates TLS in front of the admin port. Cookies are `Secure` — they won't be set over plain HTTP.
- [ ] `LLMRAILS_OIDC_REDIRECT_URL` points at the **public** URL of the gateway (the URL the browser sees), not the in-cluster address.
- [ ] `LLMRAILS_OIDC_SESSION_SECRET` is rotated periodically. Rotation invalidates every active session — schedule for a low-traffic window.
- [ ] At least one local `User` exists with `email` matching an IdP identity; otherwise the first `/callback` returns 401 (`user_not_found`).
- [ ] Static `LLMRAILS_ADMIN_KEY` is still set and stored in a secret — it's the break-glass path if the IdP is unreachable.

## Related

- [Admin API Reference](../reference/admin-api) — endpoints behind the OIDC + static-key auth layer.
- [Authentication](./authentication) — the proxy-side `/v1/*` auth model (separate from admin auth).
- [Production Checklist](../deployment/production-checklist) — admin key rotation, runbook items.
