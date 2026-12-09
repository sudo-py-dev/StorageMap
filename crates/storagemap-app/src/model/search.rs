//! Search: a name or pattern, optional filters (type, size, age, owner,
//! attribute), saved searches, across one scan or every open one.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use storagemap_core::analysis::extension_of;
use storagemap_core::search::{self, Entries, SearchQuery};
use storagemap_core::{Flags, Kind, NodeId, Tree};

use super::ScanView;
use crate::filetype::Category;

pub const SEARCH_LIMIT: usize = 2_000;
const MB: u64 = 1024 * 1024;
pub const SIZE_STEPS: [u64; 6] = [
    MB,
    10 * MB,
    100 * MB,
    1024 * MB,
    10 * 1024 * MB,
    100 * 1024 * MB,
];
const DAY: i64 = 86_400;

/// How recently entries were modified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum Modified {
    #[default]
    Any,
    /// Within the last this many days.
    Within(u16),
    /// Not for at least this many days.
    OlderThan(u16),
}

impl Modified {
    pub const PRESETS: [Modified; 7] = [
        Modified::Any,
        Modified::Within(7),
        Modified::Within(30),
        Modified::Within(365),
        Modified::OlderThan(365),
        Modified::OlderThan(2 * 365),
        Modified::OlderThan(5 * 365),
    ];

    /// `(after, before)` bounds in Unix seconds for a search run at `now`.
    fn bounds(self, now: i64) -> (Option<i64>, Option<i64>) {
        match self {
            Modified::Any => (None, None),
            Modified::Within(days) => (Some(now - i64::from(days) * DAY), None),
            Modified::OlderThan(days) => (None, Some(now - i64::from(days) * DAY)),
        }
    }

    pub fn label_id(self) -> &'static str {
        match self {
            Modified::Any => "filter-any-time",
            Modified::Within(7) => "filter-within-week",
            Modified::Within(30) => "filter-within-month",
            Modified::Within(_) => "filter-within-year",
            Modified::OlderThan(365) => "filter-older-year",
            Modified::OlderThan(730) => "filter-older-two-years",
            Modified::OlderThan(_) => "filter-older-five-years",
        }
    }
}

/// An attribute a search can require.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Attribute {
    ReadOnly,
    Hidden,
    System,
    Compressed,
    Encrypted,
    Sparse,
}

impl Attribute {
    pub const ALL: [Attribute; 6] = [
        Attribute::ReadOnly,
        Attribute::Hidden,
        Attribute::System,
        Attribute::Compressed,
        Attribute::Encrypted,
        Attribute::Sparse,
    ];

    fn flag(self) -> Flags {
        match self {
            Attribute::ReadOnly => Flags::READ_ONLY,
            Attribute::Hidden => Flags::HIDDEN,
            Attribute::System => Flags::SYSTEM,
            Attribute::Compressed => Flags::COMPRESSED,
            Attribute::Encrypted => Flags::ENCRYPTED,
            Attribute::Sparse => Flags::SPARSE,
        }
    }

    pub fn label_id(self) -> &'static str {
        match self {
            Attribute::ReadOnly => "attr-read-only",
            Attribute::Hidden => "attr-hidden",
            Attribute::System => "attr-system",
            Attribute::Compressed => "attr-compressed",
            Attribute::Encrypted => "attr-encrypted",
            Attribute::Sparse => "attr-sparse",
        }
    }
}

/// The search filters besides the name. Kept relative (for example "older
/// than a year"), so a saved search means the same thing whenever it runs.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Filters {
    pub entries: Entries,
    /// Only files of this kind (implies files).
    pub category: Option<Category>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    pub modified: Modified,
    pub owner: Option<u32>,
    pub attribute: Option<Attribute>,
}

impl Filters {
    pub fn is_empty(&self) -> bool {
        *self == Filters::default()
    }

    fn query(&self, name: &str, now: i64) -> SearchQuery {
        let (modified_after, modified_before) = self.modified.bounds(now);
        SearchQuery {
            name: name.to_owned(),
            entries: if self.category.is_some() {
                Entries::Files
            } else {
                self.entries
            },
            min_size: self.min_size,
            max_size: self.max_size,
            modified_after,
            modified_before,
            owner: self.owner,
            attributes: self.attribute.map_or(Flags::empty(), Attribute::flag),
        }
    }
}

/// A search the user saved by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSearch {
    pub name: String,
    pub text: String,
    pub filters: Filters,
}

/// The search criteria the results were computed for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    focus: NodeId,
    text: String,
    filters: Filters,
    generation: u64,
    /// The other open scans searched too (root and generation), if any.
    others: Option<Vec<(PathBuf, u64)>>,
}

/// One result: an entry of this scan, or of another open scan (by its
/// position among them).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    pub tab: Option<usize>,
    pub id: NodeId,
}

impl Hit {
    /// The tree the hit belongs to.
    pub fn tree<'a>(&self, this: &'a Tree, others: &'a [ScanView]) -> &'a Tree {
        match self.tab {
            Some(i) => &others[i].tree,
            None => this,
        }
    }
}

/// Results below `focus` in `this` and anywhere in `others`, largest first.
fn hits(this: &Tree, focus: NodeId, others: &[&Tree], text: &str, filters: &Filters) -> Vec<Hit> {
    let mut hits: Vec<Hit> = run(this, focus, text, filters)
        .into_iter()
        .map(|id| Hit { tab: None, id })
        .collect();
    if others.is_empty() {
        return hits;
    }
    for (i, other) in others.iter().enumerate() {
        hits.extend(
            run(other, other.root(), text, filters)
                .into_iter()
                .map(|id| Hit { tab: Some(i), id }),
        );
    }
    let size = |h: &Hit| match h.tab {
        Some(i) => others[i].node(h.id).size,
        None => this.node(h.id).size,
    };
    hits.sort_by_key(|h| std::cmp::Reverse(size(h)));
    hits.truncate(SEARCH_LIMIT);
    hits
}

/// Runs the search below `focus`.
pub fn run(tree: &Tree, focus: NodeId, text: &str, filters: &Filters) -> Vec<NodeId> {
    let query = filters.query(text, crate::fmt::now_unix());
    let category = filters.category;
    let in_category = |tree: &Tree, id: NodeId| match category {
        Some(cat) => {
            tree.node(id).kind != Kind::Dir
                && Category::of_extension(&extension_of(tree.name_bytes(id))) == cat
        }
        None => true,
    };
    search::search(tree, focus, &query, in_category, SEARCH_LIMIT)
}

/// Typing pauses this long before the search runs, so a large scan is not
/// searched again on every key.
pub const DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(250);

/// Whether the query was edited and the search waits for typing to pause.
pub fn pending(scan: &ScanView) -> bool {
    scan.search_edited.is_some()
}

/// Brings `scan`'s cached results up to date with its query and filters,
/// searching `others` too when asked, once typing has paused. Returns
/// whether a search is active.
pub fn refresh(scan: &mut ScanView, others: &[&ScanView]) -> bool {
    if scan.search_edited.is_some_and(|t| t.elapsed() < DEBOUNCE) {
        return !scan.search_query.trim().is_empty();
    }
    scan.search_edited = None;
    let text = scan.search_query.trim().to_owned();
    if text.is_empty() && scan.search_filters.is_empty() {
        return false;
    }
    let all_tabs = scan.search_all_tabs && !others.is_empty();
    let key = Key {
        focus: scan.focus,
        text: text.clone(),
        filters: scan.search_filters.clone(),
        generation: scan.generation,
        others: all_tabs.then(|| {
            others
                .iter()
                .map(|o| (o.tree.root_path().to_path_buf(), o.generation))
                .collect()
        }),
    };
    let (tree, focus, filters) = (&scan.tree, scan.focus, &scan.search_filters);
    let other_trees: Vec<&Tree> = if all_tabs {
        others.iter().map(|o| &o.tree).collect()
    } else {
        Vec::new()
    };
    scan.search
        .get(key, || hits(tree, focus, &other_trees, &text, filters));
    true
}

/// The filter's size choices: any, at least each step, at most each step.
pub fn size_choices() -> Vec<(Option<u64>, Option<u64>)> {
    let mut out = vec![(None, None)];
    out.extend(SIZE_STEPS.map(|s| (Some(s), None)));
    out.extend(SIZE_STEPS.map(|s| (None, Some(s))));
    out
}

/// The filter's entry choices.
pub const ENTRY_CHOICES: [Entries; 3] = [Entries::All, Entries::Files, Entries::Folders];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches_other_scans_too_largest_first() {
        use storagemap_core::{EntryInfo, TreeBuilder};
        let tree = |root: &str, files: &[(&str, u64)]| {
            let dir = EntryInfo {
                kind: Kind::Dir,
                flags: Flags::empty(),
                modified: 0,
                accessed: 0,
                created: 0,
                owner: storagemap_core::NO_OWNER,
                size: 0,
                allocated: 0,
            };
            let mut b = TreeBuilder::new(PathBuf::from(root), dir);
            for &(name, size) in files {
                b.push(
                    NodeId::ROOT,
                    name.as_bytes(),
                    EntryInfo {
                        kind: Kind::File,
                        size,
                        ..dir
                    },
                );
            }
            b.finish()
        };
        let a = tree("/a", &[("x.iso", 10), ("note.txt", 1)]);
        let b = tree("/b", &[("y.iso", 30)]);
        let filters = Filters::default();
        let here = hits(&a, a.root(), &[], "*.iso", &filters);
        assert_eq!(
            here,
            [Hit {
                tab: None,
                id: NodeId(1)
            }]
        );
        let all = hits(&a, a.root(), &[&b], "*.iso", &filters);
        assert_eq!(
            all,
            [
                Hit {
                    tab: Some(0),
                    id: NodeId(1)
                },
                Hit {
                    tab: None,
                    id: NodeId(1)
                }
            ]
        );
    }

    #[test]
    fn relative_dates_become_bounds() {
        let now = 1_000 * DAY;
        assert_eq!(Modified::Any.bounds(now), (None, None));
        assert_eq!(Modified::Within(7).bounds(now), (Some(993 * DAY), None));
        assert_eq!(
            Modified::OlderThan(365).bounds(now),
            (None, Some(635 * DAY))
        );
    }

    #[test]
    fn a_category_limits_to_files() {
        let f = Filters {
            category: Some(Category::Video),
            ..Filters::default()
        };
        assert_eq!(f.query("", 0).entries, Entries::Files);
        assert!(!f.is_empty());
        assert!(Filters::default().is_empty());
    }

    #[test]
    fn saved_searches_round_trip() {
        let s = SavedSearch {
            name: "Old videos".into(),
            text: String::new(),
            filters: Filters {
                category: Some(Category::Video),
                modified: Modified::OlderThan(365),
                min_size: Some(MB),
                ..Filters::default()
            },
        };
        let json = serde_json::to_string(&s).expect("json");
        assert_eq!(
            serde_json::from_str::<SavedSearch>(&json).expect("parse"),
            s
        );
    }
}
