//! Cleanup: grouped suggestions of space that is usually safe to free.

use storagemap_core::cleanup::{self, CleanupKind, Suggestion};

use super::ScanView;
use crate::fmt;
use crate::glyph;

/// Most items collected per category.
const PER_KIND: usize = 200;
/// Items shown per category before "Show all".
pub const PREVIEW: usize = 5;

/// Icon, title and explanation of a category.
pub fn label(kind: CleanupKind) -> (&'static str, &'static str, &'static str) {
    match kind {
        CleanupKind::Trash => (glyph::TRASH, "cleanup-trash", "cleanup-trash-hint"),
        CleanupKind::Cache => (glyph::DATABASE, "cleanup-cache", "cleanup-cache-hint"),
        CleanupKind::BuildOutput => (glyph::WRENCH, "cleanup-build", "cleanup-build-hint"),
        CleanupKind::PackageCache => (glyph::PACKAGE, "cleanup-packages", "cleanup-packages-hint"),
        CleanupKind::Temp => (glyph::HOURGLASS, "cleanup-temp", "cleanup-temp-hint"),
        CleanupKind::Logs => (glyph::SCROLL, "cleanup-logs", "cleanup-logs-hint"),
        CleanupKind::CrashDumps => (glyph::BUG, "cleanup-dumps", "cleanup-dumps-hint"),
        CleanupKind::OldDownloads => (
            glyph::DOWNLOAD,
            "cleanup-downloads",
            "cleanup-downloads-hint",
        ),
    }
}

/// Suggestions for the focused folder (cached per folder and scan).
pub fn suggestions(scan: &mut ScanView) -> &[Suggestion] {
    let (tree, focus) = (&scan.tree, scan.focus);
    scan.cleanup.get((focus, scan.generation), || {
        cleanup::suggestions(tree, focus, fmt::now_unix(), PER_KIND)
    })
}

/// Total suggested for the focused folder.
pub fn reclaimable(scan: &mut ScanView) -> u64 {
    suggestions(scan).iter().map(|s| s.size).sum()
}
