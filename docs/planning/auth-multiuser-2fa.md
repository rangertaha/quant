# Multi-user auth + YubiKey 2FA

**Status:** planned, staged. Security-critical. Owner: me. Replaces the single
bearer token with per-user identity + roles, and adds hardware 2FA (Yubico OTP)
on the irreversible operations.

## Today (grounding)
Auth is a **single bearer token** (`QUANT_TOKEN`), checked by one `route_layer`
in `src/server/http.rs` (the protected subtree). No users, no roles, no 2FA. The
`SurrealDB` `ConfigStore` (from the config-override work) and the at-rest secret
crypto (`SecretCrypto`) are already in place and reused below.

## Confirmed decisions
- **YubiKey protocol:** Yubico OTP (server-side, no browser).
- **2FA gates:** safety-critical only — arming live trading, `kill`/`flatten`,
  secret rotation. Routine reads/config stay bearer-token only.
- **OTP validation:** a **self-hosted** yubikey-val server (`[auth].validator_url`);
  the validation API client id + secret come from env
  (`QUANT_YUBIKEY_CLIENT_ID` / `QUANT_YUBIKEY_SECRET`), never config.
- **Multi-user:** users in SurrealDB, per-user token (hashed), role, and enrolled
  YubiKey public IDs.

## Model
`user` table in SurrealDB (reuse the ConfigStore DB): `{ username, token_hash,
role, yubikeys: [public_id_prefix] }`.
- **Token** hashed (argon2/sha256 + salt) — never stored plaintext, like secrets.
- **Roles:** `admin` (manage users/secrets, arm live), `operator` (run/flatten,
  no user mgmt), `viewer` (read only). Route → required role.
- **YubiKey enrollment:** the OTP's first 12 chars are the key's public ID; a
  user may enroll several. A gated request's OTP public ID must belong to the
  authenticated user.

## Stages (each lands green + committed)
1. **User store** — `user` table + `UserStore` on the ConfigStore DB: create /
   get-by-token (constant-time hash compare) / list / delete / enroll-yubikey.
   Token hashing (reuse a KDF). Tests with the in-memory engine.
2. **Auth middleware** — resolve the bearer token → user (or 401); attach the
   user (id + role) to the request. Backward-compat: if no users exist yet, fall
   back to `QUANT_TOKEN` so an existing deploy is not locked out (bootstrap).
3. **Role checks** — per-route required role; a permitted role for the safety-
   critical routes. 403 on insufficient role.
4. **Yubico OTP client** — validate an OTP against `[auth].validator_url`
   (`/wsapi/2.0/verify`, nonce + HMAC-SHA1 signature with the shared key), parse
   `status=OK`, enforce replay protection (the validator's job) + freshness.
   Unit-tested against a mock validator (wiremock).
5. **2FA gate** — the safety-critical routes require a valid OTP header whose
   public ID is enrolled to the authenticated user, in addition to role. Wire
   into the arm-live / kill / flatten / secret-rotate paths.
6. **User management** — `quant user add/list/rm/enroll` (CLI, through serve like
   `quant plugin config`), or authenticated admin API. Bootstrap the first admin.

## Per-user vs global plugin config (added 2026-07-22)
Each user configures their OWN plugins; admin configures GLOBAL plugins. This
adds a per-user layer to the config-override system ([[config-overrides-surrealdb]]):
effective config = `file defaults ⊕ global (admin) ⊕ user:<id>`. The override
record gains a scope key (`global` | `user:<id>`); `admin` role writes `global`,
every user writes their own `user:<id>`. Fold into stage 3 (role checks) — the
`GET/PUT /plugins/{name}/override` endpoints resolve the caller's scope, and the
already-built ConfigStore's single-scope overrides become the `global` scope.

## Risks / notes
- **Bootstrap / lockout:** stage 2 must not lock out an existing single-token
  deploy — fall back to `QUANT_TOKEN` as a bootstrap admin until a real user
  exists; document the migration.
- **Token + key material** never logged, never in config; tokens hashed at rest,
  OTP secrets by env.
- 2FA gating the *arm-live* path ties into the deferred live-execution arming
  (never armed autonomously) — the 2FA check is the arming gate's new prelude.
- This is a multi-session build; do NOT half-wire the auth middleware (a broken
  auth layer is a lockout or a hole). Land each stage fully tested.
