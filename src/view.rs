//! The sidebar as a phone shows it: per space its favorites, the pinned tree
//! as rows with a depth, and the Today tabs. What this phone changed and a
//! desktop has not made yet is in it, marked `pending` (`edits`).

use std::collections::HashSet;

use magnetite_core::{SidebarNode, SidebarSnapshot, TabItem};

/// A chain's sidebar at `version`.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct Sidebar {
    pub version: u64,
    pub spaces: Vec<Space>,
    /// The favorites of all profiles in the one order they have, each with
    /// its profile: to sort and to manage them. A space shows those of its
    /// own profile (`Space::favorites`).
    pub favorites: Vec<ListedFavorite>,
}

/// A favorite among those of all profiles.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ListedFavorite {
    pub page: Page,
    /// The name of the profile it runs in.
    pub profile: String,
    /// That profile's colour, if it has one.
    pub accent: Option<Accent>,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct Space {
    pub id: String,
    pub title: String,
    /// An emoji, or the name of an icon of the desktop's icon set.
    pub icon: Option<String>,
    pub accent: Option<Accent>,
    /// Pages of spaces with the same profile share cookies and logins.
    pub profile_id: String,
    /// The profile keeps nothing: logins are gone when the app quits.
    pub ephemeral: bool,
    /// The favorites of the space's profile.
    pub favorites: Vec<Page>,
    /// The pinned tree, depth first.
    pub pinned: Vec<Row>,
    pub today: Vec<Page>,
    /// Saved addresses, in folders, depth first. Not tabs: one opens as a
    /// new tab of the space and stays.
    pub bookmarks: Vec<Row>,
    /// Made or renamed on this phone; no desktop has made it yet.
    pub pending: bool,
}

/// sRGB, 0.0 to 1.0 per channel.
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct Accent {
    pub red: f32,
    pub green: f32,
    pub blue: f32,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Page {
    pub id: String,
    pub url: String,
    pub title: String,
    /// Added or renamed on this phone; no desktop has made it yet.
    pub pending: bool,
}

/// One row of the pinned tree; `depth` 0 is the top level.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Row {
    pub depth: u32,
    pub item: RowItem,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum RowItem {
    /// The rows below with a greater depth are in the folder. A smart folder
    /// fills itself on the desktop; its items are not in the chain.
    Folder {
        id: String,
        title: String,
        smart: bool,
        /// Renamed on this phone; no desktop has made it yet.
        pending: bool,
    },
    Page {
        page: Page,
    },
}

/// A closed tab in the chain's archive.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Archived {
    /// The tab's id: what `restore` and `forget_archived` take.
    pub id: String,
    pub url: String,
    pub title: String,
    /// The name of the space it was closed in, if the sidebar has it.
    pub space: Option<String>,
    /// Unix seconds.
    pub archived_at: i64,
}

/// `entries` as a phone shows them: newest first, web pages only.
pub fn archive(
    snapshot: &SidebarSnapshot,
    entries: Vec<magnetite_core::archive::ArchivedTab>,
) -> Vec<Archived> {
    let mut entries = magnetite_core::archive::newest(entries, usize::MAX);
    entries.reverse();
    let web = |url: &str| url.starts_with("https://") || url.starts_with("http://");
    (entries.into_iter())
        .filter(|e| web(&e.tab.url))
        .map(|e| Archived {
            space: (snapshot.spaces.iter())
                .find(|s| s.id == e.space_id)
                .map(|s| s.title.clone()),
            id: e.tab.id,
            url: e.tab.url,
            title: e.tab.title,
            archived_at: e.archived_at,
        })
        .collect()
}

fn accent(color: magnetite_core::Color) -> Accent {
    let c = color.sanitised();
    Accent {
        red: c.red,
        green: c.green,
        blue: c.blue,
    }
}

/// A page a phone can open: web addresses only. `home` picks where pinned
/// tabs and favorites open: at their home address, not where the desktop
/// last left them.
fn page(tab: &TabItem, home: bool, waiting: &HashSet<String>) -> Option<Page> {
    let url = match &tab.home_url {
        Some(h) if home => h,
        _ => &tab.url,
    };
    let web = url.starts_with("https://") || url.starts_with("http://");
    web.then(|| Page {
        id: tab.id.clone(),
        url: url.clone(),
        title: tab.title.clone(),
        pending: waiting.contains(&tab.id),
    })
}

fn rows(nodes: &[SidebarNode], depth: u32, waiting: &HashSet<String>, out: &mut Vec<Row>) {
    for node in nodes {
        match node {
            SidebarNode::Tab(tab) => {
                if let Some(page) = page(tab, true, waiting) {
                    out.push(Row {
                        depth,
                        item: RowItem::Page { page },
                    });
                }
            }
            SidebarNode::Folder(folder) => {
                out.push(Row {
                    depth,
                    item: RowItem::Folder {
                        id: folder.id.clone(),
                        title: folder.title.clone(),
                        smart: folder.smart.is_some(),
                        pending: waiting.contains(&folder.id),
                    },
                });
                rows(&folder.children, depth + 1, waiting, out);
            }
        }
    }
}

/// `snapshot` at `version` as a phone shows it; `waiting`: the ids of what
/// this phone's edits added or renamed.
pub fn sidebar(snapshot: &SidebarSnapshot, version: u64, waiting: &HashSet<String>) -> Sidebar {
    let spaces = snapshot
        .spaces
        .iter()
        .map(|space| {
            // The favorites of the space's profile that are for this space
            // (one may name the spaces it shows in), in the one order the
            // favorites of all profiles have.
            let favorites = (snapshot.favorites_of(&space.profile_id))
                .filter(|t| snapshot.favorite_shows(t, &space.id))
                .filter_map(|t| page(t, true, waiting))
                .collect();
            let (mut pinned, mut bookmarks) = (Vec::new(), Vec::new());
            rows(&space.pinned, 0, waiting, &mut pinned);
            rows(&space.bookmarks, 0, waiting, &mut bookmarks);
            Space {
                id: space.id.clone(),
                title: space.title.clone(),
                icon: space.icon.clone(),
                accent: space.accent.map(accent),
                profile_id: space.profile_id.clone(),
                ephemeral: snapshot
                    .profiles
                    .iter()
                    .any(|p| p.id == space.profile_id && p.ephemeral),
                favorites,
                pinned,
                today: space
                    .today
                    .iter()
                    .filter_map(|t| page(t, false, waiting))
                    .collect(),
                bookmarks,
                pending: waiting.contains(&space.id),
            }
        })
        .collect();
    let favorites = (snapshot.favorites_in_order().into_iter())
        .filter_map(|(profile, tab)| {
            let profile = snapshot.profiles.iter().find(|p| p.id == *profile);
            Some(ListedFavorite {
                page: page(tab, true, waiting)?,
                profile: profile.map(|p| p.name.clone()).unwrap_or_default(),
                accent: profile.and_then(|p| p.color).map(accent),
            })
        })
        .collect();
    Sidebar {
        version,
        spaces,
        favorites,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SNAPSHOT: &str = r#"{
        "format": "magnetite-sidebar", "version": 1,
        "profiles": [{"id": "p", "name": "Me"}, {"id": "q", "name": "Gone", "ephemeral": true}],
        "favorites": [
            {"profile_id": "p", "items": [{"id": "f1", "url": "https://a.example/deep", "title": "A", "home_url": "https://a.example/"}]},
            {"profile_id": "q", "items": [{"id": "f2", "url": "https://b.example/", "title": "B"}]}
        ],
        "spaces": [
            {"id": "s", "title": "Work", "profile_id": "p",
             "pinned": [
                {"kind": "folder", "id": "d1", "title": "Docs", "children": [
                    {"kind": "folder", "id": "d2", "title": "Inner", "children": [
                        {"kind": "tab", "id": "t1", "url": "https://c.example/now", "title": "C", "home_url": "https://c.example/"}
                    ]},
                    {"kind": "tab", "id": "t2", "url": "file:///etc/hosts", "title": "Local"}
                ]},
                {"kind": "tab", "id": "t3", "url": "https://d.example/", "title": "D"}
             ],
             "today": [{"id": "t4", "url": "https://e.example/", "title": "E"}],
             "bookmarks": [
                {"kind": "folder", "id": "b1", "title": "Reading", "children": [
                    {"kind": "tab", "id": "b2", "url": "https://f.example/", "title": "F"}
                ]},
                {"kind": "tab", "id": "b3", "url": "javascript:alert(1)", "title": "Script"}
             ]},
            {"id": "x", "title": "Private", "profile_id": "q"}
        ]
    }"#;

    fn shown() -> Sidebar {
        sidebar(&serde_json::from_str(SNAPSHOT).unwrap(), 7, &HashSet::new())
    }

    #[test]
    fn pinned_tree_becomes_rows_with_depth_and_home_addresses() {
        let work = &shown().spaces[0];
        let seen: Vec<(u32, &str)> = work
            .pinned
            .iter()
            .map(|r| match &r.item {
                RowItem::Folder { title, .. } => (r.depth, title.as_str()),
                RowItem::Page { page } => (r.depth, page.url.as_str()),
            })
            .collect();
        // The local file is left out: a phone cannot open it.
        assert_eq!(
            seen,
            [
                (0, "Docs"),
                (1, "Inner"),
                (2, "https://c.example/"),
                (0, "https://d.example/")
            ]
        );
    }

    #[test]
    fn bookmarks_become_rows_of_web_pages() {
        let work = &shown().spaces[0];
        let seen: Vec<(u32, &str)> = work
            .bookmarks
            .iter()
            .map(|r| match &r.item {
                RowItem::Folder { title, .. } => (r.depth, title.as_str()),
                RowItem::Page { page } => (r.depth, page.url.as_str()),
            })
            .collect();
        assert_eq!(seen, [(0, "Reading"), (1, "https://f.example/")]);
    }

    #[test]
    fn favorites_show_in_their_one_order_and_only_in_the_spaces_they_name() {
        // As a desktop with the one list writes them: `favorite_list` in the
        // order of the sidebar, the lists per profile beside it. `f3` is
        // for space `s` only.
        let fav = |id: &str, extra: serde_json::Value| {
            let mut tab =
                serde_json::json!({"id": id, "url": format!("https://{id}.example/"), "title": id});
            tab.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            tab
        };
        let none = || serde_json::json!({});
        let only = || serde_json::json!({"only_in": ["s"]});
        let (f1, f2, f3) = (fav("f1", none()), fav("f2", none()), fav("f3", only()));
        // In the one list each names its profile.
        let listed = |tab: &serde_json::Value| {
            let mut tab = tab.clone();
            tab["profile_id"] = "p".into();
            tab
        };
        let list = serde_json::json!([listed(&f3), listed(&f1), listed(&f2)]);
        let space = |id: &str| serde_json::json!({"id": id, "title": id, "profile_id": "p", "pinned": [], "today": []});
        let snapshot: SidebarSnapshot = serde_json::from_value(serde_json::json!({
            "format": "magnetite-sidebar", "version": 1,
            "profiles": [{"id": "p", "name": "Me", "is_default": true}],
            "favorites": [{"profile_id": "p", "items": [f1, f2, f3]}],
            "favorite_list": list,
            "spaces": [space("s"), space("t")],
        }))
        .unwrap();
        let shown = sidebar(&snapshot, 1, &HashSet::new());
        let ids = |at: usize| -> Vec<&str> {
            shown.spaces[at]
                .favorites
                .iter()
                .map(|f| f.id.as_str())
                .collect()
        };
        assert_eq!(ids(0), ["f3", "f1", "f2"], "the one list's order");
        // All of them with their profile, whatever the space.
        let all: Vec<(&str, &str)> = (shown.favorites.iter())
            .map(|f| (f.page.id.as_str(), f.profile.as_str()))
            .collect();
        assert_eq!(all, [("f3", "Me"), ("f1", "Me"), ("f2", "Me")]);
        assert_eq!(ids(1), ["f1", "f2"], "not the one for the other space");
    }

    #[test]
    fn a_space_shows_the_favorites_of_its_profile() {
        let s = shown();
        assert_eq!(s.spaces[0].favorites[0].url, "https://a.example/");
        assert_eq!(s.spaces[1].favorites[0].id, "f2");
        assert!(s.spaces[1].ephemeral && !s.spaces[0].ephemeral);
    }
}
