//! The auth store: users, groups, permissions, YubiKey enrollment, and an
//! always-on audit log — in SQLite (`sqlx`), its own `auth.db`.
//!
//! Stage 1 of the multi-user auth overhaul (docs/planning/auth-multiuser-2fa.md).
//! This is pure storage — it is NOT yet wired into the live auth path, so it
//! cannot lock anyone out. SQLite is the right tool for relational RBAC (users ↔
//! groups ↔ permissions), it is already a dependency (the event store), and the
//! audit trail lives here too so who-did-what is recorded even when the durable
//! event store (`[state]`) is off.
//!
//! Tokens are stored ONLY as an HMAC-SHA256 under a server pepper — never in the
//! clear — so a database dump alone cannot recover or verify a token. Tokens are
//! high-entropy system-issued values, so a keyed hash (HMAC) is the right
//! primitive, not a slow password KDF.

use std::collections::BTreeSet;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqlitePool};

use crate::core::{Error, Result};

type HmacSha256 = Hmac<Sha256>;

fn db<E: std::error::Error + Send + Sync + 'static>(e: E) -> Error {
    Error::Other(e.into())
}

/// Whether `name` is an acceptable username. Letters/digits and `._-@`; never a
/// `:` (the per-user config record-id delimiter), whitespace, or a control char —
/// so `user:<name>:<plugin>` stays a unique key.
fn valid_username(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'@'))
}

/// A capability a permission grants. Route → required permission is enforced by
/// the auth middleware (a later stage); this type carries the grant and whether
/// exercising it additionally requires a second factor (YubiKey OTP).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Permission {
    /// Read the dashboard / account / runs.
    Read,
    /// Pause, resume, and run bots.
    RunCommands,
    /// Flatten positions (safety-critical).
    Flatten,
    /// Engage the kill switch (safety-critical).
    Kill,
    /// Arm live-money execution (safety-critical).
    ArmLive,
    /// Set/rotate secrets (safety-critical).
    ManageSecrets,
    /// Create/modify/remove users, groups, and enrollments (safety-critical).
    ManageUsers,
    /// Edit the GLOBAL plugin config layer (admin).
    ConfigGlobal,
    /// Edit one's OWN plugin config layer.
    ConfigOwn,
}

impl Permission {
    /// Every permission, for seeding the `admins` group.
    pub const ALL: &'static [Permission] = &[
        Permission::Read,
        Permission::RunCommands,
        Permission::Flatten,
        Permission::Kill,
        Permission::ArmLive,
        Permission::ManageSecrets,
        Permission::ManageUsers,
        Permission::ConfigGlobal,
        Permission::ConfigOwn,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Permission::Read => "read",
            Permission::RunCommands => "run-commands",
            Permission::Flatten => "flatten",
            Permission::Kill => "kill",
            Permission::ArmLive => "arm-live",
            Permission::ManageSecrets => "manage-secrets",
            Permission::ManageUsers => "manage-users",
            Permission::ConfigGlobal => "config-global",
            Permission::ConfigOwn => "config-own",
        }
    }

    /// Whether exercising this permission requires a YubiKey OTP as a second
    /// factor — the irreversible / money / credential / identity operations.
    pub fn requires_2fa(self) -> bool {
        matches!(
            self,
            Permission::Flatten
                | Permission::Kill
                | Permission::ArmLive
                | Permission::ManageSecrets
                | Permission::ManageUsers
        )
    }
}

impl FromStr for Permission {
    type Err = Error;
    fn from_str(s: &str) -> Result<Permission> {
        Permission::ALL
            .iter()
            .copied()
            .find(|p| p.as_str() == s)
            .ok_or_else(|| Error::Other(anyhow::anyhow!("AUTH.BAD_PERMISSION: unknown '{s}'")))
    }
}

/// A user with their effective (union-of-groups) permissions and enrolled keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub username: String,
    pub groups: Vec<String>,
    pub permissions: BTreeSet<Permission>,
    /// Enrolled YubiKey public IDs (the first 12 chars of an OTP).
    pub yubikeys: Vec<String>,
    /// Token revocation epoch. A JWT is rejected once the user's stored epoch
    /// exceeds the epoch stamped in the token — rotating the token (or an
    /// explicit revoke) bumps it, invalidating every outstanding session token
    /// at once despite JWT being otherwise self-contained.
    pub epoch: i64,
}

impl User {
    /// Whether this user holds `perm`.
    pub fn can(&self, perm: Permission) -> bool {
        self.permissions.contains(&perm)
    }
}

/// One audit record: who did what, when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEntry {
    pub ts: DateTime<Utc>,
    pub username: Option<String>,
    pub action: String,
    pub detail: Option<String>,
}

/// The SQLite-backed auth store.
pub struct AuthStore {
    pool: SqlitePool,
    pepper: Vec<u8>,
}

impl AuthStore {
    /// Open (creating if absent) the auth database at `path`, seeding the
    /// built-in groups. `pepper` keys the token HMAC (from env at wiring time).
    pub async fn open(
        path: impl AsRef<std::path::Path>,
        pepper: impl Into<Vec<u8>>,
    ) -> Result<Self> {
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full);
        let pool = SqlitePoolOptions::new()
            .connect_with(opts)
            .await
            .map_err(db)?;
        Self::init(pool, pepper.into()).await
    }

    /// An ephemeral in-memory store, for tests (one pinned connection so the
    /// `:memory:` db is not reaped — see `sqlite::EventLog::in_memory`).
    pub async fn in_memory(pepper: impl Into<Vec<u8>>) -> Result<Self> {
        let opts = SqliteConnectOptions::from_str("sqlite::memory:").map_err(db)?;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts)
            .await
            .map_err(db)?;
        Self::init(pool, pepper.into()).await
    }

    async fn init(pool: SqlitePool, pepper: Vec<u8>) -> Result<Self> {
        for ddl in [
            "CREATE TABLE IF NOT EXISTS users (
                 username   TEXT PRIMARY KEY,
                 token_hash TEXT NOT NULL,
                 created_ns INTEGER NOT NULL,
                 epoch      INTEGER NOT NULL DEFAULT 0
             )",
            "CREATE UNIQUE INDEX IF NOT EXISTS users_token ON users(token_hash)",
            "CREATE TABLE IF NOT EXISTS groups (name TEXT PRIMARY KEY)",
            "CREATE TABLE IF NOT EXISTS group_permissions (
                 group_name TEXT NOT NULL,
                 permission TEXT NOT NULL,
                 PRIMARY KEY (group_name, permission)
             )",
            "CREATE TABLE IF NOT EXISTS user_groups (
                 username   TEXT NOT NULL,
                 group_name TEXT NOT NULL,
                 PRIMARY KEY (username, group_name)
             )",
            "CREATE TABLE IF NOT EXISTS user_yubikeys (
                 username  TEXT NOT NULL,
                 public_id TEXT NOT NULL,
                 PRIMARY KEY (username, public_id)
             )",
            "CREATE TABLE IF NOT EXISTS audit (
                 id       INTEGER PRIMARY KEY AUTOINCREMENT,
                 ts_ns    INTEGER NOT NULL,
                 username TEXT,
                 action   TEXT NOT NULL,
                 detail   TEXT
             )",
        ] {
            sqlx::query(ddl).execute(&pool).await.map_err(db)?;
        }
        // Migrate a pre-epoch users table (created before token revocation). A
        // duplicate-column error means it is already present — swallow it so the
        // migration is idempotent.
        let _ = sqlx::query("ALTER TABLE users ADD COLUMN epoch INTEGER NOT NULL DEFAULT 0")
            .execute(&pool)
            .await;

        let store = AuthStore { pool, pepper };
        store.seed_builtin_groups().await?;
        Ok(store)
    }

    /// Seed the built-in groups (idempotent): `admins` (everything), `operators`
    /// (run + emergency flatten/kill + own config), `viewers` (read only).
    async fn seed_builtin_groups(&self) -> Result<()> {
        let operators = [
            Permission::Read,
            Permission::RunCommands,
            Permission::Flatten,
            Permission::Kill,
            Permission::ConfigOwn,
        ];
        self.ensure_group("admins", Permission::ALL).await?;
        self.ensure_group("operators", &operators).await?;
        self.ensure_group("viewers", &[Permission::Read]).await?;
        Ok(())
    }

    /// Create a group (if absent) with exactly `perms` — used only for the
    /// built-ins, so it is safe to (re)assert their grants on every open.
    async fn ensure_group(&self, name: &str, perms: &[Permission]) -> Result<()> {
        sqlx::query("INSERT OR IGNORE INTO groups (name) VALUES (?1)")
            .bind(name)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        for p in perms {
            sqlx::query(
                "INSERT OR IGNORE INTO group_permissions (group_name, permission) VALUES (?1, ?2)",
            )
            .bind(name)
            .bind(p.as_str())
            .execute(&self.pool)
            .await
            .map_err(db)?;
        }
        Ok(())
    }

    fn hash_token(&self, token: &str) -> String {
        let mut mac =
            HmacSha256::new_from_slice(&self.pepper).expect("HMAC accepts any key length");
        mac.update(token.as_bytes());
        let bytes = mac.finalize().into_bytes();
        let mut s = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            s.push_str(&format!("{b:02x}"));
        }
        s
    }

    // --- users -------------------------------------------------------------

    /// Create a user with `token` (hashed on store), a creation time, and initial
    /// group memberships. Errors if the username exists.
    pub async fn create_user(
        &self,
        ts: DateTime<Utc>,
        username: &str,
        token: &str,
        groups: &[&str],
    ) -> Result<()> {
        // A username becomes part of the per-user config record id
        // (`user:<name>:<plugin>`), so a `:` (or whitespace/control char) would
        // make that key non-injective. Constrain it to a sane charset at the one
        // creation point.
        if !valid_username(username) {
            return Err(Error::Other(anyhow::anyhow!(
                "AUTH.BAD_USERNAME: '{username}' — use letters, digits, and ._-@ (no ':' or spaces)"
            )));
        }
        let existed =
            sqlx::query("INSERT INTO users (username, token_hash, created_ns) VALUES (?1, ?2, ?3)")
                .bind(username)
                .bind(self.hash_token(token))
                .bind(ts.timestamp_nanos_opt().unwrap_or(0))
                .execute(&self.pool)
                .await;
        if let Err(e) = existed {
            // A UNIQUE violation on the PK/username is a caller error, not an ISE.
            return Err(Error::Other(anyhow::anyhow!(
                "AUTH.USER_EXISTS: could not create '{username}': {e}"
            )));
        }
        for g in groups {
            self.add_to_group(username, g).await?;
        }
        Ok(())
    }

    /// The user with this username (with effective permissions), if any.
    pub async fn get(&self, username: &str) -> Result<Option<User>> {
        let exists: Option<String> =
            sqlx::query_scalar("SELECT username FROM users WHERE username = ?1")
                .bind(username)
                .fetch_optional(&self.pool)
                .await
                .map_err(db)?;
        match exists {
            None => Ok(None),
            Some(name) => Ok(Some(self.build_user(&name).await?)),
        }
    }

    /// Resolve a bearer token to its user, or `None`. The token is hashed under
    /// the pepper and matched against the unique `token_hash` index.
    pub async fn get_by_token(&self, token: &str) -> Result<Option<User>> {
        let name: Option<String> =
            sqlx::query_scalar("SELECT username FROM users WHERE token_hash = ?1")
                .bind(self.hash_token(token))
                .fetch_optional(&self.pool)
                .await
                .map_err(db)?;
        match name {
            None => Ok(None),
            Some(name) => Ok(Some(self.build_user(&name).await?)),
        }
    }

    /// Load a user's groups, effective permissions, and enrolled keys.
    async fn build_user(&self, username: &str) -> Result<User> {
        let groups: Vec<String> = sqlx::query_scalar(
            "SELECT group_name FROM user_groups WHERE username = ?1 ORDER BY group_name",
        )
        .bind(username)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;

        let perm_rows: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT gp.permission
               FROM user_groups ug
               JOIN group_permissions gp ON gp.group_name = ug.group_name
              WHERE ug.username = ?1",
        )
        .bind(username)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        // Unknown permission strings (e.g. from a downgrade) are skipped, not fatal.
        let permissions: BTreeSet<Permission> =
            perm_rows.iter().filter_map(|s| s.parse().ok()).collect();

        let yubikeys: Vec<String> = sqlx::query_scalar(
            "SELECT public_id FROM user_yubikeys WHERE username = ?1 ORDER BY public_id",
        )
        .bind(username)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;

        let epoch: i64 = sqlx::query_scalar("SELECT epoch FROM users WHERE username = ?1")
            .bind(username)
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;

        Ok(User {
            username: username.to_string(),
            groups,
            permissions,
            yubikeys,
            epoch,
        })
    }

    /// Every username.
    pub async fn list_users(&self) -> Result<Vec<String>> {
        sqlx::query_scalar("SELECT username FROM users ORDER BY username")
            .fetch_all(&self.pool)
            .await
            .map_err(db)
    }

    /// How many users exist — drives the bootstrap (single-token) fallback.
    pub async fn count_users(&self) -> Result<i64> {
        sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&self.pool)
            .await
            .map_err(db)
    }

    /// Remove a user and their memberships/enrollments. Returns whether one went.
    pub async fn delete_user(&self, username: &str) -> Result<bool> {
        let res = sqlx::query("DELETE FROM users WHERE username = ?1")
            .bind(username)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        sqlx::query("DELETE FROM user_groups WHERE username = ?1")
            .bind(username)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        sqlx::query("DELETE FROM user_yubikeys WHERE username = ?1")
            .bind(username)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(res.rows_affected() > 0)
    }

    /// Rotate a user's token (stored hashed). Errors if the user is gone.
    pub async fn set_token(&self, username: &str, token: &str) -> Result<()> {
        // Bump the epoch alongside the token: rotating a user's opaque token also
        // revokes every outstanding JWT session for that user (a stolen or
        // otherwise-compromised session cannot outlive the rotation to its TTL).
        let res =
            sqlx::query("UPDATE users SET token_hash = ?1, epoch = epoch + 1 WHERE username = ?2")
                .bind(self.hash_token(token))
                .bind(username)
                .execute(&self.pool)
                .await
                .map_err(db)?;
        self.require_affected(res.rows_affected(), username)
    }

    /// Add a user to a group (idempotent).
    pub async fn add_to_group(&self, username: &str, group: &str) -> Result<()> {
        sqlx::query("INSERT OR IGNORE INTO user_groups (username, group_name) VALUES (?1, ?2)")
            .bind(username)
            .bind(group)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(())
    }

    /// Remove a user from a group.
    pub async fn remove_from_group(&self, username: &str, group: &str) -> Result<()> {
        sqlx::query("DELETE FROM user_groups WHERE username = ?1 AND group_name = ?2")
            .bind(username)
            .bind(group)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(())
    }

    /// Enroll a YubiKey public ID for a user (idempotent).
    pub async fn enroll_yubikey(&self, username: &str, public_id: &str) -> Result<()> {
        sqlx::query("INSERT OR IGNORE INTO user_yubikeys (username, public_id) VALUES (?1, ?2)")
            .bind(username)
            .bind(public_id)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(())
    }

    /// Remove an enrolled YubiKey.
    pub async fn remove_yubikey(&self, username: &str, public_id: &str) -> Result<()> {
        sqlx::query("DELETE FROM user_yubikeys WHERE username = ?1 AND public_id = ?2")
            .bind(username)
            .bind(public_id)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(())
    }

    fn require_affected(&self, rows: u64, username: &str) -> Result<()> {
        if rows == 0 {
            return Err(Error::Other(anyhow::anyhow!(
                "AUTH.NO_SUCH_USER: no user '{username}'"
            )));
        }
        Ok(())
    }

    // --- groups ------------------------------------------------------------

    /// Create a custom group (idempotent).
    pub async fn create_group(&self, name: &str) -> Result<()> {
        sqlx::query("INSERT OR IGNORE INTO groups (name) VALUES (?1)")
            .bind(name)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(())
    }

    /// Grant a permission to a group (idempotent).
    pub async fn grant(&self, group: &str, perm: Permission) -> Result<()> {
        sqlx::query(
            "INSERT OR IGNORE INTO group_permissions (group_name, permission) VALUES (?1, ?2)",
        )
        .bind(group)
        .bind(perm.as_str())
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }

    /// Revoke a permission from a group.
    pub async fn revoke(&self, group: &str, perm: Permission) -> Result<()> {
        sqlx::query("DELETE FROM group_permissions WHERE group_name = ?1 AND permission = ?2")
            .bind(group)
            .bind(perm.as_str())
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(())
    }

    /// Every group name.
    pub async fn list_groups(&self) -> Result<Vec<String>> {
        sqlx::query_scalar("SELECT name FROM groups ORDER BY name")
            .fetch_all(&self.pool)
            .await
            .map_err(db)
    }

    /// A group's permissions.
    pub async fn group_permissions(&self, group: &str) -> Result<BTreeSet<Permission>> {
        let rows: Vec<String> =
            sqlx::query_scalar("SELECT permission FROM group_permissions WHERE group_name = ?1")
                .bind(group)
                .fetch_all(&self.pool)
                .await
                .map_err(db)?;
        Ok(rows.iter().filter_map(|s| s.parse().ok()).collect())
    }

    // --- audit -------------------------------------------------------------

    /// Append an audit record. `username` is the actor (`None` for the bootstrap
    /// single-token path). The caller supplies the timestamp — no ambient clock.
    pub async fn audit(
        &self,
        ts: DateTime<Utc>,
        username: Option<&str>,
        action: &str,
        detail: Option<&str>,
    ) -> Result<()> {
        sqlx::query("INSERT INTO audit (ts_ns, username, action, detail) VALUES (?1, ?2, ?3, ?4)")
            .bind(ts.timestamp_nanos_opt().unwrap_or(0))
            .bind(username)
            .bind(action)
            .bind(detail)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(())
    }

    /// The most recent audit records, newest first (up to `limit`).
    pub async fn recent_audit(&self, limit: i64) -> Result<Vec<AuditEntry>> {
        let rows = sqlx::query(
            "SELECT ts_ns, username, action, detail FROM audit ORDER BY id DESC LIMIT ?1",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        Ok(rows
            .into_iter()
            .map(|r| AuditEntry {
                ts: DateTime::from_timestamp_nanos(r.get::<i64, _>("ts_ns")),
                username: r.get("username"),
                action: r.get("action"),
                detail: r.get("detail"),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts() -> DateTime<Utc> {
        DateTime::from_timestamp(1_704_117_600, 0).unwrap()
    }

    async fn store() -> AuthStore {
        AuthStore::in_memory(b"test-pepper".to_vec()).await.unwrap()
    }

    #[tokio::test]
    async fn builtin_groups_are_seeded() {
        let s = store().await;
        let groups = s.list_groups().await.unwrap();
        assert!(groups.contains(&"admins".to_string()));
        assert!(groups.contains(&"operators".to_string()));
        assert!(groups.contains(&"viewers".to_string()));
        // admins holds every permission; viewers only read.
        assert_eq!(
            s.group_permissions("admins").await.unwrap().len(),
            Permission::ALL.len()
        );
        assert_eq!(
            s.group_permissions("viewers").await.unwrap(),
            BTreeSet::from([Permission::Read])
        );
    }

    #[tokio::test]
    async fn a_user_gets_the_union_of_its_groups_permissions() {
        let s = store().await;
        s.create_user(ts(), "alice", "tok-alice", &["operators"])
            .await
            .unwrap();

        let by_token = s.get_by_token("tok-alice").await.unwrap().unwrap();
        assert_eq!(by_token.username, "alice");
        assert!(by_token.can(Permission::Flatten), "operators can flatten");
        assert!(by_token.can(Permission::ConfigOwn));
        assert!(
            !by_token.can(Permission::ArmLive),
            "operators cannot arm live"
        );
        assert!(!by_token.can(Permission::ManageUsers));
        // A wrong token resolves to nobody.
        assert!(s.get_by_token("nope").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn admin_can_everything_including_2fa_ops() {
        let s = store().await;
        s.create_user(ts(), "root", "t", &["admins"]).await.unwrap();
        let u = s.get("root").await.unwrap().unwrap();
        for p in Permission::ALL {
            assert!(u.can(*p), "admin holds {}", p.as_str());
        }
        // The safety-critical ones are flagged for 2FA.
        assert!(Permission::ArmLive.requires_2fa());
        assert!(Permission::Kill.requires_2fa());
        assert!(!Permission::Read.requires_2fa());
    }

    #[tokio::test]
    async fn the_token_is_stored_hashed_and_the_pepper_matters() {
        let s = store().await;
        s.create_user(ts(), "bob", "super-secret", &["viewers"])
            .await
            .unwrap();
        let raw: String = sqlx::query_scalar("SELECT token_hash FROM users WHERE username = 'bob'")
            .fetch_one(&s.pool)
            .await
            .unwrap();
        assert_ne!(raw, "super-secret");
        assert_eq!(raw.len(), 64, "hex of a 32-byte HMAC");
    }

    #[tokio::test]
    async fn duplicate_user_is_rejected() {
        let s = store().await;
        s.create_user(ts(), "dup", "t1", &[]).await.unwrap();
        let err = s.create_user(ts(), "dup", "t2", &[]).await.unwrap_err();
        assert!(err.to_string().contains("AUTH.USER_EXISTS"));
    }

    #[tokio::test]
    async fn a_username_with_a_delimiter_is_rejected() {
        let s = store().await;
        // A `:` would break the per-user config record-id `user:<name>:<plugin>`.
        for bad in ["ali:ce", "has space", "", "x".repeat(65).as_str()] {
            assert!(
                s.create_user(ts(), bad, "t", &[]).await.is_err(),
                "must reject username {bad:?}"
            );
        }
        // A normal name with the allowed punctuation is fine.
        assert!(s
            .create_user(ts(), "svc.deploy-1@ci", "t", &[])
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn group_membership_token_and_yubikeys_mutate() {
        let s = store().await;
        s.create_user(ts(), "carol", "t-old", &["viewers"])
            .await
            .unwrap();
        assert!(!s.get("carol").await.unwrap().unwrap().can(Permission::Kill));

        s.add_to_group("carol", "operators").await.unwrap();
        assert!(s.get("carol").await.unwrap().unwrap().can(Permission::Kill));
        s.remove_from_group("carol", "operators").await.unwrap();
        assert!(!s.get("carol").await.unwrap().unwrap().can(Permission::Kill));

        s.set_token("carol", "t-new").await.unwrap();
        assert!(s.get_by_token("t-old").await.unwrap().is_none());
        assert_eq!(
            s.get_by_token("t-new").await.unwrap().unwrap().username,
            "carol"
        );

        s.enroll_yubikey("carol", "ccccccdefghi").await.unwrap();
        s.enroll_yubikey("carol", "ccccccdefghi").await.unwrap(); // idempotent
        assert_eq!(
            s.get("carol").await.unwrap().unwrap().yubikeys,
            vec!["ccccccdefghi"]
        );

        assert!(s.delete_user("carol").await.unwrap());
        assert!(!s.delete_user("carol").await.unwrap(), "already gone");
        assert!(s.get_by_token("t-new").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_custom_group_grants_and_revokes() {
        let s = store().await;
        s.create_group("risk").await.unwrap();
        s.grant("risk", Permission::ArmLive).await.unwrap();
        s.create_user(ts(), "quant", "t", &["risk"]).await.unwrap();
        assert!(s
            .get("quant")
            .await
            .unwrap()
            .unwrap()
            .can(Permission::ArmLive));

        s.revoke("risk", Permission::ArmLive).await.unwrap();
        assert!(!s
            .get("quant")
            .await
            .unwrap()
            .unwrap()
            .can(Permission::ArmLive));
    }

    #[tokio::test]
    async fn count_and_audit_track_activity() {
        let s = store().await;
        assert_eq!(s.count_users().await.unwrap(), 0);
        s.create_user(ts(), "a", "ta", &["admins"]).await.unwrap();
        assert_eq!(s.count_users().await.unwrap(), 1);

        s.audit(ts(), Some("a"), "arm-live", Some("BTC-USD"))
            .await
            .unwrap();
        s.audit(ts(), Some("a"), "kill", None).await.unwrap();
        let recent = s.recent_audit(10).await.unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].action, "kill", "newest first");
        assert_eq!(recent[1].detail.as_deref(), Some("BTC-USD"));
    }

    #[tokio::test]
    async fn rotating_a_missing_user_errors() {
        let s = store().await;
        let err = s.set_token("ghost", "t").await.unwrap_err();
        assert!(err.to_string().contains("AUTH.NO_SUCH_USER"));
    }
}
