//! Application state and the action dispatcher. The UI bridge turns user
//! input into [`Action`]s and shows what this state holds.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use storagemap_core::export::{self, Delimited, ReportLabels, ReportWriter};
use storagemap_core::formats::{self, Format};
use storagemap_core::snapshot::{self, Comparison, DEFAULT_MIN_FILE_SIZE, Snapshot};
use storagemap_core::{NodeId, ScanOptions, volumes};

use crate::fmt;
use crate::i18n::{I18n, Lang};
use crate::model::{self, ScanView, Tab};
use crate::platform;
use crate::scan_job::{Poll, ScanJob};
use crate::settings::Settings;
use crate::tabs::Tabs;
use crate::wake::{Task, Waker};

pub const TOAST_TIME: Duration = Duration::from_secs(4);
const VOLUME_REFRESH: Duration = Duration::from_secs(5);
/// Snapshots kept per scanned folder; older ones are pruned.
const MAX_SNAPSHOTS_PER_FOLDER: usize = 30;
/// The clipboard gets the focused folder and its direct contents, like the
/// details table: whole-drive reports are too large to paste.
const CLIPBOARD_DEPTH: usize = 1;

/// A bulk action the user asked for; destinations are picked first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkRequest {
    MoveTo,
    CopyTo,
    Zip,
    Rename,
    Trash,
}

/// What a report covers.
#[derive(Debug, Clone, Copy)]
enum Scope {
    /// The focused folder, this many levels deep.
    Folder(usize),
    /// The Search tab's results.
    SearchResults,
}

/// Something the user asked for; applied after the frame is drawn.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    StartScan(PathBuf),
    /// Marks or unmarks an entry for bulk actions.
    ToggleMark(NodeId),
    MarkAll(Vec<NodeId>),
    ClearMarks,
    /// Shows the tab that scanned `root` and reveals `path` in it.
    RevealInTab {
        root: PathBuf,
        path: PathBuf,
    },
    /// Shows the scan tab at this position.
    SwitchTab(usize),
    CloseTab(usize),
    PickFolder,
    Rescan,
    Stop,
    Home,
    Focus(NodeId),
    Select(NodeId),
    Up,
    Open(NodeId),
    Reveal(NodeId),
    CopyPath(NodeId),
    AskTrash(NodeId),
    ConfirmTrash,
    ScanSubtree(NodeId),
    /// Opens the export options; `ConfirmExport` then asks where to save.
    ExportCsv,
    ConfirmExport,
    /// Copies the export as tab-separated text instead of saving it.
    CopyReport,
    SetLang(Option<Lang>),
    RunAsAdmin,
    Integrate(bool),
    SaveSnapshot,
    CompareWith(PathBuf),
    BrowseSnapshot,
    /// Opens a saved scan in its own tab, to browse as it was.
    OpenSnapshot(PathBuf),
    BrowseOpenSnapshot,
    ClearComparison,
    SetDuplicateMinSize(u64),
    SetDuplicateSha256(bool),
    /// Saves the found duplicate groups as CSV.
    ExportDuplicates,
    /// A bulk action on the marked entries, from the selection bar.
    Bulk(BulkRequest),
    RunBulkTrash,
    RunBulkRename(Vec<storagemap_core::operations::PlannedRename>),
    /// Show or hide a column of a table: (table id, column title id).
    ToggleColumn(&'static str, &'static str),
    /// A table's full column order, as title ids.
    SetColumnOrder(&'static str, Vec<&'static str>),
    ResetColumns(&'static str),
    SetChartStyle(crate::model::chart::Style),
    /// Saves the current search results as CSV, or copies them.
    ExportSearch,
    CopySearch,
    /// Saves a search by name, replacing one of the same name.
    SaveSearch(crate::model::search::SavedSearch),
    DeleteSavedSearch(usize),
    OpenSettings,
    CheckUpdates,
    InstallUpdate,
    DismissUpdate,
    OpenUrl(String),
    ShowReleaseNotes(bool),
    /// Don't announce this version again (manual checks still show it).
    SkipUpdate(String),
    RestartApp,
    ConfirmEmptyTrash,
}

pub struct Toast {
    /// Display-ready text.
    pub text: String,
    pub is_error: bool,
    pub shown_at: Instant,
}

impl Toast {
    pub fn expired(&self) -> bool {
        self.shown_at.elapsed() > TOAST_TIME
    }
}

/// Requests for the window, carried out by the UI shell.
#[derive(Debug, Default)]
pub struct WindowRequests {
    /// Close the app (quit, relaunch as admin, installer took over).
    pub close: bool,
    /// New window title.
    pub title: Option<String>,
    /// Text to put on the clipboard.
    pub clipboard: Option<String>,
}

pub struct App {
    pub settings: Settings,
    pub i18n: I18n,
    pub volumes: Vec<volumes::Volume>,
    volumes_at: Option<Instant>,
    volume_task: Option<Task<Vec<volumes::Volume>>>,
    snapshot_task: Option<Task<ScanView>>,
    pub job: Option<ScanJob>,
    /// The scan tab being shown, if any.
    pub scan: Option<ScanView>,
    /// The other open scan tabs, in tab order without the shown one.
    pub parked: Vec<ScanView>,
    /// Position of `scan` among all tabs.
    pub active_tab: usize,
    pub toast: Option<Toast>,
    pub confirm_trash: Option<NodeId>,
    /// A trash folder the user may empty, waiting for confirmation.
    pub confirm_empty: Option<NodeId>,
    /// Emptying in progress: the trash folder, its size, and the result.
    emptying: Option<(
        NodeId,
        u64,
        std::sync::mpsc::Receiver<std::io::Result<usize>>,
    )>,
    /// The CSV export options dialog is open.
    pub show_export: bool,
    pub elevated: bool,
    pub actions: Vec<Action>,
    /// Background snapshot writes; joined on exit so none is cut short.
    writers: Vec<std::thread::JoinHandle<()>>,
    pub show_settings: bool,
    pub updater: crate::update::Updater,
    pub update_dismissed: bool,
    pub show_release_notes: bool,
    /// A bulk action running on the marked entries, and the scan it acts on.
    pub bulk: Option<(crate::bulk::Job, PathBuf)>,
    pub confirm_bulk_trash: bool,
    pub rename: Option<model::rename::RenameDialog>,
    /// A duplicate trash or hard-link run waiting for confirmation.
    pub confirm_duplicates: bool,
    /// Wakes the UI thread when background work has news.
    pub waker: Waker,
    pub window: WindowRequests,
}

impl App {
    pub fn new(settings: Settings, initial: Option<PathBuf>, waker: Waker) -> Self {
        let mut app = App {
            i18n: I18n::new(settings.effective_lang()),
            settings,
            volumes: Vec::new(),
            volumes_at: None,
            volume_task: None,
            snapshot_task: None,
            job: None,
            scan: None,
            parked: Vec::new(),
            active_tab: 0,
            toast: None,
            confirm_trash: None,
            confirm_empty: None,
            emptying: None,
            show_export: false,
            elevated: platform::is_elevated(),
            actions: Vec::new(),
            writers: Vec::new(),
            show_settings: false,
            updater: crate::update::Updater::default(),
            update_dismissed: false,
            show_release_notes: false,
            bulk: None,
            confirm_bulk_trash: false,
            rename: None,
            confirm_duplicates: false,
            waker,
            window: WindowRequests::default(),
        };
        app.maybe_check_updates();
        if let Err(err) = std::thread::Builder::new()
            .name("storagemap-cleanup".into())
            .spawn(crate::update::cleanup_downloads)
        {
            tracing::debug!(%err, "cannot start cleanup");
        }
        if let Some(path) = initial {
            // A saved scan opens as itself; anything else is scanned.
            let saved = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("smap"));
            app.actions.push(if saved {
                Action::OpenSnapshot(path)
            } else {
                Action::StartScan(path)
            });
        }
        app
    }

    /// Shows a transient message; `text` must already be in visual order.
    pub fn notify(&mut self, text: String, is_error: bool) {
        self.toast = Some(Toast {
            text,
            is_error,
            shown_at: Instant::now(),
        });
    }

    fn poll_job(&mut self) {
        let Some(job) = &self.job else { return };
        match job.poll() {
            Poll::Running => {
                if let Some(tree) = job.progress.take_partial() {
                    self.show_partial(tree, job.started.elapsed());
                }
            }
            Poll::Done(result) => {
                let root = job.root.clone();
                self.job = None;
                match result {
                    Ok(result) => {
                        self.settings.remember(root.clone());
                        self.window.title = Some(format!("{} - StorageMap", root.display()));
                        let mut view = match self.take_live_tab() {
                            Some(mut live) => {
                                live.finish(result);
                                live
                            }
                            None => ScanView::new(result),
                        };
                        Self::attach_history(&mut view);
                        if self.settings.auto_snapshot && !view.cancelled {
                            self.writers.retain(|w| !w.is_finished());
                            self.writers.extend(save_snapshot_in_background(&view));
                        }
                        self.open_tab(view);
                    }
                    Err(error) => {
                        // Keep whatever the live view had found.
                        if let Some(mut live) = self.take_live_tab() {
                            live.scanning = false;
                            live.cancelled = true;
                            self.open_tab(live);
                        }
                        let text = self.i18n.ta("scan-failed", &[("error", error.into())]);
                        self.notify(text, true);
                    }
                }
            }
        }
    }

    /// Shows a partial tree from the running scan: in its own tab, opened
    /// on the first one and updated in place after that.
    fn show_partial(&mut self, tree: storagemap_core::Tree, elapsed: std::time::Duration) {
        if let Some(view) = self.tabs_mut().find(|v| v.scanning) {
            view.replace_tree(tree);
            view.elapsed = elapsed;
            return;
        }
        let mut view = ScanView::new(storagemap_core::ScanResult {
            tree,
            backend: storagemap_core::Backend::Portable,
            elapsed,
            errors: 0,
            cancelled: false,
        });
        view.scanning = true;
        self.open_tab(view);
    }

    /// Every open scan tab, shown or not.
    fn tabs_mut(&mut self) -> impl Iterator<Item = &mut ScanView> {
        self.scan.iter_mut().chain(self.parked.iter_mut())
    }

    fn tabs(&mut self) -> Tabs<'_, ScanView> {
        Tabs {
            shown: &mut self.scan,
            parked: &mut self.parked,
            active: &mut self.active_tab,
        }
    }

    /// Number of open scan tabs.
    pub fn tab_count(&self) -> usize {
        self.parked.len() + usize::from(self.scan.is_some())
    }

    /// The tab at position `index`, and whether it is the one shown.
    pub fn tab(&self, index: usize) -> Option<(&ScanView, bool)> {
        crate::tabs::get(self.scan.as_ref(), &self.parked, self.active_tab, index)
    }

    fn close_tab(&mut self, index: usize) {
        if let Some((view, _)) = self.tab(index)
            && view.scanning
            && let Some(job) = &self.job
        {
            job.cancel();
        }
        self.tabs().close(index);
    }

    /// Shows `view` as a tab: replacing the tab of the same folder, or
    /// added after the others.
    fn open_tab(&mut self, view: ScanView) {
        self.tabs().open(view, |a, b| {
            a.tree.root_path() == b.tree.root_path() && a.saved_at == b.saved_at
        });
    }

    /// Removes and returns the tab showing the running scan, if any.
    fn take_live_tab(&mut self) -> Option<ScanView> {
        self.tabs().take(|v| v.scanning)
    }

    /// A folder dropped on the window is scanned.
    pub fn dropped(&mut self, path: PathBuf) {
        if path.is_dir() {
            self.actions.push(Action::StartScan(path));
        }
    }

    pub fn apply(&mut self, action: Action) {
        match action {
            Action::StartScan(path) => self.start_scan(path),
            Action::PickFolder => {
                if let Some(dir) = rfd::FileDialog::new()
                    .set_title(self.i18n.logical("action-scan-folder"))
                    .pick_folder()
                {
                    self.start_scan(dir);
                }
            }
            Action::Rescan => {
                if let Some(root) = self.scan.as_ref().map(|s| s.tree.root_path().to_path_buf()) {
                    self.start_scan(root);
                }
            }
            Action::Stop => {
                if let Some(job) = &self.job {
                    job.cancel();
                }
            }
            Action::Home => {
                // Open tabs stay; the start screen picks the next folder.
                self.tabs().park();
            }
            Action::SwitchTab(index) => self.tabs().switch(index),
            Action::ToggleMark(id) => self.with_scan(|s| {
                if !s.marked.remove(&id) {
                    s.marked.insert(id);
                }
            }),
            Action::MarkAll(ids) => self.with_scan(|s| s.marked.extend(ids)),
            Action::ClearMarks => self.with_scan(|s| s.marked.clear()),
            Action::RevealInTab { root, path } => {
                let index = (0..self.tab_count())
                    .find(|&i| self.tab(i).is_some_and(|(v, _)| v.tree.root_path() == root));
                if let Some(index) = index {
                    self.tabs().switch(index);
                    if let Some(scan) = &mut self.scan
                        && let Some(id) = scan.tree.find(&path)
                    {
                        scan.set_focus(id);
                        scan.tab = Tab::Details;
                    }
                }
            }
            Action::CloseTab(index) => self.close_tab(index),
            Action::Focus(id) => self.with_scan(|s| s.set_focus(id)),
            Action::Select(id) => self.with_scan(|s| s.select(id)),
            Action::Up => self.with_scan(ScanView::up),
            Action::Open(id) => self.on_path(id, |p| platform::open(&p)),
            Action::Reveal(id) => self.on_path(id, |p| platform::reveal(&p)),
            Action::CopyPath(id) => {
                if let Some(path) = self.path_of(id) {
                    self.window.clipboard = Some(path.to_string_lossy().into_owned());
                    self.notify(self.i18n.t("copied"), false);
                }
            }
            Action::AskTrash(_)
            | Action::Bulk(_)
            | Action::RunBulkTrash
            | Action::RunBulkRename(_)
                if self.scan.as_ref().is_some_and(|s| s.saved_at.is_some()) =>
            {
                self.notify(self.i18n.t("saved-read-only"), true);
            }
            Action::AskTrash(id) => {
                let Some(path) = self.path_of(id) else { return };
                if self.scan.as_ref().is_some_and(|s| s.scanning) {
                    self.notify(self.i18n.t("wait-for-scan"), true);
                    return;
                }
                match platform::trash_location(&path) {
                    platform::TrashLocation::Root => self.confirm_empty = Some(id),
                    platform::TrashLocation::Inside => {
                        self.notify(self.i18n.t("already-in-trash"), true)
                    }
                    platform::TrashLocation::Outside => {
                        if self.scan.as_ref().is_some_and(|s| s.tree.root() != id) {
                            self.confirm_trash = Some(id);
                        }
                    }
                }
            }
            Action::ConfirmEmptyTrash => self.start_emptying(),
            Action::ConfirmTrash => self.trash_confirmed(),
            Action::ScanSubtree(id) => {
                if let Some(path) = self.path_of(id) {
                    self.start_scan(path);
                }
            }
            Action::ExportCsv => self.show_export = self.scan.is_some(),
            Action::ConfirmExport => {
                self.show_export = false;
                let depth = self.settings.export_depth.map_or(usize::MAX, usize::from);
                self.export_report(Scope::Folder(depth));
            }
            Action::CopyReport => {
                self.show_export = false;
                self.copy_report(Scope::Folder(CLIPBOARD_DEPTH));
            }
            Action::SetLang(lang) => {
                self.settings.lang = lang;
                self.i18n = I18n::new(self.settings.effective_lang());
            }
            Action::RunAsAdmin => {
                let root = self.scan.as_ref().map(|s| s.tree.root_path().to_path_buf());
                match platform::relaunch_elevated(root.as_deref()) {
                    Ok(()) => self.window.close = true,
                    Err(e) => self.notify(self.i18n.v(&e.to_string()), true),
                }
            }
            Action::Integrate(install) => {
                let label = self.i18n.logical("action-integrate");
                let (ok_id, result) = (
                    if install {
                        "integration-done"
                    } else {
                        "integration-removed"
                    },
                    platform::set_file_manager_integration(install, &label),
                );
                match result {
                    Ok(()) => self.notify(self.i18n.t(ok_id), false),
                    Err(e) => {
                        let text = self
                            .i18n
                            .ta("integration-failed", &[("error", e.to_string().into())]);
                        self.notify(text, true);
                    }
                }
            }
            Action::SaveSnapshot => self.save_snapshot_now(),
            Action::CompareWith(file) => self.compare_with(&file),
            Action::OpenSnapshot(file) => self.open_snapshot(&file),
            Action::BrowseOpenSnapshot => {
                if self.opening_snapshot() {
                    return;
                }
                let mut dialog = rfd::FileDialog::new()
                    .set_title(self.i18n.logical("action-open-snapshot"))
                    .add_filter("StorageMap snapshot", &["smap"]);
                if let Some(dir) = platform::snapshot_dir() {
                    dialog = dialog.set_directory(dir);
                }
                if let Some(file) = dialog.pick_file() {
                    self.open_snapshot(&file);
                }
            }
            Action::BrowseSnapshot => {
                let mut dialog = rfd::FileDialog::new()
                    .set_title(self.i18n.logical("compare-browse"))
                    .add_filter("StorageMap snapshot", &["smap"]);
                if let Some(dir) = platform::snapshot_dir() {
                    dialog = dialog.set_directory(dir);
                }
                if let Some(file) = dialog.pick_file() {
                    self.compare_with(&file);
                }
            }
            Action::ClearComparison => self.with_scan(|s| s.comparison = None),
            Action::SetDuplicateMinSize(size) => self.settings.duplicate_min_size = size,
            Action::SetDuplicateSha256(on) => self.settings.duplicate_sha256 = on,
            Action::ExportDuplicates => self.export_duplicates(),
            Action::Bulk(request) => self.bulk_request(request),
            Action::RunBulkTrash => self.start_bulk(crate::bulk::Kind::Trash),
            Action::RunBulkRename(plans) => self.start_bulk(crate::bulk::Kind::Rename(plans)),
            Action::ToggleColumn(table, column) => self.settings.toggle_column(table, column),
            Action::SetColumnOrder(table, order) => {
                let order = order.into_iter().map(str::to_owned).collect();
                self.settings.column_order.insert(table.to_owned(), order);
            }
            Action::ResetColumns(table) => self.settings.reset_columns(table),
            Action::SetChartStyle(style) => self.settings.chart_style = style,
            Action::ExportSearch => self.export_report(Scope::SearchResults),
            Action::CopySearch => self.copy_report(Scope::SearchResults),
            Action::SaveSearch(search) => {
                let saved = &mut self.settings.saved_searches;
                saved.retain(|s| s.name != search.name);
                saved.push(search);
            }
            Action::DeleteSavedSearch(index) => {
                if index < self.settings.saved_searches.len() {
                    self.settings.saved_searches.remove(index);
                }
            }
            Action::OpenSettings => self.show_settings = true,
            Action::CheckUpdates => {
                self.update_dismissed = false;
                self.settings.skipped_update = None;
                self.updater.start_check(&self.waker);
                self.settings.last_update_check = fmt::now_unix();
            }
            Action::InstallUpdate => self.updater.start_install(&self.waker),
            Action::DismissUpdate => self.update_dismissed = true,
            Action::ShowReleaseNotes(show) => self.show_release_notes = show,
            Action::SkipUpdate(version) => {
                self.settings.skipped_update = Some(version);
                self.update_dismissed = true;
                self.show_release_notes = false;
            }
            Action::RestartApp => match crate::update::relaunch() {
                Ok(()) => self.window.close = true,
                Err(e) => self.notify(self.i18n.v(&e.to_string()), true),
            },
            Action::OpenUrl(url) => {
                if let Err(e) = open::that_detached(&url) {
                    let text = self
                        .i18n
                        .ta("open-failed", &[("error", e.to_string().into())]);
                    self.notify(text, true);
                }
            }
        }
    }

    fn start_scan(&mut self, path: PathBuf) {
        if let Some(job) = self.job.take() {
            job.cancel();
        }
        // A replaced scan's tab keeps what it found so far.
        for view in self.tabs_mut().filter(|v| v.scanning) {
            view.scanning = false;
            view.cancelled = true;
        }
        // Rescanning an open folder updates its tab in place, keeping the
        // user's place, instead of opening a fresh one.
        let root = std::path::absolute(&path).unwrap_or_else(|_| path.clone());
        if let Some(view) = self
            .tabs_mut()
            .find(|v| v.tree.root_path() == root && v.saved_at.is_none())
        {
            view.scanning = true;
        }
        let opts = ScanOptions {
            cross_filesystems: self.settings.cross_filesystems,
            prefer_mft: self.settings.prefer_mft,
            threads: 0,
            filter: self.settings.scan_filter.clone(),
        };
        match ScanJob::start(path, opts, self.waker.clone()) {
            Ok(job) => self.job = Some(job),
            Err(e) => {
                for view in self.tabs_mut() {
                    view.scanning = false;
                }
                self.notify(self.i18n.v(&e.to_string()), true);
            }
        }
    }

    fn with_scan(&mut self, f: impl FnOnce(&mut ScanView)) {
        if let Some(scan) = &mut self.scan {
            f(scan);
        }
    }

    fn path_of(&self, id: NodeId) -> Option<PathBuf> {
        self.scan.as_ref().map(|s| s.tree.path(id))
    }

    fn on_path(&mut self, id: NodeId, f: impl FnOnce(PathBuf) -> std::io::Result<()>) {
        if let Some(path) = self.path_of(id)
            && let Err(e) = f(path)
        {
            let text = self
                .i18n
                .ta("open-failed", &[("error", e.to_string().into())]);
            self.notify(text, true);
        }
    }

    fn trash_confirmed(&mut self) {
        let (Some(id), Some(scan)) = (self.confirm_trash.take(), self.scan.as_mut()) else {
            return;
        };
        let path = scan.tree.path(id);
        let name = scan.tree.name(id).into_owned();
        match trash::delete(&path) {
            Ok(()) => {
                scan.remove(id);
                let text = self.i18n.ta("trashed", &[("name", name.into())]);
                self.notify(text, false);
            }
            Err(e) => {
                let text = self
                    .i18n
                    .ta("trash-failed", &[("error", e.to_string().into())]);
                self.notify(text, true);
            }
        }
    }

    /// The tree report's titles and type names in the user's language.
    fn report_labels(&self) -> ReportLabels {
        let i = &self.i18n;
        let (size_id, allocated_id) = if self.settings.export_readable {
            ("col-size", "col-allocated")
        } else {
            ("csv-bytes", "csv-allocated-bytes")
        };
        ReportLabels {
            headers: [
                "col-path",
                "col-type",
                size_id,
                allocated_id,
                "col-files",
                "col-folders",
                "col-percent",
                "csv-modified-utc",
            ]
            .map(|id| i.logical(id)),
            kinds: ["type-folder", "type-file", "type-link", "type-other"].map(|id| i.logical(id)),
            include: self.settings.export_include,
            columns: if self.settings.export_columns.is_empty() {
                (0..export::COLUMN_KEYS.len()).collect()
            } else {
                self.settings.export_columns.clone()
            },
        }
    }

    /// Writes a report in `format`, or as tab-separated text for the
    /// clipboard when `format` is `None`.
    fn write_report<W: std::io::Write + std::io::Seek>(
        &self,
        scope: Scope,
        out: W,
        format: Option<Format>,
    ) -> std::io::Result<()> {
        let Some(scan) = &self.scan else {
            return Ok(());
        };
        let (i, unit) = (&self.i18n, self.settings.unit);
        let readable_fmt = |bytes: u64| fmt::size(bytes, unit, 1, |k| i.logical(k));
        let readable = self
            .settings
            .export_readable
            .then_some(&readable_fmt as &dyn Fn(u64) -> String);
        let labels = self.report_labels();
        let rtl = i.is_rtl();
        let title = format!("StorageMap · {}", scan.tree.path(scan.focus).display());
        let lang = self.settings.effective_lang().code();
        let mut writer: Box<dyn ReportWriter + '_> = match format {
            None => {
                let w = Delimited::tsv(out);
                Box::new(match readable {
                    Some(r) => w.readable_sizes(r),
                    None => w,
                })
            }
            Some(Format::Csv) => {
                let w = Delimited::csv(out).with_bom();
                Box::new(match readable {
                    Some(r) => w.readable_sizes(r),
                    None => w,
                })
            }
            Some(Format::Excel) => {
                let w = formats::Excel::new(out, rtl);
                Box::new(match readable {
                    Some(r) => w.readable_sizes(r),
                    None => w,
                })
            }
            Some(Format::Html) => {
                let w = formats::Html::new(out, &title, lang, rtl);
                Box::new(match readable {
                    Some(r) => w.readable_sizes(r),
                    None => w,
                })
            }
            Some(Format::Json) => Box::new(formats::Json::new(out, labels.keys())),
            Some(Format::Text) => {
                let w = formats::Text::new(out);
                Box::new(match readable {
                    Some(r) => w.readable_sizes(r),
                    None => w,
                })
            }
        };
        match scope {
            Scope::Folder(depth) => {
                export::write_tree(&scan.tree, scan.focus, depth, &labels, writer.as_mut())
            }
            Scope::SearchResults => {
                let entries = scan
                    .search_results()
                    .iter()
                    .map(|h| (h.tree(&scan.tree, &self.parked), h.id));
                export::write_entries(entries, &labels, writer.as_mut())
            }
        }
    }

    fn export_report(&mut self, scope: Scope) {
        if self.scan.is_none() {
            return;
        }
        let format = self.settings.export_format;
        let ext = format.extension();
        let file_name = match scope {
            Scope::Folder(_) => format!("storagemap.{ext}"),
            Scope::SearchResults => format!("storagemap-search.{ext}"),
        };
        let Some(target) = rfd::FileDialog::new()
            .set_title(self.i18n.logical("export-title"))
            .set_file_name(file_name)
            .add_filter(ext.to_uppercase(), &[ext])
            .save_file()
        else {
            return;
        };
        let result =
            std::fs::File::create(&target).and_then(|f| self.write_report(scope, f, Some(format)));
        if result.is_err() {
            // Don't leave half a report behind.
            let _ = std::fs::remove_file(&target);
        }
        let text = match &result {
            Ok(()) => self
                .i18n
                .ta("exported", &[("path", target.display().to_string().into())]),
            Err(e) => self
                .i18n
                .ta("export-failed", &[("error", e.to_string().into())]),
        };
        self.notify(text, result.is_err());
    }

    /// Copies the report as tab-separated text, which pastes into
    /// spreadsheets as a table.
    fn copy_report(&mut self, scope: Scope) {
        let mut buf = std::io::Cursor::new(Vec::new());
        let result = self.write_report(scope, &mut buf, None);
        match result {
            Ok(()) => {
                self.window.clipboard = Some(String::from_utf8_lossy(buf.get_ref()).into_owned());
                self.notify(self.i18n.t("report-copied"), false);
            }
            Err(e) => {
                let text = self
                    .i18n
                    .ta("export-failed", &[("error", e.to_string().into())]);
                self.notify(text, true);
            }
        }
    }

    /// Asks where (for move, copy and zip) or confirms, then starts.
    fn bulk_request(&mut self, request: BulkRequest) {
        let Some(scan) = &self.scan else { return };
        let top = scan.marked_top();
        if top.is_empty() || self.bulk.is_some() {
            return;
        }
        let pick_folder = |title: &str| {
            rfd::FileDialog::new()
                .set_title(self.i18n.logical(title))
                .pick_folder()
        };
        match request {
            BulkRequest::MoveTo => {
                if let Some(dest) = pick_folder("bulk-move-title") {
                    self.start_bulk(crate::bulk::Kind::MoveTo(dest));
                }
            }
            BulkRequest::CopyTo => {
                if let Some(dest) = pick_folder("bulk-copy-title") {
                    self.start_bulk(crate::bulk::Kind::CopyTo(dest));
                }
            }
            BulkRequest::Zip => {
                let name = match top.as_slice() {
                    [one] => format!("{}.zip", scan.tree.name(*one)),
                    _ => "archive.zip".to_owned(),
                };
                if let Some(archive) = rfd::FileDialog::new()
                    .set_title(self.i18n.logical("bulk-zip-title"))
                    .set_file_name(name)
                    .add_filter("ZIP", &["zip"])
                    .save_file()
                {
                    self.start_bulk(crate::bulk::Kind::Zip(archive));
                }
            }
            BulkRequest::Rename => {
                let paths = top.iter().map(|&id| scan.tree.path(id)).collect();
                self.rename = Some(model::rename::RenameDialog::new(paths));
            }
            BulkRequest::Trash => self.confirm_bulk_trash = true,
        }
    }

    /// Runs `kind` on the marked entries of the shown scan.
    fn start_bulk(&mut self, kind: crate::bulk::Kind) {
        let Some(scan) = &self.scan else { return };
        let items: Vec<(NodeId, PathBuf)> = match &kind {
            crate::bulk::Kind::Rename(plans) => plans
                .iter()
                .map(|p| {
                    (
                        scan.tree.find(&p.from).unwrap_or(scan.tree.root()),
                        p.from.clone(),
                    )
                })
                .collect(),
            _ => scan
                .marked_top()
                .into_iter()
                .map(|id| (id, scan.tree.path(id)))
                .collect(),
        };
        let bytes = items.iter().map(|(id, _)| scan.tree.node(*id).size).sum();
        let root = scan.tree.root_path().to_path_buf();
        match crate::bulk::Job::start(kind, items, bytes, &self.waker) {
            Ok(job) => self.bulk = Some((job, root)),
            Err(e) => self.notify(self.i18n.v(&e.to_string()), true),
        }
    }

    /// Reports a finished bulk action and brings the scan up to date.
    fn poll_bulk(&mut self) {
        let Some((job, root)) = &self.bulk else {
            return;
        };
        let Some(outcome) = job.poll() else { return };
        let (kind, root) = (job.kind.clone(), root.clone());
        self.bulk = None;
        let ok: Vec<NodeId> = outcome
            .iter()
            .filter(|(_, r)| r.is_ok())
            .map(|(id, _)| *id)
            .collect();
        let errors: Vec<&String> = outcome
            .iter()
            .filter_map(|(_, r)| r.as_ref().err())
            .collect();
        let i = &self.i18n;
        let mut text = i.count(kind.done_id(), ok.len() as u64);
        if let Some(first) = errors.first() {
            text = format!(
                "{text} · {}",
                i.la(
                    "dup-failed",
                    &[
                        ("count", (errors.len() as u64).into()),
                        ("error", (*first).clone().into())
                    ]
                )
            );
        }
        self.notify(i.v(&text), !errors.is_empty());
        let shown = self.scan.as_mut().filter(|s| s.tree.root_path() == root);
        // What changed on disk inside the scanned folder.
        let changed_inside = match &kind {
            crate::bulk::Kind::Trash => false,
            crate::bulk::Kind::MoveTo(_) | crate::bulk::Kind::Rename(_) => !ok.is_empty(),
            crate::bulk::Kind::CopyTo(dest) | crate::bulk::Kind::Zip(dest) => {
                !ok.is_empty() && dest.starts_with(&root)
            }
        };
        if let Some(scan) = shown {
            for &id in &ok {
                scan.marked.remove(&id);
                if matches!(kind, crate::bulk::Kind::Trash) {
                    scan.remove(id);
                }
            }
        }
        if changed_inside {
            self.actions.push(Action::StartScan(root));
        }
    }

    fn export_duplicates(&mut self) {
        let Some(scan) = &self.scan else { return };
        let Some(target) = rfd::FileDialog::new()
            .set_title(self.i18n.logical("action-export-csv"))
            .set_file_name("storagemap-duplicates.csv")
            .add_filter("CSV", &["csv"])
            .save_file()
        else {
            return;
        };
        let (i, unit) = (&self.i18n, self.settings.unit);
        let readable_fmt = |bytes: u64| fmt::size(bytes, unit, 1, |k| i.logical(k));
        let readable = self
            .settings
            .export_readable
            .then_some(&readable_fmt as &dyn Fn(u64) -> String);
        let headers = [
            i.logical("dup-col-group"),
            "SHA-256".to_owned(),
            i.logical("col-path"),
            i.logical(if readable.is_some() {
                "col-size"
            } else {
                "csv-bytes"
            }),
            i.logical("csv-modified-utc"),
        ];
        let result = std::fs::File::create(&target)
            .and_then(|f| model::duplicates::export(scan, headers, readable, f));
        let text = match &result {
            Ok(()) => i.ta("exported", &[("path", target.display().to_string().into())]),
            Err(e) => i.ta("export-failed", &[("error", e.to_string().into())]),
        };
        self.notify(text, result.is_err());
    }

    /// Lists earlier snapshots of the scanned folder and compares with the
    /// newest, so "what changed since last time" is ready immediately.
    fn attach_history(view: &mut ScanView) {
        let Some(dir) = platform::snapshot_dir() else {
            return;
        };
        view.snapshots = snapshot::list(&dir, Some(view.tree.root_path()));
        // A saved scan compares with the ones taken before it.
        if let Some(taken) = view.saved_at {
            view.snapshots.retain(|s| s.taken_at < taken);
        }
        if let Some(latest) = view.snapshots.first() {
            match Snapshot::load(&latest.file).and_then(|s| Comparison::new(&view.tree, &s)) {
                Ok(cmp) => view.comparison = Some(cmp),
                Err(err) => {
                    tracing::warn!(%err, file = %latest.file.display(), "cannot compare with snapshot")
                }
            }
        }
    }

    fn save_snapshot_now(&mut self) {
        let (Some(scan), Some(dir)) = (&self.scan, platform::snapshot_dir()) else {
            return;
        };
        let snap = Snapshot::capture(&scan.tree, fmt::now_unix(), DEFAULT_MIN_FILE_SIZE);
        match snap.save(&dir) {
            Ok(_) => {
                prune_snapshots(&dir, &snap.root);
                self.notify(self.i18n.t("snapshot-saved"), false);
            }
            Err(e) => {
                let text = self
                    .i18n
                    .ta("snapshot-failed", &[("error", e.to_string().into())]);
                self.notify(text, true);
            }
        }
    }

    /// Shows a saved scan in its own read-only tab, compared with the
    /// snapshot before it when there is one.
    fn open_snapshot(&mut self, file: &std::path::Path) {
        if self.opening_snapshot() {
            return;
        }
        let file = file.to_path_buf();
        match Task::start("storagemap-open-snapshot", self.waker.clone(), move || {
            let snap = Snapshot::load(&file).map_err(|err| err.to_string())?;
            let mut view = ScanView::new(storagemap_core::ScanResult {
                tree: snap.to_tree(),
                backend: storagemap_core::Backend::Portable,
                elapsed: Duration::ZERO,
                errors: 0,
                cancelled: false,
            });
            view.saved_at = Some(snap.taken_at);
            Self::attach_history(&mut view);
            Ok(view)
        }) {
            Ok(task) => self.snapshot_task = Some(task),
            Err(err) => self.snapshot_open_failed(err.to_string()),
        }
    }

    pub fn opening_snapshot(&self) -> bool {
        self.snapshot_task.is_some()
    }

    fn snapshot_open_failed(&mut self, error: String) {
        let text = self
            .i18n
            .ta("snapshot-open-failed", &[("error", error.into())]);
        self.notify(text, true);
    }

    fn poll_open_snapshot(&mut self) {
        if let Some(result) = self.snapshot_task.as_ref().and_then(Task::poll) {
            self.snapshot_task = None;
            match result {
                Ok(view) => self.open_tab(view),
                Err(error) => self.snapshot_open_failed(error),
            }
        }
    }

    fn compare_with(&mut self, file: &std::path::Path) {
        let Some(scan) = &mut self.scan else { return };
        match Snapshot::load(file).and_then(|s| Comparison::new(&scan.tree, &s)) {
            Ok(cmp) => {
                scan.comparison = Some(cmp);
                scan.tab = Tab::Changes;
            }
            Err(e) => {
                let text = self
                    .i18n
                    .ta("compare-failed", &[("error", e.to_string().into())]);
                self.notify(text, true);
            }
        }
    }

    /// Daily background update check, if enabled.
    fn maybe_check_updates(&mut self) {
        let now = fmt::now_unix();
        if self.settings.check_updates
            && now - self.settings.last_update_check >= crate::update::CHECK_INTERVAL_SECS
        {
            self.settings.last_update_check = now;
            self.updater.start_check(&self.waker);
        }
    }

    /// Empties the trash on a worker thread: it can hold many gigabytes.
    fn start_emptying(&mut self) {
        let (Some(id), Some(scan)) = (self.confirm_empty.take(), &self.scan) else {
            return;
        };
        let size = scan.tree.node(id).size;
        let path = scan.tree.path(id);
        let (tx, rx) = std::sync::mpsc::channel();
        let waker = self.waker.clone();
        let spawned = std::thread::Builder::new()
            .name("storagemap-empty-trash".into())
            .spawn(move || {
                let _ = tx.send(platform::empty_trash(&path));
                waker.wake();
            });
        match spawned {
            Ok(_) => {
                self.emptying = Some((id, size, rx));
                self.notify(self.i18n.t("emptying-trash"), false);
            }
            Err(e) => self.notify(self.i18n.v(&e.to_string()), true),
        }
    }

    fn poll_emptying(&mut self) {
        let Some((id, size, rx)) = &self.emptying else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err(std::io::Error::other("stopped"))
            }
        };
        let (id, size) = (*id, *size);
        self.emptying = None;
        match result {
            Ok(_) => {
                // The folder stays; everything inside it is gone.
                if let Some(scan) = &mut self.scan {
                    let children: Vec<NodeId> = scan.tree.children(id).collect();
                    for child in children {
                        scan.remove(child);
                    }
                }
                let freed = fmt::size(size, self.settings.unit, 1, |k| self.i18n.logical(k));
                let text = self.i18n.ta("trash-emptied", &[("size", freed.into())]);
                self.notify(text, false);
            }
            Err(e) => {
                let text = self
                    .i18n
                    .ta("empty-trash-failed", &[("error", e.to_string().into())]);
                self.notify(text, true);
            }
        }
    }

    fn poll_updater(&mut self) {
        self.updater.poll();
        if matches!(
            self.updater,
            crate::update::Updater::Finished(crate::update::Installed::QuitNow)
        ) {
            // The installer replaces the app and relaunches it.
            self.window.close = true;
        }
    }

    fn refresh_volumes(&mut self) {
        if let Some(result) = self.volume_task.as_ref().and_then(Task::poll) {
            self.volume_task = None;
            self.volumes_at = Some(Instant::now());
            match result {
                Ok(volumes) => self.volumes = volumes,
                Err(error) => tracing::warn!(%error, "cannot discover drives"),
            }
        }
        if self.volume_refresh_due() {
            match Task::start("storagemap-volumes", self.waker.clone(), || {
                Ok(volumes::list())
            }) {
                Ok(task) => self.volume_task = Some(task),
                Err(error) => {
                    self.volumes_at = Some(Instant::now());
                    tracing::warn!(%error, "cannot start drive discovery");
                }
            }
        }
    }

    pub fn volume_refresh_due(&self) -> bool {
        self.scan.is_none()
            && self.job.is_none()
            && self.volume_task.is_none()
            && self
                .volumes_at
                .is_none_or(|at| at.elapsed() >= VOLUME_REFRESH)
    }

    pub fn discovering_volumes(&self) -> bool {
        self.volumes_at.is_none() && self.volume_task.is_some()
    }

    /// Picks up background results and applies queued actions. Called by
    /// the UI after every user action, on wake-ups and while busy.
    pub fn tick(&mut self) {
        self.poll_job();
        self.poll_open_snapshot();
        self.refresh_volumes();
        if self.toast.as_ref().is_some_and(Toast::expired) {
            self.toast = None;
        }
        self.poll_updater();
        self.poll_emptying();
        self.poll_bulk();
        self.poll_duplicates();
        // Actions may queue more actions (a finished bulk move rescans).
        for _ in 0..4 {
            let actions = std::mem::take(&mut self.actions);
            if actions.is_empty() {
                break;
            }
            for action in actions {
                self.apply(action);
            }
        }
    }

    /// Reports a finished duplicate trash or hard-link run.
    fn poll_duplicates(&mut self) {
        let Some(scan) = &mut self.scan else { return };
        let Some(done) = model::duplicates::poll(scan) else {
            return;
        };
        let i = &self.i18n;
        let done_id = match done.op {
            model::duplicates::Op::Trash => "dup-trashed",
            model::duplicates::Op::HardLink => "dup-linked",
        };
        let mut text = i.count(done_id, done.ok as u64);
        if let Some(first) = done.failed.first() {
            text = format!(
                "{text} · {}",
                i.la(
                    "dup-failed",
                    &[
                        ("count", (done.failed.len() as u64).into()),
                        ("error", first.clone().into())
                    ]
                )
            );
        }
        let failed = !done.failed.is_empty();
        self.notify(text, failed);
    }

    /// Whether something runs in the background that the UI should watch
    /// (progress to show, results to pick up).
    pub fn busy(&self) -> bool {
        self.job.is_some()
            || self.opening_snapshot()
            || self.volume_task.is_some()
            || self.bulk.is_some()
            || self.emptying.is_some()
            || self.toast.is_some()
            || self.updater.is_busy()
            || self
                .scan
                .as_ref()
                .is_some_and(|s| model::duplicates::is_running(s) || model::search::pending(s))
    }

    /// Lets background snapshot writes finish before the app exits.
    pub fn exit(&mut self) {
        for writer in self.writers.drain(..) {
            if writer.join().is_err() {
                tracing::warn!("snapshot writer panicked");
            }
        }
    }
}

/// Captures on the UI thread (fast, read-only) and writes on a worker.
fn save_snapshot_in_background(view: &ScanView) -> Option<std::thread::JoinHandle<()>> {
    let dir = platform::snapshot_dir()?;
    let snap = Snapshot::capture(&view.tree, fmt::now_unix(), DEFAULT_MIN_FILE_SIZE);
    let spawned = std::thread::Builder::new()
        .name("storagemap-snapshot".into())
        .spawn(move || match snap.save(&dir) {
            Ok(file) => {
                tracing::info!(file = %file.display(), "snapshot saved");
                prune_snapshots(&dir, &snap.root);
            }
            Err(err) => tracing::warn!(%err, "cannot save snapshot"),
        });
    spawned
        .map_err(|err| tracing::warn!(%err, "cannot start snapshot writer"))
        .ok()
}

/// Deletes this folder's snapshots beyond the retention limit (oldest first).
fn prune_snapshots(dir: &std::path::Path, root: &std::path::Path) {
    for old in snapshot::list(dir, Some(root))
        .into_iter()
        .skip(MAX_SNAPSHOTS_PER_FOLDER)
    {
        if let Err(err) = std::fs::remove_file(&old.file) {
            tracing::warn!(%err, file = %old.file.display(), "cannot prune snapshot");
        }
    }
}

/// Seconds with one decimal, for "scanned in N s".
pub fn seconds(d: Duration) -> String {
    fmt::group(&format!("{:.1}", d.as_secs_f64()))
}
