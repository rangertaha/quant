//! Layout persistence — the console's Tile tree ⇄ local `tree.json`.
//! The console is self-contained: layout lives on the local
//! machine, not the server. Serialization is via a DTO so the runtime node
//! ids never hit disk and unknown (newer) fields are TOLERATED rather than
//! rejected — a file carrying keys this build has never heard of still loads.
//! They are not carried back out: a rewrite emits what this build knows, so
//! what actually protects a newer file is the version policy, which refuses to
//! overwrite it at all. A malformed file is set aside as `tree.json.bad-<n>`
//! rather than lost, and if it cannot be set aside the console runs read-only
//! so nothing overwrites it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::tile::{SplitLayout, SplitParts, Tile, WidgetSpec};

/// The newest `version` this build understands.
pub const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct TreeFile {
    /// ABSENT MEANS 0 — older, not corrupt.
    ///
    /// Without the default, a layout file with no `version` key failed to
    /// deserialize, and `load` routes a parse failure to `unreadable`: the
    /// operator's layout was renamed `tree.json.bad-1` and the console booted
    /// blank. The version gate twenty lines below already says this is the
    /// intended reading — "a file with no version … falls through to the body"
    /// — and it was the only half that believed it.
    ///
    /// The test that claimed to cover it asserted `!load(&p).read_only`, which
    /// passes precisely BECAUSE the set-aside succeeded, so the wrong behaviour
    /// was green.
    #[serde(default)]
    version: u32,
    tree: NodeDto,
    /// The FLOATING layer, saved beside the tiling tree rather than inside it.
    ///
    /// Outside `tree` because that is what a float is — a pane that left the
    /// tiling layer. Nesting it would mean every reader of the tree meeting a
    /// node it must not lay out. Absent in a file written before floats
    /// existed, and an empty list is not written, so a layout with no floats is
    /// byte-identical to what it always was.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    floating: Vec<FloatDto>,
    #[serde(flatten, default)]
    extra: Map<String, Value>,
}

/// One floating pane: where it sits, and the node itself.
#[derive(Serialize, Deserialize, Default)]
struct FloatDto {
    #[serde(default)]
    x: u16,
    #[serde(default)]
    y: u16,
    #[serde(default)]
    w: u16,
    #[serde(default)]
    h: u16,
    node: NodeDto,
}

/// One node, tagged by which of `split`/`widget` is present. Unknown fields
/// land in `extra`, which is what keeps an unfamiliar key from failing the
/// parse; the tree they become has nowhere to hold them, so a rewrite does not
/// carry them back out.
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
    /// Whether this container refuses layout changes. Absent means DYNAMIC,
    /// which is what every layout written before the flag existed was.
    #[serde(skip_serializing_if = "is_false", default)]
    fixed: bool,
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

fn is_false(b: &bool) -> bool {
    !*b
}

/// Both arms name EVERY field of their variant — no `..`.
///
/// `fixed` was added to `Tile::Split` and read back by `from_dto`, but the
/// writer's `..` swallowed it: the flag saved as absent, absent means dynamic,
/// and the pin came back off. A destructure that lists every field turns the
/// next such field into a compile error here instead of a guarantee that
/// quietly expires at the next restart. `id` is deliberately dropped — ids are
/// runtime identity, minted fresh on load.
fn to_dto(t: &Tile) -> NodeDto {
    match t {
        Tile::Leaf {
            id: _,
            name,
            widget,
        } => NodeDto {
            widget: Some(widget.kind.clone()),
            name: name.clone(),
            config: widget.config.clone().into_iter().collect(),
            ..Default::default()
        },
        Tile::Split {
            id: _,
            layout,
            name,
            hide_unless_permission,
            fixed,
            config,
            // NOT written. Whether a tree is the workspace strip is a property
            // of WHERE it is, not of what is in it — a file that said otherwise
            // could only be wrong, so the loader sets it from the position it
            // reads the tree out of.
            workspaces: _,
            children,
            weights,
            focused,
        } => NodeDto {
            split: Some(layout.as_str().to_string()),
            name: name.clone(),
            hide_unless_permission: hide_unless_permission.clone(),
            fixed: *fixed,
            // The SAME `config` key a leaf uses. One field on the wire, so a
            // container's override reads the way a widget's does and neither
            // spelling has to be remembered.
            config: config.clone().into_iter().collect(),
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
        // A child that will not parse FAILS THE FILE. `filter_map` dropped it
        // instead, and silently: one mistyped layout name ("columns") took its
        // whole subtree — every pane and every widget config under it — the
        // load reported nothing wrong, and the next save wrote the truncated
        // tree back over the original. Failing here routes the file to
        // `set_aside`, which is what this module promises for anything it
        // cannot read.
        let children: Vec<Tile> = d
            .children
            .into_iter()
            .map(from_dto)
            .collect::<Option<Vec<_>>>()?;
        Some(Tile::split_full(SplitParts {
            layout,
            name: d.name,
            hide_unless_permission: d.hide_unless_permission,
            fixed: d.fixed,
            config: d.config.into_iter().collect(),
            children,
            weights: d.weights,
            focused: d.focused,
        }))
    } else {
        None
    }
}

/// Serialize a tree to the on-disk JSON string.
pub fn to_json(root: &Tile) -> String {
    to_json_with_floats(root, &[])
}

/// The layout file, tiling tree plus floating layer.
pub fn to_json_with_floats(root: &Tile, floats: &[SavedFloat]) -> String {
    let file = TreeFile {
        version: VERSION,
        tree: to_dto(root),
        floating: floats
            .iter()
            .map(|f| FloatDto {
                x: f.place.x,
                y: f.place.y,
                w: f.place.w,
                h: f.place.h,
                node: to_dto(&f.tile),
            })
            .collect(),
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
    from_json_with_floats(s).map(|(t, _)| t)
}

/// The tiling tree and the floating layer.
pub fn from_json_with_floats(s: &str) -> Result<(Tile, Vec<SavedFloat>), LoadError> {
    // The VERSION first, off a generic value — before the body has to decode.
    //
    // Decoding `TreeFile` first meant the version gate only ever saw files this
    // build could already read. A future one whose SHAPE changed — floats keyed
    // by name instead of an array, `fixed` retyped, `tree` renamed — failed
    // `from_str`, came back as `Parse`, and was set aside as `.bad-N` and
    // replaced on the next save. That is the exact opposite of what the gate is
    // for: `TooNew` exists to boot read-only and leave the file alone, and it
    // could only fire for changes that did not need it.
    //
    // A file with no version, or one that is not a number, falls through to the
    // body — absent means version 0, which is older, not newer.
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(s) {
        if let Some(n) = v.get("version").and_then(serde_json::Value::as_u64) {
            if n > u64::from(VERSION) {
                return Err(LoadError::TooNew(u32::try_from(n).unwrap_or(u32::MAX)));
            }
        }
    }
    let file: TreeFile = serde_json::from_str(s).map_err(|_| LoadError::Parse)?;
    if file.version > VERSION {
        return Err(LoadError::TooNew(file.version));
    }
    let tree = from_dto(file.tree).ok_or(LoadError::Parse)?;
    // A float that will not parse FAILS THE FILE, exactly as a tree child does.
    // Dropping it silently would lose a pane the operator arranged, and losing
    // it quietly is worse than refusing to start.
    let mut floats = Vec::new();
    for d in file.floating {
        let mut place = super::tile::FloatRect {
            x: d.x,
            y: d.y,
            w: d.w,
            h: d.h,
        };
        // A hand-edited or older file may hold a rect that is off-screen or too
        // small to see; clamped rather than refused, since the pane is fine and
        // only its geometry is not.
        place.clamp();
        let tile = from_dto(d.node).ok_or(LoadError::Parse)?;
        floats.push(SavedFloat { tile, place });
    }
    Ok((tree, floats))
}

/// The outcome of loading the layout file.
pub struct Loaded {
    pub tree: Tile,
    /// The floating layer, restored. Empty for a file written before floats
    /// existed — which is every file from before this, and must stay valid.
    pub floats: Vec<SavedFloat>,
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
        // ABSENT is the only read error that means "there is nothing here".
        //
        // Every other one used to land here too, and the consequences were the
        // worst available: a file that exists but is not UTF-8 (a corrupted
        // sector, or an editor that saved it as UTF-16) or that cannot be read
        // (EACCES) booted blank, WRITABLE, and with no note — so nothing on
        // screen said anything had happened, and the next clean exit replaced
        // the operator's layout with an empty workspace strip. The whole
        // set-aside machinery was bypassed because the failure happened one line
        // before the parser.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Loaded {
                tree: blank(),
                floats: Vec::new(),
                read_only: false,
                note: None,
                recovered: false,
            }
        }
        Err(e) => return unreadable(path, &e.to_string()),
    };
    match from_json_with_floats(&text) {
        Ok((mut tree, mut floats)) => {
            // From the POSITION, before normalizing: this is the tiling tree, so
            // it is the workspace strip, and the floats are not. The flag is not
            // in the file — a file that disagreed could only be wrong.
            //
            // `make_workspace_root`, not `set_workspace_root`: the file may hold
            // a BARE LEAF as its tree (`{"tree":{"widget":"health"}}` — the
            // shape this module's own tests write), and the mark, `fixed` and
            // the layout are all no-ops on a leaf. That booted a console whose
            // root was neither the strip nor fixed: top-level panes stopped
            // being wrapped into workspaces, a pane could be promoted to sit
            // beside them, and the first `add` replaced the strip with a plain
            // dynamic split for good. Wrapped rather than refused — the file
            // parses, so nothing would recover it, and an operator's layout is
            // not ours to set aside over a shape we can repair.
            tree.make_workspace_root();
            tree.normalize();
            for f in &mut floats {
                f.tile.set_workspace_root(false);
                f.tile.normalize();
            }
            Loaded {
                tree,
                floats,
                read_only: false,
                note: None,
                recovered: false,
            }
        }
        Err(LoadError::TooNew(v)) => Loaded {
            tree: blank(),
            floats: Vec::new(),
            read_only: true,
            note: Some(format!(
                "layout file is version {v} (this build knows {VERSION}) — \
                 read-only, not overwritten"
            )),
            recovered: false,
        },
        Err(LoadError::Parse) => unreadable(path, "not a layout file"),
    }
}

/// A file that is THERE but cannot be used: set it aside and boot blank.
///
/// One routine for every way that happens — a parse failure, invalid UTF-8, a
/// permission error — because the response is the same and the consequence of
/// getting it wrong is the operator's layout being overwritten. The read errors
/// used to take a different path that did none of this.
fn unreadable(path: &Path, why: &str) -> Loaded {
    let bad = set_aside(path);
    Loaded {
        tree: Tile::root(),
        floats: Vec::new(),
        // Only writable once the original is safely out of the way. If it could
        // NOT be set aside (999 prior `.bad-N` files, a rename that failed, a
        // read-only directory), booting writable meant the next save overwrote
        // the very file the set-aside existed to preserve.
        read_only: bad.is_none(),
        note: Some(match bad {
            Some(p) => format!("unreadable layout ({why}) set aside as {}", p.display()),
            None => format!("layout file is unreadable ({why}) — started blank, read-only"),
        }),
        recovered: true,
    }
}

/// Atomically write the tree to `path` (unique temp per process + rename, so
/// two consoles cannot tear each other's writes — review 3.1).
/// A float as persisted: the tile and where it sits.
pub struct SavedFloat {
    pub tile: Tile,
    pub place: super::tile::FloatRect,
}

pub fn save(path: &Path, root: &Tile) -> std::io::Result<()> {
    save_with_floats(path, root, &[])
}

/// Save the tiling tree AND the floating layer.
///
/// A float that vanished on restart would make the whole feature untrustworthy:
/// an operator arranges a workspace once and expects to find it. `save` remains
/// for callers with no floats, and writes exactly what it always did.
pub fn save_with_floats(path: &Path, root: &Tile, floats: &[SavedFloat]) -> std::io::Result<()> {
    // The crate's own atomic writer rather than a second one here: it fsyncs
    // the temp before the rename and the directory after it, so a crash cannot
    // leave a zero-length `tree.json` where a layout used to be, and it cleans
    // up its temp instead of leaving `tree.tmp.<pid>` in the config directory
    // when the rename fails.
    crate::client::paths::write_atomic(path, to_json_with_floats(root, floats).as_bytes())
        .map_err(|e| std::io::Error::other(e.to_string()))
}

/// The single-instance lock path for a layout file.
pub fn lock_path(tree: &Path) -> PathBuf {
    tree.with_extension("lock")
}

/// Try to acquire the layout write-lock. Returns `true` if this
/// process now owns writes; `false` when another live console holds it (the
/// caller then runs read-only). A stale lock from a dead process is taken over.
pub fn try_acquire(lock: &Path) -> bool {
    if let Some(parent) = lock.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // CREATE_NEW, not read-then-write: read, decide, write is a race two
    // consoles started together both win. Both found no lock, both wrote their
    // pid, both ran writable, and the second to quit saved its older tree over
    // the first's work. Only one process can create the file.
    if create_lock(lock) {
        return true;
    }
    // It exists. Ours, or a dead console's? Anything else owns it.
    //
    // "Alive" is not enough on its own. A console that was killed leaves its
    // pid behind, and after a reboot — or enough pid cycling — that number
    // belongs to some unrelated process. Liveness alone then says the lock is
    // held forever: every later start boots read-only, every layout change is
    // discarded, and the message blames "another console" that does not exist.
    // So the holder must ALSO still look like this program.
    let held_by_live = std::fs::read_to_string(lock)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .is_some_and(|pid| pid != std::process::id() && pid_alive(pid) && is_console(pid));
    if held_by_live {
        return false;
    }
    // Take over a stale one. The window here is inherent without a real file
    // lock, and it is only reachable when the recorded owner is already gone.
    let _ = std::fs::remove_file(lock);
    create_lock(lock)
}

/// Create the lock file only if it does not exist, writing our pid into it.
fn create_lock(lock: &Path) -> bool {
    use std::io::Write as _;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(lock)
        .and_then(|mut f| f.write_all(std::process::id().to_string().as_bytes()))
        .is_ok()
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

/// Does `pid` look like another console, rather than whatever inherited its
/// number?
///
/// The half of lock ownership that liveness cannot answer. A pid is reused, and
/// a lock left behind by a killed console then reads as held by a live one for
/// as long as the reuse lasts — permanently, from the operator's side, with the
/// layout silently unsaveable and nothing naming the file to delete.
///
/// Linux only, because that is where the check is free and where it was
/// reported. Elsewhere this answers `true` and the lock stays pid-only: stealing
/// a lock that IS held is the worse failure, so the conservative answer is the
/// right default when the question cannot be asked. The message names the file
/// either way, which is what makes the remaining case recoverable in seconds.
fn is_console(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        let Ok(name) = std::fs::read_to_string(format!("/proc/{pid}/comm")) else {
            // No `/proc` entry: it is not running after all, whatever `kill(0)`
            // said a moment ago.
            return false;
        };
        // The console's binary. `CARGO_BIN_NAME` is not set for a library
        // build, so the name is written out.
        name.trim() == "quantui"
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        true
    }
}

/// Rename an unreadable file to the first free `tree.json.bad-<n>` (never
/// clobbering a prior one). Returns the path it went to.
fn set_aside(path: &Path) -> Option<PathBuf> {
    for n in 1..1000 {
        // Built on the OsString, not on `to_string_lossy`: a non-UTF-8 path
        // component becomes U+FFFD in a lossy copy, so the candidate named a
        // DIFFERENT (non-existent) directory — the rename failed, and the
        // caller then booted writable over the file it meant to save.
        let mut name = path.as_os_str().to_os_string();
        name.push(format!(".bad-{n}"));
        let cand = PathBuf::from(name);
        if !cand.exists() {
            return std::fs::rename(path, &cand).ok().map(|()| cand);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    /// **A file whose tree is a BARE LEAF still boots the workspace strip.**
    ///
    /// Regression: `load` marked the root with `set_workspace_root(true)`, which
    /// answers `false` on a `Tile::Leaf` and was called for its effect — as were
    /// `set_fixed` and `set_layout_here` at the other install site. The file
    /// parses, so nothing recovered it to a default, and the console booted with
    /// a root that was neither the strip nor fixed: `normalize` stopped wrapping
    /// top-level panes into workspaces, `move_focused`'s promotion guard
    /// (`parent.is_empty() && self.is_fixed()`) was off so a pane could be
    /// pushed out to sit BESIDE the workspaces, and the first `add_widget` took
    /// the leaf-root path and replaced the strip with a plain dynamic `Cols`
    /// split — for good, since the next save wrote that back.
    ///
    /// Wrapped, not refused: the operator's pane is fine and only the shape
    /// around it is not.
    #[test]
    fn a_bare_leaf_root_is_wrapped_into_the_workspace_strip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = dir.path().join("tree.json");
        std::fs::write(&p, r#"{"version":1,"tree":{"widget":"health"}}"#).expect("write");

        let got = load(&p);
        assert!(!got.recovered, "it parses — nothing to recover from");
        assert!(
            !dir.path().join("tree.json.bad-1").exists(),
            "and the operator's layout was not set aside"
        );
        assert_eq!(got.tree.pane_count(), 1, "the pane came back");
        assert!(
            got.tree.is_workspace_root(),
            "the root is THE workspace strip"
        );
        assert!(got.tree.is_fixed(), "and it is pinned, like every strip");
        match &got.tree {
            Tile::Split {
                layout, children, ..
            } => {
                assert_eq!(*layout, SplitLayout::Tabbed, "workspaces are numbered tabs");
                assert_eq!(children.len(), 1);
                assert!(
                    !children[0].is_leaf(),
                    "and the pane sits in a workspace CONTAINER, the way normalize \
                     wraps every bare top-level leaf"
                );
            }
            Tile::Leaf { .. } => panic!("the root is still a bare leaf"),
        }

        // The consequence that made it permanent: adding a pane must go INTO
        // the strip, not replace it with a plain split.
        let mut tree = got.tree;
        tree.add_widget(None, WidgetSpec::new("runs"));
        assert!(
            tree.is_workspace_root() && tree.is_fixed(),
            "the strip survives the first `add`"
        );
        assert_eq!(tree.pane_count(), 2);
    }

    /// **A layout file with no `version` LOADS — it is older, not corrupt.**
    ///
    /// Absent meant a failed deserialize, and `load` routes that to
    /// `unreadable`: the operator's layout was renamed `tree.json.bad-1` and the
    /// console booted blank. Losing a layout to a missing key is the worst
    /// outcome available here, and the version gate already documented the
    /// opposite intent.
    ///
    /// Asserts the TREE came back, not merely that loading did not set the file
    /// aside. The old test checked `!read_only`, which is true precisely BECAUSE
    /// the set-aside succeeded — green for the wrong reason, which is how this
    /// survived.
    #[test]
    fn a_layout_with_no_version_loads_rather_than_being_set_aside() {
        let dir = std::env::temp_dir().join(format!("quantui-ver-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("dir");
        let p = dir.join("tree.json");
        std::fs::write(
            &p,
            r#"{"tree":{"split":"tabbed","children":[{"widget":"health"}]}}"#,
        )
        .expect("write");

        let got = load(&p);
        // The saved tree, not the default layout: one workspace holding one
        // `health` pane is what was written.
        assert_eq!(got.tree.pane_count(), 1, "the saved tree came back");
        let mut ids = Vec::new();
        got.tree.leaf_ids(&mut ids);
        assert_eq!(ids.len(), 1, "with its one pane");
        assert!(
            !dir.join("tree.json.bad-1").exists(),
            "and the file was NOT set aside as corrupt"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::*;
    use tempfile::tempdir;

    /// A pinned container is still pinned after a restart.
    ///
    /// `fixed` is a GUARANTEE — this container's layout does not change — and a
    /// guarantee that survives only until the next boot is a convention. The
    /// workspace strip is the case that matters: reload it unpinned and one
    /// layout key rearranges every workspace instead of one pane.
    #[test]
    fn fixed_survives_the_round_trip() {
        let mut root = Tile::root();
        let mut dynamic = Tile::split(SplitLayout::Cols, vec![Tile::leaf("bots")]);
        dynamic.set_fixed(false);
        let mut pinned = Tile::split(SplitLayout::Rows, vec![Tile::leaf("runs")]);
        pinned.set_fixed(true);
        if let Tile::Split {
            children, weights, ..
        } = &mut root
        {
            children.push(dynamic);
            children.push(pinned);
            *weights = vec![crate::console::layout::tile::PPT / 2; 2];
        }

        let json = to_json(&root);
        let back = from_json(&json).expect("round trip");
        assert!(back.is_fixed(), "the workspace container came back pinned");
        let kids = match &back {
            Tile::Split { children, .. } => children,
            _ => panic!("a split"),
        };
        assert!(!kids[0].is_fixed(), "and a dynamic child came back dynamic");
        assert!(kids[1].is_fixed(), "and a pinned child came back pinned");

        // The common case costs nothing in the file — only the pinned node
        // spends a key, so an existing layout does not grow a `fixed: false`
        // on every split it has.
        assert_eq!(json.matches("\"fixed\"").count(), 2, "{json}");
    }

    /// A container's config survives the round trip, on the same `config` key a
    /// leaf uses.
    #[test]
    fn container_config_survives_the_round_trip() {
        let mut root = Tile::root();
        let mut tinted = Tile::split(SplitLayout::Cols, vec![Tile::leaf("bots")]);
        if let Tile::Split { config, .. } = &mut tinted {
            config.insert("theme".into(), serde_json::json!({"accent": "#ff00ff"}));
        }
        if let Tile::Split {
            children, weights, ..
        } = &mut root
        {
            children.push(tinted);
            children.push(Tile::split(SplitLayout::Cols, vec![Tile::leaf("runs")]));
            *weights = vec![crate::console::layout::tile::PPT / 2; 2];
        }

        let json = to_json(&root);
        let back = from_json(&json).expect("round trip");
        let kids = match &back {
            Tile::Split { children, .. } => children,
            _ => panic!("a split"),
        };
        assert_eq!(
            kids[0].container_config().and_then(|c| c.get("theme")),
            Some(&serde_json::json!({"accent": "#ff00ff"})),
            "{json}"
        );
        assert!(
            kids[1].container_config().is_some_and(|c| c.is_empty()),
            "a container with no override writes no key"
        );
        assert_eq!(
            json.matches("\"config\"").count(),
            1,
            "and costs nothing in the file: {json}"
        );
    }

    /// A child that will not parse takes the FILE down, not just itself.
    ///
    /// Regression: an unreadable node was filtered out of its parent's child
    /// list, so one mistyped layout name deleted its whole subtree — panes,
    /// names, widget configs — with `load` reporting success and the next save
    /// making it permanent.
    #[test]
    fn an_unreadable_child_is_not_quietly_dropped() {
        let json = r#"{"version":1,"tree":{"split":"tabbed","children":[
            {"split":"columns","children":[{"widget":"account"},{"widget":"bots"}]},
            {"widget":"runs"}]}}"#;
        assert!(
            matches!(from_json(json), Err(LoadError::Parse)),
            "`columns` is not a layout — the file is unreadable, not two thirds readable"
        );

        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("tree.json");
        std::fs::write(&path, json).expect("write");
        let loaded = load(&path);
        assert!(loaded.recovered, "it boots the default workspace");
        assert!(
            !path.exists(),
            "and the original was set aside rather than left to be overwritten"
        );
        assert!(loaded.note.is_some_and(|n| n.contains("set aside")));
    }

    /// A file that could not be set aside is never written over.
    ///
    /// Covers the READ-error path too, since both go through `unreadable` now.
    #[test]
    fn an_unreadable_file_that_cannot_be_moved_boots_read_only() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("tree.json");
        std::fs::write(&path, "{ this is not json").expect("write");
        // Occupy every set-aside name, so the rename has nowhere to go.
        for n in 1..1000 {
            std::fs::write(dir.path().join(format!("tree.json.bad-{n}")), "").expect("occupy");
        }
        let loaded = load(&path);
        assert!(
            loaded.read_only,
            "the layout must not be saved over a file we could not preserve"
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("still there"),
            "{ this is not json"
        );
    }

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
    fn unknown_fields_do_not_break_the_parse() {
        // A newer build wrote a field this one has never heard of. It must
        // still load — the version gate, not this, is what stops an older build
        // from overwriting a newer file.
        let json = r#"{"version":1,"tree":{"widget":"bots","future_field":42}}"#;
        let tree = from_json(json).expect("loads anyway");
        assert!(matches!(tree, Tile::Leaf { .. }));
        // What it does NOT do is carry the key back out — the tree has nowhere
        // to hold it. Asserted so the module doc and the code agree.
        assert!(!to_json(&tree).contains("future_field"));
    }

    /// A file that EXISTS but cannot be read is not the same as a missing one.
    ///
    /// Regression, and the worst kind: every read error but "absent" fell into
    /// the missing-file arm, which boots blank, WRITABLE and with no note. So a
    /// layout that was corrupted into invalid UTF-8 — a bad sector, or an editor
    /// that saved it as UTF-16 — drew an empty workspace strip, said nothing
    /// about it, and the next clean exit replaced the operator's file with
    /// `{"version":1,"tree":{...}}`. The set-aside machinery the module promises
    /// was bypassed entirely, because the failure happened one line before the
    /// parser ran.
    #[test]
    fn a_file_that_cannot_be_read_is_set_aside_not_treated_as_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = dir.path().join("tree.json");
        // Invalid UTF-8: the file is there, and `read_to_string` refuses it.
        std::fs::write(&p, [0x7b, 0xff, 0xfe, 0x22]).expect("write");

        let loaded = load(&p);
        assert!(loaded.recovered, "it is a recovery, not a first run");
        let note = loaded.note.expect("the operator is told");
        assert!(note.contains("set aside"), "{note}");

        // And the ORIGINAL bytes survive, under a `.bad-N` name — the whole
        // point is that the operator can get their layout back.
        let bad = std::fs::read(dir.path().join("tree.json.bad-1")).expect("set aside");
        assert_eq!(bad, [0x7b, 0xff, 0xfe, 0x22], "byte for byte");
        assert!(!p.exists(), "and it is out of the way of the next save");
    }

    /// A file from a NEWER build is protected even when its shape changed.
    ///
    /// The version gate ran after the whole body had to decode, so it only ever
    /// saw files this build could already read. A future one whose SHAPE changed
    /// — floats keyed by name instead of an array, `fixed` retyped, `tree`
    /// renamed — failed to deserialize, came back as a parse error, and was set
    /// aside as `.bad-N` and replaced on the next save. Exactly backwards:
    /// `TooNew` exists to boot read-only and leave the file ALONE, and it could
    /// only fire for changes that did not need it.
    #[test]
    fn a_newer_file_is_refused_even_when_its_shape_changed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = dir.path().join("tree.json");
        // Shapes this build cannot decode at all, each claiming a later version.
        for body in [
            r#"{"version":99,"tree":{"split":"tabbed"},"floating":{"win":{"x":1}}}"#,
            r#"{"version":99,"trees":{"split":"tabbed"}}"#,
            r#"{"version":99,"tree":{"split":"tabbed","fixed":"yes"}}"#,
        ] {
            std::fs::write(&p, body).expect("write");
            let loaded = load(&p);
            assert!(
                loaded.read_only,
                "a newer file boots READ-ONLY, whatever its shape: {body}"
            );
            assert!(
                loaded
                    .note
                    .as_deref()
                    .is_some_and(|n| n.contains("version")),
                "and says why: {:?}",
                loaded.note
            );
            assert_eq!(
                std::fs::read_to_string(&p).expect("still there"),
                body,
                "and is left exactly as it was"
            );
            assert!(
                !dir.path().join("tree.json.bad-1").exists(),
                "not set aside: {body}"
            );
        }

        // A file with no version, or a version that is not a number, is not
        // "newer" — absent means older, and it falls through to the body.
        std::fs::write(&p, r#"{"tree":{"split":"tabbed"}}"#).expect("write");
        assert!(
            !load(&p).read_only,
            "an unversioned file is not from the future"
        );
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

    /// Two consoles starting together: exactly one gets write access.
    ///
    /// Regression: the lock was read, judged, then written — so both processes
    /// found it free and both wrote their pid. Both ran writable, and the one
    /// that quit second saved its older tree over the other's work.
    #[test]
    fn only_one_holder_can_take_a_free_lock() {
        let dir = tempdir().unwrap();
        let lock = dir.path().join("tree.lock");
        assert!(create_lock(&lock), "the first creation wins");
        assert!(
            !create_lock(&lock),
            "a second creation of the same lock cannot succeed"
        );
        // Our OWN lock is still ours on a re-acquire (a reload, not a rival).
        assert!(try_acquire(&lock));
    }

    /// A live pid that is NOT a console does not hold the lock.
    ///
    /// This test used to assert the opposite, using pid 1 as "a live foreign
    /// lock" — and that is exactly the case the reclaim was missing. A console
    /// that is killed leaves its pid behind; after a reboot, or enough pid
    /// cycling, that number belongs to something unrelated. Liveness alone then
    /// said the lock was held forever: every later start booted read-only, every
    /// layout change was silently discarded, and the message blamed "another
    /// console" that did not exist.
    ///
    /// Ownership is liveness AND still looking like this program. Stealing a
    /// lock that IS held is the worse failure, so the check is conservative
    /// where it cannot be asked — see `is_console`.
    #[test]
    fn a_lock_held_by_something_that_is_not_a_console_is_reclaimed() {
        let dir = tempdir().unwrap();
        let lock = dir.path().join("tree.lock");
        // pid 1 is always alive and is not a console — an init system, or on a
        // reboot whatever inherited the dead console's number.
        std::fs::write(&lock, "1").unwrap();
        assert!(
            try_acquire(&lock),
            "a live pid that is not a console does not wedge the layout read-only"
        );
        assert_eq!(
            std::fs::read_to_string(&lock).unwrap().trim(),
            std::process::id().to_string(),
            "and the lock is ours now"
        );
    }

    /// A DEAD pid's lock is still reclaimed — the case that already worked.
    #[test]
    fn a_stale_lock_is_reclaimed() {
        let dir = tempdir().unwrap();
        let lock = dir.path().join("tree.lock");
        // A pid that cannot be running: above the system maximum.
        std::fs::write(&lock, "4294967290").unwrap();
        assert!(try_acquire(&lock));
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

    /// A float must survive a restart. One that vanished would make the whole
    /// layer untrustworthy — an operator arranges a workspace once and expects
    /// to find it.
    #[test]
    fn floating_panes_round_trip_through_the_layout_file() {
        let tree = Tile::split(SplitLayout::Cols, vec![Tile::leaf("bots")]);
        let floats = vec![SavedFloat {
            tile: Tile::leaf("runs").named("watch"),
            place: super::super::tile::FloatRect {
                x: 200,
                y: 100,
                w: 500,
                h: 400,
            },
        }];
        let json = to_json_with_floats(&tree, &floats);
        let (back, got) = from_json_with_floats(&json).expect("parses");

        assert_eq!(got.len(), 1, "the float came back");
        assert_eq!(got[0].place.x, 200);
        assert_eq!(got[0].place.w, 500);
        match &got[0].tile {
            Tile::Leaf { name, widget, .. } => {
                assert_eq!(name.as_deref(), Some("watch"), "its name survived");
                assert_eq!(widget.kind, "runs");
            }
            _ => panic!("a leaf"),
        }
        // And the tiling tree is untouched by having a layer beside it.
        assert!(matches!(back, Tile::Split { .. }));
    }

    /// A layout written before floats existed still loads, and one with no
    /// floats is byte-identical to what it always was — the file format did not
    /// change for anyone who is not using the feature.
    #[test]
    fn a_layout_without_floats_is_unchanged() {
        let tree = Tile::split(SplitLayout::Cols, vec![Tile::leaf("bots")]);
        assert_eq!(to_json(&tree), to_json_with_floats(&tree, &[]));
        assert!(
            !to_json(&tree).contains("floating"),
            "no empty key is written"
        );
        // An older file — no `floating` key at all — parses to no floats.
        let (_, floats) = from_json_with_floats(&to_json(&tree)).expect("parses");
        assert!(floats.is_empty());
    }

    /// A float's geometry is clamped on the way in. A hand-edited or older file
    /// may hold a rect that is off-screen or too small to see; the PANE is
    /// fine, so it is repaired rather than refused.
    #[test]
    fn a_float_with_impossible_geometry_is_repaired_not_refused() {
        let tree = Tile::split(SplitLayout::Cols, vec![Tile::leaf("bots")]);
        let json = to_json_with_floats(
            &tree,
            &[SavedFloat {
                tile: Tile::leaf("runs"),
                place: super::super::tile::FloatRect {
                    x: 990,
                    y: 990,
                    w: 5,
                    h: 5,
                },
            }],
        );
        let (_, floats) = from_json_with_floats(&json).expect("parses");
        assert_eq!(floats.len(), 1, "kept");
        let p = floats[0].place;
        assert!(
            p.w >= super::super::tile::MIN_FLOAT_PPT,
            "big enough to see"
        );
        assert!(p.h >= super::super::tile::MIN_FLOAT_PPT);
        assert!(p.x + p.w <= super::super::tile::PPT, "and on screen");
        assert!(p.y + p.h <= super::super::tile::PPT);
    }
}
