//! Duplicates: finds identical files on a background thread, then lets the
//! user mark copies (by hand or by a keep rule) and move them to the trash
//! or replace them with hard links to the copy kept.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use storagemap_core::duplicates::{self, DuplicateGroup, DuplicateProgress, Keep};
use storagemap_core::export::{Delimited, ReportWriter, Value};
use storagemap_core::{Flags, NodeId, Tree};

use super::ScanView;
use crate::wake::Waker;

/// Minimum-size choices offered in the UI.
pub const MIN_SIZES: [u64; 5] = [
    1024,
    100 * 1024,
    1024 * 1024,
    10 * 1024 * 1024,
    100 * 1024 * 1024,
];
/// Planned changes listed in a confirmation before "and N more".
pub const PREVIEW_LINES: usize = 200;

pub struct Job {
    pub progress: Arc<DuplicateProgress>,
    rx: Receiver<Vec<DuplicateGroup>>,
}

/// What to do with the marked copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Trash,
    HardLink,
}

/// One planned change: `file` goes; `keep` (same content) stays.
#[derive(Debug, Clone)]
pub struct Change {
    pub file: NodeId,
    pub path: PathBuf,
    pub keep: PathBuf,
    pub size: u64,
}

/// A trash or hard-link run on a background thread.
pub struct OpJob {
    pub op: Op,
    pub total: usize,
    pub done: Arc<AtomicU64>,
    rx: Receiver<Vec<(NodeId, Result<(), String>)>>,
}

pub struct Found {
    pub root: NodeId,
    pub groups: Vec<DuplicateGroup>,
    pub errors: u64,
    /// Copies marked for removal.
    pub marked: HashSet<NodeId>,
    pub rule: Keep,
    /// A confirmation being shown, with its planned changes.
    pub confirm: Option<(Op, Vec<Change>)>,
    pub running: Option<OpJob>,
}

#[derive(Default)]
pub enum State {
    #[default]
    Idle,
    Running {
        job: Job,
        root: NodeId,
    },
    Done(Box<Found>),
}

/// How a finished trash or hard-link run went.
#[derive(Debug)]
pub struct Finished {
    pub op: Op,
    pub ok: usize,
    pub failed: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    Group(usize),
    File(NodeId),
}

/// Live files of a group: deleted ones and ones already linked are gone.
pub fn live(tree: &Tree, g: &DuplicateGroup) -> Vec<NodeId> {
    g.files
        .iter()
        .copied()
        .filter(|&f| {
            let flags = tree.node(f).flags;
            !flags.contains(Flags::DELETED) && !flags.contains(Flags::HARDLINK_DUP)
        })
        .collect()
}

/// Groups flattened into rows, skipping groups with fewer than two copies left.
pub fn rows(tree: &Tree, groups: &[DuplicateGroup]) -> (Vec<Row>, u64) {
    let mut out = Vec::new();
    let mut wasted: u64 = 0;
    for (index, g) in groups.iter().enumerate() {
        let files = live(tree, g);
        if files.len() < 2 {
            continue;
        }
        wasted = wasted.saturating_add(g.size.saturating_mul(files.len() as u64 - 1));
        out.push(Row::Group(index));
        out.extend(files.into_iter().map(Row::File));
    }
    (out, wasted)
}

/// The marked copies as changes, each paired with an unmarked copy of the
/// same group to keep. Groups where every copy is marked are skipped, so
/// one copy always survives.
pub fn plan(tree: &Tree, groups: &[DuplicateGroup], marked: &HashSet<NodeId>) -> Vec<Change> {
    let mut out = Vec::new();
    for g in groups {
        let files = live(tree, g);
        let Some(&keep) = files.iter().find(|f| !marked.contains(f)) else {
            continue;
        };
        let keep_path = tree.path(keep);
        out.extend(
            files
                .iter()
                .filter(|f| marked.contains(f))
                .map(|&file| Change {
                    file,
                    path: tree.path(file),
                    keep: keep_path.clone(),
                    size: g.size,
                }),
        );
    }
    out
}

/// Starts a search for duplicates below the focused folder.
pub fn start_search(
    scan: &mut ScanView,
    min_size: u64,
    sha256: bool,
    waker: &Waker,
) -> std::io::Result<()> {
    let candidates = duplicates::candidates(&scan.tree, scan.focus, min_size);
    let progress = Arc::new(DuplicateProgress::default());
    let (tx, rx) = mpsc::channel();
    let (thread_progress, waker) = (Arc::clone(&progress), waker.clone());
    std::thread::Builder::new()
        .name("storagemap-duplicates".into())
        .spawn(move || {
            let mut groups = duplicates::find(&candidates, &thread_progress);
            if sha256 {
                duplicates::add_sha256(&mut groups, &candidates, &thread_progress);
            }
            // The view may have been closed (new scan); nothing to report then.
            let _ = tx.send(groups);
            waker.wake();
        })?;
    scan.duplicates = State::Running {
        job: Job { progress, rx },
        root: scan.focus,
    };
    Ok(())
}

/// Stops a running search.
pub fn cancel(scan: &ScanView) {
    if let State::Running { job, .. } = &scan.duplicates {
        job.progress.cancel();
    }
}

pub fn is_running(scan: &ScanView) -> bool {
    match &scan.duplicates {
        State::Running { .. } => true,
        State::Done(found) => found.running.is_some(),
        State::Idle => false,
    }
}

/// Marks every copy but the one `found.rule` keeps, in every group.
pub fn mark_others(tree: &Tree, found: &mut Found) {
    found.marked.clear();
    for g in &found.groups {
        let files = live(tree, g);
        if let Some(keep) = duplicates::keeper(tree, &files, found.rule) {
            found
                .marked
                .extend(files.into_iter().filter(|&f| f != keep));
        }
    }
}

/// Picks up a finished search, and applies a finished trash or hard-link
/// run to the tree. Returns how a run went, for the status message.
pub fn poll(scan: &mut ScanView) -> Option<Finished> {
    if let State::Running { job, root } = &mut scan.duplicates {
        let finished = match job.rx.try_recv() {
            Ok(groups) => Some(groups),
            Err(TryRecvError::Disconnected) => Some(Vec::new()),
            Err(TryRecvError::Empty) => None,
        };
        if let Some(groups) = finished {
            scan.duplicates = if job.progress.is_cancelled() {
                State::Idle
            } else {
                State::Done(Box::new(Found {
                    root: *root,
                    groups,
                    errors: job.progress.errors.load(Relaxed),
                    marked: HashSet::new(),
                    rule: Keep::Oldest,
                    confirm: None,
                    running: None,
                }))
            };
        }
        return None;
    }
    let State::Done(found) = &mut scan.duplicates else {
        return None;
    };
    let job = found.running.as_ref()?;
    let results = match job.rx.try_recv() {
        Ok(results) => results,
        Err(TryRecvError::Empty) => return None,
        Err(TryRecvError::Disconnected) => Vec::new(),
    };
    let op = job.op;
    found.running = None;
    let mut failed = Vec::new();
    let mut ok = Vec::new();
    for (id, result) in results {
        found.marked.remove(&id);
        match result {
            Ok(()) => ok.push(id),
            Err(e) => failed.push(e),
        }
    }
    for &id in &ok {
        match op {
            Op::Trash => scan.remove(id),
            Op::HardLink => scan.mark_linked(id),
        }
    }
    Some(Finished {
        op,
        ok: ok.len(),
        failed,
    })
}

/// Runs the confirmed changes on a background thread.
pub fn run_confirmed(found: &mut Found, waker: &Waker) -> std::io::Result<()> {
    let Some((op, changes)) = found.confirm.take() else {
        return Ok(());
    };
    let (tx, rx) = mpsc::channel();
    let done = Arc::new(AtomicU64::new(0));
    let (thread_done, waker) = (Arc::clone(&done), waker.clone());
    let total = changes.len();
    std::thread::Builder::new()
        .name("storagemap-dedupe".into())
        .spawn(move || {
            let results = changes
                .into_iter()
                .map(|c| {
                    let result = match op {
                        Op::Trash => trash::delete(&c.path).map_err(|e| e.to_string()),
                        Op::HardLink => duplicates::replace_with_hard_link(&c.keep, &c.path)
                            .map_err(|e| e.to_string()),
                    };
                    thread_done.fetch_add(1, Relaxed);
                    (c.file, result)
                })
                .collect();
            let _ = tx.send(results);
            waker.wake();
        })?;
    found.running = Some(OpJob {
        op,
        total,
        done,
        rx,
    });
    Ok(())
}

pub fn export(
    scan: &ScanView,
    headers: [String; 5],
    readable: Option<&dyn Fn(u64) -> String>,
    out: impl std::io::Write,
) -> std::io::Result<()> {
    let State::Done(found) = &scan.duplicates else {
        return Ok(());
    };
    let mut writer = Delimited::csv(out).with_bom();
    if let Some(r) = readable {
        writer = writer.readable_sizes(r);
    }
    writer.header(&headers)?;
    let tree = &scan.tree;
    for (n, g) in found.groups.iter().enumerate() {
        let sha = g.sha256.as_ref().map(duplicates::hex).unwrap_or_default();
        for id in live(tree, g) {
            writer.row(&[
                Value::Count(n as u64 + 1),
                Value::Text(sha.as_str().into()),
                Value::Text(tree.path(id).to_string_lossy()),
                Value::Bytes(g.size),
                Value::Date(tree.node(id).modified),
            ])?;
        }
    }
    writer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use storagemap_core::{EntryInfo, Kind, TreeBuilder};

    fn tree() -> (Tree, [NodeId; 4]) {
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
        let file = EntryInfo {
            kind: Kind::File,
            size: 10,
            ..dir
        };
        let mut b = TreeBuilder::new(PathBuf::from("/r"), dir);
        let ids = [b"a", b"b", b"c", b"d"].map(|n| b.push(NodeId::ROOT, n, file));
        (b.finish(), ids)
    }

    #[test]
    fn plan_keeps_one_copy_per_group() {
        let (t, [a, b, c, d]) = tree();
        let groups = vec![
            DuplicateGroup {
                size: 10,
                files: vec![a, b],
                sha256: None,
            },
            DuplicateGroup {
                size: 10,
                files: vec![c, d],
                sha256: None,
            },
        ];
        // Every copy of the second group is marked: it is left alone.
        let marked = HashSet::from([b, c, d]);
        let changes = plan(&t, &groups, &marked);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].file, b);
        assert_eq!(changes[0].keep, PathBuf::from("/r/a"));
    }
}
