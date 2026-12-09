//! Connects the app state to the Slint window: user actions arrive as
//! verbs through `S.act`, and after every change the `S` global is filled
//! again from the app state.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use slint::{
    Color, ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer,
    TimerMode, VecModel,
};
use storagemap_core::cleanup::CleanupKind;
use storagemap_core::duplicates::Keep;
use storagemap_core::export::{self, Include};
use storagemap_core::formats::Format;
use storagemap_core::search::Entries;
use storagemap_core::volumes::VolumeKind;
use storagemap_core::{Metric, NodeId};

use crate::app::{Action, App, BulkRequest};
use crate::filetype::Category;
use crate::fmt;
use crate::glyph;
use crate::i18n::{I18n, Lang};
use crate::model::chart::{self, Style};
use crate::model::duplicates::{self as dups, Op, State as DupState};
use crate::model::search::{self, Attribute, Modified, SavedSearch};
use crate::model::treemap;
use crate::model::{ScanView, Tab, tree_rows};
use crate::rows::{self, ColumnData, Fmt, Ref, RowData, Target};
use crate::settings::{self, Theme as ThemeChoice};
use crate::ui::{
    AppWindow, Column, Crumb, Locale, Recent, S, ScanTab, Shortcut, Slice, Swatch, TableRow, Theme,
    TileLabel, Volume,
};
use crate::wake::Waker;

/// Pages of the views pane, in tab order.
const PAGES: [Tab; 10] = [
    Tab::Treemap,
    Tab::Chart,
    Tab::Details,
    Tab::TopFiles,
    Tab::Types,
    Tab::Cleanup,
    Tab::Ages,
    Tab::Changes,
    Tab::Duplicates,
    Tab::Search,
];
const METRICS: [Metric; 3] = [Metric::Size, Metric::Allocated, Metric::FileCount];
const SCALES: [f32; 8] = [0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0];
const EXPORT_DEPTHS: [Option<u8>; 5] = [Some(1), Some(2), Some(3), Some(5), None];
const EXPORT_COLUMN_TITLES: [&str; 8] = [
    "col-path",
    "col-type",
    "col-size",
    "col-allocated",
    "col-files",
    "col-folders",
    "col-percent",
    "col-modified",
];
/// Base font size at 100 % scale, in logical pixels.
const BASE_FONT: f32 = 13.0;
/// How often the window refreshes while work runs in the background.
const BUSY_REFRESH: Duration = crate::scan_job::PROGRESS_REFRESH;

thread_local! {
    /// The bridge of the window on this (the UI) thread, for wake-ups from
    /// worker threads.
    static CURRENT: RefCell<Option<Rc<RefCell<Bridge>>>> = const { RefCell::new(None) };
}

/// A table model the window keeps, updated only when its rows change.
struct Synced<T: Clone + 'static, D: PartialEq> {
    model: Rc<VecModel<T>>,
    last: Option<D>,
}

impl<T: Clone + 'static, D: PartialEq> Synced<T, D> {
    fn new() -> Self {
        Synced {
            model: Rc::new(VecModel::default()),
            last: None,
        }
    }

    fn model(&self) -> ModelRc<T> {
        ModelRc::from(self.model.clone())
    }

    /// Replaces the rows when `data` differs from what is shown.
    fn sync(&mut self, data: D, convert: impl FnOnce(&D) -> Vec<T>) {
        if self.last.as_ref() != Some(&data) {
            self.model.set_vec(convert(&data));
            self.last = Some(data);
        }
    }
}

pub struct Bridge {
    pub app: App,
    window: slint::Weak<AppWindow>,
    /// Translations for the window's labels (`Locale.lookup`).
    labels: Rc<RefCell<I18n>>,
    lang: Lang,
    rev: i32,
    tree_refs: Vec<Ref>,
    list_refs: Vec<Ref>,
    tree_columns: Synced<Column, Vec<ColumnData>>,
    tree_rows: Synced<TableRow, Vec<RowData>>,
    list_columns: Synced<Column, Vec<ColumnData>>,
    list_rows: Synced<TableRow, Vec<RowData>>,
    /// The list table's settings id, for its column menu.
    list_table: &'static str,
    /// Treemap size in physical pixels, and physical pixels per logical one.
    treemap_size: [u32; 2],
    treemap_scale: f32,
    /// The layout key whose image the window shows.
    treemap_shown: Option<treemap::Key>,
    settings_path: Option<PathBuf>,
    /// The settings as last written, to save only on change.
    saved_settings: String,
    _timer: Timer,
}

/// Wakes the UI thread from a worker: picks up results and refreshes.
pub fn waker() -> Waker {
    Waker::new(|| {
        let _ = slint::invoke_from_event_loop(|| {
            CURRENT.with(|c| {
                if let Some(bridge) = c.borrow().as_ref()
                    && let Ok(mut b) = bridge.try_borrow_mut()
                {
                    b.app.tick();
                    b.present();
                }
            });
        });
    })
}

/// Builds the bridge, wires the window's callbacks and shows the state.
pub fn install(ui: &AppWindow, app: App, settings_path: Option<PathBuf>) -> Rc<RefCell<Bridge>> {
    let lang = app.settings.effective_lang();
    let labels = Rc::new(RefCell::new(I18n::new(lang)));
    let saved_settings = serde_json::to_string(&app.settings).unwrap_or_default();
    let bridge = Rc::new(RefCell::new(Bridge {
        app,
        window: ui.as_weak(),
        labels: labels.clone(),
        lang,
        rev: 0,
        tree_refs: Vec::new(),
        list_refs: Vec::new(),
        tree_columns: Synced::new(),
        tree_rows: Synced::new(),
        list_columns: Synced::new(),
        list_rows: Synced::new(),
        list_table: "details",
        treemap_size: [0, 0],
        treemap_scale: 1.0,
        treemap_shown: None,
        settings_path,
        saved_settings,
        _timer: Timer::default(),
    }));
    CURRENT.with(|c| *c.borrow_mut() = Some(bridge.clone()));

    ui.global::<Locale>()
        .on_lookup(move |key, _rev| SharedString::from(labels.borrow().t(&key)));
    {
        let b = bridge.borrow();
        let s = ui.global::<S>();
        s.set_tree_columns(b.tree_columns.model());
        s.set_tree_rows(b.tree_rows.model());
        s.set_list_columns(b.list_columns.model());
        s.set_list_rows(b.list_rows.model());
    }

    let weak = Rc::downgrade(&bridge);
    ui.global::<S>().on_act(move |verb, id, arg| {
        if let Some(bridge) = weak.upgrade() {
            let mut b = bridge.borrow_mut();
            b.act(&verb, id, &arg);
            b.app.tick();
            b.present();
        }
    });
    let weak = Rc::downgrade(&bridge);
    ui.global::<S>().on_treemap_resized(move |w, h, scale| {
        if let Some(bridge) = weak.upgrade() {
            let mut b = bridge.borrow_mut();
            b.treemap_size = [w.max(0) as u32, h.max(0) as u32];
            b.treemap_scale = scale.max(0.1);
            b.present();
        }
    });
    let weak = Rc::downgrade(&bridge);
    ui.global::<S>().on_treemap_pointer(move |kind, x, y| {
        if let Some(bridge) = weak.upgrade() {
            bridge.borrow_mut().treemap_pointer(&kind, x, y);
        }
    });
    let weak = Rc::downgrade(&bridge);
    ui.on_close_requested(move || {
        if let Some(bridge) = weak.upgrade() {
            let mut b = bridge.borrow_mut();
            b.app.window.close = true;
            b.present();
        }
    });
    // Only a drag carrying a folder is accepted.
    ui.global::<S>()
        .on_can_drop(|data| dropped_folder(&data).is_some());
    let weak = Rc::downgrade(&bridge);
    ui.global::<S>().on_dropped(move |data| {
        if let Some(bridge) = weak.upgrade()
            && let Some(dir) = dropped_folder(&data)
        {
            let mut b = bridge.borrow_mut();
            b.app.dropped(dir);
            b.app.tick();
            b.present();
        }
    });

    // While work runs in the background, refresh progress regularly.
    let weak = Rc::downgrade(&bridge);
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, BUSY_REFRESH, move || {
        if let Some(bridge) = weak.upgrade()
            && let Ok(mut b) = bridge.try_borrow_mut()
            && (b.app.busy() || b.app.volume_refresh_due())
        {
            b.app.tick();
            b.present();
        }
    });
    bridge.borrow_mut()._timer = timer;

    {
        let mut b = bridge.borrow_mut();
        b.app.tick();
        b.present();
    }
    bridge
}

impl Bridge {
    fn fmt(&self) -> Fmt<'_> {
        Fmt {
            i: &self.app.i18n,
            s: &self.app.settings,
        }
    }

    /// The entry a row id, or -2 for the treemap tile under the pointer,
    /// stands for, in the shown scan.
    fn node(&self, id: i32) -> Option<NodeId> {
        let scan = self.app.scan.as_ref()?;
        let node = if id == -2 {
            scan.hovered?
        } else {
            match rows::decode(id, &self.list_refs)? {
                Target::Node(n) => n,
                Target::Ref(_) => return None,
            }
        };
        (node.index() < scan.tree.len()).then_some(node)
    }

    fn push(&mut self, action: Action) {
        self.app.actions.push(action);
    }

    fn with_scan(&mut self, f: impl FnOnce(&mut ScanView)) {
        if let Some(scan) = &mut self.app.scan {
            f(scan);
        }
    }

    /// Applies one user action from the window.
    fn act(&mut self, verb: &str, id: i32, arg: &str) {
        let index = usize::try_from(id).ok();
        let on = id != 0;
        match verb {
            // Navigation and scanning.
            "pick-folder" => self.push(Action::PickFolder),
            "scan" if !arg.is_empty() => self.push(Action::StartScan(PathBuf::from(arg))),
            "scan" => {
                if let Some(n) = self.node(id) {
                    self.push(Action::ScanSubtree(n));
                }
            }
            "rescan" => self.push(Action::Rescan),
            "stop" => self.push(Action::Stop),
            "home" => self.push(Action::Home),
            "up" => self.push(Action::Up),
            "tab" => {
                if let Some(i) = index {
                    self.push(Action::SwitchTab(i));
                }
            }
            "close-tab" => {
                if let Some(i) = index {
                    self.push(Action::CloseTab(i));
                }
            }
            "open-snapshot" => self.push(Action::BrowseOpenSnapshot),
            "save-snapshot" => self.push(Action::SaveSnapshot),
            "metric" => {
                if let Some(&m) = index.and_then(|i| METRICS.get(i)) {
                    self.app.settings.metric = m;
                }
            }
            "page" => {
                if let Some(&tab) = index.and_then(|i| PAGES.get(i)) {
                    self.with_scan(|s| s.tab = tab);
                }
            }

            // Entries: tree, lists, treemap, chart and breadcrumbs.
            "focus" => {
                if let Some(n) = self.node(id) {
                    self.push(Action::Focus(n));
                }
            }
            "tree-select" => {
                if let Some(n) = self.node(id) {
                    self.push(Action::Focus(n));
                }
            }
            "toggle" => {
                if let Some(n) = self.node(id) {
                    self.with_scan(|s| s.toggle(n));
                }
            }
            "expand" | "collapse" => {
                if let Some(n) = self.node(id) {
                    self.with_scan(|s| s.set_expanded(n, verb == "expand"));
                }
            }
            "collapse-all" => self.with_scan(ScanView::collapse_all),
            "list-select" => self.list_select(id),
            "list-open" => self.list_open(id),
            "list-mark" => self.list_mark(id),
            "mark" => {
                if let Some(n) = self.node(id) {
                    self.push(Action::ToggleMark(n));
                }
            }
            "clear-marks" => self.push(Action::ClearMarks),
            "open" => {
                if let Some(n) = self.node(id) {
                    self.push(Action::Open(n));
                }
            }
            "reveal" => {
                if let Some(n) = self.node(id) {
                    self.push(Action::Reveal(n));
                }
            }
            "copy" => {
                if let Some(n) = self.node(id) {
                    self.push(Action::CopyPath(n));
                }
            }
            "trash" => {
                if let Some(n) = self.node(id) {
                    self.push(Action::AskTrash(n));
                }
            }
            "group-expand" | "group-collapse" => self.list_select(id),
            "sort" => {
                if let Some(by) = crate::model::details::SortBy::from_key(arg) {
                    self.with_scan(|s| {
                        let sort = &mut s.details_sort;
                        if sort.by == by {
                            sort.descending = !sort.descending;
                        } else {
                            sort.by = by;
                            sort.descending = !matches!(
                                by,
                                crate::model::details::SortBy::Name
                                    | crate::model::details::SortBy::Type
                            );
                        }
                    });
                }
            }
            "tree-sort" => {}
            "column-toggle" | "column-reset" | "column-earlier" | "column-later" => {
                self.column_action(verb, arg)
            }
            "tree-filter" => {
                if let (Some(i), Some(scan)) = (index, self.app.scan.as_mut()) {
                    let tree = &scan.tree;
                    let owners = scan
                        .all_owners
                        .get(scan.generation, || tree_rows::known_owners(tree))
                        .clone();
                    if let Some(&f) = tree_rows::filter_choices(&owners).get(i) {
                        scan.tree_filter = f;
                    }
                }
            }

            // Bulk actions on marked entries.
            "bulk-move" => self.push(Action::Bulk(BulkRequest::MoveTo)),
            "bulk-copy" => self.push(Action::Bulk(BulkRequest::CopyTo)),
            "bulk-zip" => self.push(Action::Bulk(BulkRequest::Zip)),
            "bulk-rename" => self.push(Action::Bulk(BulkRequest::Rename)),
            "bulk-trash" => self.push(Action::Bulk(BulkRequest::Trash)),
            "rename-changed" => self.rename_changed(),
            "rename-apply" => {
                if let Some(mut dialog) = self.app.rename.take() {
                    let plans = dialog.runnable();
                    if !plans.is_empty() {
                        self.push(Action::RunBulkRename(plans));
                    }
                }
            }

            // Confirmations.
            "dialog-cancel" => self.cancel_dialog(),
            "dialog-confirm" => self.confirm_dialog(),

            // Export.
            "export" => self.push(Action::ExportCsv),
            "export-save" => self.push(Action::ConfirmExport),
            "export-copy" => self.push(Action::CopyReport),
            "export-format" => {
                if let Some(&f) = index.and_then(|i| Format::ALL.get(i)) {
                    self.app.settings.export_format = f;
                }
            }
            "export-depth" => {
                if let Some(&d) = index.and_then(|i| EXPORT_DEPTHS.get(i)) {
                    self.app.settings.export_depth = d;
                }
            }
            "export-include" => {
                if let Some(&inc) = index.and_then(|i| Include::ALL.get(i)) {
                    self.app.settings.export_include = inc;
                }
            }
            "export-readable" => self.app.settings.export_readable = on,
            "export-column" => {
                // Index 0 (the path) is always written.
                if let Some(c) = index.filter(|&c| c > 0 && c < export::COLUMN_KEYS.len()) {
                    let cols = &mut self.app.settings.export_columns;
                    if cols.is_empty() {
                        *cols = (0..export::COLUMN_KEYS.len()).collect();
                    }
                    if let Some(at) = cols.iter().position(|&x| x == c) {
                        cols.remove(at);
                    } else {
                        cols.push(c);
                        cols.sort_unstable();
                    }
                }
            }

            // Treemap, chart, types.
            "chart-style" => self.push(Action::SetChartStyle(if id == 1 {
                Style::Bars
            } else {
                Style::Donut
            })),
            "by-owner" => self.with_scan(|s| s.by_owner = id == 1),

            // Search.
            "search" => {
                let text = arg.to_owned();
                self.with_scan(|s| {
                    s.search_query = text;
                    s.search_edited = Some(std::time::Instant::now());
                    s.tab = Tab::Search;
                });
            }
            "search-mark-all" => {
                if let Some(scan) = &self.app.scan {
                    // Only this scan's hits: marks act on the shown tab.
                    let ids: Vec<NodeId> = scan
                        .search_results()
                        .iter()
                        .filter(|h| h.tab.is_none())
                        .map(|h| h.id)
                        .collect();
                    self.push(Action::MarkAll(ids));
                }
            }
            "search-export" => self.push(Action::ExportSearch),
            "search-copy" => self.push(Action::CopySearch),
            "toggle-filters" => self.with_scan(|s| s.show_search_filters = !s.show_search_filters),
            "clear-filters" => self.with_scan(|s| s.search_filters = search::Filters::default()),
            "search-all-tabs" => self.with_scan(|s| s.search_all_tabs = on),
            "filter-entries" | "filter-type" | "filter-size" | "filter-age"
            | "filter-attribute" | "filter-owner" => {
                if let Some(i) = index {
                    self.set_filter(verb, i);
                }
            }
            "save-search" => self.save_search(),
            "load-search" => {
                if let Some(saved) = index.and_then(|i| self.app.settings.saved_searches.get(i)) {
                    let saved = saved.clone();
                    self.with_scan(|s| {
                        s.search_query = saved.text;
                        s.search_filters = saved.filters;
                        s.tab = Tab::Search;
                    });
                }
            }
            "delete-search" => {
                if let Some(i) = index {
                    self.push(Action::DeleteSavedSearch(i));
                }
            }

            // Changes.
            "compare-browse" => self.push(Action::BrowseSnapshot),
            "compare-clear" => self.push(Action::ClearComparison),
            "compare-index" => {
                if let Some(file) = index.and_then(|i| {
                    self.app
                        .scan
                        .as_ref()
                        .and_then(|s| s.snapshots.get(i))
                        .map(|s| s.file.clone())
                }) {
                    self.push(Action::CompareWith(file));
                }
            }

            // Duplicates.
            "dup-find" => self.find_duplicates(),
            "dup-stop" => {
                if let Some(scan) = &self.app.scan {
                    dups::cancel(scan);
                }
            }
            "dup-size" => {
                if let Some(&size) = index.and_then(|i| dups::MIN_SIZES.get(i)) {
                    self.push(Action::SetDuplicateMinSize(size));
                }
            }
            "dup-sha" => self.push(Action::SetDuplicateSha256(on)),
            "dup-rule" => {
                if let Some(&rule) = index.and_then(|i| Keep::ALL.get(i))
                    && let Some(scan) = &mut self.app.scan
                    && let DupState::Done(found) = &mut scan.duplicates
                {
                    found.rule = rule;
                }
            }
            "dup-mark" => {
                if let Some(scan) = &mut self.app.scan
                    && let DupState::Done(found) = &mut scan.duplicates
                {
                    dups::mark_others(&scan.tree, found);
                }
            }
            "dup-trash" => self.ask_duplicates(Op::Trash),
            "dup-hardlink" => self.ask_duplicates(Op::HardLink),
            "dup-export" => self.push(Action::ExportDuplicates),

            // Settings.
            "settings" => self.push(Action::OpenSettings),
            "set-language" => {
                let lang = index
                    .and_then(|i| i.checked_sub(1))
                    .and_then(|i| Lang::ALL.get(i).copied());
                self.push(Action::SetLang(lang));
            }
            "set-theme" => {
                if let Some(&t) = index.and_then(|i| ThemeChoice::ALL.get(i)) {
                    self.app.settings.theme = t;
                }
            }
            "set-scale" => {
                if let Some(&s) = index.and_then(|i| SCALES.get(i)) {
                    self.app.settings.ui_scale = s;
                }
            }
            "zoom" => {
                let at = scale_index(self.app.settings.ui_scale);
                let next = match id {
                    1 => (at + 1).min(SCALES.len() - 1),
                    -1 => at.saturating_sub(1),
                    _ => scale_index(1.0),
                };
                self.app.settings.ui_scale = SCALES[next];
            }
            "set-unit" => {
                if let Some(&u) = index.and_then(|i| fmt::Unit::ALL.get(i)) {
                    self.app.settings.unit = u;
                }
            }
            "set-decimals" => self.app.settings.decimals = id.clamp(0, 3) as u8,
            "set-highlight-large" => self.app.settings.highlight_large = on,
            "set-treemap-depth" => {
                self.app.settings.treemap_depth =
                    id.clamp(1, i32::from(settings::MAX_TREEMAP_DEPTH)) as u8
            }
            "set-treemap-files" => self.app.settings.treemap_files = on,
            "set-treemap-labels" => self.app.settings.treemap_labels = on,
            "set-cross-fs" => self.app.settings.cross_filesystems = on,
            "set-prefer-mft" => self.app.settings.prefer_mft = on,
            "set-auto-snapshot" => self.app.settings.auto_snapshot = on,
            "set-excludes" => self.app.settings.scan_filter.exclude = lines(arg),
            "set-includes" => self.app.settings.scan_filter.include_files = lines(arg),
            "set-check-updates" => self.app.settings.check_updates = on,
            "integrate" => self.push(Action::Integrate(on)),
            "run-as-admin" => self.push(Action::RunAsAdmin),
            "open-repo" => self.push(Action::OpenUrl(format!(
                "https://github.com/{}",
                crate::update::REPO
            ))),
            "open-issues" => self.push(Action::OpenUrl(format!(
                "https://github.com/{}/issues",
                crate::update::REPO
            ))),

            // Updates.
            "update-check" => self.push(Action::CheckUpdates),
            "update-install" => self.push(Action::InstallUpdate),
            "update-dismiss" => self.push(Action::DismissUpdate),
            "update-notes" => self.push(Action::ShowReleaseNotes(true)),
            "update-restart" => self.push(Action::RestartApp),
            "update-skip" => {
                if let Some(r) = self.app.updater.available() {
                    let version = r.version.to_string();
                    self.push(Action::SkipUpdate(version));
                }
            }
            other => tracing::debug!(verb = other, "unknown UI action"),
        }
    }

    fn list_select(&mut self, id: i32) {
        match rows::decode(id, &self.list_refs) {
            Some(Target::Node(n)) => self.push(Action::Select(n)),
            Some(Target::Ref(Ref::CleanupMore(kind))) => self.toggle_cleanup(kind),
            _ => {}
        }
    }

    fn toggle_cleanup(&mut self, kind: CleanupKind) {
        self.with_scan(|s| {
            if !s.cleanup_expanded.remove(&kind) {
                s.cleanup_expanded.insert(kind);
            }
        });
    }

    fn list_open(&mut self, id: i32) {
        match rows::decode(id, &self.list_refs) {
            Some(Target::Node(n)) => self.push(Action::Focus(n)),
            Some(Target::Ref(Ref::Other(tab, n))) => {
                // A hit in another tab: go there and show it.
                let others: Vec<&ScanView> = self.app.parked.iter().collect();
                if let Some(other) = others.get(tab) {
                    let root = other.tree.root_path().to_path_buf();
                    let path = other.tree.path(n);
                    self.push(Action::RevealInTab { root, path });
                }
            }
            Some(Target::Ref(Ref::CleanupMore(kind))) => self.toggle_cleanup(kind),
            _ => {}
        }
    }

    fn list_mark(&mut self, id: i32) {
        let Some(n) = self.node(id) else { return };
        let on_duplicates = self
            .app
            .scan
            .as_ref()
            .is_some_and(|s| s.tab == Tab::Duplicates);
        if on_duplicates {
            if let Some(scan) = &mut self.app.scan
                && let DupState::Done(found) = &mut scan.duplicates
                && !found.marked.remove(&n)
            {
                found.marked.insert(n);
            }
        } else {
            self.push(Action::ToggleMark(n));
        }
    }

    /// "toggle" or "reset" from a table header's column menu. `arg` is
    /// "tree:<key>" or "list:<key>".
    fn column_action(&mut self, verb: &str, arg: &str) {
        let (which, key) = arg.split_once(':').unwrap_or((arg, ""));
        let (table, shown) = if which == "tree" {
            ("tree", &self.tree_columns.last)
        } else {
            (self.list_table, &self.list_columns.last)
        };
        match verb {
            "column-reset" => self.push(Action::ResetColumns(table)),
            "column-earlier" | "column-later" => {
                let keys = shown
                    .as_deref()
                    .and_then(|cols| rows::moved(table, cols, key, verb == "column-earlier"));
                if let Some(keys) = keys {
                    self.push(Action::SetColumnOrder(table, keys));
                }
            }
            _ => {
                let defs = rows::defs_of(table);
                // The leading columns always stay on, like the menu shows.
                let fixed = rows::fixed_columns(table);
                if let Some(i) = defs.iter().position(|d| d.key == key)
                    && i > fixed
                {
                    self.push(Action::ToggleColumn(table, defs[i].key));
                }
            }
        }
    }

    fn set_filter(&mut self, verb: &str, i: usize) {
        let owners = self.known_owners();
        self.with_scan(|s| {
            let f = &mut s.search_filters;
            match verb {
                "filter-entries" => {
                    if let Some(&e) = search::ENTRY_CHOICES.get(i) {
                        f.entries = e;
                    }
                }
                "filter-type" => {
                    f.category = i.checked_sub(1).and_then(|c| Category::ALL.get(c).copied())
                }
                "filter-size" => {
                    if let Some(&(min, max)) = search::size_choices().get(i) {
                        (f.min_size, f.max_size) = (min, max);
                    }
                }
                "filter-age" => {
                    if let Some(&m) = Modified::PRESETS.get(i) {
                        f.modified = m;
                    }
                }
                "filter-attribute" => {
                    f.attribute = i
                        .checked_sub(1)
                        .and_then(|a| Attribute::ALL.get(a).copied());
                }
                _ => f.owner = i.checked_sub(1).and_then(|o| owners.get(o).copied()),
            }
        });
    }

    fn known_owners(&mut self) -> Vec<u32> {
        let Some(scan) = &mut self.app.scan else {
            return Vec::new();
        };
        let tree = &scan.tree;
        scan.all_owners
            .get(scan.generation, || tree_rows::known_owners(tree))
            .clone()
    }

    fn save_search(&mut self) {
        let Some(scan) = &self.app.scan else { return };
        let text = scan.search_query.trim().to_owned();
        if text.is_empty() && scan.search_filters.is_empty() {
            return;
        }
        let name = if text.is_empty() {
            self.app.i18n.logical("search-filters")
        } else {
            text.clone()
        };
        let saved = SavedSearch {
            name,
            text,
            filters: scan.search_filters.clone(),
        };
        self.push(Action::SaveSearch(saved));
    }

    fn find_duplicates(&mut self) {
        let (min, sha) = (
            self.app.settings.duplicate_min_size,
            self.app.settings.duplicate_sha256,
        );
        let waker = self.app.waker.clone();
        let Some(scan) = &mut self.app.scan else {
            return;
        };
        if scan.saved_at.is_some() {
            let text = self.app.i18n.t("saved-read-only");
            self.app.notify(text, true);
            return;
        }
        if let Err(e) = dups::start_search(scan, min, sha, &waker) {
            let text = self.app.i18n.v(&e.to_string());
            self.app.notify(text, true);
        }
    }

    fn ask_duplicates(&mut self, op: Op) {
        let Some(scan) = &mut self.app.scan else {
            return;
        };
        let DupState::Done(found) = &mut scan.duplicates else {
            return;
        };
        let changes = dups::plan(&scan.tree, &found.groups, &found.marked);
        if changes.is_empty() {
            return;
        }
        found.confirm = Some((op, changes));
        self.app.confirm_duplicates = true;
    }

    fn rename_changed(&mut self) {
        let Some(ui) = self.window.upgrade() else {
            return;
        };
        let s = ui.global::<S>();
        if let Some(dialog) = &mut self.app.rename {
            dialog.rule.find = s.get_rename_find().to_string();
            dialog.rule.replace = s.get_rename_replace().to_string();
        }
    }

    fn cancel_dialog(&mut self) {
        let app = &mut self.app;
        app.confirm_trash = None;
        app.confirm_empty = None;
        app.confirm_bulk_trash = false;
        app.rename = None;
        app.show_export = false;
        app.show_release_notes = false;
        app.show_settings = false;
        if app.confirm_duplicates {
            app.confirm_duplicates = false;
            if let Some(scan) = &mut app.scan
                && let DupState::Done(found) = &mut scan.duplicates
            {
                found.confirm = None;
            }
        }
    }

    fn confirm_dialog(&mut self) {
        let app = &mut self.app;
        if app.confirm_trash.is_some() {
            app.actions.push(Action::ConfirmTrash);
        } else if app.confirm_empty.is_some() {
            app.actions.push(Action::ConfirmEmptyTrash);
        } else if app.confirm_bulk_trash {
            app.confirm_bulk_trash = false;
            app.actions.push(Action::RunBulkTrash);
        } else if app.confirm_duplicates {
            app.confirm_duplicates = false;
            let waker = app.waker.clone();
            if let Some(scan) = &mut app.scan
                && let DupState::Done(found) = &mut scan.duplicates
                && let Err(e) = dups::run_confirmed(found, &waker)
            {
                let text = app.i18n.v(&e.to_string());
                app.notify(text, true);
            }
        }
    }

    /// Pointer events on the treemap: hover outline and tooltip, select,
    /// open a folder.
    fn treemap_pointer(&mut self, kind: &str, x: f32, y: f32) {
        let scale = self.treemap_scale;
        let hit = self.app.scan.as_ref().and_then(|scan| {
            scan.treemap
                .hit(x * scale, y * scale)
                .map(|t| (t.id, t.rect))
        });
        let Some(ui) = self.window.upgrade() else {
            return;
        };
        let s = ui.global::<S>();
        match kind {
            "leave" => {
                s.set_hover_show(false);
                s.set_treemap_tip("".into());
                return;
            }
            "click" => {
                if let Some((id, _)) = hit {
                    self.push(Action::Select(id));
                    self.app.tick();
                    self.present();
                }
                return;
            }
            "open" => {
                if let Some((id, _)) = hit {
                    self.push(Action::Focus(id));
                    self.app.tick();
                    self.present();
                }
                return;
            }
            _ => {}
        }
        let previous = self.app.scan.as_ref().and_then(|s| s.hovered);
        if let Some(scan) = &mut self.app.scan {
            scan.hovered = hit.map(|(id, _)| id);
        }
        match hit {
            Some((id, r)) => {
                s.set_hover_show(true);
                s.set_hover_x(r.x / scale);
                s.set_hover_y(r.y / scale);
                s.set_hover_width(r.w / scale);
                s.set_hover_height(r.h / scale);
                if previous != Some(id) {
                    s.set_treemap_tip(self.tooltip(id).into());
                }
            }
            None => {
                s.set_hover_show(false);
                s.set_treemap_tip("".into());
            }
        }
    }

    fn tooltip(&self, id: NodeId) -> String {
        let Some(scan) = &self.app.scan else {
            return String::new();
        };
        let f = self.fmt();
        let tree = &scan.tree;
        let node = tree.node(id);
        let mut lines = vec![
            f.i.v(&crate::model::relative_path(tree, id)),
            format!(
                "{} · {}",
                f.size(node.size),
                fmt::percent(tree.share_of_parent(id, f.s.metric))
            ),
        ];
        if node.is_dir() {
            lines.push(format!(
                "{} · {}",
                f.i.count("files-count", node.files),
                f.i.count("folders-count", node.dirs)
            ));
        }
        lines.push(fmt::date(node.modified));
        lines.join("\n")
    }

    /// Fills the window from the app state.
    pub fn present(&mut self) {
        let Some(ui) = self.window.upgrade() else {
            return;
        };
        self.app.tick_requests(&ui);
        self.save_settings();
        self.sync_language(&ui);

        let s = ui.global::<S>();
        let theme = ui.global::<Theme>();
        theme.set_preference(match self.app.settings.theme {
            ThemeChoice::System => 0,
            ThemeChoice::Light => 1,
            ThemeChoice::Dark => 2,
        });
        theme.set_base(BASE_FONT * self.app.settings.ui_scale);

        self.present_start(&s);
        self.present_settings(&s);
        self.present_status(&s);
        self.present_dialogs(&s);
        self.present_scan(&ui, &s);
    }

    fn sync_language(&mut self, ui: &AppWindow) {
        let lang = self.app.settings.effective_lang();
        if lang != self.lang {
            self.lang = lang;
            *self.labels.borrow_mut() = I18n::new(lang);
            self.rev += 1;
        }
        let locale = ui.global::<Locale>();
        locale.set_rtl(self.app.i18n.is_rtl());
        locale.set_rev(self.rev);
    }

    /// Writes the settings when they changed. A failed write is reported
    /// once per change, not on every refresh.
    fn save_settings(&mut self) {
        let Ok(now) = serde_json::to_string(&self.app.settings) else {
            return;
        };
        if now == self.saved_settings {
            return;
        }
        self.saved_settings = now;
        if let Some(path) = &self.settings_path
            && let Err(e) = settings::save(path, &self.app.settings)
        {
            tracing::warn!(%e, "cannot save settings");
        }
    }

    fn present_start(&self, s: &S<'_>) {
        let f = self.fmt();
        let volumes: Vec<Volume> = self
            .app
            .volumes
            .iter()
            .map(|v| {
                let used = storagemap_core::ratio(v.used(), v.total);
                let name = if v.label.is_empty() {
                    v.mount.display().to_string()
                } else {
                    v.label.clone()
                };
                Volume {
                    path: v.mount.display().to_string().into(),
                    name: f.i.v(&name).into(),
                    detail: f
                        .i
                        .v(&format!("{} · {}", v.mount.display(), v.fs_type))
                        .into(),
                    icon: match v.kind {
                        VolumeKind::Removable => glyph::USB,
                        VolumeKind::Network => glyph::NETWORK,
                        VolumeKind::Optical => glyph::DISC,
                        VolumeKind::Ram => glyph::MEMORY,
                        _ => glyph::DRIVE,
                    }
                    .into(),
                    used: used as f32,
                    used_text: f
                        .i
                        .ta(
                            "volume-free",
                            &[
                                ("free", f.size(v.free).into()),
                                ("total", f.size(v.total).into()),
                            ],
                        )
                        .into(),
                    level: if used > 0.9 {
                        2
                    } else if used > 0.75 {
                        1
                    } else {
                        0
                    },
                }
            })
            .collect();
        s.set_volumes(model(volumes));
        s.set_discovering_volumes(self.app.discovering_volumes());
        let recent: Vec<Recent> = self
            .app
            .settings
            .recent
            .iter()
            .map(|p| Recent {
                path: p.display().to_string().into(),
                name: f
                    .i
                    .v(&p.file_name().map_or_else(
                        || p.display().to_string(),
                        |n| n.to_string_lossy().into_owned(),
                    ))
                    .into(),
            })
            .collect();
        s.set_recent(model(recent));
        s.set_version(env!("CARGO_PKG_VERSION").into());
        s.set_elevated(self.app.elevated);
        s.set_windows(crate::platform::ELEVATION_HELPS);
    }

    fn present_settings(&self, s: &S<'_>) {
        let (i, st) = (&self.app.i18n, &self.app.settings);
        let mut languages = vec![i.t("lang-system")];
        languages.extend(Lang::ALL.iter().map(|l| l.native_name().to_owned()));
        s.set_languages(strings(languages));
        s.set_language(
            st.lang
                .and_then(|l| Lang::ALL.iter().position(|&x| x == l))
                .map_or(0, |p| p as i32 + 1),
        );
        s.set_theme(
            ThemeChoice::ALL
                .iter()
                .position(|&t| t == st.theme)
                .unwrap_or(0) as i32,
        );
        s.set_scales(strings(
            SCALES
                .iter()
                .map(|x| format!("{:.0}%", x * 100.0))
                .collect(),
        ));
        s.set_scale(scale_index(st.ui_scale) as i32);
        s.set_units(strings(
            fmt::Unit::ALL.iter().map(|u| i.t(u.label_id())).collect(),
        ));
        s.set_unit(
            fmt::Unit::ALL
                .iter()
                .position(|&u| u == st.unit)
                .unwrap_or(0) as i32,
        );
        s.set_decimals(i32::from(st.decimals));
        s.set_highlight_large(st.highlight_large);
        s.set_treemap_depth(i32::from(st.treemap_depth));
        s.set_treemap_files(st.treemap_files);
        s.set_treemap_labels(st.treemap_labels);
        s.set_cross_fs(st.cross_filesystems);
        s.set_prefer_mft(st.prefer_mft);
        s.set_auto_snapshot(st.auto_snapshot);
        s.set_excludes(st.scan_filter.exclude.join("\n").into());
        s.set_includes(st.scan_filter.include_files.join("\n").into());
        s.set_check_updates(st.check_updates);
        s.set_metric(METRICS.iter().position(|&m| m == st.metric).unwrap_or(0) as i32);
        s.set_chart_style(i32::from(st.chart_style == Style::Bars));
        s.set_shortcuts(model(shortcuts(i)));

        // Export options.
        s.set_export_formats(strings(
            [
                "export-format-csv",
                "export-format-excel",
                "export-format-html",
                "export-format-json",
                "export-format-text",
            ]
            .iter()
            .map(|id| i.t(id))
            .collect(),
        ));
        s.set_export_format(
            Format::ALL
                .iter()
                .position(|&x| x == st.export_format)
                .unwrap_or(0) as i32,
        );
        s.set_export_depths(strings(
            EXPORT_DEPTHS
                .iter()
                .map(|d| match d {
                    Some(n) => i.ta("export-depth-levels", &[("count", u64::from(*n).into())]),
                    None => i.t("export-depth-all"),
                })
                .collect(),
        ));
        s.set_export_depth(
            EXPORT_DEPTHS
                .iter()
                .position(|&d| d == st.export_depth)
                .unwrap_or(0) as i32,
        );
        s.set_export_includes(strings(
            [
                "export-include-all",
                "export-include-folders",
                "export-include-files",
            ]
            .iter()
            .map(|id| i.t(id))
            .collect(),
        ));
        s.set_export_include(
            Include::ALL
                .iter()
                .position(|&x| x == st.export_include)
                .unwrap_or(0) as i32,
        );
        s.set_export_readable(st.export_readable);
        let columns: Vec<Column> = EXPORT_COLUMN_TITLES
            .iter()
            .enumerate()
            .map(|(c, id)| Column {
                key: export::COLUMN_KEYS[c].into(),
                title: i.t(id).into(),
                visible: c == 0 || st.export_columns.is_empty() || st.export_columns.contains(&c),
                // The path is always written.
                sortable: c != 0,
                ..Column::default()
            })
            .collect();
        s.set_export_columns(model(columns));

        // Update state.
        use crate::update::{Installed, Updater};
        let (state, text, progress) = match &self.app.updater {
            Updater::Available(r) if !self.app.update_dismissed => (
                1,
                i.ta(
                    "update-available",
                    &[("version", r.version.to_string().into())],
                ),
                -1.0,
            ),
            Updater::Downloading { progress, .. } => {
                let done = progress
                    .downloaded
                    .load(std::sync::atomic::Ordering::Relaxed);
                let total = progress.total.load(std::sync::atomic::Ordering::Relaxed);
                let text = if total > 0 && done >= total {
                    i.t("update-ready")
                } else {
                    i.ta(
                        "update-downloading",
                        &[
                            ("done", fmt::size_en(done).into()),
                            ("total", fmt::size_en(total).into()),
                        ],
                    )
                };
                let p = if total > 0 {
                    done as f32 / total as f32
                } else {
                    -1.0
                };
                (2, text, p)
            }
            Updater::Finished(Installed::RestartToFinish) => (3, i.t("update-restart"), -1.0),
            Updater::Finished(Installed::HandedOff) if !self.app.update_dismissed => {
                (3, i.t("update-handed-off"), -1.0)
            }
            Updater::Failed(e) if !self.app.update_dismissed => {
                (4, i.ta("update-failed", &[("error", i.v(e).into())]), -1.0)
            }
            _ => (0, String::new(), -1.0),
        };
        s.set_update_state(state);
        s.set_update_text(text.into());
        s.set_update_progress(progress);
        s.set_update_busy(self.app.updater.is_busy());
        let status = match &self.app.updater {
            Updater::Checking(_) => i.t("update-checking"),
            Updater::UpToDate => i.t("update-up-to-date"),
            Updater::Available(r) => i.ta(
                "update-available",
                &[("version", r.version.to_string().into())],
            ),
            Updater::Failed(e) => i.ta("update-failed", &[("error", i.v(e).into())]),
            _ => i.ta(
                "version-current",
                &[("version", env!("CARGO_PKG_VERSION").into())],
            ),
        };
        s.set_update_status(status.into());
        let notes = self
            .app
            .updater
            .available()
            .map(|r| crate::update::plain_notes(&r.notes));
        s.set_release_notes(
            notes
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| i.t("update-no-notes"))
                .into(),
        );
    }

    fn present_status(&self, s: &S<'_>) {
        let f = self.fmt();
        let i = f.i;
        // Message.
        match &self.app.toast {
            Some(t) => {
                if s.get_toast().as_str() != t.text {
                    s.set_toast_serial(s.get_toast_serial() + 1);
                }
                s.set_toast(t.text.clone().into());
                s.set_toast_error(t.is_error);
            }
            None => s.set_toast("".into()),
        }
        // Bulk action progress.
        match &self.app.bulk {
            Some((job, _)) => {
                let done = job.done.load(std::sync::atomic::Ordering::Relaxed);
                let (d, t) = if matches!(job.kind, crate::bulk::Kind::Zip(_)) {
                    (f.size(done), f.size(job.total))
                } else {
                    (fmt::count(done), fmt::count(job.total))
                };
                s.set_bulk_text(
                    i.ta(
                        job.kind.working_id(),
                        &[("done", d.into()), ("total", t.into())],
                    )
                    .into(),
                );
                s.set_bulk_progress(if job.total > 0 {
                    done as f32 / job.total as f32
                } else {
                    -1.0
                });
            }
            None => {
                s.set_bulk_text("".into());
                s.set_bulk_progress(-1.0);
            }
        }
        let Some(scan) = &self.app.scan else {
            s.set_status("".into());
            s.set_status_end("".into());
            s.set_disk_used(-1.0);
            return;
        };
        // Status line.
        let mut parts = Vec::new();
        if let Some(taken) = scan.saved_at {
            parts.push(i.ta("saved-scan-from", &[("date", fmt::date_time(taken).into())]));
            parts.push(i.t("saved-read-only"));
        } else if scan.scanning {
            parts.push(i.t("scan-live-hint"));
        } else {
            parts.push(i.ta(
                "scan-done",
                &[
                    ("items", fmt::count(scan.tree.len() as u64).into()),
                    ("seconds", crate::app::seconds(scan.elapsed).into()),
                ],
            ));
            if scan.errors > 0 {
                parts.push(i.count("scan-errors", scan.errors));
            }
            if scan.cancelled {
                parts.push(i.t("scan-cancelled"));
            }
            if let Some(cmp) = &scan.comparison
                && let Some(delta) = cmp.size_delta(&scan.tree, scan.tree.root())
            {
                parts.push(i.ta(
                    "compare-summary",
                    &[
                        ("change", f.signed(delta).into()),
                        ("date", fmt::date_time(cmp.taken_at).into()),
                    ],
                ));
            }
        }
        s.set_status(parts.join(" · ").into());
        let volume = self
            .app
            .volumes
            .iter()
            .filter(|v| scan.tree.root_path().starts_with(&v.mount))
            .max_by_key(|v| v.mount.as_os_str().len());
        match volume {
            Some(v) => {
                s.set_status_end(
                    i.ta("free-on-volume", &[("free", f.size(v.free).into())])
                        .into(),
                );
                s.set_disk_used(storagemap_core::ratio(v.used(), v.total) as f32);
            }
            None => {
                s.set_status_end("".into());
                s.set_disk_used(-1.0);
            }
        }
    }

    fn present_dialogs(&mut self, s: &S<'_>) {
        let f = self.fmt();
        let i = f.i;
        let app = &self.app;
        let scan = app.scan.as_ref();
        let mut dialog = 0;
        let (mut title, mut confirm, mut text, mut detail) =
            (String::new(), String::new(), String::new(), String::new());
        if let (Some(id), Some(scan)) = (app.confirm_trash, scan) {
            dialog = 1;
            title = i.t("confirm-trash-title");
            confirm = i.t("confirm-trash");
            text = i.ta(
                "confirm-trash-body",
                &[
                    ("name", f.name(&scan.tree, id).into()),
                    ("size", f.size(scan.tree.node(id).size).into()),
                ],
            );
            detail = i.v(&scan.tree.path(id).display().to_string());
        } else if let (Some(id), Some(scan)) = (app.confirm_empty, scan) {
            dialog = 2;
            title = i.t("confirm-empty-title");
            confirm = i.t("action-empty-trash");
            text = i.ta(
                "confirm-empty-body",
                &[("size", f.size(scan.tree.node(id).size).into())],
            );
        } else if let (true, Some(scan)) = (app.confirm_bulk_trash, scan) {
            dialog = 3;
            let top = scan.marked_top();
            let size: u64 = top.iter().map(|&id| scan.tree.node(id).size).sum();
            title = i.t("bulk-trash-title");
            confirm = i.t("bulk-trash");
            text = i.ta(
                "bulk-trash-body",
                &[
                    ("count", (top.len() as u64).into()),
                    ("size", f.size(size).into()),
                ],
            );
            detail = top
                .iter()
                .take(dups::PREVIEW_LINES)
                .map(|&id| i.v(&scan.tree.path(id).display().to_string()))
                .collect::<Vec<_>>()
                .join("\n");
        } else if let (true, Some(scan)) = (app.confirm_duplicates, scan)
            && let DupState::Done(found) = &scan.duplicates
            && let Some((op, changes)) = &found.confirm
        {
            dialog = 9;
            let size: u64 = changes.iter().map(|c| c.size).sum();
            let (title_id, body_id, button_id) = match op {
                Op::Trash => ("dup-confirm-trash", "dup-confirm-trash-body", "dup-trash"),
                Op::HardLink => ("dup-confirm-link", "dup-confirm-link-body", "dup-link"),
            };
            title = i.t(title_id);
            confirm = i.t(button_id);
            text = i.ta(
                body_id,
                &[
                    ("count", (changes.len() as u64).into()),
                    ("size", f.size(size).into()),
                ],
            );
            let mut lines: Vec<String> = changes
                .iter()
                .take(dups::PREVIEW_LINES)
                .map(|c| i.v(&c.path.display().to_string()))
                .collect();
            if changes.len() > dups::PREVIEW_LINES {
                lines.push(i.count("dup-more", (changes.len() - dups::PREVIEW_LINES) as u64));
            }
            detail = lines.join("\n");
        } else if app.rename.is_some() {
            dialog = 4;
        } else if app.show_export && scan.is_some() {
            dialog = 5;
        } else if app.show_release_notes {
            dialog = 7;
        } else if app.show_settings {
            dialog = 8;
        }
        s.set_dialog(dialog);
        s.set_dialog_title(title.into());
        s.set_dialog_confirm(confirm.into());
        s.set_dialog_text(text.into());
        s.set_dialog_detail(detail.into());

        // Rename preview.
        let preview = self.app.rename.as_mut().map(|d| d.plan().to_vec());
        match preview {
            Some(plan) => {
                let i = &self.app.i18n;
                let lines: Vec<String> = plan
                    .iter()
                    .take(dups::PREVIEW_LINES)
                    .map(|p| {
                        let name = |p: &std::path::Path| {
                            i.v(&p
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default())
                        };
                        match p.problem {
                            None => format!("{} → {}", name(&p.from), name(&p.to)),
                            Some(problem) => format!(
                                "{} · {}",
                                name(&p.from),
                                i.t(crate::model::rename::problem_id(problem))
                            ),
                        }
                    })
                    .collect();
                let ok = plan.iter().any(|p| p.problem.is_none());
                let problem = plan
                    .iter()
                    .find_map(|p| {
                        p.problem
                            .filter(|&x| x != storagemap_core::operations::RenameProblem::Unchanged)
                    })
                    .map(|x| i.t(crate::model::rename::problem_id(x)))
                    .unwrap_or_default();
                s.set_rename_preview(strings(lines));
                s.set_rename_ok(ok);
                s.set_rename_problem(problem.into());
            }
            None => {
                s.set_rename_find("".into());
                s.set_rename_replace("".into());
                s.set_rename_preview(strings(Vec::new()));
                s.set_rename_ok(false);
                s.set_rename_problem("".into());
            }
        }
    }

    fn present_scan(&mut self, ui: &AppWindow, s: &S<'_>) {
        // Tabs.
        let tabs: Vec<ScanTab> = (0..self.app.tab_count())
            .filter_map(|n| self.app.tab(n))
            .map(|(v, _)| {
                let root = v.tree.root_path();
                let title = root.file_name().map_or_else(
                    || root.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                ScanTab {
                    title: self.app.i18n.v(&title).into(),
                    tip: self.app.i18n.v(&root.display().to_string()).into(),
                    scanning: v.scanning,
                    saved: v.saved_at.is_some(),
                }
            })
            .collect();
        s.set_tabs(model(tabs));
        s.set_active_tab(if self.app.scan.is_some() {
            self.app.active_tab as i32
        } else {
            -1
        });
        s.set_scanning(self.app.job.is_some());
        let progress = self.app.job.as_ref().map(|job| {
            let f = self.fmt();
            let snap = job.progress.snapshot();
            let path = job.root.display().to_string();
            let stopping = job.progress.is_cancelled();
            let text = f.i.ta(
                if stopping {
                    "scan-stopping"
                } else {
                    "scan-progress"
                },
                &[
                    ("path", path.into()),
                    ("files", fmt::count(snap.files).into()),
                    ("dirs", fmt::count(snap.dirs).into()),
                    ("size", f.size(snap.bytes).into()),
                ],
            );
            (stopping, text)
        });
        let (stopping, text) = progress.unwrap_or_default();
        s.set_scan_stopping(stopping);
        s.set_progress_text(text.into());
        s.set_opening_snapshot(self.app.opening_snapshot());
        s.set_busy(self.app.busy());
        s.set_screen(i32::from(self.app.scan.is_some()));
        s.set_page_titles(strings(
            PAGES
                .iter()
                .map(|t| self.app.i18n.t(t.label_id()))
                .collect(),
        ));
        s.set_page_icons(strings(PAGES.iter().map(|t| t.icon().to_owned()).collect()));

        let Some(mut scan) = self.app.scan.take() else {
            s.set_crumbs(model(Vec::new()));
            s.set_marked(0);
            return;
        };
        self.present_view(ui, s, &mut scan);
        self.app.scan = Some(scan);
    }

    fn present_view(&mut self, ui: &AppWindow, s: &S<'_>, scan: &mut ScanView) {
        let parked: Vec<&ScanView> = self.app.parked.iter().collect();
        let f = Fmt {
            i: &self.app.i18n,
            s: &self.app.settings,
        };
        let i = f.i;
        s.set_saved_view(scan.saved_at.is_some());
        s.set_saved_banner(
            scan.saved_at
                .map(|t| i.ta("saved-scan-from", &[("date", fmt::date_time(t).into())]))
                .unwrap_or_default()
                .into(),
        );
        let crumbs: Vec<Crumb> = scan
            .tree
            .ancestry(scan.focus)
            .into_iter()
            .map(|id| Crumb {
                id: id.0 as i32,
                name: if id == scan.tree.root() {
                    i.v(&scan.tree.root_path().display().to_string()).into()
                } else {
                    f.name(&scan.tree, id).into()
                },
            })
            .collect();
        s.set_crumbs(model(crumbs));
        s.set_can_up(scan.focus != scan.tree.root());
        let page = PAGES.iter().position(|&t| t == scan.tab).unwrap_or(0);
        s.set_page(page as i32);

        // Marked entries.
        let top = scan.marked_top();
        let size: u64 = top.iter().map(|&id| scan.tree.node(id).size).sum();
        s.set_marked(top.len() as i32);
        s.set_marked_text(
            i.ta(
                "marked-summary",
                &[
                    ("count", (top.len() as u64).into()),
                    ("size", f.size(size).into()),
                ],
            )
            .into(),
        );

        // Cleanup badge, shown on its tab.
        let reclaim = crate::model::cleanup::reclaimable(scan);
        s.set_cleanup_badge(if reclaim > 0 {
            f.size(reclaim).into()
        } else {
            "".into()
        });
        s.set_cleanup_total(
            i.ta("cleanup-total", &[("size", f.size(reclaim).into())])
                .into(),
        );

        // Folder tree.
        let owners = {
            let tree = &scan.tree;
            scan.all_owners
                .get(scan.generation, || tree_rows::known_owners(tree))
                .clone()
        };
        let filters = tree_rows::filter_choices(&owners);
        s.set_tree_filters(strings(
            filters
                .iter()
                .map(|flt| match flt {
                    tree_rows::TreeFilter::All => i.t("tree-filter-all"),
                    tree_rows::TreeFilter::Type(c) => i.t(c.label_id()),
                    tree_rows::TreeFilter::Age(b) => i.t(crate::model::lists::age_label_id(*b)),
                    tree_rows::TreeFilter::Owner(o) => f.owner(*o),
                })
                .collect(),
        ));
        s.set_tree_filter(
            filters
                .iter()
                .position(|&x| x == scan.tree_filter)
                .unwrap_or(0) as i32,
        );
        let mut tree = rows::tree(&f, scan);
        rows::arrange(&mut tree, f.s);
        self.tree_refs = tree.refs;
        self.tree_columns
            .sync(tree.columns, |c| c.iter().map(column).collect());
        self.tree_rows
            .sync(tree.rows, |r| r.iter().map(row).collect());
        if let Some(target) = scan.scroll_tree_to.take()
            && let Some(at) = self
                .tree_rows
                .last
                .as_ref()
                .and_then(|r| r.iter().position(|x| x.id == target.0 as i32))
        {
            s.set_tree_current(at as i32);
        }

        // The page shown.
        let list = match scan.tab {
            Tab::Details => Some(rows::details(&f, scan)),
            Tab::TopFiles => Some(rows::top_files(&f, scan)),
            Tab::Types => Some(rows::types(&f, scan)),
            Tab::Ages => Some(rows::ages(&f, scan)),
            Tab::Cleanup => Some(rows::cleanup(&f, scan)),
            Tab::Changes => Some(rows::changes(&f, scan)),
            Tab::Duplicates => Some(rows::duplicates(&f, scan)),
            Tab::Search => {
                search::refresh(scan, &parked);
                Some(rows::search(&f, scan, scan.search_results(), &parked))
            }
            Tab::Treemap | Tab::Chart => None,
        };
        let mut list = list.unwrap_or_default();
        rows::arrange(&mut list, f.s);
        self.list_table = if list.id.is_empty() {
            "details"
        } else {
            list.id
        };
        self.list_refs = list.refs;
        s.set_list_empty(list.empty.into());
        s.set_list_summary(list.summary.into());
        self.list_columns
            .sync(list.columns, |c| c.iter().map(column).collect());
        self.list_rows
            .sync(list.rows, |r| r.iter().map(row).collect());

        if scan.tab == Tab::Chart {
            present_chart(&f, s, scan);
        }
        if scan.tab == Tab::Types {
            s.set_by_owner(scan.by_owner);
            s.set_owners_supported(crate::model::lists::owners_known(scan, f.s.metric));
        }
        if scan.tab == Tab::Search {
            present_search(&f, s, scan, &owners, !parked.is_empty());
        }
        if scan.tab == Tab::Changes {
            s.set_has_comparison(scan.comparison.is_some());
            s.set_compare_text(
                scan.comparison
                    .as_ref()
                    .and_then(|cmp| {
                        cmp.size_delta(&scan.tree, scan.focus).map(|d| {
                            i.ta(
                                "compare-summary",
                                &[
                                    ("change", f.signed(d).into()),
                                    ("date", fmt::date_time(cmp.taken_at).into()),
                                ],
                            )
                        })
                    })
                    .unwrap_or_default()
                    .into(),
            );
            s.set_snapshots(strings(
                scan.snapshots
                    .iter()
                    .map(|sn| fmt::date_time(sn.taken_at))
                    .collect(),
            ));
        }
        if scan.tab == Tab::Duplicates {
            present_duplicates(&f, s, scan);
        }
        if scan.tab == Tab::Treemap {
            self.present_treemap(ui, s, scan);
        }
    }

    fn present_treemap(&mut self, ui: &AppWindow, s: &S<'_>, scan: &mut ScanView) {
        let st = &self.app.settings;
        let key = treemap::Key {
            focus: scan.focus,
            metric: st.metric,
            generation: scan.generation,
            size: self.treemap_size,
            scale: (self.treemap_scale * 1000.0).round() as u32,
            depth: st.treemap_depth,
            files: st.treemap_files,
            rtl: self.app.i18n.is_rtl(),
            dark: ui.global::<Theme>().get_dark(),
        };
        let [w, h] = key.size;
        if w == 0 || h == 0 {
            return;
        }
        scan.treemap.update(&scan.tree, key);
        let scale = self.treemap_scale;
        if self.treemap_shown != Some(key) {
            self.treemap_shown = Some(key);
            let buffer =
                SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&scan.treemap.pixels, w, h);
            s.set_treemap(Image::from_rgba8(buffer));
            s.set_hover_show(false);

            let f = self.fmt();
            let labels: Vec<TileLabel> = if st.treemap_labels {
                scan.treemap
                    .tiles
                    .iter()
                    .filter_map(|t| {
                        let (x, y, tw, th) = (
                            t.rect.x / scale,
                            t.rect.y / scale,
                            t.rect.w / scale,
                            t.rect.h / scale,
                        );
                        if t.header {
                            Some(TileLabel {
                                x,
                                y,
                                width: tw,
                                name: f.name(&scan.tree, t.id).into(),
                                size: f.value(scan.tree.node(t.id).metric(st.metric)).into(),
                                dark_text: !key.dark,
                            })
                        } else if let Some(cat) = t.category
                            && tw >= 56.0
                            && th >= 18.0
                        {
                            Some(TileLabel {
                                x,
                                y,
                                width: tw,
                                name: f.name(&scan.tree, t.id).into(),
                                size: if th >= 34.0 {
                                    f.value(scan.tree.node(t.id).metric(st.metric)).into()
                                } else {
                                    "".into()
                                },
                                dark_text: treemap::dark_text_on(cat.color()),
                            })
                        } else {
                            None
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            };
            s.set_tile_labels(model(labels));
            let mut cats: Vec<Category> = scan
                .treemap
                .tiles
                .iter()
                .filter_map(|t| t.category)
                .collect();
            cats.sort_unstable();
            cats.dedup();
            let legend: Vec<Swatch> = cats
                .into_iter()
                .map(|c| Swatch {
                    name: f.t(c.label_id()).into(),
                    color: rgb(c.color()),
                    value: "".into(),
                })
                .collect();
            s.set_legend(model(legend));
        }
        // Selection outline.
        let picked = scan
            .selected
            .and_then(|id| scan.treemap.tiles.iter().find(|t| t.id == id));
        match picked {
            Some(t) => {
                s.set_pick_show(true);
                s.set_pick_x(t.rect.x / scale);
                s.set_pick_y(t.rect.y / scale);
                s.set_pick_width(t.rect.w / scale);
                s.set_pick_height(t.rect.h / scale);
            }
            None => s.set_pick_show(false),
        }
    }
}

fn present_chart(f: &Fmt<'_>, s: &S<'_>, scan: &mut ScanView) {
    let metric = f.s.metric;
    let (tree, focus) = (&scan.tree, scan.focus);
    let slices = scan
        .chart
        .get((focus, metric, scan.generation), || {
            chart::slices(tree, focus, metric)
        })
        .clone();
    let total: u64 = slices.iter().map(|x| x.value).sum();
    let mut start = 0.0f32;
    let out: Vec<Slice> = slices
        .iter()
        .enumerate()
        .map(|(n, sl)| {
            let share = storagemap_core::ratio(sl.value, total) as f32;
            // A hairline gap between slices; a lone slice is a full ring.
            let end = start + share;
            let gap = if slices.len() > 1 { 0.002 } else { 0.0 };
            let commands =
                chart::ring_segment(start + gap, (end - gap).max(start + gap), f.i.is_rtl());
            start = end;
            Slice {
                id: sl.id.map_or(-1, |id| id.0 as i32),
                commands: commands.into(),
                color: rgb(sl.color(n)),
                name: match sl.id {
                    Some(id) => f.name(tree, id).into(),
                    None => {
                        f.i.ta("chart-other", &[("count", (sl.grouped as u64).into())])
                            .into()
                    }
                },
                value: f.value(sl.value).into(),
                share,
                share_text: fmt::percent(f64::from(share)).into(),
            }
        })
        .collect();
    s.set_slices(model(out));
    s.set_chart_center(f.value(tree.node(focus).metric(metric)).into());
    s.set_chart_caption(f.name(tree, focus).into());
}

fn present_search(f: &Fmt<'_>, s: &S<'_>, scan: &ScanView, owners: &[u32], others: bool) {
    let i = f.i;
    let flt = &scan.search_filters;
    if s.get_query().as_str() != scan.search_query {
        s.set_query(scan.search_query.clone().into());
    }
    s.set_show_filters(scan.show_search_filters || !flt.is_empty());
    s.set_search_all_tabs(scan.search_all_tabs && others);
    s.set_filter_entries(strings(
        ["filter-everything", "filter-files", "filter-folders"]
            .iter()
            .map(|id| i.t(id))
            .collect(),
    ));
    s.set_filter_entry(match flt.entries {
        Entries::All => 0,
        Entries::Files => 1,
        Entries::Folders => 2,
    });
    let mut types = vec![i.t("filter-everything")];
    types.extend(Category::ALL.iter().map(|c| i.t(c.label_id())));
    s.set_filter_types(strings(types));
    s.set_filter_type(
        flt.category
            .and_then(|c| Category::ALL.iter().position(|&x| x == c))
            .map_or(0, |p| p as i32 + 1),
    );
    let sizes = search::size_choices();
    s.set_filter_sizes(strings(
        sizes
            .iter()
            .map(|&(min, max)| match (min, max) {
                (Some(b), _) => i.ta("filter-at-least", &[("size", f.size(b).into())]),
                (_, Some(b)) => i.ta("filter-at-most", &[("size", f.size(b).into())]),
                _ => i.t("filter-any-size"),
            })
            .collect(),
    ));
    s.set_filter_size(
        sizes
            .iter()
            .position(|&x| x == (flt.min_size, flt.max_size))
            .unwrap_or(0) as i32,
    );
    s.set_filter_ages(strings(
        Modified::PRESETS
            .iter()
            .map(|m| i.t(m.label_id()))
            .collect(),
    ));
    s.set_filter_age(
        Modified::PRESETS
            .iter()
            .position(|&m| m == flt.modified)
            .unwrap_or(0) as i32,
    );
    let mut attrs = vec![i.t("filter-any-attribute")];
    attrs.extend(Attribute::ALL.iter().map(|a| i.t(a.label_id())));
    s.set_filter_attributes(strings(attrs));
    s.set_filter_attribute(
        flt.attribute
            .and_then(|a| Attribute::ALL.iter().position(|&x| x == a))
            .map_or(0, |p| p as i32 + 1),
    );
    let mut owner_names = vec![i.t("filter-any-owner")];
    owner_names.extend(owners.iter().map(|&o| f.owner(o)));
    s.set_filter_owners(strings(owner_names));
    s.set_filter_owner(
        flt.owner
            .and_then(|o| owners.iter().position(|&x| x == o))
            .map_or(0, |p| p as i32 + 1),
    );
    s.set_saved_searches(strings(
        f.s.saved_searches.iter().map(|x| i.v(&x.name)).collect(),
    ));
}

fn present_duplicates(f: &Fmt<'_>, s: &S<'_>, scan: &ScanView) {
    use std::sync::atomic::Ordering::Relaxed;
    let i = f.i;
    s.set_dup_sizes(strings(
        dups::MIN_SIZES
            .iter()
            .map(|&b| i.ta("filter-at-least", &[("size", f.size(b).into())]))
            .collect(),
    ));
    s.set_dup_size(
        dups::MIN_SIZES
            .iter()
            .position(|&b| b == f.s.duplicate_min_size)
            .unwrap_or(2) as i32,
    );
    s.set_dup_sha(f.s.duplicate_sha256);
    s.set_dup_rules(strings(
        ["dup-keep-newest", "dup-keep-oldest", "dup-keep-shortest"]
            .iter()
            .map(|id| i.t(id))
            .collect(),
    ));
    let (state, text, progress, rule, marked) = match &scan.duplicates {
        DupState::Idle => (0, i.t("dup-hint"), -1.0, 1, 0),
        DupState::Running { job, .. } => {
            let p = &job.progress;
            let (done, total) = (p.files_hashed.load(Relaxed), p.candidates.load(Relaxed));
            let text = i.ta(
                "dup-progress",
                &[
                    ("files", fmt::count(done).into()),
                    ("total", fmt::count(total).into()),
                    ("size", f.size(p.bytes_hashed.load(Relaxed)).into()),
                ],
            );
            (
                1,
                text,
                if total > 0 {
                    done as f32 / total as f32
                } else {
                    -1.0
                },
                1,
                0,
            )
        }
        DupState::Done(found) => {
            let rule = Keep::ALL.iter().position(|&k| k == found.rule).unwrap_or(1) as i32;
            if let Some(job) = &found.running {
                let done = job.done.load(Relaxed);
                let text = i.ta(
                    "dup-working",
                    &[
                        ("done", fmt::count(done).into()),
                        ("total", fmt::count(job.total as u64).into()),
                    ],
                );
                (
                    3,
                    text,
                    done as f32 / job.total.max(1) as f32,
                    rule,
                    found.marked.len() as i32,
                )
            } else {
                let (rows, wasted) = dups::rows(&scan.tree, &found.groups);
                let groups = rows
                    .iter()
                    .filter(|r| matches!(r, dups::Row::Group(_)))
                    .count() as u64;
                let changes = dups::plan(&scan.tree, &found.groups, &found.marked);
                let size: u64 = changes.iter().map(|c| c.size).sum();
                let mut text = if groups == 0 {
                    i.t("dup-none")
                } else {
                    format!(
                        "{} · {}",
                        i.count("dup-groups", groups),
                        i.la("dup-reclaimable", &[("size", f.size(wasted).into())])
                    )
                };
                if !changes.is_empty() {
                    text = format!(
                        "{text} · {}",
                        i.la(
                            "dup-marked",
                            &[
                                ("count", (changes.len() as u64).into()),
                                ("size", f.size(size).into())
                            ]
                        )
                    );
                }
                if found.errors > 0 {
                    text = format!("{text} · {}", i.count("scan-errors", found.errors));
                }
                // Found in another folder than the one shown: say where.
                if found.root != scan.focus {
                    let scope = crate::model::relative_path(&scan.tree, found.root);
                    text = format!(
                        "{text} · {}",
                        i.la("dup-scope", &[("path", i.v(&scope).into())])
                    );
                }
                (2, text, -1.0, rule, changes.len() as i32)
            }
        }
    };
    s.set_dup_state(state);
    s.set_dup_text(text.into());
    s.set_dup_progress(progress);
    s.set_dup_rule(rule);
    s.set_dup_marked(marked);
}

impl App {
    /// Carries out window requests: closing, the clipboard.
    fn tick_requests(&mut self, ui: &AppWindow) {
        if let Some(text) = self.window.clipboard.take() {
            match crate::clipboard::copy(text) {
                Ok(()) => {}
                Err(e) => {
                    let text = self.i18n.v(&e);
                    self.notify(text, true);
                }
            }
        }
        self.window.title = None;
        if std::mem::take(&mut self.window.close) {
            let _ = ui.hide();
            let _ = slint::quit_event_loop();
        }
    }
}

fn scale_index(scale: f32) -> usize {
    SCALES
        .iter()
        .enumerate()
        .min_by(|a, b| (a.1 - scale).abs().total_cmp(&(b.1 - scale).abs()))
        .map_or(2, |(n, _)| n)
}

fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn strings(items: Vec<String>) -> ModelRc<SharedString> {
    model(items.into_iter().map(SharedString::from).collect())
}

fn rgb([r, g, b]: [u8; 3]) -> Color {
    Color::from_rgb_u8(r, g, b)
}

fn column(c: &ColumnData) -> Column {
    Column {
        key: c.key.into(),
        title: c.title.clone().into(),
        width: c.width,
        kind: c.kind,
        end: c.end,
        sortable: c.sortable,
        sort: c.sort,
        visible: c.visible,
    }
}

fn row(r: &RowData) -> TableRow {
    TableRow {
        id: r.id,
        cells: strings(r.cells.clone()),
        share: r.share,
        depth: r.depth,
        expandable: r.expandable,
        expanded: r.expanded,
        icon: r.icon.into(),
        icon_color: rgb(r.color),
        tone: r.tone,
        marked: r.marked,
        selected: r.selected,
        header: r.header,
        entry: r.entry,
    }
}

/// Keyboard shortcuts listed in Settings.
fn shortcuts(i: &I18n) -> Vec<Shortcut> {
    let mut list = vec![
        ("Ctrl+O", i.t("action-scan-folder")),
        ("F5", i.t("action-rescan")),
        ("Ctrl+E", i.t("action-export-csv")),
        ("Ctrl+F", i.t("tab-search")),
        ("Ctrl+W", i.t("tab-close")),
        ("Ctrl+,", i.t("menu-settings")),
        (
            "Ctrl + / Ctrl −",
            format!("{} / {}", i.t("action-zoom-in"), i.t("action-zoom-out")),
        ),
        ("Alt+↑ / Backspace", i.t("action-up")),
        ("Esc", i.t("action-stop")),
        ("Enter", i.t("shortcut-enter")),
        ("↑ ↓ ← →", i.t("shortcut-arrows")),
        ("Space", i.t("action-mark")),
        ("Delete", i.t("action-trash")),
    ];
    list.push(("Double-click", i.t("shortcut-double-click")));
    list.into_iter()
        .map(|(k, a)| Shortcut {
            keys: k.into(),
            action: a.into(),
        })
        .collect()
}

/// The first folder among the paths a drag carries.
fn dropped_folder(data: &slint::DataTransfer) -> Option<PathBuf> {
    data.file_paths()
        .ok()?
        .find(|p| p.is_dir())
        .map(std::path::Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;
    use std::time::{Duration, Instant};

    /// Builds the real window headless, scans a small folder and shows
    /// every page and dialog in both directions, so a broken binding or a
    /// panic in presenting shows up in tests.
    /// Saves the window as a PNG when `STORAGEMAP_PREVIEW_DIR` is set, so a
    /// person can look at every screen without running the app.
    fn preview(ui: &AppWindow, name: &str) {
        let Ok(dir) = std::env::var("STORAGEMAP_PREVIEW_DIR") else {
            return;
        };
        for _ in 0..4 {
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(300));
            slint::platform::update_timers_and_animations();
        }
        let shot = ui.window().take_snapshot().expect("snapshot");
        std::fs::create_dir_all(&dir).expect("preview folder");
        let file = std::fs::File::create(format!("{dir}/{name}.png")).expect("preview file");
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), shot.width(), shot.height());
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()
            .and_then(|mut w| w.write_image_data(shot.as_bytes()))
            .expect("preview png");
    }

    #[test]
    fn every_page_and_dialog_presents() {
        slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
            i_slint_backend_testing::TestingBackendOptions {
                mock_time: true,
                threading: false,
                renderer_name: Some("software".into()),
            },
        )))
        .expect("platform");
        let dir = std::env::temp_dir().join(format!("storagemap-ui-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).expect("test folder");
        std::fs::write(dir.join("a.txt"), vec![b'a'; 4096]).expect("test file");
        std::fs::write(dir.join("sub/b.log"), vec![b'b'; 8192]).expect("test file");
        std::fs::write(dir.join("sub/c.log"), vec![b'b'; 8192]).expect("test file");

        let ui = AppWindow::new().expect("window");
        let app = App::new(
            settings::Settings {
                auto_snapshot: false,
                check_updates: false,
                ..settings::Settings::default()
            },
            Some(dir.clone()),
            Waker::new(|| {}),
        );
        let bridge = install(&ui, app, None);
        let s = ui.global::<S>();
        assert_eq!(
            s.get_screen(),
            0,
            "home stays visible until scan results arrive"
        );
        assert!(s.get_scanning());
        assert!(
            !s.get_progress_text().is_empty(),
            "progress is visible before the first result"
        );
        let start = Instant::now();
        loop {
            let mut b = bridge.borrow_mut();
            b.app.tick();
            b.present();
            if b.app.scan.is_some() && !b.app.busy() {
                break;
            }
            drop(b);
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "scan did not finish"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(s.get_screen(), 1, "the scan is shown");
        ui.window().set_size(slint::PhysicalSize::new(1280, 800));
        s.invoke_treemap_resized(800, 500, 1.0);

        // Through the same callback a click uses. 1 English, 2 Hebrew, 3 Arabic;
        // theme 1 light, 2 dark.
        let act = |verb: &str, id: i32| s.invoke_act(verb.into(), id, "".into());
        let show = |b: &Rc<RefCell<Bridge>>| {
            let mut b = b.borrow_mut();
            b.app.tick();
            b.present();
        };
        for (lang, theme, language) in [(1, 1, "en"), (2, 1, "he"), (3, 2, "ar"), (1, 2, "en")] {
            let tag = format!("{}-{}", language, if theme == 2 { "dark" } else { "light" });
            act("set-language", lang);
            act("set-theme", theme);
            assert_eq!(
                ui.global::<Locale>().get_rtl(),
                lang != 1,
                "direction for {lang}"
            );
            for page in 0..10 {
                act("page", page);
                assert_eq!(s.get_page(), page, "page {page} in {lang}");
                show(&bridge);
                preview(&ui, &format!("{tag}-page{page}"));
            }
            act("settings", 0);
            assert_eq!(s.get_dialog(), 8, "settings open in {lang}");
            preview(&ui, &format!("{tag}-settings"));
            act("dialog-cancel", 0);
            assert_eq!(s.get_dialog(), 0, "settings closed in {lang}");
            act("export", 0);
            assert_eq!(s.get_dialog(), 5, "export open in {lang}");
            preview(&ui, &format!("{tag}-export"));
            act("dialog-cancel", 0);
            act("home", 0);
            show(&bridge);
            assert_eq!(s.get_screen(), 0);
            assert_eq!(s.get_tabs().row_count(), 1, "home keeps the only scan tab");
            preview(&ui, &format!("{tag}-start"));
            act("tab", 0);
            show(&bridge);
            assert_eq!(s.get_screen(), 1, "the parked scan can be reopened");
        }

        // Shortcuts are bound on the window, not on a menu bar.
        use slint::platform::{Key, WindowEvent};
        let press = |text: slint::SharedString| {
            ui.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window()
                .dispatch_event(WindowEvent::KeyReleased { text });
        };
        ui.window().dispatch_event(WindowEvent::KeyPressed {
            text: Key::Control.into(),
        });
        press(",".into());
        ui.window().dispatch_event(WindowEvent::KeyReleased {
            text: Key::Control.into(),
        });
        assert_eq!(s.get_dialog(), 8, "Ctrl+, opens settings");
        act("dialog-cancel", 0);
        // "About" in the More menu opens settings at the About group.
        s.set_settings_section(6);
        act("settings", 0);
        preview(&ui, "en-dark-about");
        act("dialog-cancel", 0);

        let snapshot_file = {
            let b = bridge.borrow();
            let scan = b.app.scan.as_ref().expect("live scan");
            storagemap_core::snapshot::Snapshot::capture(&scan.tree, 42, 0)
                .save(&dir)
                .expect("save fixture snapshot")
        };
        for (path, saved) in [(snapshot_file, true), (dir.join("missing.smap"), false)] {
            {
                let mut b = bridge.borrow_mut();
                b.app.apply(Action::OpenSnapshot(path));
                b.present();
                assert!(
                    s.get_opening_snapshot(),
                    "loading is presented before polling"
                );
            }
            let start = Instant::now();
            while s.get_opening_snapshot() {
                show(&bridge);
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "load did not finish"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            let b = bridge.borrow();
            assert_eq!(b.app.tab_count(), 2, "failed opens add no tab");
            assert_eq!(b.app.scan.as_ref().and_then(|v| v.saved_at), Some(42));
            assert_eq!(b.app.toast.as_ref().is_some_and(|t| t.is_error), !saved);
        }
        drop(bridge);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
