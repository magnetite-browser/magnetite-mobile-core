//! What Magnetite's phone apps share with the desktop browser: joining a
//! sync chain, reading the sidebar and the archive it holds, and changing
//! them.
//!
//! A phone's changes (`edits` module) are few and each about one item. It
//! writes them itself (`chain::write_changes`): into the sidebar and archive
//! the chain holds at that moment, as their next versions. Desktops merge
//! what arrives with their own changes (magnetite, `docs/spec/sync.md`), and
//! the model keeps the fields this version does not know, so the phone
//! writes back what a newer desktop put there. While a write does not go
//! through, a desktop is asked to make those it knows, as before phones
//! wrote: they are listed in this phone's entry of the `devices` collection
//! (`devices` module), with the tabs open on it, which another device can
//! take over. The phone's history (`History`) stays on the phone, and so do
//! its filter lists for content blocking (`blocking` module).
//!
//! The apps call the functions below through UniFFI; every one of them
//! blocks, so call them off the main thread. The sync code's secret is
//! handed back to the app, which keeps it in the system's key store: this
//! crate keeps the sidebar and archive it last read, and the changes not
//! written yet.

mod blocking;
mod chain;
mod devices;
/// Public for Rust callers that play a desktop (the demo server); the apps
/// use the functions below.
pub mod edits;
mod files;
mod history;
mod view;

use std::path::Path;

pub use blocking::{FilterList, ListsUpdate};
pub use devices::{Device, DeviceTab};
pub use history::{History, Visit};
pub use view::{Accent, Archived, ListedFavorite, Page, Row, RowItem, Sidebar, Space};

uniffi::setup_scaffolding!();

/// Why a call failed. The apps get the kind and the message below; the text
/// is in our words, never the server's: a server cannot use the app to ask
/// for the sync code.
#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum SyncError {
    /// The words are not a sync code.
    #[error("these are not the 24 words of a sync code")]
    NotACode,
    /// The address cannot be a sync server's.
    #[error("{reason}")]
    Address { reason: String },
    /// The server has no chain for this code.
    #[error("no sync chain with this code on this server")]
    NoChain,
    /// The chain is there but holds no sidebar yet.
    #[error("this sync chain holds no data yet; sync the device that started it first")]
    Empty,
    /// The server cannot be reached or refused.
    #[error("{reason}")]
    Server { reason: String },
    /// The chain's data cannot be read by this version.
    #[error("{reason}")]
    Unreadable { reason: String },
    /// The sidebar could not be kept on this device.
    #[error("{reason}")]
    Storage { reason: String },
}

/// Magnetite's own sync server, preselected in the apps.
#[uniffi::export]
pub fn default_server() -> String {
    "https://sync.magnetitebrowser.org".to_string()
}

/// Check that `server` has a chain for the 24 `words`. Returns the secret to
/// keep in the system's key store and to pass to `refresh`.
#[uniffi::export]
pub fn join(server: String, words: String) -> Result<String, SyncError> {
    chain::join(&server, &words)
}

/// Ask `server` for the chain's sidebar. Returns it when it is newer than the
/// one kept in `dir`, and keeps it there; `None` when nothing changed.
#[uniffi::export]
pub fn refresh(server: String, secret: String, dir: String) -> Result<Option<Sidebar>, SyncError> {
    chain::refresh(&server, &secret, Path::new(&dir))
}

/// The sidebar last read, for a start without a connection, with this
/// phone's changes on top.
#[uniffi::export]
pub fn cached(dir: String) -> Option<Sidebar> {
    chain::cached(Path::new(&dir))
}

/// Forget the sidebar kept in `dir` and the changes not made yet (the
/// device leaves the chain).
#[uniffi::export]
pub fn forget(dir: String) {
    chain::forget(Path::new(&dir));
}

/// Write the changes kept in `dir` into the chain's sidebar and archive, and
/// tell the chain which `tabs` are open on this `device` (and the changes
/// not written that a desktop makes, for it to make); learn which tabs
/// another device took over since: their ids are returned, and the app
/// closes those tabs. Writes only what changed.
#[uniffi::export]
pub fn exchange(
    server: String,
    secret: String,
    device: Device,
    tabs: Vec<DeviceTab>,
    dir: String,
) -> Result<Vec<String>, SyncError> {
    devices::exchange(&server, &secret, &device, tabs, Path::new(&dir))
}

// Changes to the sidebar and the archive. `exchange` writes them into the
// chain (`edits`); until then the sidebar kept in `dir` shows them, marked
// `pending`. Each returns that sidebar; `None` when none is kept (the device
// is in no chain). Run `exchange` after, so the chain hears of the change.

/// Pin `url` in `space`, last in its pinned tree.
#[uniffi::export]
pub fn pin(
    dir: String,
    space: String,
    url: String,
    title: String,
) -> Result<Option<Sidebar>, SyncError> {
    let (id, url) = (edits::new_id(), web_address(&url)?);
    change(
        &dir,
        edits::Change::Pin {
            space,
            item: id,
            url,
            title,
        },
    )
}

/// Make `url` a favorite of `space`'s profile, after the others.
#[uniffi::export]
pub fn add_favorite(
    dir: String,
    space: String,
    url: String,
    title: String,
) -> Result<Option<Sidebar>, SyncError> {
    let (id, url) = (edits::new_id(), web_address(&url)?);
    change(
        &dir,
        edits::Change::Favorite {
            space,
            item: id,
            url,
            title,
        },
    )
}

/// A new space named `title`, after the others; `icon`: one of the
/// desktop's glyph names, or none for its default.
#[uniffi::export]
pub fn new_space(
    dir: String,
    title: String,
    icon: Option<String>,
) -> Result<Option<Sidebar>, SyncError> {
    let id = edits::new_id();
    change(
        &dir,
        edits::Change::NewSpace {
            item: id,
            title,
            icon,
        },
    )
}

/// Name the space, folder, pinned tab or favorite `item` `title`.
#[uniffi::export]
pub fn rename(dir: String, item: String, title: String) -> Result<Option<Sidebar>, SyncError> {
    change(&dir, edits::Change::Rename { item, title })
}

/// Give space `space` the icon `icon`: an emoji, or the name of one of the
/// desktop's icons; none: no icon of its own.
#[uniffi::export]
pub fn set_space_icon(
    dir: String,
    space: String,
    icon: Option<String>,
) -> Result<Option<Sidebar>, SyncError> {
    let icon = icon.map(|i| i.trim().to_string()).filter(|i| !i.is_empty());
    change(&dir, edits::Change::SpaceIcon { item: space, icon })
}

/// Give space `space` the colour `accent`; none: no colour of its own.
#[uniffi::export]
pub fn set_space_color(
    dir: String,
    space: String,
    accent: Option<Accent>,
) -> Result<Option<Sidebar>, SyncError> {
    let accent = accent.map(|a| {
        let color = magnetite_core::Color {
            red: a.red,
            green: a.green,
            blue: a.blue,
        };
        color.sanitised()
    });
    change(
        &dir,
        edits::Change::SpaceColor {
            item: space,
            accent,
        },
    )
}

/// Put space `space` before space `before`; last without one.
#[uniffi::export]
pub fn move_space(
    dir: String,
    space: String,
    before: Option<String>,
) -> Result<Option<Sidebar>, SyncError> {
    change(
        &dir,
        edits::Change::MoveSpace {
            item: space,
            before,
        },
    )
}

/// Delete space `space`, as a desktop does: its pinned and Today tabs go to
/// the archive, its bookmarks go with it. The last space stays.
#[uniffi::export]
pub fn remove_space(dir: String, space: String) -> Result<Option<Sidebar>, SyncError> {
    // Not kept when it is refused here, for the last space or one not
    // shown: made later, after another device added a space, it would take
    // more than was asked.
    let spaces = chain::space_ids(Path::new(&dir));
    if spaces.len() < 2 || !spaces.contains(&space) {
        return Ok(chain::cached(Path::new(&dir)));
    }
    change(&dir, edits::Change::RemoveSpace { item: space })
}

/// Put favorite `item` before favorite `before`, among the favorites of all
/// profiles; last without one. The profile it runs in stays.
#[uniffi::export]
pub fn move_favorite(
    dir: String,
    item: String,
    before: Option<String>,
) -> Result<Option<Sidebar>, SyncError> {
    change(&dir, edits::Change::MoveFavorite { item, before })
}

/// A new folder named `title` ("Untitled" without one, as on a desktop),
/// last in the pinned tree of `space`, or last in its folder `parent`.
#[uniffi::export]
pub fn new_folder(
    dir: String,
    space: String,
    title: String,
    parent: Option<String>,
) -> Result<Option<Sidebar>, SyncError> {
    let id = edits::new_id();
    change(
        &dir,
        edits::Change::NewFolder {
            space,
            item: id,
            title: title.trim().to_string(),
            parent,
        },
    )
}

/// Put pinned tab or folder `item` into folder `folder` of its space (none:
/// the top of the pinned tree), before `before` there; last without one.
/// Nothing goes into a smart folder or out of one, and a folder not into
/// itself: then nothing changes.
#[uniffi::export]
pub fn move_pinned(
    dir: String,
    item: String,
    folder: Option<String>,
    before: Option<String>,
) -> Result<Option<Sidebar>, SyncError> {
    change(
        &dir,
        edits::Change::MovePinned {
            item,
            folder,
            before,
        },
    )
}

/// Save `url` as a bookmark of `space`, first of its bookmarks. An address
/// the space has a bookmark of already is not saved twice. Nothing is kept
/// for a space the chain does not have, such as the phone's private one.
#[uniffi::export]
pub fn add_bookmark(
    dir: String,
    space: String,
    url: String,
    title: String,
) -> Result<Option<Sidebar>, SyncError> {
    let url = web_address(&url)?;
    if !chain::space_ids(Path::new(&dir)).contains(&space) {
        return Ok(chain::cached(Path::new(&dir)));
    }
    let id = edits::new_id();
    change(
        &dir,
        edits::Change::Bookmark {
            space,
            item: id,
            url,
            title,
        },
    )
}

/// Remove bookmark `item`, for good: a bookmark leaves no record in the
/// archive.
#[uniffi::export]
pub fn remove_bookmark(dir: String, item: String) -> Result<Option<Sidebar>, SyncError> {
    change(&dir, edits::Change::RemoveBookmark { item })
}

/// Remove folder `folder` of a pinned tree. What is in it stays where the
/// folder was, as on a desktop. A smart folder stays: only a desktop lets
/// one go.
#[uniffi::export]
pub fn remove_folder(dir: String, folder: String) -> Result<Option<Sidebar>, SyncError> {
    change(&dir, edits::Change::RemoveFolder { item: folder })
}

/// Unpin pinned tab `item`, or remove favorite `item`. It goes to the
/// archive.
#[uniffi::export]
pub fn remove(dir: String, item: String) -> Result<Option<Sidebar>, SyncError> {
    change(&dir, edits::Change::Remove { item })
}

/// Ask `server` for the chain's archive and keep it in `dir`. Returns it
/// with this phone's changes on top, newest first.
#[uniffi::export]
pub fn refresh_archive(
    server: String,
    secret: String,
    dir: String,
) -> Result<Vec<Archived>, SyncError> {
    chain::refresh_archive(&server, &secret, Path::new(&dir))
}

/// The archive last read, for a start without a connection, with this
/// phone's changes on top.
#[uniffi::export]
pub fn cached_archive(dir: String) -> Vec<Archived> {
    chain::cached_archive(Path::new(&dir))
}

/// Bring archived tab `item` back as a Today tab of the space it was closed
/// in (the first space if that one is gone). Returns the sidebar with it.
#[uniffi::export]
pub fn restore(dir: String, item: String) -> Result<Option<Sidebar>, SyncError> {
    change(&dir, edits::Change::Restore { item })
}

/// Remove archived tab `item` from the archive for good.
#[uniffi::export]
pub fn forget_archived(dir: String, item: String) -> Result<Vec<Archived>, SyncError> {
    let dir = Path::new(&dir);
    edits::propose(dir, edits::Change::Forget { item })?;
    Ok(chain::cached_archive(dir))
}

/// Tab `id`, closed on this phone, goes to the chain's archive, so another
/// device can bring it back: `space` is the space it was open in. Not for a
/// tab of the phone's private space, nor for one that shows a sidebar item,
/// which stays. A space the chain does not have, or one whose profile keeps
/// nothing, leaves no record. Returns the archive with it.
#[uniffi::export]
pub fn archive_closed(
    dir: String,
    space: String,
    id: String,
    url: String,
    title: String,
) -> Result<Vec<Archived>, SyncError> {
    let (dir, url) = (Path::new(&dir), web_address(&url)?);
    // Decided before the tab is kept, not only when it is written: a tab
    // that leaves no record is never stored on this phone.
    if chain::archives(dir, &space) {
        edits::propose(
            dir,
            edits::Change::Close {
                space,
                item: id,
                url,
                title,
            },
        )?;
    }
    Ok(chain::cached_archive(dir))
}

/// `url` without the parameters that only say where a visitor came from
/// (`utm_source`, `fbclid` and the like), as the desktop's "Copy link"
/// gives it: for a link that is copied or shared. One without any comes
/// back as it is.
#[uniffi::export]
pub fn clean_link(url: String) -> String {
    magnetite_core::links::clean_link(&url).0
}

/// `clean_link` for an address about to be opened, as the desktop opens
/// one: an address with a signature stays whole (a signed download, a
/// verification link, which break when a parameter goes), and so do the
/// tracking names a page may need to work.
#[uniffi::export]
pub fn clean_opened_link(url: String) -> String {
    magnetite_core::links::clean_opened_link(&url).0
}

fn change(dir: &str, change: edits::Change) -> Result<Option<Sidebar>, SyncError> {
    let dir = Path::new(dir);
    edits::propose(dir, change)?;
    Ok(chain::cached(dir))
}

/// Only web pages go into the sidebar from a phone.
fn web_address(url: &str) -> Result<String, SyncError> {
    let url = url.trim();
    if url.starts_with("https://") || url.starts_with("http://") {
        Ok(url.to_string())
    } else {
        Err(SyncError::Address {
            reason: format!("only web pages can be added: {url}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_lose_their_trackers_as_on_the_desktop() {
        let tracked = "https://shop.example/item?id=7&utm_source=mail&fbclid=abc#top";
        assert_eq!(
            clean_link(tracked.into()),
            "https://shop.example/item?id=7#top"
        );
        assert_eq!(
            clean_opened_link(tracked.into()),
            "https://shop.example/item?id=7#top"
        );
        // Opened, a signed address stays whole; copied, it loses the tracker.
        let signed = "https://shop.example/verify?id=1&utm_source=mail&signature=f00";
        assert_eq!(clean_opened_link(signed.into()), signed);
        assert_eq!(
            clean_link(signed.into()),
            "https://shop.example/verify?id=1&signature=f00"
        );
        let plain = "https://example.org/";
        assert_eq!(clean_link(plain.into()), plain);
    }
}
