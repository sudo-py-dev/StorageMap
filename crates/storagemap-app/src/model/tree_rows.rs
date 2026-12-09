//! The folder tree's rows: the expanded part of the hierarchy, largest
//! first, optionally counting only the files a filter keeps.

use std::collections::HashSet;

use storagemap_core::analysis::{AgeBucket, extension_of};
use storagemap_core::{Flags, Kind, Metric, NodeId, Tree};

use super::ScanView;
use crate::filetype::Category;

/// Which files the folder tree counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TreeFilter {
    #[default]
    All,
    Type(Category),
    Age(AgeBucket),
    Owner(u32),
}

impl TreeFilter {
    fn matches(self, tree: &Tree, id: NodeId, now: i64) -> bool {
        match self {
            TreeFilter::All => true,
            TreeFilter::Type(cat) => {
                Category::of_extension(&extension_of(tree.name_bytes(id))) == cat
            }
            TreeFilter::Age(bucket) => {
                AgeBucket::of(now.saturating_sub(tree.node(id).modified).max(0)) == bucket
            }
            TreeFilter::Owner(owner) => tree.node(id).owner == owner,
        }
    }
}

/// Every filter the folder tree offers: all files, each file type, each
/// age, then each known owner.
pub fn filter_choices(owners: &[u32]) -> Vec<TreeFilter> {
    let mut out = vec![TreeFilter::All];
    out.extend(Category::ALL.map(TreeFilter::Type));
    out.extend(AgeBucket::ALL.map(TreeFilter::Age));
    out.extend(owners.iter().map(|&o| TreeFilter::Owner(o)));
    out
}

/// Per-node totals of the files `filter` keeps, indexed by node.
pub fn filtered_values(tree: &Tree, filter: TreeFilter, metric: Metric, now: i64) -> Vec<u64> {
    let mut values = vec![0u64; tree.len()];
    let order: Vec<NodeId> = tree.walk(tree.root()).collect();
    // Pre-order: walking it backwards finishes children before parents.
    for &id in order.iter().rev() {
        let node = tree.node(id);
        if node.kind != Kind::Dir
            && !node.flags.contains(Flags::HARDLINK_DUP)
            && filter.matches(tree, id, now)
        {
            values[id.index()] = node.metric(metric);
        }
        if let Some(parent) = tree.parent(id) {
            values[parent.index()] += values[id.index()];
        }
    }
    values
}

/// One visible folder row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub id: NodeId,
    pub depth: u16,
    pub has_children: bool,
    pub expanded: bool,
}

/// Flattens the expanded part of the folder hierarchy, largest first.
/// With `values`, folders holding nothing the filter keeps are left out and
/// the rest are sorted by the filtered value.
pub fn build_rows(
    tree: &Tree,
    expanded: &HashSet<NodeId>,
    metric: Metric,
    values: Option<&[u64]>,
) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut stack = vec![(tree.root(), 0u16)];
    while let Some((id, depth)) = stack.pop() {
        let mut dirs: Vec<NodeId> = tree
            .children(id)
            .filter(|&c| tree.node(c).is_dir())
            .filter(|&c| values.is_none_or(|v| v[c.index()] > 0))
            .collect();
        let is_open = expanded.contains(&id);
        rows.push(Row {
            id,
            depth,
            has_children: !dirs.is_empty(),
            expanded: is_open,
        });
        if is_open {
            if let Some(v) = values {
                dirs.sort_by_key(|&d| std::cmp::Reverse(v[d.index()]));
            } else if metric != Metric::Size {
                dirs.sort_by_key(|&d| std::cmp::Reverse(tree.node(d).metric(metric)));
            }
            stack.extend(dirs.into_iter().rev().map(|d| (d, depth.saturating_add(1))));
        }
    }
    rows
}

/// Known owners anywhere in the scan, largest first.
pub fn known_owners(tree: &Tree) -> Vec<u32> {
    storagemap_core::analysis::owners(tree, tree.root(), Metric::Size)
        .into_iter()
        .map(|s| s.owner)
        .filter(|&o| o != storagemap_core::NO_OWNER)
        .collect()
}

/// Brings the cached rows (and filtered values, when a filter is active)
/// up to date; read them with [`rows`] and [`values`].
pub fn refresh(scan: &mut ScanView, metric: Metric) {
    let filter = scan.tree_filter;
    let tree = &scan.tree;
    let values: Option<&[u64]> = (filter != TreeFilter::All).then(|| {
        let now = crate::fmt::now_unix();
        scan.filtered
            .get((filter, metric, scan.generation), || {
                filtered_values(tree, filter, metric, now)
            })
            .as_slice()
    });
    let key = (metric, scan.generation, scan.expansion_version, filter);
    scan.tree_rows
        .get(key, || build_rows(tree, &scan.expanded, metric, values));
}

/// The visible rows as of the last [`refresh`].
pub fn rows(scan: &ScanView) -> &[Row] {
    scan.tree_rows.value()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use storagemap_core::{EntryInfo, TreeBuilder};

    #[test]
    fn filter_counts_only_matching_files_and_hides_empty_folders() {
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
        let file = |size| EntryInfo {
            kind: Kind::File,
            size,
            ..dir
        };
        let mut b = TreeBuilder::new(PathBuf::from("/r"), dir);
        let videos = b.push(NodeId::ROOT, b"videos", dir);
        b.push(videos, b"a.mp4", file(100));
        b.push(videos, b"notes.txt", file(5));
        let docs = b.push(NodeId::ROOT, b"docs", dir);
        b.push(docs, b"b.pdf", file(50));
        let t = b.finish();

        let filter = TreeFilter::Type(Category::Video);
        let values = filtered_values(&t, filter, Metric::Size, 0);
        let videos = t.find(std::path::Path::new("/r/videos")).expect("videos");
        assert_eq!(values[t.root().index()], 100);
        assert_eq!(values[videos.index()], 100);

        let expanded = HashSet::from([t.root()]);
        let rows = build_rows(&t, &expanded, Metric::Size, Some(&values));
        let ids: Vec<NodeId> = rows.iter().map(|r| r.id).collect();
        assert_eq!(ids, [t.root(), videos]);
    }
}
