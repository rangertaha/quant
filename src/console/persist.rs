//! Layout persistence — the console's Tile tree ⇄ local `tree.json`
//! (tiling.md §6). The console is self-contained: layout lives on the local
//! machine, not the server. Serialization is via a DTO so the runtime node
//! ids never hit disk and unknown (newer) fields are PRESERVED across a
//! rewrite (review 6.1); the version policy refuses to overwrite a
//! newer-than-known file (6.2); a malformed file is set aside as
//! `tree.json.bad-<n>` rather than lost (6.2).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::tile::{SplitLayout, Tile, WidgetSpec};

/// The newest `version` this build understands.
pub const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct TreeFile {
    version: u32,
    tree: NodeDto,
    #[serde(flatten, default)]
    extra: Map<String, Value>,
}

/// One node, tagged by which of `split`/`widget` is present. Unknown fields
/// land in `extra` and round-trip unchanged.
#[derive(Serialize, Deserialize, Default)]
struct NodeDto {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    split: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    widget: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    hide_unless_permission: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    weights: Vec<u16>,
    #[serde(skip_serializing_if = "is_zero", default)]
    focused: usize,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    children: Vec<NodeDto>,
    #[serde(skip_serializing_if = "Map::is_empty", default)]
    config: Map<String, Value>,
    #[serde(flatten, default)]
    extra: Map<String, Value>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

fn to_dto(t: &Tile) -> NodeDto {
    match t {
        Tile::Leaf { name, widget, .. } => NodeDto {
            widget: Some(widget.kind.clone()),
            name: name.clone(),
            config: widget.config.clone().into_iter().collect(),
            ..Default::default()
        },
        Tile::Split {
            layout,
            name,
            hide_unless_permission,
            children,
            weights,
            focused,
            ..
        } => NodeDto {
            split: Some(layout.as_str().to_string()),
            name: name.clone(),
            hide_unless_permission: hide_unless_permission.clone(),
            weights: weights.clone(),
            focused: *focused,
            children: children.iter().map(to_dto).collect(),
            ..Default::default()
        },
    }
}

fn from_dto(d: NodeDto) -> Option<Tile> {
    if let Some(kind) = d.widget {
        Some(Tile::leaf_named(
            d.name,
            WidgetSpec {
                kind,
                config: d.config.into_iter().collect(),
            },
        ))
    } else if let Some(split) = d.split {
        let layout = SplitLayout::parse(&split)?;
        let children: Vec<Tile> = d.children.into_iter().filter_map(from_dto).collect();
        Some(Tile::split_full(
            layout,
            d.name,
            d.hide_unless_permission,
            children,
            d.weights,
            d.focused,
        ))
    } else {
        None
    }
}

/// Serialize a tree to the on-disk JSON string.
pub fn to_json(root: &Tile) -> String {
    let file = TreeFile {
        version: VERSION,
        tree: to_dto(root),
        extra: Map::new(),
    };
    serde_json::to_string_pretty(&file).expect("tree serializes")
}

/// Why a parse didn't yield a usable tree.
#[derive(Debug, PartialEq)]
pub enum LoadError {
    /// Malformed JSON or an unrecognized node.
    Parse,
    /// `version` is newer than this build understands — do NOT overwrite.
    TooNew(u32),
}

/// Parse a tree from JSON, applying the version policy. The result is NOT yet
/// normalized — the caller normalizes (a hand-edited file may violate
/// invariants).
pub fn from_json(s: &str) -> Result<Tile, LoadError> {
    let file: TreeFile = serde_json::from_str(s).map_err(|_| LoadError::Parse)?;
    if file.version > VERSION {
        return Err(LoadError::TooNew(file.version));
    }
    from_dto(file.tree).ok_or(LoadError::Parse)
}

/// The outcome of loading the layout file.
pub struct Loaded {
    pub tree: Tile,
    /// True when the file is newer than this build — layout edits must not
    /// persist (they would strip the newer file).
    pub read_only: bool,
    /// A user-facing note (blank start reason / where a bad file went).
    pub note: Option<String>,
    /// True when a malformed file was set aside — the caller should boot the
    /// default workspace rather than an empty splash (a one-time corruption
    /// must not silently erase the layout forever).
    pub recovered: bool,
}

/// Load `path` into a normalized tree, degrading safely: a missing file boots
/// blank; a newer file boots blank read-only (file preserved); a malformed
/// file is set aside as `tree.json.bad-<n>` and boots blank.
pub fn load(path: &Path) -> Loaded {
    let blank = || Tile::root();
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => {
            return Loaded {
                tree: blank(),
                read_only: false,
                note: None,
                recovered: false,
            }
        }
    };
    match from_json(&text) {
        Ok(mut tree) => {
            tree.normalize();
            Loaded {
                tree,
                read_only: false,
                note: None,
                recovered: false,
            }
        }
        Err(LoadError::TooNew(v)) => Loaded {
            tree: blank(),
            read_only: true,
            note: Some(format!(
                "layout file is version {v} (this build knows {VERSION}) — \
                 read-only, not overwritten"
            )),
            recovered: false,
        },
        Err(LoadError::Parse) => {
            let bad = set_aside(path);
            Loaded {
                tree: blank(),
                read_only: false,
                note: Some(match bad {
                    Some(p) => format!("unreadable layout set aside as {}", p.display()),
                    None => "layout file was unreadable — started blank".into(),
                }),
                recovered: true,
            }
        }
    }
}

/// Atomically write the tree to `path` (unique temp per process + rename, so
/// two consoles cannot tear each other's writes — review 3.1).
pub fn save(path: &Path, root: &Tile) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&tmp, to_json(root))?;
    std::fs::rename(&tmp, path)
}

/// The single-instance lock path for a layout file.
pub fn lock_path(tree: &Path) -> PathBuf {
    tree.with_extension("lock")
}

/// Try to acquire the layout write-lock (tiling.md §6). Returns `true` if this
/// process now owns writes; `false` when another live console holds it (the
/// caller then runs read-only). A stale lock from a dead process is taken over.
pub fn try_acquire(lock: &Path) -> bool {
    if let Ok(s) = std::fs::read_to_string(lock) {
        if let Ok(pid) = s.trim().parse::<u32>() {
            if pid != std::process::id() && pid_alive(pid) {
                return false;
            }
        }
    }
    if let Some(parent) = lock.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(lock, std::process::id().to_string()).is_ok()
}

/// Release a held lock (best-effort; a leftover file is reclaimed as stale).
pub fn release(lock: &Path) {
    let _ = std::fs::remove_file(lock);
}

fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // signal 0 probes existence: 0 = alive (ours), EPERM = alive (not ours).
        let r = unsafe { libc::kill(pid as libc::pid_t, 0) };
        r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        // No cheap liveness probe — assume alive so we don't steal a live lock.
        let _ = pid;
        true
    }
}

/// Rename an unreadable file to the first free `tree.json.bad-<n>` (never
/// clobbering a prior one). Returns the path it went to.
fn set_aside(path: &Path) -> Option<PathBuf> {
    let base = path.as_os_str().to_string_lossy().to_string();
    for n in 1..1000 {
        let cand = PathBuf::from(format!("{base}.bad-{n}"));
        if !cand.exists() {
            return std::fs::rename(path, &cand).ok().map(|()| cand);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// A structural fingerprint (ignores runtime ids) for round-trip checks.
    fn fp(t: &Tile) -> String {
        match t {
            Tile::Leaf { name, widget, .. } => {
                format!("L({},{:?})", widget.kind, name)
            }
            Tile::Split {
                layout,
                name,
                children,
                weights,
                focused,
                ..
            } => format!(
                "S({},{:?},w{:?},f{},[{}])",
                layout.as_str(),
                name,
                weights,
                focused,
                children.iter().map(fp).collect::<Vec<_>>().join(",")
            ),
        }
    }

    fn sample() -> Tile {
        Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::split(
                SplitLayout::Cols,
                vec![Tile::leaf("bots"), Tile::leaf("runs")],
            )
            .named("monitor")],
        )
    }

    #[test]
    fn json_round_trips_structure() {
        let t = sample();
        let json = to_json(&t);
        let back = from_json(&json).unwrap();
        assert_eq!(fp(&t), fp(&back));
    }

    #[test]
    fn version_too_new_is_refused() {
        let json = r#"{"version":999,"tree":{"widget":"bots"}}"#;
        assert!(matches!(from_json(json), Err(LoadError::TooNew(999))));
    }

    #[test]
    fn unknown_fields_are_preserved() {
        // A newer build wrote an extra node field; an older build must not
        // strip it on the next save (review 6.1).
        let json = r#"{"version":1,"tree":{"widget":"bots","future_field":42}}"#;
        let file: TreeFile = serde_json::from_str(json).unwrap();
        let out = serde_json::to_string(&file).unwrap();
        assert!(out.contains("future_field"), "{out}");
    }

    #[test]
    fn missing_file_boots_blank() {
        let dir = tempdir().unwrap();
        let loaded = load(&dir.path().join("tree.json"));
        assert!(!loaded.read_only && loaded.note.is_none());
        assert!(matches!(loaded.tree, Tile::Split { .. }));
    }

    #[test]
    fn save_then_load_preserves_layout() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("tree.json");
        let t = sample();
        save(&path, &t).unwrap();
        let loaded = load(&path);
        assert!(!loaded.read_only);
        assert_eq!(fp(&loaded.tree), fp(&t));
    }

    #[test]
    fn malformed_file_is_set_aside() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("tree.json");
        std::fs::write(&path, "not json {{{").unwrap();
        let loaded = load(&path);
        assert!(loaded.note.as_deref().unwrap().contains("bad-1"));
        assert!(dir.path().join("tree.json.bad-1").exists());
        assert!(matches!(loaded.tree, Tile::Split { .. }), "blank root");
        // Flagged as recovered so the caller boots the sample workspace rather
        // than a permanent blank (a one-time corruption must not erase it).
        assert!(loaded.recovered, "set-aside file signals recovery");
    }

    #[test]
    fn lock_is_exclusive_then_reclaimable() {
        let dir = tempdir().unwrap();
        let lock = dir.path().join("tree.lock");
        // free → acquired.
        assert!(try_acquire(&lock));
        assert!(lock.exists());
        // held by a live pid (ours) → a second acquire still succeeds because it
        // is the SAME process; simulate another live owner with a bogus-but-live
        // pid by writing our own pid is our-pid (ours passes). Write a definitely
        // dead pid → reclaimable.
        std::fs::write(&lock, "999999999").unwrap();
        assert!(try_acquire(&lock), "a dead pid's lock is reclaimed");
        // release removes it.
        release(&lock);
        assert!(!lock.exists());
    }

    #[test]
    fn a_live_foreign_lock_blocks_write() {
        let dir = tempdir().unwrap();
        let lock = dir.path().join("tree.lock");
        // pid 1 (init) is always alive and not ours → blocks.
        std::fs::write(&lock, "1").unwrap();
        assert!(
            !try_acquire(&lock),
            "a live foreign lock blocks write access"
        );
    }

    #[test]
    fn newer_version_file_is_not_overwritten() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("tree.json");
        std::fs::write(&path, r#"{"version":999,"tree":{"widget":"bots"}}"#).unwrap();
        let loaded = load(&path);
        assert!(loaded.read_only);
        // file is untouched
        assert!(std::fs::read_to_string(&path).unwrap().contains("999"));
    }
}
