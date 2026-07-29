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
//! directory ACL provides the isolation. With no home directory at all — a
//! container started with an unmapped uid — there is no per-user directory to
//! use and the session falls back to the temp dir, which everyone can write.
//!
//! ## What the session file is trusted for
//! It names the host a client's bearer token is sent to, and nobody typed it.
//! Two guards keep that from becoming a way to redirect a credential: a session
//! is only read when the file is **ours and not writable by anyone else**
//! ([`Session::read`]), and the URL it names is only honoured when it is on
//! **this machine** — the auto-discovery it exists for. A session that fails
//! either is ignored whole, token included, and the client falls back to
//! [`DEFAULT_CLIENT_URL`].

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::client::{Error, Result};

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

/// An explicit config directory, from `--config`. Set once, before anything
/// reads it — a directory that changed mid-run would leave half the files
/// loaded from one place and half from another.
static CONFIG_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Point every config lookup at `dir`. Returns whether it took — a second call
/// is ignored rather than allowed to move the goalposts.
pub fn set_config_dir(dir: PathBuf) -> bool {
    CONFIG_DIR.set(dir).is_ok()
}

/// The configuration directory holding the console's own files. An explicit
/// `--config` wins; otherwise a superuser gets `/etc/quant` and every other user
/// the per-user config dir.
pub fn config_dir() -> PathBuf {
    // An explicit --config wins over every discovery rule below: an operator who
    // named a directory means that directory, including when they are root.
    if let Some(p) = CONFIG_DIR.get() {
        return p.clone();
    }
    #[cfg(unix)]
    if is_superuser() {
        return PathBuf::from("/etc/quant");
    }
    directories::ProjectDirs::from("", "", "quant")
        .map(|d| d.config_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("./config"))
}

// The server's token-HMAC pepper lives in the engine crate: it is a SERVER
// secret, and a read-only terminal client has no business being able to read
// or generate one. The console authenticates with a bearer token it is given.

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
    // A DISCOVERED session may only point at this machine. The session file is
    // the one input here nobody typed: it names the host that a `QUANT_TOKEN`
    // exported in the operator's shell — the break-glass credential — is then
    // sent to. Anything that can write that file could otherwise redirect it to
    // a host of its choosing, which is a token exfiltration with no operator
    // action beyond starting the console. Same-host discovery is the whole
    // point of the file (see the module docs), so a non-loopback URL is not a
    // configuration to honour; it is one to ignore.
    let session = session.filter(|s| {
        let ok = is_loopback_url(&s.url);
        if !ok {
            eprintln!(
                "quant: ignoring the published session — it points at {} rather than this machine",
                s.url
            );
        }
        ok
    });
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

/// Whether `url` names THIS machine — the only endpoint an auto-discovered
/// session is allowed to name.
///
/// Host-only, deliberately: the port is not a trust boundary here (any local
/// process can bind one), and requiring loopback is what keeps a published
/// session from becoming a way to point a client's credential somewhere else.
fn is_loopback_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    // `host_str` keeps the brackets on an IPv6 literal.
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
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
        // Through [`write_atomic_owner_only`] rather than a staging file of its
        // own: this used to stage through a FIXED name (`session.json.tmp`), and
        // a fixed name is what `write_atomic` had already learned not to use.
        // Two servers publishing at once then shared one staging path, and the
        // loser renamed the winner's half-written file over `session.json` while
        // reporting success — a client reading that window got no token at all.
        write_atomic_owner_only(path, &body)
    }

    /// Read a session from `path`, or `None` if it is absent, unreadable, or not
    /// ours — a missing session simply means "no local server published one".
    ///
    /// "Ours" is checked on Unix: the file must be owned by this user and not
    /// writable by group or world. [`write`](Self::write) creates it `0600`, so
    /// anything looser was not written by a server running as this user — and
    /// this file decides where a client sends its bearer token. It can land in
    /// a shared directory: [`session_path`] falls back to the temp dir when
    /// there is no home directory to put it in (a container started with an
    /// unmapped uid), and `/tmp` is writable by everyone.
    pub fn read(path: &Path) -> Option<Session> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let meta = std::fs::metadata(path).ok()?;
            // SAFETY: getuid is always safe — it reads a process attribute and
            // cannot fail.
            let me = unsafe { libc::geteuid() };
            if meta.uid() != me || meta.mode() & 0o022 != 0 {
                eprintln!(
                    "quant: ignoring {path:?} — a session file this console did not \
                     write, or one others can write to"
                );
                return None;
            }
        }
        let body = std::fs::read(path).ok()?;
        serde_json::from_slice(&body).ok()
    }

    /// Remove the session file, ignoring a missing one. Called on server
    /// shutdown so a dead server does not leave a live-looking token behind.
    pub fn remove(path: &Path) {
        let _ = std::fs::remove_file(path);
    }
}

/// Who may read a file this module stages.
///
/// The distinction is applied at CREATION, never by a later `chmod`: a plain
/// create followed by a permission change leaves the bytes readable to everyone
/// in the window between, and for a server running as root the session file sits
/// in a `0755` `/run/quant`, so that window is a real local-token leak.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    /// Whatever the process umask gives — right for a layout or a node file.
    Inherited,
    /// `0600` on Unix. Off Unix the per-user profile directory's ACL provides
    /// the isolation and a plain write suffices.
    OwnerOnly,
}

/// Write `bytes` to `path` atomically: a uniquely-named temp file in the same
/// directory, fsynced, then renamed over the target.
///
/// A direct `File::create` truncates the existing file in place, so a crash or
/// ENOSPC mid-write leaves a truncated file *after* destroying the previously
/// good one. With this, a reader always sees either the old complete file or the
/// new one, never a torn write. The temp name is unique so two concurrent
/// writers cannot scribble on each other's staging file.
///
/// **Every file this crate writes should go through here or through
/// [`write_atomic_owner_only`].** `Session::write` once staged through a fixed
/// `session.json.tmp` instead, and two concurrent publishers unlinked each
/// other's staging file — one reported success having published nothing, the
/// other failed a rename whose source no longer existed. A staging name that is
/// not unique is the same bug wherever it is written next.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    write_staged(path, bytes, Access::Inherited)
}

/// [`write_atomic`], with the file restricted to its owner from the first byte.
///
/// For files whose CONTENT is a secret — the session file's bytes are a bearer
/// token. Same atomicity, same unique staging name, same fsync.
pub fn write_atomic_owner_only(path: &Path, bytes: &[u8]) -> Result<()> {
    write_staged(path, bytes, Access::OwnerOnly)
}

/// The one staging implementation behind both entry points.
fn write_staged(path: &Path, bytes: &[u8], access: Access) -> Result<()> {
    use std::io::Write as _;
    let file_name = path.file_name().and_then(|f| f.to_str()).unwrap_or("file");
    let tmp = path.with_file_name(format!("{file_name}.{}.tmp", uuid::Uuid::new_v4()));
    // A staging file that never made it to its destination is litter — and the
    // name is unique per attempt, so a full disk or a cross-device rename would
    // otherwise leave a new one in the directory on every save.
    let staged = |e: std::io::Error, what: &str| {
        let _ = std::fs::remove_file(&tmp);
        Error::Other(anyhow::anyhow!("{what} {tmp:?}: {e}"))
    };
    {
        let mut opts = std::fs::OpenOptions::new();
        // `create_new`, not `create`: the name carries a fresh UUID, so a file
        // already at it is not ours and must not be written through.
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if access == Access::OwnerOnly {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = access;
        let mut f = opts
            .open(&tmp)
            .map_err(|e| Error::Other(anyhow::anyhow!("create {tmp:?}: {e}")))?;
        f.write_all(bytes).map_err(|e| staged(e, "write"))?;
        f.sync_all().map_err(|e| staged(e, "sync"))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        Error::Other(anyhow::anyhow!("rename {tmp:?} -> {path:?}: {e}"))
    })?;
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

    /// Publishing must not depend on one particular staging name being free.
    ///
    /// A fixed `session.json.tmp` could be squatted by anything — another
    /// publisher mid-write, or, in the documented no-home fallback to a
    /// world-writable temp dir, a local user who created it first. Here the
    /// squatter is a directory, which cannot be unlinked with `remove_file` or
    /// opened as a file, so a staging name that is not unique fails outright.
    #[test]
    fn a_squatted_staging_name_does_not_stop_a_session_being_published() {
        let dir = std::env::temp_dir().join(format!("quant-session-squat-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.json");
        std::fs::create_dir_all(dir.join("session.json.tmp")).unwrap();

        let s = Session {
            url: "http://127.0.0.1:8088".into(),
            token: "tok-squat".into(),
        };
        s.write(&path)
            .expect("a squatted staging name blocked the publish");
        assert_eq!(Session::read(&path).expect("read back"), s);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two servers publishing at once — a restart overlap, or an operator
    /// starting a second one. Every writer must either publish its own token or
    /// say why it could not; none may report success having published nothing,
    /// and no reader may ever be handed a half-written file.
    #[test]
    fn concurrent_publishers_never_report_a_success_they_did_not_have() {
        let dir = std::env::temp_dir().join(format!("quant-session-race-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.json");

        const WRITERS: usize = 8;
        const ROUNDS: usize = 40;
        let tokens: Vec<String> = (0..WRITERS).map(|i| format!("tok-{i}")).collect();

        std::thread::scope(|scope| {
            for token in &tokens {
                let path = path.clone();
                scope.spawn(move || {
                    for _ in 0..ROUNDS {
                        let s = Session {
                            url: "http://127.0.0.1:8088".into(),
                            token: token.clone(),
                        };
                        s.write(&path).unwrap_or_else(|e| {
                            panic!("a publisher failed while another was writing: {e}")
                        });
                    }
                });
            }
        });

        // Whoever renamed last, the file is one writer's WHOLE session — never a
        // staging file caught mid-write, and never empty.
        let read = Session::read(&path).expect("the published session is readable");
        assert!(
            tokens.contains(&read.token),
            "the file holds no writer's token: {read:?}"
        );
        // Nothing left behind: every staging name is cleaned up or renamed away.
        let strays: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(strays.is_empty(), "staging files left behind: {strays:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn client_resolution_follows_precedence() {
        // Loopback: a session naming any other host is refused outright (see
        // `a_session_pointing_off_this_machine_is_refused` below).
        let sess = Some(Session {
            url: "http://127.0.0.1:9".into(),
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
        assert_eq!(e.base, "http://127.0.0.1:9");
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
        assert_eq!(e.base, "http://127.0.0.1:9");
    }

    /// A published session may only name THIS machine.
    ///
    /// The session file is the one input nobody typed, and it decides where a
    /// `QUANT_TOKEN` exported in the operator's shell gets sent. Anything able
    /// to write that file — and it can land in the temp dir, which is everyone
    /// — could otherwise redirect the break-glass credential to a host of its
    /// choosing, with no operator action beyond starting the console.
    #[test]
    fn a_session_pointing_off_this_machine_is_refused() {
        let planted = Some(Session {
            url: "http://attacker.example".into(),
            token: "planted".into(),
        });
        let e = resolve_client_with(None, None, Some("real-token".into()), planted.clone());
        assert_eq!(e.base, DEFAULT_CLIENT_URL, "the URL is not honoured");
        assert_eq!(
            e.token.as_deref(),
            Some("real-token"),
            "and QUANT_TOKEN goes to the default LOCAL endpoint, not the planted one"
        );
        // Its own token is refused with it.
        let e = resolve_client_with(None, None, None, planted);
        assert_eq!(e.token, None);

        // The forms that ARE this machine.
        for url in [
            "http://127.0.0.1:8088",
            "http://localhost:8088",
            "http://[::1]:8088",
            "http://127.9.9.9:1",
        ] {
            assert!(is_loopback_url(url), "{url} is this machine");
        }
        for url in [
            "http://attacker.example",
            "http://10.0.0.1:8088",
            "http://127.0.0.1.evil.test",
            "not a url",
            "",
        ] {
            assert!(!is_loopback_url(url), "{url} is NOT this machine");
        }
    }

    /// A session file others can write to is not read at all.
    ///
    /// `session_path` can land in the temp dir when there is no home directory
    /// (a container started with an unmapped uid), and everyone can write
    /// there. Refusing a group/world-writable file means a planted one never
    /// even reaches the URL check.
    #[cfg(unix)]
    #[test]
    fn a_world_writable_session_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("quant-session-perm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("session.json");
        Session {
            url: "http://127.0.0.1:8088".into(),
            token: "tok".into(),
        }
        .write(&path)
        .expect("write");
        assert!(Session::read(&path).is_some(), "ours, 0600, is read");

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).expect("chmod");
        assert!(
            Session::read(&path).is_none(),
            "a session anyone can rewrite is not a session"
        );
        let _ = std::fs::remove_dir_all(&dir);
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
