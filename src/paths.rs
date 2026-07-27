//! Platform-aware directory resolution and the local **session file** that lets a
//! client on the same machine auto-discover a running server.
//!
//! ## Scope follows who runs the server
//! A server run by the system superuser (Unix uid 0) owns **system** locations;
//! any other user owns **per-user** locations under their profile. This keeps a
//! non-root server entirely inside the user's own directories — it never writes
//! to `/etc` or `/var/lib`, and its admin token never lands in a shared path.
//!
//! | | config | data | session (url + token) |
//! |---|---|---|---|
//! | superuser (Unix) | `/etc/quant` | `/var/lib/quant` | `/run/quant/session.json` |
//! | per-user | `ProjectDirs` config | `ProjectDirs` data | runtime dir → local data |
//!
//! ## Portability
//! Windows has no uid-0 concept, so [`is_superuser`] is always `false` there and
//! every path is per-user (`%APPDATA%` / `%LOCALAPPDATA%`, via `directories`).
//! The session file prefers an OS runtime dir (Linux tmpfs, wiped on logout) and
//! falls back to the per-user *local* data dir on Windows and macOS, where
//! `directories` exposes no runtime dir — so the server rotates it on startup and
//! removes it on shutdown rather than relying on the OS to clear it. The `0600`
//! mode is applied on Unix only; on other platforms the file's per-user profile
//! directory ACL provides the isolation.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::{Error, Result};

/// True when the process runs as the system superuser (Unix uid 0). Always
/// `false` off Unix — Windows has no uid-0 concept and this module falls back to
/// per-user paths there (elevation is intentionally not detected).
pub fn is_superuser() -> bool {
    #[cfg(unix)]
    {
        // SAFETY: `geteuid` is a pure syscall with no arguments that cannot fail.
        unsafe { libc::geteuid() == 0 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// The OS login name (`USER`, then `LOGNAME`, then `USERNAME` on Windows), or
/// `"user"` if the environment names none — used to seed the first local admin.
pub fn os_username() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .or_else(|_| std::env::var("USERNAME"))
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "user".to_string())
}

/// The catalogue + state directory. `flag` (the `--data-dir` / `QUANT_DATA_DIR`
/// override) always wins; otherwise a superuser gets `/var/lib/quant` and every
/// other user gets the per-user data dir.
pub fn data_dir(flag: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = flag {
        return dir;
    }
    #[cfg(unix)]
    if is_superuser() {
        return PathBuf::from("/var/lib/quant");
    }
    directories::ProjectDirs::from("", "", "quant")
        .map(|d| d.data_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("./data"))
}

/// The configuration directory holding `config.toml` and the `conf.d/` plugin
/// drop-ins. A superuser gets `/etc/quant`; every other user the per-user config
/// dir.
pub fn config_dir() -> PathBuf {
    #[cfg(unix)]
    if is_superuser() {
        return PathBuf::from("/etc/quant");
    }
    directories::ProjectDirs::from("", "", "quant")
        .map(|d| d.config_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("./config"))
}

/// The path of the auto-generated server pepper (the token-HMAC key). Lives in
/// the config dir, owner-only, SEPARATE from `auth.db` in the data dir so a
/// leak of the database alone cannot forge tokens. An explicit
/// `QUANT_AUTH_PEPPER` env var overrides this file entirely.
pub fn pepper_path() -> PathBuf {
    config_dir().join("pepper")
}

/// Resolve the token-HMAC pepper for `serve`, enabling zero-config local auth:
/// an explicit `QUANT_AUTH_PEPPER` wins (operator-managed, not persisted);
/// otherwise read the persisted per-user pepper; otherwise generate a random
/// one, persist it owner-only, and return it (the `bool` is `true` when a new
/// pepper was created, so the caller can announce it). The pepper must be
/// STABLE across restarts — this file provides that stability without the
/// operator managing an env var.
pub fn resolve_or_create_pepper() -> Result<(String, bool)> {
    let env = std::env::var("QUANT_AUTH_PEPPER")
        .ok()
        .filter(|s| !s.is_empty());
    resolve_pepper_at(env, &pepper_path())
}

/// The pure logic behind [`resolve_or_create_pepper`], with the env value and
/// file path passed in so it is deterministic to test.
fn resolve_pepper_at(env: Option<String>, path: &Path) -> Result<(String, bool)> {
    if let Some(env) = env {
        return Ok((env, false));
    }
    if let Ok(existing) = std::fs::read_to_string(path) {
        let trimmed = existing.trim().to_string();
        if !trimmed.is_empty() {
            return Ok((trimmed, false));
        }
    }
    // Generate 32 random bytes → hex, persist owner-only.
    let mut bytes = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut bytes);
    let pepper: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| Error::Other(anyhow::anyhow!("config dir {parent:?}: {e}")))?;
    }
    write_owner_only(path, pepper.as_bytes())?;
    Ok((pepper, true))
}

/// The path of the local session file. A superuser writes `/run/quant`; a
/// per-user server prefers an OS runtime dir (Linux tmpfs) and otherwise its
/// per-user local data dir (Windows/macOS, where no runtime dir exists).
pub fn session_path() -> PathBuf {
    #[cfg(unix)]
    if is_superuser() {
        return PathBuf::from("/run/quant/session.json");
    }
    let proj = directories::ProjectDirs::from("", "", "quant");
    let base = proj
        .as_ref()
        .and_then(|d| d.runtime_dir().map(Path::to_path_buf))
        .or_else(|| proj.as_ref().map(|d| d.data_local_dir().to_path_buf()))
        .unwrap_or_else(std::env::temp_dir);
    base.join("session.json")
}

/// A running server's endpoint and bearer token, published to [`session_path`]
/// so a client on the same host connects without the operator copying a token by
/// hand. The token is a real credential — the file is created `0600` on Unix and
/// lives in a per-user directory everywhere.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Session {
    /// The base URL a client should connect to, e.g. `http://127.0.0.1:8088`.
    pub url: String,
    /// The bearer token to authenticate with — a named-admin API token (RBAC and
    /// 2FA still apply), never the break-glass `QUANT_TOKEN`.
    pub token: String,
}

/// The control-plane endpoint a client falls back to when neither a `--url`
/// flag, `QUANT_SERVER`, nor a published session names one.
pub const DEFAULT_CLIENT_URL: &str = "http://127.0.0.1:8088";

/// A resolved client endpoint: where to connect and the bearer to present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientEndpoint {
    /// Base URL, trailing slash trimmed.
    pub base: String,
    /// Bearer token, if one was found.
    pub token: Option<String>,
}

/// Resolve how a same-host client should reach the server.
///
/// URL precedence: an explicit `--url` flag, then `QUANT_SERVER`, then a locally
/// published [`Session`], then [`DEFAULT_CLIENT_URL`]. Token precedence:
/// `QUANT_TOKEN`, then the published session's token. So a client "just works"
/// against a server running for this user, while an explicit flag or env var
/// always overrides the auto-discovered value.
pub fn resolve_client(url_flag: Option<&str>) -> ClientEndpoint {
    resolve_client_with(
        url_flag,
        std::env::var("QUANT_SERVER").ok().filter(|s| !s.is_empty()),
        std::env::var("QUANT_TOKEN").ok().filter(|t| !t.is_empty()),
        Session::read(&session_path()),
    )
}

/// The pure precedence logic behind [`resolve_client`], with the env vars and
/// session read out so it is deterministic to test.
fn resolve_client_with(
    url_flag: Option<&str>,
    env_server: Option<String>,
    env_token: Option<String>,
    session: Option<Session>,
) -> ClientEndpoint {
    // Base URL precedence: an explicit --url, then QUANT_SERVER, then the
    // published session, then the default. Track whether the base came FROM the
    // session: the session's token is scoped to the session's own server and must
    // never ride to a flag/env-chosen (possibly remote) URL.
    let explicit = url_flag
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .or(env_server);
    let (base, from_session) = match explicit {
        Some(b) => (b, false),
        None => match session
            .as_ref()
            .map(|s| s.url.clone())
            .filter(|u| !u.is_empty())
        {
            Some(u) => (u, true),
            None => (DEFAULT_CLIENT_URL.to_string(), false),
        },
    };
    // Token: QUANT_TOKEN always wins (the operator set it deliberately); otherwise
    // the session token, but ONLY when we are actually talking to the server that
    // published it — never leak a local admin token to a --url/QUANT_SERVER host.
    let token = env_token.or_else(|| session.filter(|_| from_session).map(|s| s.token));
    ClientEndpoint {
        base: base.trim_end_matches('/').to_string(),
        token,
    }
}

/// What `serve` needs to publish a session once it knows its bound address: the
/// file path to write and the named-admin token to advertise. The URL is filled
/// in by the server from the actual listener address (so a `:0` ephemeral port
/// resolves correctly).
#[derive(Debug, Clone)]
pub struct SessionPublish {
    /// Where to write the session file ([`session_path`]).
    pub path: PathBuf,
    /// The named-admin bearer token to advertise.
    pub token: String,
}

impl Session {
    /// Write the session atomically to `path` (creating parent dirs), restricting
    /// it to the owner (`0600`) on Unix. Overwrites any prior session — a server
    /// restart rotates the published token, so a stale one cannot linger.
    pub fn write(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| Error::Other(anyhow::anyhow!("session dir {parent:?}: {e}")))?;
        }
        let body = serde_json::to_vec_pretty(self)
            .map_err(|e| Error::Other(anyhow::anyhow!("serialize session: {e}")))?;
        // Write to a temp sibling then rename, so a reader never sees a half-file.
        // The temp is created owner-only (0600) FROM THE START on Unix — a plain
        // create + later chmod would leave the token bytes world-readable in the
        // window between, and for a superuser server the file sits in a 0755
        // /run/quant, so that window is a real local-token leak.
        let tmp = path.with_extension("json.tmp");
        write_owner_only(&tmp, &body)?;
        std::fs::rename(&tmp, path)
            .map_err(|e| Error::Other(anyhow::anyhow!("rename {tmp:?} -> {path:?}: {e}")))?;
        Ok(())
    }

    /// Read a session from `path`, or `None` if it is absent or unreadable — a
    /// missing session simply means "no local server published one".
    pub fn read(path: &Path) -> Option<Session> {
        let body = std::fs::read(path).ok()?;
        serde_json::from_slice(&body).ok()
    }

    /// Remove the session file, ignoring a missing one. Called on server
    /// shutdown so a dead server does not leave a live-looking token behind.
    pub fn remove(path: &Path) {
        let _ = std::fs::remove_file(path);
    }
}

/// Write `body` to `path`, creating it owner-only (`0600`) from the first byte on
/// Unix so the token is never briefly world-readable. Off Unix the per-user
/// profile directory's ACL provides the isolation and a plain write suffices.
pub fn write_owner_only(path: &Path, body: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        // Remove any stale temp so the mode on create applies to a fresh file.
        let _ = std::fs::remove_file(path);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| Error::Other(anyhow::anyhow!("create {path:?}: {e}")))?;
        f.write_all(body)
            .map_err(|e| Error::Other(anyhow::anyhow!("write {path:?}: {e}")))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, body)
            .map_err(|e| Error::Other(anyhow::anyhow!("write {path:?}: {e}")))?;
    }
    Ok(())
}

/// Write `bytes` to `path` atomically: a uniquely-named temp file in the same
/// directory, fsynced, then renamed over the target.
///
/// A direct `File::create` truncates the existing file in place, so a crash or
/// ENOSPC mid-write leaves a truncated file *after* destroying the previously
/// good one. With this, a reader always sees either the old complete file or the
/// new one, never a torn write. The temp name is unique so two concurrent
/// writers cannot scribble on each other's staging file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write as _;
    let file_name = path.file_name().and_then(|f| f.to_str()).unwrap_or("file");
    let tmp = path.with_file_name(format!("{file_name}.{}.tmp", uuid::Uuid::new_v4()));
    {
        let mut f = std::fs::File::create(&tmp)
            .map_err(|e| Error::Other(anyhow::anyhow!("create {tmp:?}: {e}")))?;
        f.write_all(bytes)
            .map_err(|e| Error::Other(anyhow::anyhow!("write {tmp:?}: {e}")))?;
        f.sync_all()
            .map_err(|e| Error::Other(anyhow::anyhow!("sync {tmp:?}: {e}")))?;
    }
    std::fs::rename(&tmp, path)
        .map_err(|e| Error::Other(anyhow::anyhow!("rename {tmp:?} -> {path:?}: {e}")))?;
    // Persist the rename itself: fsync the containing directory. Best-effort by
    // design — some filesystems don't support it, and a failure here must never
    // fail a write whose file data is already durable.
    if let Some(dir) = path.parent() {
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_atomic_replaces_a_file_without_leaving_temps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("year.parquet");
        write_atomic(&path, b"first").unwrap();
        write_atomic(&path, b"second").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        // The staging file is renamed, never left behind.
        let strays: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(strays.is_empty(), "temp file left behind: {strays:?}");
    }

    #[test]
    fn os_username_falls_back_to_a_default() {
        // We cannot safely mutate process env in parallel tests; just assert the
        // function returns a non-empty name (real env or the "user" default).
        assert!(!os_username().is_empty());
    }

    #[test]
    fn a_non_root_data_dir_flag_always_wins() {
        let explicit = PathBuf::from("/tmp/quant-explicit");
        assert_eq!(data_dir(Some(explicit.clone())), explicit);
    }

    #[test]
    fn pepper_env_wins_then_file_then_generate() {
        let dir = std::env::temp_dir().join(format!("quant-pepper-{}", std::process::id()));
        let path = dir.join("pepper");
        let _ = std::fs::remove_dir_all(&dir);

        // 1. an explicit env value wins and is NOT persisted.
        let (p, created) = resolve_pepper_at(Some("env-pepper".into()), &path).unwrap();
        assert_eq!(p, "env-pepper");
        assert!(!created);
        assert!(!path.exists(), "env pepper is not written to disk");

        // 2. no env, no file → generate + persist (created == true), owner-only.
        let (gen, created) = resolve_pepper_at(None, &path).unwrap();
        assert!(created && gen.len() == 64, "32 random bytes as hex");
        assert!(path.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "pepper file is owner-only");
        }

        // 3. no env, file present → read it back, stable, not re-created.
        let (again, created) = resolve_pepper_at(None, &path).unwrap();
        assert_eq!(again, gen, "pepper is stable across restarts");
        assert!(!created);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_round_trips_through_a_file() {
        let dir = std::env::temp_dir().join(format!("quant-session-test-{}", std::process::id()));
        let path = dir.join("session.json");
        let s = Session {
            url: "http://127.0.0.1:8088".into(),
            token: "tok-abc".into(),
        };
        s.write(&path).expect("write session");

        let read = Session::read(&path).expect("read back");
        assert_eq!(read, s);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "session file is owner-only");
        }

        Session::remove(&path);
        assert!(Session::read(&path).is_none(), "removed session is gone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn client_resolution_follows_precedence() {
        let sess = Some(Session {
            url: "http://sess:9".into(),
            token: "sesstok".into(),
        });

        // Explicit flag wins the URL over everything; QUANT_TOKEN wins the token.
        let e = resolve_client_with(
            Some("http://flag:1/"),
            Some("http://server:2".into()),
            Some("envtok".into()),
            sess.clone(),
        );
        assert_eq!(
            e.base, "http://flag:1",
            "flag wins + trailing slash trimmed"
        );
        assert_eq!(e.token.as_deref(), Some("envtok"), "QUANT_TOKEN wins");

        // No flag: QUANT_SERVER beats the session URL — and the session token must
        // NOT ride to that (different) server; only QUANT_TOKEN would.
        let e = resolve_client_with(None, Some("http://server:2".into()), None, sess.clone());
        assert_eq!(e.base, "http://server:2");
        assert_eq!(
            e.token, None,
            "session token must not leak to a non-session URL"
        );
        // A --url host likewise does not receive the session token.
        let e = resolve_client_with(Some("http://flag:1"), None, None, sess.clone());
        assert_eq!(e.token, None, "session token must not leak to a --url host");

        // No flag, no env: the published session is used for BOTH url and token
        // (we are talking to the server that published it).
        let e = resolve_client_with(None, None, None, sess.clone());
        assert_eq!(e.base, "http://sess:9");
        assert_eq!(e.token.as_deref(), Some("sesstok"));

        // A session with an empty URL falls through to the default, and its token
        // is not used (we are not talking to it).
        let empty_url = Some(Session {
            url: String::new(),
            token: "t".into(),
        });
        let e = resolve_client_with(None, None, None, empty_url);
        assert_eq!(e.base, DEFAULT_CLIENT_URL);
        assert_eq!(e.token, None);

        // Nothing at all: the built-in default, no token.
        let e = resolve_client_with(None, None, None, None);
        assert_eq!(e.base, DEFAULT_CLIENT_URL);
        assert_eq!(e.token, None);

        // An empty flag is treated as unset (a common shell mistake).
        let e = resolve_client_with(Some(""), None, None, sess);
        assert_eq!(e.base, "http://sess:9");
    }

    #[test]
    fn reading_an_absent_session_is_none() {
        let path = std::env::temp_dir().join("quant-nonexistent-session-xyz.json");
        let _ = std::fs::remove_file(&path);
        assert!(Session::read(&path).is_none());
    }

    #[test]
    fn a_rewrite_replaces_the_prior_session() {
        let dir = std::env::temp_dir().join(format!("quant-session-rot-{}", std::process::id()));
        let path = dir.join("session.json");
        Session {
            url: "u1".into(),
            token: "t1".into(),
        }
        .write(&path)
        .unwrap();
        Session {
            url: "u2".into(),
            token: "t2".into(),
        }
        .write(&path)
        .unwrap();
        assert_eq!(
            Session::read(&path).unwrap().token,
            "t2",
            "restart rotates the token"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
