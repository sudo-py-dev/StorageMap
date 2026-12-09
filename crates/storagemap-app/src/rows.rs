//! Table columns and rows for the folder tree and every list page, as
//! plain data. The bridge compares them with what the window shows and
//! sends only what changed.

use storagemap_core::analysis::{AgeBucket, extension_of};
use storagemap_core::cleanup::{self, CleanupKind};
use storagemap_core::snapshot::Change;
use storagemap_core::{Flags, Kind, Metric, NodeId, Tree, duplicates as core_dup};

use crate::filetype::Category;
use crate::fmt;
use crate::glyph;
use crate::i18n::I18n;
use crate::model::details::{self, SortBy};
use crate::model::duplicates::{self, Row as DupRow, State as DupState};
use crate::model::search::Hit;
use crate::model::{self, ScanView, changes, cleanup as cleanup_model, lists, tree_rows};
use crate::settings::Settings;

/// Folder icon colour, the accent blue.
const FOLDER_COLOR: [u8; 3] = [59, 124, 240];
const MUTED_COLOR: [u8; 3] = [140, 140, 150];

/// What a table row stands for, when it is not simply an entry of the
/// shown scan (those use the node index as their row id).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ref {
    /// An entry of another open scan: its position among the parked tabs.
    Other(usize, NodeId),
    /// An entry gone since the compared snapshot.
    Removed(usize),
    /// A heading (duplicate group, cleanup category).
    Heading,
    /// "Show all" / "Show fewer" under a cleanup category.
    CleanupMore(CleanupKind),
    /// A file type, age or owner line: not an entry.
    Summary,
}

/// Row id for a reference: negative, so it never clashes with a node index.
fn encode(index: usize) -> i32 {
    -10 - i32::try_from(index).unwrap_or(i32::MAX - 10)
}

/// What a row id stands for: an entry of the shown scan, or a reference.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Target {
    Node(NodeId),
    Ref(Ref),
}

pub fn decode(id: i32, refs: &[Ref]) -> Option<Target> {
    if id >= 0 {
        Some(Target::Node(NodeId(id as u32)))
    } else if id <= -10 {
        refs.get((-10 - id) as usize).copied().map(Target::Ref)
    } else {
        None
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ColumnData {
    pub key: &'static str,
    pub title: String,
    /// Logical pixels; 0 takes the remaining width.
    pub width: f32,
    /// 0 text, 1 share bar, 2 mark tick box.
    pub kind: i32,
    pub end: bool,
    pub sortable: bool,
    /// 0 unsorted, 1 ascending, 2 descending.
    pub sort: i32,
    pub visible: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct RowData {
    pub id: i32,
    pub cells: Vec<String>,
    pub share: f32,
    pub depth: i32,
    pub expandable: bool,
    pub expanded: bool,
    pub icon: &'static str,
    pub color: [u8; 3],
    /// 0 normal, 1 unusually large, 2 grew, 3 shrank, 4 muted, 5 removed.
    pub tone: i32,
    pub marked: bool,
    pub selected: bool,
    pub header: bool,
    pub entry: bool,
}

/// A table as shown: its saved-settings id, columns, rows, and the
/// references its negative row ids point into.
#[derive(Debug, Default)]
pub struct Table {
    pub id: &'static str,
    pub columns: Vec<ColumnData>,
    pub rows: Vec<RowData>,
    pub refs: Vec<Ref>,
    pub empty: String,
    pub summary: String,
}

impl Table {
    fn push_ref(&mut self, r: Ref) -> i32 {
        self.refs.push(r);
        encode(self.refs.len() - 1)
    }
}

/// A column: settings key and title id, width (0 flexible), kind, end-aligned.
#[derive(Debug, Clone, Copy)]
pub struct Def {
    pub key: &'static str,
    width: f32,
    kind: i32,
    end: bool,
}

const fn text(key: &'static str, width: f32) -> Def {
    Def {
        key,
        width,
        kind: 0,
        end: false,
    }
}
const fn num(key: &'static str, width: f32) -> Def {
    Def {
        key,
        width,
        kind: 0,
        end: true,
    }
}
const fn share(key: &'static str, width: f32) -> Def {
    Def {
        key,
        width,
        kind: 1,
        end: false,
    }
}
const MARK: Def = Def {
    key: "col-mark",
    width: 30.0,
    kind: 2,
    end: false,
};

pub const TREE_COLUMNS: [Def; 3] = [
    text("col-name", 0.0),
    num("col-size", 84.0),
    share("col-percent", 140.0),
];
pub const DETAILS_COLUMNS: [Def; 13] = [
    MARK,
    text("col-name", 0.0),
    num("col-size", 84.0),
    num("col-allocated", 84.0),
    share("col-percent", 140.0),
    num("col-files", 80.0),
    num("col-folders", 70.0),
    num("col-modified", 96.0),
    text("col-type", 84.0),
    num("col-accessed", 96.0),
    num("col-created", 96.0),
    text("col-attributes", 70.0),
    text("col-owner", 100.0),
];
pub const ENTRY_COLUMNS: [Def; 5] = [
    MARK,
    text("col-name", 240.0),
    num("col-size", 84.0),
    text("col-path", 0.0),
    num("col-modified", 96.0),
];
pub const TYPE_COLUMNS: [Def; 6] = [
    MARK,
    text("col-extension", 120.0),
    text("col-type", 160.0),
    num("col-size", 90.0),
    share("col-share", 0.0),
    num("col-files", 90.0),
];
pub const OWNER_COLUMNS: [Def; 5] = [
    MARK,
    text("col-owner", 200.0),
    num("col-size", 90.0),
    share("col-share", 0.0),
    num("col-files", 90.0),
];
pub const AGE_COLUMNS: [Def; 5] = [
    MARK,
    text("col-modified", 180.0),
    num("col-size", 90.0),
    share("col-share", 0.0),
    num("col-files", 90.0),
];
pub const CHANGE_COLUMNS: [Def; 5] = [
    MARK,
    text("col-name", 0.0),
    num("col-before", 96.0),
    num("col-now", 96.0),
    num("col-change", 110.0),
];
pub const DUP_COLUMNS: [Def; 4] = [
    Def {
        key: "dup-col-remove",
        width: 72.0,
        kind: 2,
        end: false,
    },
    text("col-path", 0.0),
    num("col-size", 90.0),
    num("col-modified", 96.0),
];
pub const CLEANUP_COLUMNS: [Def; 3] = [MARK, text("col-name", 0.0), num("col-size", 100.0)];

/// The column definitions of a table, by its id, for column menu actions.
pub fn defs_of(table: &str) -> &'static [Def] {
    match table {
        "tree" => &TREE_COLUMNS,
        "details" => &DETAILS_COLUMNS,
        "top-files" | "search" => &ENTRY_COLUMNS,
        "types" => &TYPE_COLUMNS,
        "owners" => &OWNER_COLUMNS,
        "ages" => &AGE_COLUMNS,
        "changes" => &CHANGE_COLUMNS,
        "duplicates" => &DUP_COLUMNS,
        "cleanup" => &CLEANUP_COLUMNS,
        _ => &[],
    }
}

/// Text formatting in the user's language and units.
pub struct Fmt<'a> {
    pub i: &'a I18n,
    pub s: &'a Settings,
}

impl Fmt<'_> {
    pub fn t(&self, id: &str) -> String {
        self.i.t(id)
    }
    pub fn size(&self, bytes: u64) -> String {
        fmt::size(bytes, self.s.unit, usize::from(self.s.decimals), |id| {
            self.i.logical(id)
        })
    }
    pub fn signed(&self, delta: i128) -> String {
        fmt::signed_size(delta, self.s.unit, usize::from(self.s.decimals), |id| {
            self.i.logical(id)
        })
    }
    /// A value of the active metric.
    pub fn value(&self, v: u64) -> String {
        match self.s.metric {
            Metric::FileCount => fmt::count(v),
            _ => self.size(v),
        }
    }
    pub fn owner(&self, owner: u32) -> String {
        if owner == storagemap_core::NO_OWNER {
            return self.i.logical("owner-unknown");
        }
        crate::platform::user_name(owner)
            .map(|n| self.i.v(&n))
            .unwrap_or_else(|| self.i.la("owner-id", &[("id", owner.to_string().into())]))
    }
    /// A file or folder name, cleaned of bidi controls.
    pub fn name(&self, tree: &Tree, id: NodeId) -> String {
        let node = tree.node(id);
        if node.flags.contains(Flags::SUMMARY) {
            return self.i.count("saved-small-files", node.files);
        }
        self.i.v(&tree.name(id))
    }
}

/// Columns for `defs`, with visibility from the settings and the sort shown.
fn columns(
    f: &Fmt<'_>,
    table: &str,
    defs: &[Def],
    sort: Option<(&str, bool)>,
    marks: bool,
) -> Vec<ColumnData> {
    defs.iter()
        .map(|d| ColumnData {
            key: d.key,
            title: if d.kind == 2 {
                String::new()
            } else {
                f.t(d.key)
            },
            width: d.width,
            kind: d.kind,
            end: d.end,
            sortable: sort.is_some() && d.kind != 2 && SortBy::from_key(d.key).is_some(),
            sort: match sort {
                Some((key, descending)) if key == d.key => {
                    if descending {
                        2
                    } else {
                        1
                    }
                }
                _ => 0,
            },
            visible: if d.kind == 2 {
                marks
            } else {
                !f.s.column_hidden(table, d.key)
            },
        })
        .collect()
}

fn entry_icon(tree: &Tree, id: NodeId) -> (&'static str, [u8; 3]) {
    let node = tree.node(id);
    if node.is_dir() {
        (glyph::FOLDER, FOLDER_COLOR)
    } else if node.kind == Kind::Symlink {
        (glyph::LINK, MUTED_COLOR)
    } else {
        let cat = Category::of_extension(&extension_of(tree.name_bytes(id)));
        (glyph::FILE, cat.color())
    }
}

fn type_label(f: &Fmt<'_>, tree: &Tree, id: NodeId) -> String {
    let node = tree.node(id);
    let ext = extension_of(tree.name_bytes(id));
    if node.kind == Kind::File && !ext.is_empty() {
        format!(".{ext}")
    } else {
        f.t(details::kind_label_id(node.kind))
    }
}

/// An entry of the shown scan as a row with only its lead cell filled.
fn entry_row(f: &Fmt<'_>, scan: &ScanView, id: NodeId) -> RowData {
    let (icon, color) = entry_icon(&scan.tree, id);
    RowData {
        id: id.0 as i32,
        icon,
        color,
        tone: if model::is_large(f.s, &scan.tree, id) {
            1
        } else {
            0
        },
        marked: scan.marked.contains(&id),
        selected: scan.selected == Some(id),
        entry: true,
        ..RowData::default()
    }
}

/// The folder tree pane.
pub fn tree(f: &Fmt<'_>, scan: &mut ScanView) -> Table {
    let metric = f.s.metric;
    tree_rows::refresh(scan, metric);
    let filtered = (scan.tree_filter != tree_rows::TreeFilter::All).then(|| scan.filtered.value());
    let tree = &scan.tree;
    let rows = tree_rows::rows(scan)
        .iter()
        .map(|r| {
            let value = |id: NodeId| match filtered {
                Some(v) => v[id.index()],
                None => tree.node(id).metric(metric),
            };
            let share = match tree.parent(r.id) {
                Some(p) if value(p) > 0 => value(r.id) as f64 / value(p) as f64,
                Some(_) => 0.0,
                None => 1.0,
            };
            RowData {
                cells: vec![
                    f.name(tree, r.id),
                    f.value(value(r.id)),
                    fmt::percent(share),
                ],
                share: share as f32,
                depth: i32::from(r.depth),
                expandable: r.has_children,
                expanded: r.expanded,
                ..entry_row(f, scan, r.id)
            }
        })
        .collect();
    Table {
        id: "tree",
        columns: columns(f, "tree", &TREE_COLUMNS, None, false),
        rows,
        ..Table::default()
    }
}

fn details_cells(f: &Fmt<'_>, tree: &Tree, id: NodeId) -> Vec<String> {
    let node = tree.node(id);
    vec![
        String::new(),
        f.name(tree, id),
        f.size(node.size),
        f.size(node.allocated),
        fmt::percent(tree.share_of_parent(id, f.s.metric)),
        fmt::count(node.files),
        fmt::count(node.dirs),
        fmt::date(node.modified),
        type_label(f, tree, id),
        fmt::date(node.accessed),
        fmt::date(node.created),
        details::attribute_letters(node.flags),
        f.owner(node.owner),
    ]
}

pub fn details(f: &Fmt<'_>, scan: &mut ScanView) -> Table {
    let sort = scan.details_sort;
    let (tree, focus) = (&scan.tree, scan.focus);
    let ids = scan
        .details_rows
        .get((focus, sort, scan.generation), || {
            details::sorted_children(tree, focus, sort)
        })
        .clone();
    let rows = ids
        .iter()
        .map(|&id| RowData {
            cells: details_cells(f, &scan.tree, id),
            share: scan.tree.share_of_parent(id, f.s.metric) as f32,
            ..entry_row(f, scan, id)
        })
        .collect();
    let sort_key = DETAILS_COLUMNS
        .iter()
        .find(|d| SortBy::from_key(d.key) == Some(sort.by))
        .map(|d| d.key)
        .unwrap_or("col-size");
    Table {
        id: "details",
        columns: columns(
            f,
            "details",
            &DETAILS_COLUMNS,
            Some((sort_key, sort.descending)),
            true,
        ),
        rows,
        empty: f.t("empty-folder"),
        ..Table::default()
    }
}

/// Path of the folder holding `id`, below the scanned folder.
fn folder_of(tree: &Tree, id: NodeId) -> String {
    tree.parent(id)
        .map(|p| model::relative_path(tree, p))
        .unwrap_or_default()
}

fn entry_cells(f: &Fmt<'_>, tree: &Tree, id: NodeId) -> Vec<String> {
    let node = tree.node(id);
    vec![
        String::new(),
        f.name(tree, id),
        f.value(node.metric(f.s.metric)),
        f.i.v(&folder_of(tree, id)),
        fmt::date(node.modified),
    ]
}

pub fn top_files(f: &Fmt<'_>, scan: &mut ScanView) -> Table {
    let ids = lists::top_files(scan, f.s.metric).to_vec();
    let rows = ids
        .iter()
        .map(|&id| RowData {
            cells: entry_cells(f, &scan.tree, id),
            ..entry_row(f, scan, id)
        })
        .collect();
    Table {
        id: "top-files",
        columns: columns(f, "top-files", &ENTRY_COLUMNS, None, true),
        rows,
        empty: f.t("empty-folder"),
        ..Table::default()
    }
}

fn summary_row(t: &mut Table, cells: Vec<String>, share: f64, color: Option<[u8; 3]>) -> RowData {
    RowData {
        id: t.push_ref(Ref::Summary),
        cells,
        share: share as f32,
        icon: if color.is_some() { glyph::FILE } else { "" },
        color: color.unwrap_or_default(),
        ..RowData::default()
    }
}

pub fn types(f: &Fmt<'_>, scan: &mut ScanView) -> Table {
    let metric = f.s.metric;
    if scan.by_owner {
        let stats = lists::owners(scan, metric).to_vec();
        let total: u64 = stats.iter().map(|s| s.metric(metric)).sum();
        let mut t = Table {
            id: "owners",
            columns: columns(f, "owners", &OWNER_COLUMNS, None, false),
            empty: f.t("empty-folder"),
            ..Table::default()
        };
        for s in &stats {
            let share = storagemap_core::ratio(s.metric(metric), total);
            let row = summary_row(
                &mut t,
                vec![
                    String::new(),
                    f.owner(s.owner),
                    f.value(s.metric(metric)),
                    fmt::percent(share),
                    fmt::count(s.files),
                ],
                share,
                None,
            );
            t.rows.push(row);
        }
        return t;
    }
    let stats = lists::types(scan, metric).to_vec();
    let total: u64 = stats.iter().map(|s| s.metric(metric)).sum();
    let mut t = Table {
        id: "types",
        columns: columns(f, "types", &TYPE_COLUMNS, None, false),
        empty: f.t("empty-folder"),
        ..Table::default()
    };
    for s in &stats {
        let share = storagemap_core::ratio(s.metric(metric), total);
        let cat = Category::of_extension(&s.extension);
        let ext = if s.extension.is_empty() {
            f.t("no-extension")
        } else {
            format!(".{}", f.i.v(&s.extension))
        };
        let row = summary_row(
            &mut t,
            vec![
                String::new(),
                ext,
                f.t(cat.label_id()),
                f.value(s.metric(metric)),
                fmt::percent(share),
                fmt::count(s.files),
            ],
            share,
            Some(cat.color()),
        );
        t.rows.push(row);
    }
    t
}

pub fn ages(f: &Fmt<'_>, scan: &mut ScanView) -> Table {
    let metric = f.s.metric;
    let stats = *lists::ages(scan);
    let total: u64 = stats.iter().map(|s| lists::age_metric(s, metric)).sum();
    let mut t = Table {
        id: "ages",
        columns: columns(f, "ages", &AGE_COLUMNS, None, false),
        empty: f.t("empty-folder"),
        ..Table::default()
    };
    for (bucket, s) in AgeBucket::ALL.iter().zip(stats.iter()) {
        let value = lists::age_metric(s, metric);
        let share = storagemap_core::ratio(value, total);
        let row = summary_row(
            &mut t,
            vec![
                String::new(),
                f.t(lists::age_label_id(*bucket)),
                f.value(value),
                fmt::percent(share),
                fmt::count(s.files),
            ],
            share,
            None,
        );
        t.rows.push(row);
    }
    t
}

pub fn cleanup(f: &Fmt<'_>, scan: &mut ScanView) -> Table {
    let list = cleanup_model::suggestions(scan).to_vec();
    let mut t = Table {
        id: "cleanup",
        columns: columns(f, "cleanup", &CLEANUP_COLUMNS, None, false),
        empty: f.t("cleanup-none"),
        ..Table::default()
    };
    for (kind, size, count) in cleanup::totals(&list) {
        let (icon, title, _) = cleanup_model::label(kind);
        let id = t.push_ref(Ref::Heading);
        t.rows.push(RowData {
            id,
            cells: vec![String::new(), f.t(title), f.size(size)],
            icon,
            color: FOLDER_COLOR,
            header: true,
            ..RowData::default()
        });
        let open = scan.cleanup_expanded.contains(&kind);
        let shown = if open { count } else { cleanup_model::PREVIEW };
        for s in list.iter().filter(|s| s.kind == kind).take(shown) {
            let path = model::relative_path(&scan.tree, s.node);
            t.rows.push(RowData {
                cells: vec![String::new(), f.i.v(&path), f.size(s.size)],
                ..entry_row(f, scan, s.node)
            });
        }
        if count > cleanup_model::PREVIEW {
            let id = t.push_ref(Ref::CleanupMore(kind));
            let label = if open {
                f.t("cleanup-fewer")
            } else {
                f.i.ta("cleanup-all", &[("count", fmt::count(count as u64).into())])
            };
            t.rows.push(RowData {
                id,
                cells: vec![String::new(), label],
                tone: 4,
                ..RowData::default()
            });
        }
    }
    t
}

pub fn changes(f: &Fmt<'_>, scan: &mut ScanView) -> Table {
    let mut t = Table {
        id: "changes",
        columns: columns(f, "changes", &CHANGE_COLUMNS, None, true),
        ..Table::default()
    };
    let Some(cmp) = &scan.comparison else {
        t.empty = f.t("compare-none");
        return t;
    };
    t.empty = f.t("compare-unchanged");
    let (tree, focus) = (&scan.tree, scan.focus);
    let rows = scan
        .change_rows
        .get((focus, scan.generation, cmp.taken_at), || {
            changes::build_rows(tree, cmp, focus)
        })
        .clone();
    for row in rows {
        match row {
            changes::Row::Present(id, delta) => {
                let now = scan.tree.node(id).size;
                let before = match cmp.change(&scan.tree, id) {
                    Change::New => f.t("change-new"),
                    _ => f.size(u64::try_from(i128::from(now) - delta).unwrap_or(0)),
                };
                t.rows.push(RowData {
                    cells: vec![
                        String::new(),
                        f.name(&scan.tree, id),
                        before,
                        f.size(now),
                        f.signed(delta),
                    ],
                    tone: if delta > 0 { 2 } else { 3 },
                    ..entry_row(f, scan, id)
                });
            }
            changes::Row::Removed(index) => {
                let r = &cmp.removed[index];
                let name = r
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let id = t.push_ref(Ref::Removed(index));
                t.rows.push(RowData {
                    id,
                    cells: vec![
                        String::new(),
                        f.i.v(&name),
                        f.size(r.stats.size),
                        f.t("change-removed"),
                        f.signed(-i128::from(r.stats.size)),
                    ],
                    icon: if r.is_dir { glyph::FOLDER } else { glyph::FILE },
                    color: MUTED_COLOR,
                    tone: 5,
                    ..RowData::default()
                });
            }
        }
    }
    t
}

pub fn duplicates(f: &Fmt<'_>, scan: &ScanView) -> Table {
    let mut t = Table {
        id: "duplicates",
        columns: columns(f, "duplicates", &DUP_COLUMNS, None, true),
        ..Table::default()
    };
    let DupState::Done(found) = &scan.duplicates else {
        t.empty = f.t("dup-hint");
        return t;
    };
    t.empty = f.t("dup-none-hint");
    let tree = &scan.tree;
    let (rows, _) = duplicates::rows(tree, &found.groups);
    for row in rows {
        match row {
            DupRow::Group(index) => {
                let g = &found.groups[index];
                let copies = duplicates::live(tree, g).len() as u64;
                let mut text = format!(
                    "{} · {} · {}",
                    f.i.count("dup-copies", copies),
                    f.i.la("dup-each", &[("size", f.size(g.size).into())]),
                    f.i.la(
                        "dup-reclaimable",
                        &[(
                            "size",
                            f.size(g.size.saturating_mul(copies.saturating_sub(1)))
                                .into()
                        )]
                    ),
                );
                if let Some(digest) = &g.sha256 {
                    text.push_str(&format!(" · SHA-256 {}…", &core_dup::hex(digest)[..12]));
                }
                let id = t.push_ref(Ref::Heading);
                t.rows.push(RowData {
                    id,
                    cells: vec![String::new(), text],
                    header: true,
                    ..RowData::default()
                });
            }
            DupRow::File(id) => {
                let marked = found.marked.contains(&id);
                t.rows.push(RowData {
                    cells: vec![
                        String::new(),
                        f.i.v(&model::relative_path(tree, id)),
                        f.size(tree.node(id).size),
                        fmt::date(tree.node(id).modified),
                    ],
                    marked,
                    tone: if marked { 4 } else { 0 },
                    ..entry_row(f, scan, id)
                });
            }
        }
    }
    t
}

pub fn search(f: &Fmt<'_>, scan: &ScanView, hits: &[Hit], others: &[&ScanView]) -> Table {
    let mut t = Table {
        id: "search",
        columns: columns(f, "search", &ENTRY_COLUMNS, None, true),
        empty: f.t("search-empty"),
        ..Table::default()
    };
    for hit in hits {
        match hit.tab {
            None => t.rows.push(RowData {
                cells: entry_cells(f, &scan.tree, hit.id),
                ..entry_row(f, scan, hit.id)
            }),
            Some(tab) => {
                let Some(other) = others.get(tab) else {
                    continue;
                };
                let (icon, color) = entry_icon(&other.tree, hit.id);
                let mut cells = entry_cells(f, &other.tree, hit.id);
                cells[3] = f.i.v(&other.tree.path(hit.id).to_string_lossy());
                let id = t.push_ref(Ref::Other(tab, hit.id));
                t.rows.push(RowData {
                    id,
                    cells,
                    icon,
                    color,
                    tone: 4,
                    ..RowData::default()
                });
            }
        }
    }
    if !hits.is_empty() {
        t.summary = f.i.count("search-results", hits.len() as u64);
    }
    t
}

/// Columns up to this index (mark box, name) never move.
pub fn fixed_columns(table: &str) -> usize {
    if table == "tree" { 0 } else { 1 }
}

/// Applies the saved column order of the table to its columns and cells.
pub fn arrange(t: &mut Table, s: &Settings) {
    let Some(saved) = s.column_order.get(t.id) else {
        return;
    };
    let n = t.columns.len();
    let fixed = fixed_columns(t.id).min(n.saturating_sub(1));
    let mut order: Vec<usize> = (0..=fixed).collect();
    for key in saved {
        if let Some(i) = t.columns.iter().position(|c| c.key == key)
            && i > fixed
            && !order.contains(&i)
        {
            order.push(i);
        }
    }
    for i in 0..n {
        if !order.contains(&i) {
            order.push(i);
        }
    }
    if order.iter().enumerate().all(|(a, &b)| a == b) {
        return;
    }
    t.columns = order.iter().map(|&i| t.columns[i].clone()).collect();
    for r in &mut t.rows {
        r.cells = order
            .iter()
            .map(|&i| r.cells.get(i).cloned().unwrap_or_default())
            .collect();
    }
}

/// The column keys of `columns` after moving `key` one place earlier or
/// later, for the settings; `None` when it cannot move that way.
pub fn moved(
    table: &str,
    columns: &[ColumnData],
    key: &str,
    earlier: bool,
) -> Option<Vec<&'static str>> {
    let fixed = fixed_columns(table);
    let at = columns.iter().position(|c| c.key == key)?;
    let to = if earlier { at.checked_sub(1)? } else { at + 1 };
    if at <= fixed || to <= fixed || to >= columns.len() {
        return None;
    }
    let mut keys: Vec<&'static str> = columns.iter().map(|c| c.key).collect();
    keys.swap(at, to);
    Some(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(key: &'static str) -> ColumnData {
        ColumnData {
            key,
            title: key.into(),
            width: 0.0,
            kind: 0,
            end: false,
            sortable: false,
            sort: 0,
            visible: true,
        }
    }

    #[test]
    fn saved_order_moves_columns_and_cells_but_not_the_name() {
        let mut settings = Settings::default();
        settings.column_order.insert(
            "top-files".into(),
            vec!["col-modified".into(), "col-name".into()],
        );
        let mut t = Table {
            id: "top-files",
            columns: vec![
                col("col-mark"),
                col("col-name"),
                col("col-size"),
                col("col-modified"),
            ],
            rows: vec![RowData {
                cells: vec!["".into(), "a.txt".into(), "1 KB".into(), "2026".into()],
                ..RowData::default()
            }],
            ..Table::default()
        };
        arrange(&mut t, &settings);
        let keys: Vec<_> = t.columns.iter().map(|c| c.key).collect();
        assert_eq!(keys, ["col-mark", "col-name", "col-modified", "col-size"]);
        assert_eq!(t.rows[0].cells, ["", "a.txt", "2026", "1 KB"]);

        assert_eq!(
            moved("top-files", &t.columns, "col-size", true),
            Some(vec!["col-mark", "col-name", "col-size", "col-modified"])
        );
        assert_eq!(
            moved("top-files", &t.columns, "col-modified", true),
            None,
            "cannot pass the name"
        );
        assert_eq!(
            moved("top-files", &t.columns, "col-name", false),
            None,
            "the name stays"
        );
    }

    #[test]
    fn row_ids_round_trip() {
        let refs = [Ref::Heading, Ref::Removed(3)];
        assert_eq!(decode(5, &refs), Some(Target::Node(NodeId(5))));
        assert_eq!(decode(encode(1), &refs), Some(Target::Ref(Ref::Removed(3))));
        assert_eq!(decode(-2, &refs), None);
        assert_eq!(decode(encode(7), &refs), None);
    }
}
