//! Chart: the focused folder's largest items as a donut or as bars.

use std::f32::consts::{FRAC_PI_2, TAU};
use std::fmt::Write;

use storagemap_core::{Metric, NodeId, Tree};

/// Items shown on their own; the rest are grouped.
pub const MAX_SLICES: usize = 10;
/// Donut hole as a fraction of the radius.
const HOLE: f32 = 0.55;
/// Size of the square the donut path is drawn in (the Slint viewbox).
const VIEW: f32 = 200.0;
/// Largest step between points along the rim, in radians.
const ARC_STEP: f32 = 0.05;

/// Distinct, colour-blind friendly hues; "everything else" is grey.
const PALETTE: [[u8; 3]; MAX_SLICES] = [
    [37, 99, 235],
    [230, 159, 0],
    [0, 158, 115],
    [204, 121, 167],
    [86, 180, 233],
    [213, 94, 0],
    [120, 94, 240],
    [160, 120, 70],
    [0, 114, 178],
    [170, 70, 120],
];
const OTHER: [u8; 3] = [140, 140, 150];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Style {
    #[default]
    Donut,
    Bars,
}

/// One slice: an item, or the grouped rest (`id` is `None`).
#[derive(Debug, Clone, PartialEq)]
pub struct Slice {
    pub id: Option<NodeId>,
    pub value: u64,
    /// How many items the grouped rest stands for.
    pub grouped: usize,
}

impl Slice {
    pub fn color(&self, index: usize) -> [u8; 3] {
        match self.id {
            Some(_) => PALETTE[index % PALETTE.len()],
            None => OTHER,
        }
    }
}

/// The largest children of `focus` for `metric`, plus one slice for the rest.
pub fn slices(tree: &Tree, focus: NodeId, metric: Metric) -> Vec<Slice> {
    let mut items: Vec<(NodeId, u64)> = tree
        .children(focus)
        .map(|c| (c, tree.node(c).metric(metric)))
        .filter(|&(_, v)| v > 0)
        .collect();
    items.sort_by_key(|&(_, v)| std::cmp::Reverse(v));
    let rest = items.split_off(items.len().min(MAX_SLICES));
    let mut out: Vec<Slice> = items
        .into_iter()
        .map(|(id, value)| Slice {
            id: Some(id),
            value,
            grouped: 0,
        })
        .collect();
    if !rest.is_empty() {
        out.push(Slice {
            id: None,
            value: rest.iter().map(|&(_, v)| v).sum(),
            grouped: rest.len(),
        });
    }
    out
}

/// SVG path commands for the ring segment from `start` to `end` (fractions
/// of a full turn, clockwise from the top) in a `VIEW`-sized square.
/// `mirror` flips it for right-to-left layouts, so the first slice sits
/// counter-clockwise from the top.
pub fn ring_segment(start: f32, end: f32, mirror: bool) -> String {
    let (c, outer) = (VIEW / 2.0, VIEW / 2.0);
    let inner = outer * HOLE;
    let (a0, a1) = (start * TAU, end * TAU);
    let steps = (((a1 - a0) / ARC_STEP).ceil() as usize).max(1);
    let point = |angle: f32, r: f32| {
        let a = angle - FRAC_PI_2;
        let x = if mirror {
            c - r * a.cos()
        } else {
            c + r * a.cos()
        };
        (x, c + r * a.sin())
    };
    let mut out = String::new();
    for i in 0..=steps {
        let (x, y) = point(a0 + (a1 - a0) * i as f32 / steps as f32, outer);
        let cmd = if i == 0 { 'M' } else { 'L' };
        let _ = write!(out, "{cmd}{x:.2} {y:.2} ");
    }
    for i in (0..=steps).rev() {
        let (x, y) = point(a0 + (a1 - a0) * i as f32 / steps as f32, inner);
        let _ = write!(out, "L{x:.2} {y:.2} ");
    }
    out.push('Z');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use storagemap_core::{EntryInfo, Flags, Kind, TreeBuilder};

    #[test]
    fn groups_everything_past_the_largest_items() {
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
        let mut b = TreeBuilder::new(PathBuf::from("/r"), dir);
        for i in 0..14u64 {
            let name = format!("f{i}");
            b.push(
                NodeId(0),
                name.as_bytes(),
                EntryInfo {
                    kind: Kind::File,
                    size: (i + 1) * 10,
                    ..dir
                },
            );
        }
        b.push(
            NodeId(0),
            b"empty",
            EntryInfo {
                kind: Kind::File,
                ..dir
            },
        );
        let t = b.finish();
        let s = slices(&t, t.root(), Metric::Size);
        assert_eq!(s.len(), MAX_SLICES + 1);
        assert_eq!(s[0].value, 140);
        let rest = s.last().expect("rest");
        assert_eq!((rest.id, rest.grouped), (None, 4));
        assert_eq!(rest.value, 10 + 20 + 30 + 40);
    }

    #[test]
    fn ring_segment_starts_at_the_top_and_mirrors() {
        let ltr = ring_segment(0.0, 0.25, false);
        let rtl = ring_segment(0.0, 0.25, true);
        assert!(ltr.starts_with("M100.00 0.00"));
        assert!(ltr.ends_with('Z'));
        // A quarter turn ends at the right edge, or the left one in RTL.
        assert!(ltr.contains("L200.00 100.00"));
        assert!(rtl.contains("L0.00 100.00"));
    }
}
