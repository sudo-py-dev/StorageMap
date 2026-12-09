//! Details: the focused folder's entries, sortable by any column.

use std::cmp::Ordering;

use storagemap_core::analysis::extension_of;
use storagemap_core::{Flags, Kind, NodeId, Tree};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortBy {
    Name,
    #[default]
    Size,
    Allocated,
    Files,
    Folders,
    Modified,
    Type,
    Accessed,
    Created,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub by: SortBy,
    pub descending: bool,
}

impl Default for Sort {
    fn default() -> Self {
        Sort {
            by: SortBy::Size,
            descending: true,
        }
    }
}

impl SortBy {
    /// The sort a column header stands for, by column key.
    pub fn from_key(key: &str) -> Option<SortBy> {
        Some(match key {
            "col-name" => SortBy::Name,
            "col-size" => SortBy::Size,
            "col-allocated" => SortBy::Allocated,
            "col-files" => SortBy::Files,
            "col-folders" => SortBy::Folders,
            "col-modified" => SortBy::Modified,
            "col-type" => SortBy::Type,
            "col-accessed" => SortBy::Accessed,
            "col-created" => SortBy::Created,
            _ => return None,
        })
    }
}

/// Attribute letters, in the order shown: read-only, hidden, system,
/// compressed, encrypted, sparse.
pub fn attribute_letters(flags: Flags) -> String {
    [
        (Flags::READ_ONLY, 'R'),
        (Flags::HIDDEN, 'H'),
        (Flags::SYSTEM, 'S'),
        (Flags::COMPRESSED, 'C'),
        (Flags::ENCRYPTED, 'E'),
        (Flags::SPARSE, 'P'),
    ]
    .into_iter()
    .filter(|&(flag, _)| flags.contains(flag))
    .map(|(_, letter)| letter)
    .collect()
}

pub fn sorted_children(tree: &Tree, focus: NodeId, sort: Sort) -> Vec<NodeId> {
    let mut ids: Vec<NodeId> = tree.children(focus).collect();
    let key = |a: &NodeId, b: &NodeId| -> Ordering {
        let (x, y) = (tree.node(*a), tree.node(*b));
        match sort.by {
            SortBy::Name => tree
                .name(*a)
                .to_lowercase()
                .cmp(&tree.name(*b).to_lowercase()),
            SortBy::Size => x.size.cmp(&y.size),
            SortBy::Allocated => x.allocated.cmp(&y.allocated),
            SortBy::Files => x.files.cmp(&y.files),
            SortBy::Folders => x.dirs.cmp(&y.dirs),
            SortBy::Modified => x.modified.cmp(&y.modified),
            SortBy::Accessed => x.accessed.cmp(&y.accessed),
            SortBy::Created => x.created.cmp(&y.created),
            SortBy::Type => (x.kind != Kind::Dir, extension_of(tree.name_bytes(*a)))
                .cmp(&(y.kind != Kind::Dir, extension_of(tree.name_bytes(*b)))),
        }
    };
    ids.sort_by(|a, b| {
        if sort.descending {
            key(b, a)
        } else {
            key(a, b)
        }
    });
    ids
}

pub fn kind_label_id(kind: Kind) -> &'static str {
    match kind {
        Kind::Dir => "type-folder",
        Kind::File => "type-file",
        Kind::Symlink => "type-link",
        Kind::Other => "type-other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use storagemap_core::{EntryInfo, Flags, TreeBuilder};

    #[test]
    fn sorts_by_name_and_size() {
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
            allocated: size,
            ..dir
        };
        let mut b = TreeBuilder::new(PathBuf::from("/"), dir);
        b.push(NodeId(0), b"b", file(1));
        b.push(NodeId(0), b"A", file(3));
        b.push(NodeId(0), b"c", file(2));
        let t = b.finish();
        let names = |s| {
            sorted_children(&t, t.root(), s)
                .iter()
                .map(|&i| t.name(i).into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(Sort {
                by: SortBy::Name,
                descending: false
            }),
            ["A", "b", "c"]
        );
        assert_eq!(
            names(Sort {
                by: SortBy::Size,
                descending: true
            }),
            ["A", "c", "b"]
        );
    }
}
