//! Changes: what grew, shrank, appeared or vanished since a snapshot.

use storagemap_core::snapshot::Comparison;
use storagemap_core::{NodeId, Tree};

/// One line of the table: a current entry or one that is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    Present(NodeId, i128),
    Removed(usize),
}

/// Direct children of `focus` that changed, biggest change first.
pub fn build_rows(tree: &Tree, cmp: &Comparison, focus: NodeId) -> Vec<Row> {
    let mut rows: Vec<(u128, Row)> = tree
        .children(focus)
        .filter_map(|id| {
            cmp.size_delta(tree, id)
                .map(|d| (d.unsigned_abs(), Row::Present(id, d)))
        })
        .collect();
    let focus_path = tree.path(focus);
    rows.extend(
        cmp.removed
            .iter()
            .enumerate()
            .filter(|(_, r)| r.path.parent() == Some(focus_path.as_path()))
            .map(|(i, r)| (u128::from(r.stats.size), Row::Removed(i))),
    );
    rows.sort_by_key(|(magnitude, _)| std::cmp::Reverse(*magnitude));
    rows.into_iter().map(|(_, r)| r).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use storagemap_core::snapshot::Snapshot;
    use storagemap_core::{EntryInfo, Flags, Kind, TreeBuilder};

    fn info(kind: Kind, size: u64) -> EntryInfo {
        EntryInfo {
            kind,
            flags: Flags::empty(),
            modified: 0,
            accessed: 0,
            created: 0,
            owner: storagemap_core::NO_OWNER,
            size,
            allocated: size,
        }
    }

    #[test]
    fn rows_sorted_by_magnitude_with_removed_entries() {
        const MB: u64 = 1 << 20;
        let mut b = TreeBuilder::new(PathBuf::from("/r"), info(Kind::Dir, 0));
        b.push(NodeId::ROOT, b"grow", info(Kind::File, 2 * MB));
        b.push(NodeId::ROOT, b"gone", info(Kind::File, 5 * MB));
        let old = b.finish();
        let mut b = TreeBuilder::new(PathBuf::from("/r"), info(Kind::Dir, 0));
        b.push(NodeId::ROOT, b"grow", info(Kind::File, 3 * MB));
        let now = b.finish();
        let cmp = Comparison::new(&now, &Snapshot::capture(&old, 0, MB)).expect("compare");
        let rows = build_rows(&now, &cmp, now.root());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], Row::Removed(0));
        assert!(matches!(rows[1], Row::Present(_, d) if d == i128::from(MB)));
    }
}
