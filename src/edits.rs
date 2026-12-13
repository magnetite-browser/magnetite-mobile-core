//! This phone's changes to the chain's sidebar and archive.
//!
//! A change is kept in `edits.json` beside the sidebar the phone read, and
//! shown on top of that sidebar at once, marked as waiting. The phone then
//! writes it to the chain itself (`chain::write_changes`): it reads the
//! newest sidebar and archive, makes its waiting changes in them and writes
//! them as the next versions. A change is made in what the chain holds at
//! that moment, never in what the phone last saw, so nothing another device
//! did in between is lost.
//!
//! While that write does not go through (the chain holds data this version
//! cannot read, other devices keep writing first), the changes stay listed
//! in the phone's entry of the `devices` collection (`devices::exchange`),
//! as before phones wrote the sidebar (all but a closed tab, which no
//! desktop makes and which carries the page's address): a desktop makes
//! those it knows in its own sidebar, syncs it, and puts the edit's id into
//! its entry's `applied`. Once the phone sees that, it stops listing the
//! edit and no longer writes it itself (the desktop may have changed the
//! item again since), and drops it when the sidebar it reads shows the
//! change, with the earlier edits of the same item, or a week after the
//! desktop said so.
//!
//! Every change can be made twice without harm: one that adds something
//! carries the new item's id, so whoever makes it again finds the item
//! there and leaves it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use magnetite_core::archive::ArchivedTab;
use magnetite_core::sidebar::remove_from_tree;
use magnetite_core::{
    Color, Favorite, Folder, Other, SidebarNode, SidebarSnapshot, Space, TabItem,
};
use serde::{Deserialize, Serialize};

use crate::SyncError;
use crate::chain::now_ms;

/// An applied edit the sidebar does not show after this long is dropped.
const SHOWN_FOR_SECONDS: i64 = 7 * 24 * 60 * 60;

/// Edits are read, changed and written under this lock, so that two calls at
/// once (the apps call from several threads) cannot lose one.
static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a phone asks for. The desktop reads the same format
/// (`crates/app/src/devices.rs` in magnetite).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Change {
    /// A new pinned tab `item`, last in the space's pinned tree.
    Pin {
        space: String,
        item: String,
        url: String,
        title: String,
    },
    /// A new favorite `item` in the space's profile, last of all favorites.
    Favorite {
        space: String,
        item: String,
        url: String,
        title: String,
    },
    /// A new space `item`, after the others.
    NewSpace {
        item: String,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
    },
    /// A new name for a pinned tab, folder, favorite or space.
    Rename { item: String, title: String },
    /// A pinned tab or a favorite goes, into the archive.
    Remove { item: String },
    /// An archived tab comes back as a Today tab of its space. Desktops do
    /// not make this one for a phone, so it is not listed for one: it waits
    /// until the phone can write.
    Restore { item: String },
    /// An archived tab is removed from the archive for good. As `Restore`.
    Forget { item: String },
    /// A tab `item` closed on this phone, which was open in `space`, goes
    /// to the archive. As `Restore`.
    Close {
        space: String,
        item: String,
        url: String,
        title: String,
    },
    /// The icon of space `item`: an emoji, or the name of one of the
    /// desktop's icons; none: no icon of its own. As `Restore`.
    SpaceIcon {
        item: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
    },
    /// The colour of space `item`; none: no colour of its own. As
    /// `Restore`.
    SpaceColor {
        item: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        accent: Option<Color>,
    },
    /// Space `item` goes before space `before`; last without one, or with
    /// one that is gone. As `Restore`.
    MoveSpace {
        item: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
    },
    /// Space `item` goes, as a desktop deletes one: its pinned and Today
    /// tabs go to the archive like closed ones, its bookmarks go with it.
    /// Never the last space. As `Restore`.
    RemoveSpace { item: String },
    /// Favorite `item` goes before favorite `before` among the favorites of
    /// all profiles; last without one, or with one that is gone. Its
    /// profile stays. As `Restore`.
    MoveFavorite {
        item: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
    },
    /// A new folder `item` named `title`, last in the pinned tree of
    /// `space`, or last in its folder `parent`. As `Restore`.
    NewFolder {
        space: String,
        item: String,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
    },
    /// Pinned tab or folder `item` goes into folder `folder` of its space
    /// (none: the top of the pinned tree), before `before` there; last
    /// without one, or with one that is not there. A folder does not go
    /// into itself or deeper than a desktop takes one (`MAX_DEPTH`), and
    /// nothing goes into a smart folder or out of one: that one lists what
    /// its service has. As `Restore`.
    MovePinned {
        item: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
    },
    /// A new bookmark `item` of `space`, first of its bookmarks, as a
    /// desktop adds one; not for an address the space has a bookmark of
    /// already. As `Restore`.
    Bookmark {
        space: String,
        item: String,
        url: String,
        title: String,
    },
    /// Bookmark `item` goes, for good: a bookmark leaves no record. As
    /// `Restore`.
    RemoveBookmark { item: String },
    /// Folder `item` of a pinned tree goes; what is in it stays where the
    /// folder was, as when a desktop deletes one. Not a smart folder: what
    /// that one lists is its service's, and only a desktop can let it go.
    /// As `Restore`.
    RemoveFolder { item: String },
}

impl Change {
    /// The item the change is about.
    pub fn item(&self) -> &str {
        match self {
            Change::Pin { item, .. }
            | Change::Favorite { item, .. }
            | Change::NewSpace { item, .. }
            | Change::Rename { item, .. }
            | Change::Remove { item }
            | Change::Restore { item }
            | Change::Forget { item }
            | Change::Close { item, .. }
            | Change::SpaceIcon { item, .. }
            | Change::SpaceColor { item, .. }
            | Change::MoveSpace { item, .. }
            | Change::RemoveSpace { item }
            | Change::MoveFavorite { item, .. }
            | Change::NewFolder { item, .. }
            | Change::MovePinned { item, .. }
            | Change::Bookmark { item, .. }
            | Change::RemoveBookmark { item }
            | Change::RemoveFolder { item } => item,
        }
    }

    /// Whether a desktop makes this change for a phone (`Change` in
    /// magnetite's `crates/app/src/devices.rs`). It notes each change of
    /// these kinds as applied, made or not, and leaves the others alone.
    pub fn desktop_makes(&self) -> bool {
        matches!(
            self,
            Change::Pin { .. }
                | Change::Favorite { .. }
                | Change::NewSpace { .. }
                | Change::Rename { .. }
                | Change::Remove { .. }
        )
    }

    /// The items and spaces the change names: its item, the space it is
    /// made in, the folder it goes into, the one it goes before.
    fn names(&self) -> Vec<&str> {
        let named = match self {
            Change::Pin { space, item, .. }
            | Change::Favorite { space, item, .. }
            | Change::Close { space, item, .. }
            | Change::Bookmark { space, item, .. } => vec![Some(item), Some(space)],
            Change::MoveSpace { item, before } | Change::MoveFavorite { item, before } => {
                vec![Some(item), before.as_ref()]
            }
            Change::NewFolder {
                space,
                item,
                parent,
                ..
            } => vec![Some(item), Some(space), parent.as_ref()],
            Change::MovePinned {
                item,
                folder,
                before,
            } => vec![Some(item), folder.as_ref(), before.as_ref()],
            Change::NewSpace { item, .. }
            | Change::Rename { item, .. }
            | Change::Remove { item }
            | Change::Restore { item }
            | Change::Forget { item }
            | Change::SpaceIcon { item, .. }
            | Change::SpaceColor { item, .. }
            | Change::RemoveSpace { item }
            | Change::RemoveBookmark { item }
            | Change::RemoveFolder { item } => vec![Some(item)],
        };
        named.into_iter().flatten().map(String::as_str).collect()
    }

    /// The item the change puts in the sidebar, if it puts one there.
    fn creates(&self) -> Option<&str> {
        match self {
            Change::Pin { item, .. }
            | Change::Favorite { item, .. }
            | Change::NewSpace { item, .. }
            | Change::Restore { item }
            | Change::NewFolder { item, .. }
            | Change::Bookmark { item, .. } => Some(item),
            Change::Rename { .. }
            | Change::Remove { .. }
            | Change::Forget { .. }
            | Change::Close { .. }
            | Change::SpaceIcon { .. }
            | Change::SpaceColor { .. }
            | Change::MoveSpace { .. }
            | Change::RemoveSpace { .. }
            | Change::MoveFavorite { .. }
            | Change::MovePinned { .. }
            | Change::RemoveBookmark { .. }
            | Change::RemoveFolder { .. } => None,
        }
    }
}

/// Of `pending`, the edits to list for a desktop to make. A desktop notes
/// what it reads as applied, made or not, so: only the kinds it makes; none
/// about an item only this phone makes (a rename of an archived tab this
/// phone brings back: the desktop would not find the tab); and none that
/// makes an item an edit only this phone makes is about (a new space this
/// phone gives an icon: written before the desktop's space reaches the
/// chain, the icon would find no space). Those wait for this phone to write
/// them, in order.
pub fn for_desktop(pending: &[Edit]) -> Vec<&Edit> {
    let phone_only = || pending.iter().filter(|e| !e.change.desktop_makes());
    let made_here: HashSet<&str> = phone_only().filter_map(|e| e.change.creates()).collect();
    let named_here: HashSet<&str> = phone_only().flat_map(|e| e.change.names()).collect();
    (pending.iter())
        .filter(|e| e.change.desktop_makes())
        .filter(|e| !e.change.names().iter().any(|n| made_here.contains(n)))
        .filter(|e| e.change.creates().is_none_or(|i| !named_here.contains(i)))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Edit {
    /// The edit's own id; `item` in the change names what it is about.
    pub id: String,
    /// Unix seconds.
    pub made_at: i64,
    #[serde(flatten)]
    pub change: Change,
}

/// This phone's edits, as kept in `edits.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Kept {
    /// Not made in the chain yet; those a desktop makes are listed in the
    /// `devices` entry (`for_desktop`).
    #[serde(default)]
    pending: Vec<Edit>,
    /// Applied by a desktop, shown until the sidebar shows them: the desktop
    /// syncs its sidebar after it said so.
    #[serde(default)]
    applied: Vec<(Edit, i64)>,
}

fn path(dir: &Path) -> PathBuf {
    dir.join("edits.json")
}

/// The edits kept in `dir`; none without a file. A file that cannot be
/// read is an error, never no edits: writing after that would lose them.
fn load(dir: &Path) -> Result<Kept, SyncError> {
    let unreadable = |e: &dyn std::fmt::Display| SyncError::Storage {
        reason: format!("cannot read the changes kept on this device: {e}"),
    };
    match std::fs::read(path(dir)) {
        Ok(data) => serde_json::from_slice(&data).map_err(|e| unreadable(&e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Kept::default()),
        Err(e) => Err(unreadable(&e)),
    }
}

/// Written beside the file and moved over it, so a crash leaves the old one.
fn save(dir: &Path, kept: &Kept) -> Result<(), SyncError> {
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let part = dir.join(format!("edits.json.{}.part", new_id()));
        std::fs::write(&part, serde_json::to_vec(kept)?)?;
        std::fs::rename(part, path(dir))
    };
    write().map_err(|e| SyncError::Storage {
        reason: format!("cannot keep the change on this device: {e}"),
    })
}

/// A new id for an edit or an item: random, so ids made on different
/// devices never meet.
pub fn new_id() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the system has random numbers");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Keep `change` for the desktop.
pub fn propose(dir: &Path, change: Change) -> Result<(), SyncError> {
    let _lock = lock();
    let mut kept = load(dir)?;
    kept.pending.push(Edit {
        id: new_id(),
        made_at: now_ms() / 1000,
        change,
    });
    save(dir, &kept)
}

/// The edits not made in the chain yet.
pub fn pending(dir: &Path) -> Result<Vec<Edit>, SyncError> {
    Ok(load(dir)?.pending)
}

/// This phone wrote the edits `ids` into the chain itself: the sidebar and
/// archive it keeps have them, and nothing of them is left to show.
pub fn written(dir: &Path, ids: &[String]) -> Result<(), SyncError> {
    let _lock = lock();
    let mut kept = load(dir)?;
    kept.pending.retain(|e| !ids.contains(&e.id));
    save(dir, &kept)
}

/// A desktop applied the edits `ids`: no longer listed, still shown.
pub fn applied(dir: &Path, ids: &[String]) -> Result<(), SyncError> {
    if ids.is_empty() {
        return Ok(());
    }
    let _lock = lock();
    let mut kept = load(dir)?;
    let now = now_ms() / 1000;
    let (done, waiting) = kept.pending.into_iter().partition(|e| ids.contains(&e.id));
    kept.pending = waiting;
    kept.applied
        .extend(done.into_iter().map(|e: Edit| (e, now)));
    save(dir, &kept)
}

/// Drop the applied edits `snapshot` shows, with the earlier ones of the
/// same item, and those applied long ago. True when it dropped any.
pub fn settle(dir: &Path, snapshot: &SidebarSnapshot) -> bool {
    let _lock = lock();
    let Ok(mut kept) = load(dir) else {
        return false;
    };
    let now = now_ms() / 1000;
    // Newest first: an edit the sidebar shows settles the earlier edits of
    // its item, which it replaced (a rename after a rename, a removal
    // after a pin).
    let mut settled: HashSet<String> = HashSet::new();
    let mut keep = vec![true; kept.applied.len()];
    for (i, (edit, at)) in kept.applied.iter().enumerate().rev() {
        let item = edit.change.item();
        if settled.contains(item) || now - at >= SHOWN_FOR_SECONDS || shows(snapshot, &edit.change)
        {
            keep[i] = false;
            settled.insert(item.to_string());
        }
    }
    if keep.iter().all(|&k| k) {
        return false;
    }
    let mut keep = keep.into_iter();
    kept.applied.retain(|_| keep.next().unwrap_or(true));
    save(dir, &kept).is_ok()
}

pub fn forget(dir: &Path) {
    let _lock = lock();
    std::fs::remove_file(path(dir)).ok();
}

/// Put this phone's edits on top of `snapshot`, as they will be made.
/// Returns the ids of the items they add or change, which wait to be
/// written.
pub fn overlay(dir: &Path, snapshot: &mut SidebarSnapshot) -> HashSet<String> {
    overlay_both(dir, snapshot, &mut Vec::new())
}

/// `overlay`, with the archive the edits take tabs from and put them into.
pub fn overlay_both(
    dir: &Path,
    snapshot: &mut SidebarSnapshot,
    archive: &mut Vec<ArchivedTab>,
) -> HashSet<String> {
    // Only read; a file is replaced whole, never seen half written.
    let kept = load(dir).unwrap_or_default();
    let edits = kept.applied.iter().map(|(e, _)| e).chain(&kept.pending);
    let mut waiting = HashSet::new();
    for edit in edits {
        if let Some(item) = apply_both(snapshot, archive, &edit.change, edit.made_at) {
            waiting.insert(item);
        }
    }
    waiting
}

/// Make `change` in `snapshot`, unless it is made already, without an
/// archive: what it removes is gone. Returns the item it added or renamed.
pub fn apply(snapshot: &mut SidebarSnapshot, change: &Change) -> Option<String> {
    apply_both(snapshot, &mut Vec::new(), change, now_ms() / 1000)
}

/// The space a tab of profile `profile` is archived for when it had none (a
/// favorite): the first space of that profile, else the first space.
fn space_of_profile(spaces: &[Space], profile: &str) -> Option<String> {
    let of_profile = spaces.iter().find(|s| s.profile_id == profile);
    of_profile.or(spaces.first()).map(|s| s.id.clone())
}

/// What is left of a removed pinned tab or favorite: a Today tab at the page
/// it was kept for.
fn archived(mut tab: TabItem, space: String, at: i64) -> ArchivedTab {
    if let Some(home) = tab.home_url.take() {
        tab.url = home;
    }
    tab.keep_active = false;
    tab.end_panel();
    ArchivedTab {
        tab,
        space_id: space,
        archived_at: at,
        other: Other::new(),
    }
}

/// Make `change`, of the time `at`, in `snapshot` and `archive`, unless it
/// is made already. Returns the item it added or renamed.
pub fn apply_both(
    snapshot: &mut SidebarSnapshot,
    archive: &mut Vec<ArchivedTab>,
    change: &Change,
    at: i64,
) -> Option<String> {
    match change {
        Change::Restore { item } => {
            // The record archived last, should there be two.
            let found = archive.iter().rposition(|e| &e.tab.id == item)?;
            let record = archive.remove(found);
            archive.retain(|e| &e.tab.id != item);
            // In the sidebar again already (another device brought it back).
            if snapshot.all_tabs().any(|t| &t.id == item) {
                return None;
            }
            let mut tab = record.tab;
            tab.home_url = None;
            let here = snapshot.spaces.iter().position(|s| s.id == record.space_id);
            let space = snapshot.spaces.get_mut(here.unwrap_or(0))?;
            space.today.insert(0, tab);
            Some(item.clone())
        }
        Change::Forget { item } => {
            archive.retain(|e| &e.tab.id != item);
            None
        }
        Change::Close {
            space,
            item,
            url,
            title,
        } => {
            if !archives(snapshot, space) {
                return None;
            }
            // Made already, or brought back by another device since.
            if archive.iter().any(|e| &e.tab.id == item)
                || snapshot.all_tabs().any(|t| &t.id == item)
            {
                return None;
            }
            archive.push(ArchivedTab {
                tab: TabItem::new(item, url, title),
                space_id: space.clone(),
                archived_at: at,
                other: Other::new(),
            });
            None
        }
        Change::Pin {
            space,
            item: id,
            url,
            title,
        } => {
            if find_tab(snapshot, id) {
                return None;
            }
            let space = snapshot.spaces.iter_mut().find(|s| &s.id == space)?;
            space.pinned.push(SidebarNode::Tab(new_tab(id, url, title)));
            Some(id.clone())
        }
        Change::Favorite {
            space,
            item: id,
            url,
            title,
        } => {
            if find_tab(snapshot, id) {
                return None;
            }
            let profile = snapshot
                .spaces
                .iter()
                .find(|s| &s.id == space)?
                .profile_id
                .clone();
            let tab = new_tab(id, url, title);
            snapshot.favorites.push(Favorite {
                profile_id: profile,
                tab,
            });
            Some(id.clone())
        }
        Change::NewSpace {
            item: id,
            title,
            icon,
        } => {
            if snapshot.spaces.iter().any(|s| &s.id == id) {
                return None;
            }
            // As the desktop makes one: its star and violet, in the default
            // profile (the first space's, should the sidebar name none).
            let default = snapshot.profiles.iter().find(|p| p.is_default);
            let profile = match default {
                Some(p) => p.id.clone(),
                None => snapshot.spaces.first()?.profile_id.clone(),
            };
            snapshot.spaces.push(Space {
                id: id.clone(),
                title: title.clone(),
                icon: icon.clone().or_else(|| Some("star".into())),
                accent: Some(magnetite_core::Color {
                    red: 0.55,
                    green: 0.5,
                    blue: 1.0,
                }),
                profile_id: profile,
                ..Space::default()
            });
            Some(id.clone())
        }
        Change::Rename { item, title } => rename(snapshot, item, title).then(|| item.clone()),
        Change::Remove { item } => {
            let mut gone: Vec<(TabItem, Option<String>)> = Vec::new();
            for space in &mut snapshot.spaces {
                let removed = remove_pinned(&mut space.pinned, item);
                gone.extend(removed.into_iter().map(|t| (t, Some(space.id.clone()))));
            }
            let (out, stay): (Vec<Favorite>, Vec<Favorite>) =
                (std::mem::take(&mut snapshot.favorites).into_iter())
                    .partition(|f| &f.tab.id == item);
            snapshot.favorites = stay;
            for favorite in out {
                let space = space_of_profile(&snapshot.spaces, &favorite.profile_id);
                gone.push((favorite.tab, space));
            }
            for (tab, space) in gone {
                if let Some(space) = space {
                    archive.push(archived(tab, space, at));
                }
            }
            None
        }
        Change::SpaceIcon { item, icon } => {
            let space = snapshot.spaces.iter_mut().find(|s| &s.id == item)?;
            // The phone does not show an icon of its own image: the glyph
            // under it is chosen again to replace it.
            if space.icon == *icon && space.icon_image.is_none() {
                return None;
            }
            space.icon.clone_from(icon);
            // An icon of its own image gives way to the one chosen.
            space.icon_image = None;
            Some(item.clone())
        }
        Change::SpaceColor { item, accent } => {
            let space = snapshot.spaces.iter_mut().find(|s| &s.id == item)?;
            if space.accent == *accent {
                return None;
            }
            space.accent = *accent;
            Some(item.clone())
        }
        Change::MoveSpace { item, before } => {
            // Dropped where it stands.
            if before.as_ref() == Some(item) {
                return None;
            }
            let spaces = &mut snapshot.spaces;
            let from = spaces.iter().position(|s| &s.id == item)?;
            let ids =
                |spaces: &[Space]| -> Vec<String> { spaces.iter().map(|s| s.id.clone()).collect() };
            let was = ids(spaces);
            let space = spaces.remove(from);
            let to = (before.as_ref())
                .and_then(|b| spaces.iter().position(|s| &s.id == b))
                .unwrap_or(spaces.len());
            spaces.insert(to, space);
            (ids(spaces) != was).then(|| item.clone())
        }
        Change::RemoveSpace { item } => {
            if snapshot.spaces.len() < 2 {
                return None;
            }
            let found = snapshot.spaces.iter().position(|s| &s.id == item)?;
            // As closed tabs (`is_private_tab` in magnetite): none of a
            // profile that keeps nothing, the tab's own or else the space's,
            // none of a profile of its own that is gone, and none of
            // Magnetite's own pages.
            let space = &snapshot.spaces[found];
            let profile = |id: &str| snapshot.profiles.iter().find(|p| p.id == id);
            let recorded = |t: &&TabItem| match &t.profile_id {
                Some(own) => profile(own).is_some_and(|p| !p.ephemeral),
                None => profile(&space.profile_id).is_none_or(|p| !p.ephemeral),
            };
            let tabs = (space.pinned.iter().flat_map(SidebarNode::tabs)).chain(&space.today);
            let gone: Vec<TabItem> = tabs
                .filter(recorded)
                .filter(|t| !t.url.starts_with("magnetite://"))
                .cloned()
                .collect();
            for mut tab in gone {
                // It comes back as a Today tab, where it was left.
                tab.home_url = None;
                tab.keep_active = false;
                tab.end_panel();
                archive.push(ArchivedTab {
                    tab,
                    space_id: item.clone(),
                    archived_at: at,
                    other: Other::new(),
                });
            }
            snapshot.spaces.remove(found);
            None
        }
        // Dropped where it stands.
        Change::MoveFavorite { item, before } if before.as_ref() == Some(item) => None,
        Change::MoveFavorite { item, before } => snapshot
            .order_favorite(item, before.as_deref())
            .then(|| item.clone()),
        Change::NewFolder {
            space,
            item,
            title,
            parent,
        } => {
            let there = |s: &Space| in_tree(&s.pinned, item).is_some();
            if snapshot.spaces.iter().any(there) {
                return None;
            }
            let space = snapshot.spaces.iter_mut().find(|s| &s.id == space)?;
            // As the desktop names a folder without a name.
            let title = match title.trim() {
                "" => "Untitled",
                title => title,
            };
            let folder = SidebarNode::Folder(Folder {
                id: item.clone(),
                title: title.to_string(),
                icon: None,
                children: Vec::new(),
                smart: None,
                other: Other::new(),
            });
            // A parent that is gone, smart or as deep as folders go: the top.
            let takes = (parent.as_deref())
                .and_then(|p| in_tree(&space.pinned, p))
                .is_some_and(|at| !at.smart && at.is_folder && at.depth < MAX_DEPTH);
            match parent.as_deref().filter(|_| takes) {
                Some(p) => folder_mut(&mut space.pinned, p)?.children.push(folder),
                None => space.pinned.push(folder),
            }
            Some(item.clone())
        }
        Change::MovePinned {
            item,
            folder,
            before,
        } => {
            let space =
                (snapshot.spaces.iter_mut()).find(|s| in_tree(&s.pinned, item).is_some())?;
            let from = in_tree(&space.pinned, item)?;
            // What a smart folder lists is its service's, and stays there.
            // Dropped where it stands, it stays too.
            if from.in_smart || before.as_ref() == Some(item) {
                return None;
            }
            if let Some(target) = folder.as_deref() {
                let to = in_tree(&space.pinned, target)?;
                // Not into itself, or into a folder inside it.
                let inside = in_tree(&space.pinned, item)
                    .is_some_and(|_| holds(&space.pinned, item, target));
                if !to.is_folder || to.smart || to.in_smart || inside || target == item {
                    return None;
                }
                if from.is_folder && to.depth + from.height > MAX_DEPTH {
                    return None;
                }
            }
            let was = outline(&space.pinned);
            let node = remove_from_tree(&mut space.pinned, item)?;
            let list = match folder.as_deref() {
                Some(target) => &mut folder_mut(&mut space.pinned, target)?.children,
                None => &mut space.pinned,
            };
            let to = (before.as_deref())
                .and_then(|b| list.iter().position(|n| node_id(n) == b))
                .unwrap_or(list.len());
            list.insert(to, node);
            (outline(&space.pinned) != was).then(|| item.clone())
        }
        Change::Bookmark {
            space,
            item,
            url,
            title,
        } => {
            // Made already, in whichever space it is now.
            if snapshot.all_bookmarks().any(|b| &b.id == item) {
                return None;
            }
            let space = snapshot.spaces.iter_mut().find(|s| &s.id == space)?;
            // An address the space has saved.
            let saved = (space.bookmarks.iter())
                .flat_map(SidebarNode::tabs)
                .any(|b| &b.url == url);
            if saved {
                return None;
            }
            let bookmark = TabItem {
                created_at: Some(at),
                ..TabItem::new(item, url, title)
            };
            space.bookmarks.insert(0, SidebarNode::Tab(bookmark));
            Some(item.clone())
        }
        Change::RemoveBookmark { item } => {
            for space in &mut snapshot.spaces {
                let is_bookmark = (space.bookmarks.iter())
                    .flat_map(SidebarNode::tabs)
                    .any(|b| &b.id == item);
                if is_bookmark {
                    remove_from_tree(&mut space.bookmarks, item);
                }
            }
            None
        }
        Change::RemoveFolder { item } => {
            let space =
                (snapshot.spaces.iter_mut()).find(|s| in_tree(&s.pinned, item).is_some())?;
            let at = in_tree(&space.pinned, item)?;
            if !at.is_folder || at.smart || at.in_smart {
                return None;
            }
            magnetite_core::sidebar::dissolve_folder(&mut space.pinned, item);
            None
        }
    }
}

/// As deep as a desktop lets folders go (`MAX_DEPTH` in
/// `crates/app/src/state/folders.rs` of magnetite).
const MAX_DEPTH: usize = 32;

/// Where a pinned tab or folder stands in a pinned tree.
struct Place {
    is_folder: bool,
    /// A folder: how deep it stands, one at the top of the tree being 1.
    depth: usize,
    /// A folder: how many folders deep it goes itself, one without folders being 1.
    height: usize,
    /// A folder: a smart one.
    smart: bool,
    /// In a smart folder, at any depth.
    in_smart: bool,
}

fn node_id(node: &SidebarNode) -> &str {
    match node {
        SidebarNode::Tab(t) => &t.id,
        SidebarNode::Folder(f) => &f.id,
    }
}

fn height(node: &SidebarNode) -> usize {
    match node {
        SidebarNode::Tab(_) => 0,
        SidebarNode::Folder(f) => 1 + f.children.iter().map(height).max().unwrap_or(0),
    }
}

/// Pinned tab or folder `id` in `nodes`, if it is there.
fn in_tree(nodes: &[SidebarNode], id: &str) -> Option<Place> {
    fn find(nodes: &[SidebarNode], id: &str, depth: usize, in_smart: bool) -> Option<Place> {
        nodes.iter().find_map(|node| {
            if node_id(node) == id {
                let smart = matches!(node, SidebarNode::Folder(f) if f.smart.is_some());
                return Some(Place {
                    is_folder: matches!(node, SidebarNode::Folder(_)),
                    depth,
                    height: height(node),
                    smart,
                    in_smart,
                });
            }
            match node {
                SidebarNode::Folder(f) => {
                    find(&f.children, id, depth + 1, in_smart || f.smart.is_some())
                }
                SidebarNode::Tab(_) => None,
            }
        })
    }
    find(nodes, id, 1, false)
}

/// Whether folder `outer` of `nodes` holds `inner`, at any depth.
fn holds(nodes: &[SidebarNode], outer: &str, inner: &str) -> bool {
    nodes.iter().any(|node| match node {
        SidebarNode::Folder(f) if f.id == outer => in_tree(&f.children, inner).is_some(),
        SidebarNode::Folder(f) => holds(&f.children, outer, inner),
        SidebarNode::Tab(_) => false,
    })
}

fn folder_mut<'a>(nodes: &'a mut [SidebarNode], id: &str) -> Option<&'a mut Folder> {
    for node in nodes {
        if let SidebarNode::Folder(f) = node {
            if f.id == id {
                return Some(f);
            }
            if let Some(found) = folder_mut(&mut f.children, id) {
                return Some(found);
            }
        }
    }
    None
}

/// The ids of a pinned tree with how deep each stands: two trees with the
/// same outline have everything at the same place.
fn outline(nodes: &[SidebarNode]) -> Vec<(usize, String)> {
    fn walk(nodes: &[SidebarNode], depth: usize, out: &mut Vec<(usize, String)>) {
        for node in nodes {
            out.push((depth, node_id(node).to_string()));
            if let SidebarNode::Folder(f) = node {
                walk(&f.children, depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(nodes, 0, &mut out);
    out
}

/// Whether a tab closed in `space` leaves a record: only one of a space the
/// sidebar has (not the phone's private one), and never one whose profile
/// keeps nothing.
pub fn archives(snapshot: &SidebarSnapshot, space: &str) -> bool {
    let Some(home) = snapshot.spaces.iter().find(|s| s.id == space) else {
        return false;
    };
    !(snapshot.profiles.iter()).any(|p| p.id == home.profile_id && p.ephemeral)
}

/// Whether `snapshot` shows `change` made.
fn shows(snapshot: &SidebarSnapshot, change: &Change) -> bool {
    match change {
        Change::Pin { item, .. } | Change::Favorite { item, .. } => find_tab(snapshot, item),
        Change::NewSpace { item, .. } => snapshot.spaces.iter().any(|s| &s.id == item),
        // Not while the item is missing: the sidebar here may be older than
        // the one that adds it, and settling the rename would settle that
        // addition too. A rename of something gone meanwhile expires.
        Change::Rename { item, title } => title_of(snapshot, item) == Some(title.as_str()),
        Change::Remove { item } => !find_tab(snapshot, item),
        // No desktop makes these; nothing of them is ever left to show.
        Change::Restore { .. }
        | Change::Forget { .. }
        | Change::Close { .. }
        | Change::SpaceIcon { .. }
        | Change::SpaceColor { .. }
        | Change::MoveSpace { .. }
        | Change::RemoveSpace { .. }
        | Change::MoveFavorite { .. }
        | Change::NewFolder { .. }
        | Change::MovePinned { .. }
        | Change::Bookmark { .. }
        | Change::RemoveBookmark { .. }
        | Change::RemoveFolder { .. } => true,
    }
}

fn new_tab(id: &str, url: &str, title: &str) -> TabItem {
    TabItem {
        home_url: Some(url.into()),
        created_at: Some(now_ms() / 1000),
        ..TabItem::new(id, url, title)
    }
}

/// Whether a pinned tab or favorite `id` is in `snapshot`.
fn find_tab(snapshot: &SidebarSnapshot, id: &str) -> bool {
    fn in_tree(nodes: &[SidebarNode], id: &str) -> bool {
        nodes.iter().any(|n| match n {
            SidebarNode::Tab(t) => t.id == id,
            SidebarNode::Folder(f) => in_tree(&f.children, id),
        })
    }
    snapshot.spaces.iter().any(|s| in_tree(&s.pinned, id))
        || snapshot.favorites.iter().any(|f| f.tab.id == id)
}

/// The name of space, folder, pinned tab or favorite `id`, if it is there.
fn title_of<'a>(snapshot: &'a SidebarSnapshot, id: &str) -> Option<&'a str> {
    fn in_tree<'a>(nodes: &'a [SidebarNode], id: &str) -> Option<&'a str> {
        nodes.iter().find_map(|n| match n {
            SidebarNode::Tab(t) if t.id == id => Some(t.title.as_str()),
            SidebarNode::Folder(f) if f.id == id => Some(f.title.as_str()),
            SidebarNode::Folder(f) => in_tree(&f.children, id),
            SidebarNode::Tab(_) => None,
        })
    }
    let space = snapshot.spaces.iter().find_map(|s| {
        if s.id == id {
            Some(s.title.as_str())
        } else {
            in_tree(&s.pinned, id)
        }
    });
    space.or_else(|| {
        (snapshot.favorites.iter().map(|f| &f.tab))
            .find(|t| t.id == id)
            .map(|t| t.title.as_str())
    })
}

/// Give space, folder, pinned tab or favorite `id` the name `title`. True
/// when that changed something.
fn rename(snapshot: &mut SidebarSnapshot, id: &str, title: &str) -> bool {
    fn set(name: &mut String, title: &str) -> bool {
        let changed = name != title;
        *name = title.to_string();
        changed
    }
    fn in_tree(nodes: &mut [SidebarNode], id: &str, title: &str) -> Option<bool> {
        nodes.iter_mut().find_map(|n| match n {
            SidebarNode::Tab(t) if t.id == id => {
                t.custom_title = true;
                Some(set(&mut t.title, title))
            }
            SidebarNode::Folder(f) if f.id == id => Some(set(&mut f.title, title)),
            SidebarNode::Folder(f) => in_tree(&mut f.children, id, title),
            SidebarNode::Tab(_) => None,
        })
    }
    for space in &mut snapshot.spaces {
        if space.id == id {
            return set(&mut space.title, title);
        }
        if let Some(changed) = in_tree(&mut space.pinned, id, title) {
            return changed;
        }
    }
    let favorite = snapshot
        .favorites
        .iter_mut()
        .map(|f| &mut f.tab)
        .find(|t| t.id == id);
    favorite.is_some_and(|t| {
        t.custom_title = true;
        set(&mut t.title, title)
    })
}

/// Take pinned tab `id` out of the tree; folders stay.
fn remove_pinned(nodes: &mut Vec<SidebarNode>, id: &str) -> Vec<TabItem> {
    let mut removed = Vec::new();
    let (out, stay) = std::mem::take(nodes)
        .into_iter()
        .partition(|n| matches!(n, SidebarNode::Tab(t) if t.id == id));
    *nodes = stay;
    for node in Vec::into_iter(out) {
        if let SidebarNode::Tab(t) = node {
            removed.push(t);
        }
    }
    for node in nodes {
        if let SidebarNode::Folder(f) = node {
            removed.extend(remove_pinned(&mut f.children, id));
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    const SNAPSHOT: &str = r#"{
        "format": "magnetite-sidebar", "version": 1,
        "profiles": [{"id": "p", "name": "Me"}],
        "favorites": [{"profile_id": "p", "items": [{"id": "f1", "url": "https://a.example/", "title": "A"}]}],
        "spaces": [{"id": "s", "title": "Work", "profile_id": "p", "pinned": [
            {"kind": "folder", "id": "d", "title": "Docs", "children": [
                {"kind": "tab", "id": "t1", "url": "https://c.example/", "title": "C"}]}]}]
    }"#;

    fn snapshot() -> SidebarSnapshot {
        serde_json::from_str(SNAPSHOT).unwrap()
    }

    fn dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("magnetite-edits-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn pin(id: &str) -> Change {
        Change::Pin {
            space: "s".into(),
            item: id.into(),
            url: "https://new.example/".into(),
            title: "New".into(),
        }
    }

    #[test]
    fn the_format_is_the_one_the_desktop_reads() {
        let edit = Edit {
            id: "e".into(),
            made_at: 5,
            change: Change::Rename {
                item: "t1".into(),
                title: "Mine".into(),
            },
        };
        assert_eq!(
            serde_json::to_string(&edit).unwrap(),
            r#"{"id":"e","made_at":5,"op":"rename","item":"t1","title":"Mine"}"#
        );
    }

    #[test]
    fn an_edit_is_made_once_however_often_it_is_applied() {
        let mut s = snapshot();
        assert_eq!(apply(&mut s, &pin("n")), Some("n".into()));
        assert_eq!(apply(&mut s, &pin("n")), None);
        assert_eq!(s.spaces[0].pinned.len(), 2);
        let SidebarNode::Tab(tab) = &s.spaces[0].pinned[1] else {
            panic!()
        };
        assert_eq!(tab.home_url.as_deref(), Some("https://new.example/"));
    }

    #[test]
    fn renames_and_removals_reach_into_folders_and_favorites() {
        let mut s = snapshot();
        let rename = |item: &str| Change::Rename {
            item: item.into(),
            title: "Mine".into(),
        };
        assert!(apply(&mut s, &rename("t1")).is_some());
        assert!(apply(&mut s, &rename("f1")).is_some());
        assert!(apply(&mut s, &rename("d")).is_some());
        assert!(apply(&mut s, &rename("s")).is_some());
        assert!(apply(&mut s, &rename("gone")).is_none());
        assert_eq!(s.spaces[0].title, "Mine");
        assert!(s.favorites[0].tab.custom_title);

        apply(&mut s, &Change::Remove { item: "t1".into() });
        apply(&mut s, &Change::Remove { item: "f1".into() });
        assert!(!find_tab(&s, "t1") && !find_tab(&s, "f1"));
        // The folder stays.
        assert!(matches!(&s.spaces[0].pinned[0], SidebarNode::Folder(f) if f.children.is_empty()));
    }

    #[test]
    fn an_edit_waits_listed_then_shown_until_the_sidebar_has_it() {
        let dir = dir("waits");
        propose(&dir, pin("n")).unwrap();
        let edit = pending(&dir).unwrap().remove(0);

        let mut shown = snapshot();
        assert_eq!(overlay(&dir, &mut shown), HashSet::from(["n".to_string()]));

        // A desktop applied it: no longer listed, still shown.
        applied(&dir, std::slice::from_ref(&edit.id)).unwrap();
        assert!(pending(&dir).unwrap().is_empty());
        let mut shown = snapshot();
        assert!(overlay(&dir, &mut shown).contains("n"));

        // An older sidebar keeps it; the one with the change drops it.
        settle(&dir, &snapshot());
        let mut synced = snapshot();
        apply(&mut synced, &edit.change);
        let mut shown = synced.clone();
        assert!(
            overlay(&dir, &mut shown).is_empty(),
            "the sidebar has it: nothing waits"
        );
        assert!(settle(&dir, &synced));
        assert!(load(&dir).unwrap().applied.is_empty());
    }

    /// Make `changes`, have a desktop apply them all, and return the
    /// sidebar it syncs after.
    fn made_by_a_desktop(dir: &Path, changes: &[Change]) -> SidebarSnapshot {
        let mut synced = snapshot();
        for change in changes {
            propose(dir, change.clone()).unwrap();
            apply(&mut synced, change);
        }
        let ids: Vec<String> = pending(dir).unwrap().into_iter().map(|e| e.id).collect();
        applied(dir, &ids).unwrap();
        synced
    }

    #[test]
    fn the_last_edit_of_an_item_settles_the_earlier_ones() {
        let rename = |title: &str| Change::Rename {
            item: "t1".into(),
            title: title.into(),
        };
        let dir = dir("renamed-twice");
        let synced = made_by_a_desktop(&dir, &[rename("A"), rename("B")]);
        settle(&dir, &synced);
        let mut shown = synced.clone();
        overlay(&dir, &mut shown);
        assert_eq!(shown, synced, "not back to the first name");

        let dir = self::dir("pinned-then-removed");
        let synced = made_by_a_desktop(&dir, &[pin("n"), Change::Remove { item: "n".into() }]);
        settle(&dir, &synced);
        let mut shown = synced.clone();
        overlay(&dir, &mut shown);
        assert!(!find_tab(&shown, "n"), "the removed tab does not come back");
    }

    #[test]
    fn a_rename_of_what_the_sidebar_here_lacks_yet_settles_nothing() {
        let dir = dir("pinned-then-renamed");
        let rename = Change::Rename {
            item: "n".into(),
            title: "Named".into(),
        };
        // A desktop made both; the sidebar here is still the one before.
        made_by_a_desktop(&dir, &[pin("n"), rename]);
        assert!(!settle(&dir, &snapshot()));
        let mut shown = snapshot();
        overlay(&dir, &mut shown);
        assert_eq!(title_of(&shown, "n"), Some("Named"));
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_written_over() {
        let dir = dir("unreadable");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(path(&dir), "{ not json").unwrap();
        assert!(propose(&dir, pin("n")).is_err());
        assert!(pending(&dir).is_err());
        assert_eq!(std::fs::read_to_string(path(&dir)).unwrap(), "{ not json");
    }

    /// `snapshot` with a second space `t` behind `s`: a pinned tab away from
    /// its page, a Today tab, one of Magnetite's own pages and a bookmark.
    fn two_spaces() -> SidebarSnapshot {
        let mut s = snapshot();
        s.spaces.push(Space {
            id: "t".into(),
            title: "Play".into(),
            profile_id: "p".into(),
            pinned: vec![SidebarNode::Tab(TabItem {
                home_url: Some("https://pin.example/".into()),
                ..TabItem::new("p1", "https://pin.example/deep", "Pin")
            })],
            today: vec![
                TabItem::new("n1", "https://now.example/", "Now"),
                TabItem::new("own", "magnetite://ui/settings", "Settings"),
            ],
            bookmarks: vec![SidebarNode::Tab(TabItem::new(
                "b1",
                "https://b.example/",
                "B",
            ))],
            ..Space::default()
        });
        s
    }

    #[test]
    fn a_space_gets_an_icon_and_a_colour_once() {
        let mut s = snapshot();
        let icon = Change::SpaceIcon {
            item: "s".into(),
            icon: Some("rocket".into()),
        };
        let red = Color {
            red: 1.0,
            green: 0.0,
            blue: 0.0,
        };
        let colour = Change::SpaceColor {
            item: "s".into(),
            accent: Some(red),
        };
        assert_eq!(apply(&mut s, &icon).as_deref(), Some("s"));
        assert_eq!(apply(&mut s, &colour).as_deref(), Some("s"));
        assert_eq!(
            (s.spaces[0].icon.as_deref(), s.spaces[0].accent),
            (Some("rocket"), Some(red))
        );
        // Made already: nothing waits to be shown.
        assert!(apply(&mut s, &icon).is_none() && apply(&mut s, &colour).is_none());
        // A picture of its own, which the phone does not show, gives way to
        // the glyph under it chosen again.
        s.spaces[0].icon_image = Some("data:image/png;base64,AA==".into());
        assert!(apply(&mut s, &icon).is_some() && s.spaces[0].icon_image.is_none());
        // None of its own again, and nothing for a space that is not there.
        let none = Change::SpaceColor {
            item: "s".into(),
            accent: None,
        };
        assert!(apply(&mut s, &none).is_some() && s.spaces[0].accent.is_none());
        let gone = Change::SpaceIcon {
            item: "gone".into(),
            icon: None,
        };
        assert!(apply(&mut s, &gone).is_none());
        // As it is kept on the phone.
        let kept = serde_json::to_value(&none).unwrap();
        assert_eq!(kept, serde_json::json!({"op": "space_color", "item": "s"}));
    }

    #[test]
    fn a_space_moves_before_another_or_to_the_end() {
        let mut s = two_spaces();
        let ids = |s: &SidebarSnapshot| -> Vec<String> {
            s.spaces.iter().map(|x| x.id.clone()).collect()
        };
        let to = |item: &str, before: Option<&str>| Change::MoveSpace {
            item: item.into(),
            before: before.map(Into::into),
        };
        assert_eq!(apply(&mut s, &to("t", Some("s"))).as_deref(), Some("t"));
        assert_eq!(ids(&s), ["t", "s"]);
        assert!(
            apply(&mut s, &to("t", Some("s"))).is_none(),
            "it stands there"
        );
        // Last without a space to stand before, or with one that is gone.
        assert!(apply(&mut s, &to("t", None)).is_some());
        assert_eq!(ids(&s), ["s", "t"]);
        assert!(apply(&mut s, &to("s", Some("gone"))).is_some());
        assert_eq!(ids(&s), ["t", "s"]);
        // Dropped where it stands.
        assert!(apply(&mut s, &to("t", Some("t"))).is_none());
        assert_eq!(ids(&s), ["t", "s"]);
    }

    #[test]
    fn a_removed_space_leaves_its_tabs_in_the_archive_and_the_last_one_stays() {
        let mut s = two_spaces();
        let mut archive = Vec::new();
        let remove = |item: &str| Change::RemoveSpace { item: item.into() };
        assert!(apply_both(&mut s, &mut archive, &remove("t"), 7).is_none());
        assert_eq!(s.spaces.len(), 1);
        // The pinned tab where it was left, the Today tab; not Magnetite's own
        // page, and no bookmark.
        let left: Vec<(&str, &str, Option<&str>)> = (archive.iter())
            .map(|a| {
                (
                    a.tab.id.as_str(),
                    a.tab.url.as_str(),
                    a.tab.home_url.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            left,
            [
                ("p1", "https://pin.example/deep", None),
                ("n1", "https://now.example/", None)
            ]
        );
        assert!(
            archive
                .iter()
                .all(|a| a.space_id == "t" && a.archived_at == 7)
        );
        // Made twice without harm, and never the last space.
        assert!(apply_both(&mut s, &mut archive, &remove("t"), 8).is_none());
        assert!(apply_both(&mut s, &mut archive, &remove("s"), 8).is_none());
        assert_eq!((s.spaces.len(), archive.len()), (1, 2));
    }

    #[test]
    fn a_space_whose_profile_keeps_nothing_leaves_no_record() {
        let mut s = two_spaces();
        s.profiles.push(magnetite_core::Profile {
            id: "q".into(),
            name: "Gone".into(),
            is_default: false,
            ephemeral: true,
            isolated: false,
            color: None,
            other: Other::new(),
        });
        s.spaces[1].profile_id = "q".into();
        let mut archive = Vec::new();
        apply_both(
            &mut s,
            &mut archive,
            &Change::RemoveSpace { item: "t".into() },
            7,
        );
        assert_eq!((s.spaces.len(), archive.len()), (1, 0));
    }

    #[test]
    fn a_tab_of_a_profile_of_its_own_is_recorded_as_that_profile_keeps() {
        let mut s = two_spaces();
        s.profiles.push(magnetite_core::Profile {
            id: "q".into(),
            name: "Gone".into(),
            is_default: false,
            ephemeral: true,
            isolated: false,
            color: None,
            other: Other::new(),
        });
        // A space of the profile that keeps nothing: its Today tab of a
        // lasting profile is recorded; its pinned tab of a profile that is
        // gone is not, as the desktop takes that one for private.
        s.spaces[1].profile_id = "q".into();
        s.spaces[1].today[0].profile_id = Some("p".into());
        if let SidebarNode::Tab(t) = &mut s.spaces[1].pinned[0] {
            t.profile_id = Some("gone".into());
        }
        let mut archive = Vec::new();
        let remove = Change::RemoveSpace { item: "t".into() };
        apply_both(&mut s, &mut archive, &remove, 7);
        let recorded: Vec<&str> = archive.iter().map(|a| a.tab.id.as_str()).collect();
        assert_eq!(recorded, ["n1"]);
    }

    fn edit(id: &str, change: Change) -> Edit {
        Edit {
            id: id.into(),
            made_at: 1,
            change,
        }
    }

    #[test]
    fn a_desktop_is_asked_only_for_what_it_makes_and_can_find() {
        let pending = [
            edit("pin", pin("p")),
            edit(
                "close",
                Change::Close {
                    space: "s".into(),
                    item: "c".into(),
                    url: "https://c.example/".into(),
                    title: "C".into(),
                },
            ),
            edit(
                "space",
                Change::NewSpace {
                    item: "s9".into(),
                    title: "Trip".into(),
                    icon: None,
                },
            ),
            edit(
                "icon",
                Change::SpaceIcon {
                    item: "s9".into(),
                    icon: Some("plane".into()),
                },
            ),
            edit("back", Change::Restore { item: "old".into() }),
            edit(
                "rename",
                Change::Rename {
                    item: "old".into(),
                    title: "Old".into(),
                },
            ),
            edit("remove", Change::Remove { item: "f1".into() }),
            edit(
                "folder",
                Change::NewFolder {
                    space: "s".into(),
                    item: "n".into(),
                    title: "New".into(),
                    parent: None,
                },
            ),
            edit(
                "name",
                Change::Rename {
                    item: "n".into(),
                    title: "Docs 2".into(),
                },
            ),
            edit("pin2", pin("p2")),
            edit("move", moved("p2", Some("n"), None)),
        ];
        let listed: Vec<&str> = (for_desktop(&pending).iter())
            .map(|e| e.id.as_str())
            .collect();
        // Not what no desktop makes; not the space the phone gives an icon,
        // nor the rename of the tab the phone brings back or of the folder it
        // makes, nor the pin it moves into that folder. A pin into the space
        // a tab was closed in is listed.
        assert_eq!(listed, ["pin", "remove"]);
    }

    /// The pinned tree of the first space as its outline: `d[t1 x]`.
    fn tree(s: &SidebarSnapshot) -> String {
        fn of(nodes: &[SidebarNode]) -> String {
            let parts: Vec<String> = (nodes.iter())
                .map(|n| match n {
                    SidebarNode::Tab(t) => t.id.clone(),
                    SidebarNode::Folder(f) => format!("{}[{}]", f.id, of(&f.children)),
                })
                .collect();
            parts.join(" ")
        }
        of(&s.spaces[0].pinned)
    }

    #[test]
    fn a_removed_folder_leaves_what_it_held_where_it_was() {
        let mut s = snapshot();
        let x = Change::NewFolder {
            space: "s".into(),
            item: "x".into(),
            title: "X".into(),
            parent: None,
        };
        apply(&mut s, &x);
        assert_eq!(tree(&s), "d[t1] x[]");
        let remove = |item: &str| Change::RemoveFolder { item: item.into() };
        apply(&mut s, &remove("d"));
        assert_eq!(tree(&s), "t1 x[]");
        // A tab is no folder: nothing goes.
        apply(&mut s, &remove("t1"));
        assert_eq!(tree(&s), "t1 x[]");
        // A smart folder stays: what it lists is its service's.
        let SidebarNode::Folder(x) = &mut s.spaces[0].pinned[1] else {
            panic!("a folder")
        };
        x.smart = serde_json::from_value(serde_json::json!({
            "source": {"service": "youtrack", "url": "https://example.org", "query": "for: me"},
            "limit": 20, "refresh_minutes": 15, "items": [], "filled": false, "sort": "newest"
        }))
        .unwrap();
        apply(&mut s, &remove("x"));
        assert_eq!(tree(&s), "t1 x[]");
    }

    fn moved(item: &str, folder: Option<&str>, before: Option<&str>) -> Change {
        Change::MovePinned {
            item: item.into(),
            folder: folder.map(Into::into),
            before: before.map(Into::into),
        }
    }

    #[test]
    fn a_favorite_is_sorted_among_all_of_them() {
        let mut s = snapshot();
        for id in ["f2", "f3"] {
            s.favorites.push(Favorite {
                profile_id: "q".into(),
                tab: TabItem::new(id, "https://b.example/", "B"),
            });
        }
        let ids = |s: &SidebarSnapshot| s.favorite_ids_in_order();
        let to = |item: &str, before: Option<&str>| Change::MoveFavorite {
            item: item.into(),
            before: before.map(Into::into),
        };
        assert_eq!(apply(&mut s, &to("f3", Some("f1"))).as_deref(), Some("f3"));
        assert_eq!(ids(&s), ["f3", "f1", "f2"]);
        assert_eq!(
            s.favorite_profile("f3").map(String::as_str),
            Some("q"),
            "its profile stays"
        );
        assert!(
            apply(&mut s, &to("f3", Some("f1"))).is_none(),
            "it stands there"
        );
        assert!(apply(&mut s, &to("f3", None)).is_some());
        assert_eq!(ids(&s), ["f1", "f2", "f3"]);
        assert!(apply(&mut s, &to("gone", None)).is_none());
        // Dropped where it stands.
        assert!(apply(&mut s, &to("f1", Some("f1"))).is_none());
        assert_eq!(ids(&s), ["f1", "f2", "f3"]);
    }

    #[test]
    fn a_new_folder_stands_last_and_takes_what_is_moved_into_it() {
        let mut s = snapshot();
        let folder = |item: &str, parent: Option<&str>| Change::NewFolder {
            space: "s".into(),
            item: item.into(),
            title: "New".into(),
            parent: parent.map(Into::into),
        };
        assert_eq!(apply(&mut s, &folder("n", None)).as_deref(), Some("n"));
        assert!(apply(&mut s, &folder("n", None)).is_none(), "made once");
        assert_eq!(
            apply(&mut s, &folder("in", Some("d"))).as_deref(),
            Some("in")
        );
        // A parent that is not there: at the top.
        assert!(apply(&mut s, &folder("top", Some("gone"))).is_some());
        assert_eq!(tree(&s), "d[t1 in[]] n[] top[]");

        // A tab into a folder, a folder before another, a folder into a folder.
        assert_eq!(
            apply(&mut s, &moved("t1", Some("n"), None)).as_deref(),
            Some("t1")
        );
        assert!(
            apply(&mut s, &moved("t1", Some("n"), None)).is_none(),
            "it stands there"
        );
        assert!(apply(&mut s, &moved("top", None, Some("d"))).is_some());
        assert!(apply(&mut s, &moved("n", Some("d"), Some("in"))).is_some());
        assert_eq!(tree(&s), "top[] d[n[t1] in[]]");
        // Out to the top again, last.
        assert!(apply(&mut s, &moved("t1", None, None)).is_some());
        assert_eq!(tree(&s), "top[] d[n[] in[]] t1");
        // Dropped where it stands.
        assert!(apply(&mut s, &moved("top", None, Some("top"))).is_none());
        assert_eq!(tree(&s), "top[] d[n[] in[]] t1");
        // Without a name, as the desktop names one.
        let unnamed = Change::NewFolder {
            space: "s".into(),
            item: "u".into(),
            title: " ".into(),
            parent: None,
        };
        apply(&mut s, &unnamed);
        assert_eq!(title_of(&s, "u"), Some("Untitled"));
    }

    #[test]
    fn a_folder_does_not_go_into_itself_and_a_smart_folder_keeps_what_it_lists() {
        let mut s = snapshot();
        let folder = |item: &str, parent: Option<&str>| Change::NewFolder {
            space: "s".into(),
            item: item.into(),
            title: "New".into(),
            parent: parent.map(Into::into),
        };
        apply(&mut s, &folder("in", Some("d")));
        let before = tree(&s);
        assert!(apply(&mut s, &moved("d", Some("d"), None)).is_none());
        assert!(apply(&mut s, &moved("d", Some("in"), None)).is_none());
        assert!(apply(&mut s, &moved("t1", Some("gone"), None)).is_none());
        assert!(apply(&mut s, &moved("gone", None, None)).is_none());
        assert_eq!(tree(&s), before);

        // A smart folder: nothing into it, nothing out of it, no folder made in it.
        let SidebarNode::Folder(d) = &mut s.spaces[0].pinned[0] else {
            panic!("a folder")
        };
        d.smart = serde_json::from_value(serde_json::json!({
            "source": {"service": "youtrack", "url": "https://example.org", "query": "for: me"},
            "limit": 20, "refresh_minutes": 15, "items": [], "filled": false, "sort": "newest"
        }))
        .unwrap();
        apply(&mut s, &folder("n", None));
        let before = tree(&s);
        assert!(apply(&mut s, &moved("t1", None, None)).is_none());
        assert!(apply(&mut s, &moved("n", Some("d"), None)).is_none());
        assert!(apply(&mut s, &moved("n", Some("in"), None)).is_none());
        assert_eq!(tree(&s), before);
        // A folder asked for inside it is made at the top.
        assert!(apply(&mut s, &folder("x", Some("d"))).is_some());
        assert_eq!(tree(&s), format!("{before} x[]"));
    }

    #[test]
    fn a_bookmark_is_saved_once_first_of_its_space_and_removed_for_good() {
        let mut s = snapshot();
        let save = |item: &str, url: &str| Change::Bookmark {
            space: "s".into(),
            item: item.into(),
            url: url.into(),
            title: "Read".into(),
        };
        let urls = |s: &SidebarSnapshot| -> Vec<String> {
            let saved = s.spaces[0].bookmarks.iter().flat_map(SidebarNode::tabs);
            saved.map(|b| b.url.clone()).collect()
        };
        assert_eq!(
            apply(&mut s, &save("b1", "https://one.example/")).as_deref(),
            Some("b1")
        );
        assert_eq!(
            apply(&mut s, &save("b2", "https://two.example/")).as_deref(),
            Some("b2")
        );
        assert_eq!(urls(&s), ["https://two.example/", "https://one.example/"]);
        // Made once, and no second bookmark of an address.
        assert!(apply(&mut s, &save("b2", "https://two.example/")).is_none());
        assert!(apply(&mut s, &save("b3", "https://one.example/")).is_none());
        assert!(apply(&mut s, &save("b4", "https://x.example/")).is_some());
        // Made again after a desktop moved it to another space: still once.
        let mut moved = two_spaces();
        apply(&mut moved, &save("b6", "https://z.example/"));
        let b6 = moved.spaces[0].bookmarks.remove(0);
        moved.spaces[1].bookmarks.push(b6);
        assert!(apply(&mut moved, &save("b6", "https://z.example/")).is_none());
        assert_eq!(moved.all_bookmarks().filter(|b| b.id == "b6").count(), 1);
        let none = Change::Bookmark {
            space: "gone".into(),
            item: "b5".into(),
            url: "https://y.example/".into(),
            title: String::new(),
        };
        assert!(apply(&mut s, &none).is_none());

        let mut archive = Vec::new();
        let remove = |item: &str| Change::RemoveBookmark { item: item.into() };
        apply_both(&mut s, &mut archive, &remove("b2"), 7);
        // Not a pinned tab of that name: only a bookmark goes.
        apply_both(&mut s, &mut archive, &remove("t1"), 7);
        assert_eq!(urls(&s), ["https://x.example/", "https://one.example/"]);
        assert!(archive.is_empty(), "a bookmark leaves no record");
        assert!(find_tab(&s, "t1"));
    }
}
