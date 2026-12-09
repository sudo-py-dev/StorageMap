//! Largest files, types, owners and ages of the focused folder.

use storagemap_core::Metric;
use storagemap_core::NodeId;
use storagemap_core::analysis::{self, AgeBucket, AgeStat, ExtensionStat, OwnerStat};

use super::ScanView;
use crate::fmt;

/// Largest files listed.
const TOP_FILES: usize = 500;

pub fn age_label_id(bucket: AgeBucket) -> &'static str {
    match bucket {
        AgeBucket::Week => "age-week",
        AgeBucket::Month => "age-month",
        AgeBucket::HalfYear => "age-half-year",
        AgeBucket::Year => "age-year",
        AgeBucket::TwoYears => "age-two-years",
        AgeBucket::FiveYears => "age-five-years",
        AgeBucket::Older => "age-older",
    }
}

pub fn age_metric(s: &AgeStat, metric: Metric) -> u64 {
    match metric {
        Metric::Size => s.size,
        Metric::Allocated => s.allocated,
        Metric::FileCount => s.files,
    }
}

pub fn top_files(scan: &mut ScanView, metric: Metric) -> &[NodeId] {
    let (tree, focus) = (&scan.tree, scan.focus);
    scan.top_files.get((focus, metric, scan.generation), || {
        analysis::top_files(tree, focus, metric, TOP_FILES)
    })
}

pub fn types(scan: &mut ScanView, metric: Metric) -> &[ExtensionStat] {
    let (tree, focus) = (&scan.tree, scan.focus);
    scan.types.get((focus, metric, scan.generation), || {
        analysis::extensions(tree, focus, metric)
    })
}

pub fn owners(scan: &mut ScanView, metric: Metric) -> &[OwnerStat] {
    let (tree, focus) = (&scan.tree, scan.focus);
    scan.owners.get((focus, metric, scan.generation), || {
        analysis::owners(tree, focus, metric)
    })
}

/// Whether the scan knows who owns its files, so a by-owner view is worth offering.
pub fn owners_known(scan: &mut ScanView, metric: Metric) -> bool {
    owners(scan, metric)
        .iter()
        .any(|o| o.owner != storagemap_core::NO_OWNER)
}

pub fn ages(scan: &mut ScanView) -> &[AgeStat; 7] {
    let (tree, focus) = (&scan.tree, scan.focus);
    scan.ages.get((focus, scan.generation), || {
        analysis::ages(tree, focus, fmt::now_unix())
    })
}
