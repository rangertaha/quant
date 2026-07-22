# Desktop auto-updater setup

`tauri-plugin-updater` is wired into `src-tauri` (Rust plugin registered,
`tauri-plugin-process` for relaunch, frontend `lib/updater.ts` +
Settings → About "Check for Updates") but is **intentionally left
unconfigured** — it needs a signing keypair and a release manifest endpoint,
and generating a private signing key is not something this assistant will do
on your behalf. Until configured, the check reports "not configured" rather
than erroring.

To finish setup:

1. **Generate a signing keypair** (do this yourself, on a machine you trust —
   the private key must never be committed or shared):
   ```sh
   cd ui
   npm run tauri signer generate -- -w ~/.tauri/quant-terminal.key
   ```
   This writes a private key to the given path and prints the public key.

2. **Add the public key + release endpoint(s)** to `src-tauri/tauri.conf.json`:
   ```json
   {
     "bundle": { "createUpdaterArtifacts": true },
     "plugins": {
       "updater": {
         "pubkey": "<paste the printed public key here>",
         "endpoints": [
           "https://<your release host>/{{target}}/{{arch}}/{{current_version}}"
         ]
       }
     }
   }
   ```

3. **Add `updater:default` to `src-tauri/capabilities/default.json`** — already
   present in this repo.

4. **Stand up a release pipeline** that builds signed artifacts (the private
   key signs each release build — read it from an env var / secrets store in
   CI, never commit it) and publishes a `latest.json` manifest matching the
   endpoint URL shape above. GitHub Releases + `tauri-action` is the common
   path; see https://v2.tauri.app/plugin/updater/ for the manifest format.

Until steps 1–4 are done, `checkForUpdates()` (`ui/src/lib/updater.ts`) will
fail with whatever error `@tauri-apps/plugin-updater` throws for a missing
config, surfaced verbatim as `{ status: 'error', message }` — the UI's
"Check for Updates" points back at this doc rather than guessing that every
error means "not configured" (a real network/DNS failure against a properly
configured endpoint would otherwise be misreported the same way).
