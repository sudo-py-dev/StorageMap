//! What the app knows about each open scan, and the analyses behind every
//! page, with no drawing: the UI bridge turns these into rows and images.

pub mod changes;
pub mod chart;
pub mod cleanup;
pub mod details;
pub mod duplicates;
pub mod lists;
pub mod rename;
pub mod search;
pub mod tree_rows;
pub mod treemap;

use std::collections::HashSet;
use std::time::Duration;

use storagemap_core::analysis::{AgeStat, ExtensionStat, OwnerStat};
use storagemap_core::snapshot::{Comparison, SnapshotInfo};
use storagemap_core::{Backend, Metric, NodeId, ScanResult, Tree};

use crate::glyph;
use crate::settings::Settings;

/// Share of its folder above which an item stands out.
const LARGE_SHARE_OF_PARENT: f64 = 0.25;
/// ...as long as it is also this much of the whole scan, so a big file in a
/// tiny folder does not.
const LARGE_SHARE_OF_SCAN: f64 = 0.02;

/// Whether `id` should be highlighted as unusually large.
pub fn is_large(settings: &Settings, tree: &Tree, id: NodeId) -> bool {
    let metric = settings.metric;
    settings.highlight_large
        && id != tree.root()
        && tree.share_of_parent(id, metric) >= LARGE_SHARE_OF_PARENT
        && storagemap_core::ratio(
            tree.node(id).metric(metric),
            tree.node(tree.root()).metric(metric),
        ) >= LARGE_SHARE_OF_SCAN
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Treemap,
    Details,
    TopFiles,
    Types,
    Ages,
    Search,
    Changes,
    Duplicates,
    Cleanup,
    Chart,
}

impl Tab {
    pub fn icon(self) -> &'static str {
        match self {
            Tab::Treemap => glyph::TREEMAP,
            Tab::Details => glyph::DETAILS,
            Tab::TopFiles => glyph::LARGEST,
            Tab::Types => glyph::TYPES,
            Tab::Ages => glyph::AGE,
            Tab::Search => glyph::SEARCH,
            Tab::Changes => glyph::CHANGES,
            Tab::Duplicates => glyph::DUPLICATES,
            Tab::Cleanup => glyph::CLEANUP,
            Tab::Chart => glyph::CHART,
        }
    }

    pub fn label_id(self) -> &'static str {
        match self {
            Tab::Treemap => "tab-treemap",
            Tab::Details => "tab-details",
            Tab::TopFiles => "tab-top-files",
            Tab::Types => "tab-types",
            Tab::Ages => "tab-ages",
            Tab::Search => "tab-search",
            Tab::Changes => "tab-changes",
            Tab::Duplicates => "tab-duplicates",
            Tab::Cleanup => "tab-cleanup",
            Tab::Chart => "tab-chart",
        }
    }
}

/// Path of `id` below the scanned folder, e.g. `Photos/beach.jpg`; the
/// scanned folder itself is shown by name.
pub fn relative_path(tree: &Tree, id: NodeId) -> String {
    let full = tree.path(id);
    match full.strip_prefix(tree.root_path()) {
        Ok(rel) if rel.as_os_str().is_empty() => tree.name(id).to_string(),
        Ok(rel) => rel.to_string_lossy().into_owned(),
        Err(_) => full.to_string_lossy().into_owned(),
    }
}

/// A cached computation, valid while its key matches.
pub struct Cached<K, V> {
    key: Option<K>,
    value: V,
}

impl<K: PartialEq, V: Default> Default for Cached<K, V> {
    fn default() -> Self {
        Cached {
            key: None,
            value: V::default(),
        }
    }
}

impl<K: PartialEq, V> Cached<K, V> {
    /// The value as last computed by [`Cached::get`].
    pub fn value(&self) -> &V {
        &self.value
    }

    pub fn get(&mut self, key: K, compute: impl FnOnce() -> V) -> &V {
        if self.key.as_ref() != Some(&key) {
            self.value = compute();
            self.key = Some(key);
        }
        &self.value
    }
}

/// (focus, metric, generation): what most analyses depend on.
pub type AnalysisKey = (NodeId, Metric, u64);

/// Everything about a loaded scan the UI keeps between frames.
pub struct ScanView {
    pub tree: Tree,
    pub backend: Backend,
    pub elapsed: Duration,
    pub errors: u64,
    pub cancelled: bool,
    /// The tree is a partial one from a scan still running; it is replaced
    /// as the scan progresses.
    pub scanning: bool,
    /// When this tab shows a saved scan instead of the disk now: when it was
    /// taken (Unix seconds). Such a tab is read-only.
    pub saved_at: Option<i64>,
    /// Folder shown by the central views.
    pub focus: NodeId,
    pub selected: Option<NodeId>,
    /// Entries marked for a bulk action (move, copy, zip, rename, trash).
    pub marked: HashSet<NodeId>,
    pub tab: Tab,
    /// Bumped whenever the tree changes (deletions).
    pub generation: u64,
    pub expanded: HashSet<NodeId>,
    pub scroll_tree_to: Option<NodeId>,
    pub search_query: String,
    pub search_edited: Option<std::time::Instant>,
    pub details_sort: details::Sort,
    /// The treemap tile under the pointer, for its context menu.
    pub hovered: Option<NodeId>,
    pub treemap: treemap::Cache,
    pub tree_rows: Cached<(Metric, u64, u64, tree_rows::TreeFilter), Vec<tree_rows::Row>>,
    /// Which files the folder tree counts.
    pub tree_filter: tree_rows::TreeFilter,
    pub filtered: Cached<(tree_rows::TreeFilter, Metric, u64), Vec<u64>>,
    pub expansion_version: u64,
    pub top_files: Cached<AnalysisKey, Vec<NodeId>>,
    pub types: Cached<AnalysisKey, Vec<ExtensionStat>>,
    pub owners: Cached<AnalysisKey, Vec<OwnerStat>>,
    /// The Types tab lists owners instead of file types.
    pub by_owner: bool,
    /// Owners anywhere in the scan, for the folder tree's filter.
    pub all_owners: Cached<u64, Vec<u32>>,
    pub ages: Cached<(NodeId, u64), [AgeStat; 7]>,
    pub search: Cached<search::Key, Vec<search::Hit>>,
    /// Search every open scan, not only this one.
    pub search_all_tabs: bool,
    pub search_filters: search::Filters,
    pub show_search_filters: bool,
    pub details_rows: Cached<(NodeId, details::Sort, u64), Vec<NodeId>>,
    pub chart: Cached<(NodeId, Metric, u64), Vec<chart::Slice>>,
    /// Active comparison with an earlier snapshot.
    pub comparison: Option<Comparison>,
    /// Earlier snapshots of this folder, newest first.
    pub snapshots: Vec<SnapshotInfo>,
    pub change_rows: Cached<(NodeId, u64, i64), Vec<changes::Row>>,
    pub duplicates: duplicates::State,
    pub cleanup: Cached<(NodeId, u64), Vec<storagemap_core::cleanup::Suggestion>>,
    pub cleanup_expanded: HashSet<storagemap_core::cleanup::CleanupKind>,
}

impl ScanView {
    pub fn new(result: ScanResult) -> Self {
        let root = result.tree.root();
        ScanView {
            tree: result.tree,
            backend: result.backend,
            elapsed: result.elapsed,
            errors: result.errors,
            cancelled: result.cancelled,
            scanning: false,
            saved_at: None,
            focus: root,
            selected: Some(root),
            marked: HashSet::new(),
            tab: Tab::default(),
            generation: 0,
            expanded: HashSet::from([root]),
            scroll_tree_to: None,
            search_query: String::new(),
            search_edited: None,
            details_sort: details::Sort::default(),
            hovered: None,
            treemap: treemap::Cache::default(),
            tree_rows: Cached::default(),
            tree_filter: tree_rows::TreeFilter::default(),
            filtered: Cached::default(),
            expansion_version: 0,
            top_files: Cached::default(),
            types: Cached::default(),
            owners: Cached::default(),
            by_owner: false,
            all_owners: Cached::default(),
            ages: Cached::default(),
            search: Cached::default(),
            search_all_tabs: false,
            search_filters: search::Filters::default(),
            show_search_filters: false,
            details_rows: Cached::default(),
            chart: Cached::default(),
            comparison: None,
            snapshots: Vec::new(),
            change_rows: Cached::default(),
            duplicates: duplicates::State::default(),
            cleanup: Cached::default(),
            cleanup_expanded: HashSet::new(),
        }
    }

    /// Marked entries without those inside a marked folder (acting on the
    /// folder covers them), in tree order.
    pub fn marked_top(&self) -> Vec<NodeId> {
        let mut top: Vec<NodeId> = self
            .marked
            .iter()
            .copied()
            .filter(|&id| {
                let mut cur = self.tree.parent(id);
                while let Some(p) = cur {
                    if self.marked.contains(&p) {
                        return false;
                    }
                    cur = self.tree.parent(p);
                }
                true
            })
            .collect();
        top.sort_unstable();
        top
    }

    /// The current search's results, as last shown in the Search tab.
    pub fn search_results(&self) -> &[search::Hit] {
        self.search.value()
    }

    /// Swaps in a newer tree of the same folder (a fresher partial tree, or
    /// the finished one), keeping focus, selection and open folders by path.
    pub fn replace_tree(&mut self, tree: Tree) {
        let path = |id: NodeId| self.tree.path(id);
        let focus = path(self.focus);
        let selected = self.selected.map(path);
        let expanded: Vec<_> = self.expanded.iter().map(|&id| path(id)).collect();
        let marked: Vec<_> = self.marked.iter().map(|&id| path(id)).collect();
        self.tree = tree;
        self.marked = marked.iter().filter_map(|p| self.tree.find(p)).collect();
        let root = self.tree.root();
        self.focus = self.tree.find(&focus).unwrap_or(root);
        self.selected = selected.and_then(|p| self.tree.find(&p));
        self.expanded = expanded.iter().filter_map(|p| self.tree.find(p)).collect();
        self.expanded.insert(root);
        self.scroll_tree_to = None;
        self.hovered = None;
        self.duplicates = duplicates::State::default();
        self.tree_filter = tree_rows::TreeFilter::default();
        self.treemap.invalidate();
        self.generation += 1;
        self.expansion_changed();
    }

    /// Replaces a live view's partial tree with the finished scan.
    pub fn finish(&mut self, result: ScanResult) {
        self.replace_tree(result.tree);
        self.backend = result.backend;
        self.elapsed = result.elapsed;
        self.errors = result.errors;
        self.cancelled = result.cancelled;
        self.scanning = false;
    }

    /// Shows `id` (a folder; files show their parent) in the central views.
    pub fn set_focus(&mut self, id: NodeId) {
        let dir = if self.tree.node(id).is_dir() {
            id
        } else {
            self.tree.parent(id).unwrap_or(id)
        };
        self.focus = dir;
        self.select(id);
    }

    /// Selects `id` and reveals it in the folder tree.
    pub fn select(&mut self, id: NodeId) {
        self.selected = Some(id);
        let mut changed = false;
        for a in self.tree.ancestry(id) {
            if a != id || !self.tree.node(id).is_dir() {
                changed |= self.expanded.insert(a);
            }
        }
        if changed {
            self.expansion_changed();
        }
        self.scroll_tree_to = Some(if self.tree.node(id).is_dir() {
            id
        } else {
            self.tree.parent(id).unwrap_or(id)
        });
    }

    pub fn up(&mut self) {
        if let Some(parent) = self.tree.parent(self.focus) {
            self.set_focus(parent);
        }
    }

    pub fn toggle(&mut self, id: NodeId) {
        if !self.expanded.remove(&id) {
            self.expanded.insert(id);
        }
        self.expansion_changed();
    }

    pub fn set_expanded(&mut self, id: NodeId, open: bool) {
        let changed = if open {
            self.expanded.insert(id)
        } else {
            self.expanded.remove(&id)
        };
        if changed {
            self.expansion_changed();
        }
    }

    pub fn collapse_all(&mut self) {
        self.expanded = HashSet::from([self.tree.root()]);
        self.expansion_changed();
    }

    fn expansion_changed(&mut self) {
        self.expansion_version += 1;
    }

    /// A file was replaced by a hard link: it no longer takes space of its own.
    pub fn mark_linked(&mut self, id: NodeId) {
        self.tree.mark_linked(id);
        self.generation += 1;
    }

    /// Removes a deleted entry and moves focus/selection off it.
    pub fn remove(&mut self, id: NodeId) {
        self.marked.remove(&id);
        let parent = self.tree.parent(id).unwrap_or(self.tree.root());
        let ancestry = self.tree.ancestry(self.focus);
        self.tree.remove(id);
        self.generation += 1;
        if ancestry.contains(&id) {
            self.focus = parent;
        }
        if self
            .selected
            .is_some_and(|s| self.tree.ancestry(s).contains(&id))
        {
            self.selected = Some(parent);
        }
        self.treemap.invalidate();
        self.expansion_changed();
    }
}
