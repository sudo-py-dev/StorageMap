//! Nested, squarified treemap: lays tiles out in physical pixels and paints
//! them into an RGBA buffer with cushion shading. The UI shows the buffer as
//! an image and draws labels, hover and selection on top of it.

use storagemap_core::analysis::extension_of;
use storagemap_core::treemap::{self, squarify};
use storagemap_core::{Metric, NodeId, Tree};

use crate::filetype::Category;

/// Hard cap on tiles; keeps painting fast on million-file scans.
const MAX_TILES: usize = 30_000;
/// Tiles narrower or shorter than this (logical pixels) are not drawn.
const MIN_SIDE: f32 = 3.0;
const PAD: f32 = 2.0;
const HEADER: f32 = 16.0;

/// Axis-aligned rectangle in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    fn right(&self) -> f32 {
        self.x + self.w
    }
    fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    fn shrink(&self, by: f32) -> Rect {
        Rect {
            x: self.x + by,
            y: self.y + by,
            w: (self.w - 2.0 * by).max(0.0),
            h: (self.h - 2.0 * by).max(0.0),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Tile {
    pub id: NodeId,
    pub rect: Rect,
    pub depth: u8,
    /// File category; `None` for folders.
    pub category: Option<Category>,
    /// A folder tile with room for a name line above its children.
    pub header: bool,
}

impl Tile {
    pub fn is_dir(&self) -> bool {
        self.category.is_none()
    }
}

/// What a layout depends on; a new key means a new layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Key {
    pub focus: NodeId,
    pub metric: Metric,
    pub generation: u64,
    /// Physical size.
    pub size: [u32; 2],
    /// Physical pixels per logical pixel, in thousandths.
    pub scale: u32,
    pub depth: u8,
    pub files: bool,
    pub rtl: bool,
    pub dark: bool,
}

/// The last layout and its painted pixels.
#[derive(Default)]
pub struct Cache {
    pub key: Option<Key>,
    pub tiles: Vec<Tile>,
    /// RGBA, `size[0] * size[1] * 4` bytes.
    pub pixels: Vec<u8>,
}

impl Cache {
    pub fn invalidate(&mut self) {
        self.key = None;
    }

    /// Lays out and paints again when `key` differs from the last one.
    /// Returns whether anything changed.
    pub fn update(&mut self, tree: &Tree, key: Key) -> bool {
        if self.key == Some(key) {
            return false;
        }
        let scale = key.scale as f32 / 1000.0;
        let [w, h] = key.size;
        let area = Rect {
            x: 0.0,
            y: 0.0,
            w: w as f32,
            h: h as f32,
        };
        let params = Params {
            tree,
            metric: key.metric,
            max_depth: key.depth.max(1),
            files: key.files,
            scale,
        };
        let mut tiles = Vec::new();
        layout(&params, key.focus, area.shrink(scale), 0, &mut tiles);
        if key.rtl {
            mirror(&mut tiles, area);
        }
        self.pixels = paint(&tiles, w, h, key.dark);
        self.tiles = tiles;
        self.key = Some(key);
        true
    }

    /// The innermost tile at a physical point.
    pub fn hit(&self, x: f32, y: f32) -> Option<&Tile> {
        self.tiles.iter().rev().find(|t| t.rect.contains(x, y))
    }
}

struct Params<'a> {
    tree: &'a Tree,
    metric: Metric,
    max_depth: u8,
    files: bool,
    scale: f32,
}

fn layout(p: &Params<'_>, id: NodeId, area: Rect, depth: u8, tiles: &mut Vec<Tile>) {
    let mut kids: Vec<(NodeId, u64)> = p
        .tree
        .children(id)
        .filter_map(|c| {
            let n = p.tree.node(c);
            let v = n.metric(p.metric);
            (v > 0 && (p.files || n.is_dir())).then_some((c, v))
        })
        .collect();
    kids.sort_unstable_by_key(|k| std::cmp::Reverse(k.1));
    let weights: Vec<f64> = kids.iter().map(|k| k.1 as f64).collect();
    let core_area = treemap::Rect {
        x: area.x,
        y: area.y,
        w: area.w,
        h: area.h,
    };
    let min_side = MIN_SIDE * p.scale;
    for ((kid, _), r) in kids.iter().zip(squarify(&weights, core_area)) {
        let rect = Rect {
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
        };
        if rect.w < min_side || rect.h < min_side {
            continue;
        }
        if tiles.len() >= MAX_TILES {
            return;
        }
        let node = p.tree.node(*kid);
        let category = (!node.is_dir())
            .then(|| Category::of_extension(&extension_of(p.tree.name_bytes(*kid))));
        let header = node.is_dir() && has_header(rect, p.scale);
        tiles.push(Tile {
            id: *kid,
            rect,
            depth,
            category,
            header,
        });
        if node.is_dir()
            && depth + 1 < p.max_depth
            && let Some(inner) = inner_rect(rect, p.scale)
        {
            layout(p, *kid, inner, depth + 1, tiles);
        }
    }
}

/// Whether a folder tile is big enough for a header line above its
/// children. Shared by layout and labels so a header never overlaps a child.
fn has_header(r: Rect, scale: f32) -> bool {
    r.w >= 48.0 * scale && r.h >= (HEADER + 2.0 * PAD + MIN_SIDE + 10.0) * scale
}

/// Space for a folder's children: below a header when there is room.
fn inner_rect(r: Rect, scale: f32) -> Option<Rect> {
    let (pad, header) = (PAD * scale, HEADER * scale);
    let min = 2.0 * pad + MIN_SIDE * scale;
    if has_header(r, scale) {
        Some(Rect {
            x: r.x + pad,
            y: r.y + header,
            w: r.w - 2.0 * pad,
            h: r.h - header - pad,
        })
    } else if r.w > min && r.h > min {
        Some(r.shrink(pad))
    } else {
        None
    }
}

fn mirror(tiles: &mut [Tile], area: Rect) {
    for t in tiles {
        t.rect.x = area.x + area.right() - t.rect.right();
    }
}

fn folder_color(depth: u8, dark: bool) -> [u8; 3] {
    let step = f32::from(depth.min(10));
    let g = if dark {
        (38.0 + step * 7.0) as u8
    } else {
        (236.0 - step * 9.0) as u8
    };
    [g, g, g]
}

fn background(dark: bool) -> [u8; 3] {
    if dark { [24, 26, 32] } else { [250, 250, 252] }
}

/// Black or white text, whichever reads better on `bg`.
pub fn dark_text_on(bg: [u8; 3]) -> bool {
    let [r, g, b] = bg.map(f32::from);
    0.299 * r + 0.587 * g + 0.114 * b > 150.0
}

/// Paints the tiles into a `w`×`h` RGBA buffer.
pub fn paint(tiles: &[Tile], w: u32, h: u32, dark: bool) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut px = vec![0u8; w * h * 4];
    let bg = background(dark);
    for p in px.as_chunks_mut::<4>().0 {
        p.copy_from_slice(&[bg[0], bg[1], bg[2], 255]);
    }
    let border = if dark { [10, 11, 14] } else { [170, 172, 178] };
    for t in tiles.iter().filter(|t| t.is_dir()) {
        fill(&mut px, w, h, t.rect, |_, _| folder_color(t.depth, dark));
        outline(&mut px, w, h, t.rect, border);
    }
    for t in tiles {
        if let Some(cat) = t.category {
            let r = t.rect.shrink(0.5);
            let base = cat.color();
            let (rw, rh) = (r.w.max(1.0), r.h.max(1.0));
            // Lit from the top-left: a cheap stand-in for van Wijk cushions.
            fill(&mut px, w, h, r, |fx, fy| {
                let u = ((fx - r.x) / rw + (fy - r.y) / rh) / 2.0;
                if u < 0.5 {
                    mix(base, [255, 255, 255], 0.30 * (1.0 - 2.0 * u))
                } else {
                    mix(base, [0, 0, 0], 0.35 * (2.0 * u - 1.0))
                }
            });
        }
    }
    px
}

fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    [0, 1, 2].map(|i| (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t).round() as u8)
}

/// Pixel bounds of `r`, clipped to the buffer.
fn bounds(r: Rect, w: usize, h: usize) -> (usize, usize, usize, usize) {
    let clip = |v: f32, max: usize| (v.round().max(0.0) as usize).min(max);
    (
        clip(r.x, w),
        clip(r.y, h),
        clip(r.right(), w),
        clip(r.bottom(), h),
    )
}

fn fill(px: &mut [u8], w: usize, h: usize, r: Rect, color: impl Fn(f32, f32) -> [u8; 3]) {
    let (x0, y0, x1, y1) = bounds(r, w, h);
    for y in y0..y1 {
        let row = &mut px[(y * w + x0) * 4..(y * w + x1) * 4];
        for (i, p) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let c = color((x0 + i) as f32 + 0.5, y as f32 + 0.5);
            p[..3].copy_from_slice(&c);
        }
    }
}

fn outline(px: &mut [u8], w: usize, h: usize, r: Rect, c: [u8; 3]) {
    let (x0, y0, x1, y1) = bounds(r, w, h);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let mut put = |x: usize, y: usize| px[(y * w + x) * 4..(y * w + x) * 4 + 3].copy_from_slice(&c);
    for x in x0..x1 {
        put(x, y0);
        put(x, y1 - 1);
    }
    for y in y0..y1 {
        put(x0, y);
        put(x1 - 1, y);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use storagemap_core::{EntryInfo, Flags, Kind, TreeBuilder};

    fn tree() -> Tree {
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
            ..dir
        };
        let mut b = TreeBuilder::new(PathBuf::from("/r"), dir);
        let sub = b.push(NodeId::ROOT, b"sub", dir);
        b.push(sub, b"a.mp4", file(300));
        b.push(NodeId::ROOT, b"b.txt", file(100));
        b.finish()
    }

    fn key(rtl: bool) -> Key {
        Key {
            focus: NodeId::ROOT,
            metric: Metric::Size,
            generation: 0,
            size: [400, 200],
            scale: 1000,
            depth: 4,
            files: true,
            rtl,
            dark: false,
        }
    }

    #[test]
    fn lays_out_paints_and_hit_tests() {
        let t = tree();
        let mut cache = Cache::default();
        assert!(cache.update(&t, key(false)));
        assert!(!cache.update(&t, key(false)), "same key, no new layout");
        assert_eq!(cache.pixels.len(), 400 * 200 * 4);
        assert_eq!(cache.tiles.len(), 3);
        // The folder holds 3/4 of the space and comes first, on the left.
        let sub = cache.tiles[0];
        assert!(sub.is_dir() && sub.rect.x < 2.0 && sub.rect.w > 250.0);
        // A point inside the folder's child hits the child, not the folder.
        let child = cache.tiles[1].rect;
        let hit = cache.hit(child.x + child.w / 2.0, child.y + child.h / 2.0);
        assert_eq!(hit.map(|t| t.depth), Some(1));
    }

    #[test]
    fn mirrors_for_right_to_left() {
        let t = tree();
        let mut cache = Cache::default();
        cache.update(&t, key(true));
        let sub = cache.tiles[0].rect;
        assert!(sub.right() > 398.0, "largest tile starts at the right edge");
    }
}
