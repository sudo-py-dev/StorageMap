//! User preferences, saved as JSON in the app's data folder.

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use storagemap_core::export::Include;
use storagemap_core::{Metric, ScanFilter};

use crate::fmt::Unit;
use crate::i18n::Lang;

const SETTINGS_FILE: &str = "settings.json";
/// A settings file larger than this is not ours; refuse it instead of
/// reading it into memory.
const MAX_SETTINGS_BYTES: u64 = 4 * 1024 * 1024;
const MAX_RECENT: usize = 5;
pub const MAX_TREEMAP_DEPTH: u8 = 12;
pub const DEFAULT_DUPLICATE_MIN_SIZE: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    pub const ALL: [Theme; 3] = [Theme::System, Theme::Light, Theme::Dark];
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// `None` follows the system language.
    pub lang: Option<Lang>,
    pub metric: Metric,
    pub theme: Theme,
    pub unit: Unit,
    pub decimals: u8,
    pub treemap_depth: u8,
    pub treemap_files: bool,
    pub treemap_labels: bool,
    /// Colour the names of items that take an unusually large share.
    pub highlight_large: bool,
    pub chart_style: crate::model::chart::Style,
    pub cross_filesystems: bool,
    pub prefer_mft: bool,
    pub recent: Vec<PathBuf>,
    /// Save a snapshot after every completed scan (enables "what changed").
    pub auto_snapshot: bool,
    /// Smallest file the duplicate finder considers.
    pub duplicate_min_size: u64,
    /// Also compute a SHA-256 checksum of each duplicate group.
    pub duplicate_sha256: bool,
    /// Ask GitHub once a day whether a newer release exists.
    pub check_updates: bool,
    /// Unix seconds of the last update check.
    pub last_update_check: i64,
    /// Interface zoom (also changed with Ctrl +/-).
    pub ui_scale: f32,
    /// The window has been sized to the monitor once.
    pub window_sized: bool,
    /// A release the user chose to skip.
    pub skipped_update: Option<String>,
    /// Rows the CSV report lists.
    pub export_include: Include,
    /// Write sizes in reports as "1.4 GB" rather than bytes.
    pub export_readable: bool,
    pub export_format: storagemap_core::formats::Format,
    /// Folder levels a report goes down; `None` for all.
    pub export_depth: Option<u8>,
    /// Report columns, as indices into `export::COLUMN_KEYS`; empty for all.
    pub export_columns: Vec<usize>,
    /// Files and folders every scan leaves out or limits itself to.
    pub scan_filter: ScanFilter,
    /// Columns the user hid, by table id, as column title ids.
    pub hidden_columns: BTreeMap<String, Vec<String>>,
    /// Column order the user chose, by table id; columns not listed keep
    /// their default place after the listed ones.
    pub column_order: BTreeMap<String, Vec<String>>,
    pub saved_searches: Vec<crate::model::search::SavedSearch>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            lang: None,
            metric: Metric::Size,
            theme: Theme::System,
            unit: Unit::Auto,
            decimals: 1,
            treemap_depth: 6,
            treemap_files: true,
            treemap_labels: true,
            highlight_large: true,
            chart_style: crate::model::chart::Style::Donut,
            cross_filesystems: false,
            prefer_mft: true,
            recent: Vec::new(),
            auto_snapshot: true,
            duplicate_min_size: DEFAULT_DUPLICATE_MIN_SIZE,
            duplicate_sha256: false,
            check_updates: true,
            last_update_check: 0,
            ui_scale: 1.0,
            window_sized: false,
            skipped_update: None,
            export_include: Include::All,
            export_readable: true,
            export_format: storagemap_core::formats::Format::Csv,
            export_depth: None,
            export_columns: Vec::new(),
            scan_filter: ScanFilter::default(),
            hidden_columns: default_hidden_columns(),
            column_order: BTreeMap::new(),
            saved_searches: Vec::new(),
        }
    }
}

/// Details columns few people need, hidden until asked for from the
/// header's right-click menu.
fn default_hidden_columns() -> BTreeMap<String, Vec<String>> {
    let details = ["col-accessed", "col-created", "col-attributes", "col-owner"];
    BTreeMap::from([("details".to_owned(), details.map(str::to_owned).to_vec())])
}

/// Where settings live, if the platform has a data folder.
pub fn settings_path() -> Option<PathBuf> {
    crate::platform::data_dir().map(|d| d.join(SETTINGS_FILE))
}

/// Reads settings from `path`. A missing file means defaults; a file that
/// exists but cannot be read or parsed is an error, so the caller can keep
/// it instead of overwriting the user's preferences with defaults.
pub fn load(path: &Path) -> std::io::Result<Settings> {
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Settings::default()),
        Err(e) => return Err(e),
    };
    let mut text = String::new();
    file.take(MAX_SETTINGS_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_SETTINGS_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "settings file is too large",
        ));
    }
    serde_json::from_str(&text).map_err(std::io::Error::other)
}

/// Writes settings atomically: a temporary file next to `path`, then a
/// rename, so a crash mid-write never leaves a half-written file.
pub fn save(path: &Path, settings: &Settings) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_vec_pretty(settings).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(&json)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)
}

impl Settings {
    pub fn effective_lang(&self) -> Lang {
        self.lang.unwrap_or_else(Lang::system)
    }

    pub fn column_hidden(&self, table: &str, column: &str) -> bool {
        self.hidden_columns
            .get(table)
            .is_some_and(|cols| cols.iter().any(|c| c == column))
    }

    pub fn toggle_column(&mut self, table: &str, column: &str) {
        let cols = self.hidden_columns.entry(table.to_owned()).or_default();
        if let Some(i) = cols.iter().position(|c| c == column) {
            cols.remove(i);
        } else {
            cols.push(column.to_owned());
        }
        if cols.is_empty() {
            self.hidden_columns.remove(table);
        }
    }

    /// Puts the columns of `table` back to their default set and order.
    pub fn reset_columns(&mut self, table: &str) {
        match default_hidden_columns().remove(table) {
            Some(cols) => self.hidden_columns.insert(table.to_owned(), cols),
            None => self.hidden_columns.remove(table),
        };
        self.column_order.remove(table);
    }

    pub fn remember(&mut self, path: PathBuf) {
        self.recent.retain(|p| p != &path);
        self.recent.insert(0, path);
        self.recent.truncate(MAX_RECENT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_is_deduplicated_and_bounded() {
        let mut s = Settings::default();
        for i in 0..20 {
            s.remember(PathBuf::from(format!("/p{i}")));
        }
        s.remember(PathBuf::from("/p15"));
        assert_eq!(s.recent.len(), MAX_RECENT);
        assert_eq!(s.recent[0], PathBuf::from("/p15"));
        assert_eq!(
            s.recent
                .iter()
                .filter(|p| p.as_path() == std::path::Path::new("/p15"))
                .count(),
            1
        );
    }

    #[test]
    fn columns_toggle_per_table() {
        let mut s = Settings::default();
        s.toggle_column("details", "col-type");
        assert!(s.column_hidden("details", "col-type"));
        assert!(!s.column_hidden("search", "col-type"));
        s.toggle_column("details", "col-type");
        assert!(!s.column_hidden("details", "col-type"));
        assert_eq!(s.hidden_columns, Settings::default().hidden_columns);
    }

    #[test]
    fn save_then_load_round_trips_and_bad_files_are_errors() {
        let dir = std::env::temp_dir().join(format!("storagemap-settings-{}", std::process::id()));
        let path = dir.join("settings.json");
        assert_eq!(load(&path).expect("missing is default").decimals, 1);
        let s = Settings {
            decimals: 3,
            ..Settings::default()
        };
        save(&path, &s).expect("save");
        assert_eq!(load(&path).expect("load").decimals, 3);
        std::fs::write(&path, "{ not json").expect("write");
        assert!(
            load(&path).is_err(),
            "a broken file must not become defaults"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_settings_files_still_load() {
        let s: Settings =
            serde_json::from_str(r#"{"decimals":2,"unknown_future_field":true}"#).expect("parse");
        assert_eq!(s.decimals, 2);
        assert!(s.treemap_files);
    }
}
