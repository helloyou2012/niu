//! Inline-image storage and the placeholder scheme that anchors images to terminal cells.
//!
//! Images are never stored in the emulator. Instead the stream filter replaces an image
//! sequence by ordinary text: a rectangle of `PLACEHOLDER` cells whose *foreground colour*
//! carries the image id and whose *underline colour* carries the tile (row, column). The
//! emulator then scrolls, wraps, erases and resizes images exactly like text, and the renderer
//! paints the matching tile of the stored bitmap over each placeholder cell.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

/// Private-use code point written into every tile cell.
pub const PLACEHOLDER: char = '\u{10EEEE}';

pub const MAX_DIM: u32 = 16_384;
pub const MAX_PIXELS: u64 = 32 * 1024 * 1024;
/// Total pixel memory kept for placements before the oldest are evicted.
pub const MAX_STORE_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_TILE: u32 = 4095;
const MAX_ROWS: u32 = 500;

/// Straight-alpha RGBA bitmap.
#[derive(Debug)]
pub struct ImageData {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl ImageData {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Option<Self> {
        let ok = width > 0
            && height > 0
            && width <= MAX_DIM
            && height <= MAX_DIM
            && (width as u64) * (height as u64) <= MAX_PIXELS
            && rgba.len() == (width as usize) * (height as usize) * 4;
        ok.then_some(Self { width, height, rgba })
    }
}

/// An image shown over `cols × rows` cells.
#[derive(Debug)]
pub struct Placement {
    pub data: Arc<ImageData>,
    pub cols: u32,
    pub rows: u32,
}

#[derive(Default)]
struct Inner {
    next_id: u32,
    placements: HashMap<u32, Arc<Placement>>,
    order: VecDeque<u32>,
    bytes: usize,
    /// kitty graphics: client image id -> bitmap
    kitty: HashMap<u32, Arc<ImageData>>,
    kitty_order: VecDeque<u32>,
    /// client image id -> [(client placement id, our placement id)]
    kitty_placements: HashMap<u32, Vec<(u32, u32)>>,
}

/// Transmitted-but-not-placed kitty images kept for later `a=p`.
const MAX_KITTY_IMAGES: usize = 128;

#[derive(Default)]
pub struct ImageStore {
    inner: Mutex<Inner>,
}

/// Crops to the pixel rectangle `x,y,w,h` (clamped to the image). `None` if it is empty.
pub fn crop(img: &ImageData, x: u32, y: u32, w: u32, h: u32) -> Option<ImageData> {
    let x = x.min(img.width);
    let y = y.min(img.height);
    let w = w.min(img.width - x);
    let h = h.min(img.height - y);
    if w == 0 || h == 0 {
        return None;
    }
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for row in y..y + h {
        let start = ((row * img.width + x) * 4) as usize;
        out.extend_from_slice(&img.rgba[start..start + (w * 4) as usize]);
    }
    ImageData::new(w, h, out)
}

impl ImageStore {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Registers a placement and returns its 24-bit id.
    pub fn add_placement(&self, data: Arc<ImageData>, cols: u32, rows: u32) -> u32 {
        let mut g = self.lock();
        let size = data.rgba.len();
        loop {
            g.next_id = (g.next_id % 0x00FF_FFFF) + 1;
            if !g.placements.contains_key(&g.next_id) {
                break;
            }
        }
        let id = g.next_id;
        g.placements.insert(id, Arc::new(Placement { data, cols, rows }));
        g.order.push_back(id);
        g.bytes += size;
        while g.bytes > MAX_STORE_BYTES && g.order.len() > 1 {
            if let Some(old) = g.order.pop_front() {
                if let Some(p) = g.placements.remove(&old) {
                    g.bytes = g.bytes.saturating_sub(p.data.rgba.len());
                }
            }
        }
        id
    }

    pub fn get(&self, id: u32) -> Option<Arc<Placement>> {
        self.lock().placements.get(&id).cloned()
    }

    pub fn len(&self) -> usize {
        self.lock().placements.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn put_kitty(&self, client_id: u32, data: Arc<ImageData>) {
        let mut g = self.lock();
        if g.kitty.insert(client_id, data).is_none() {
            g.kitty_order.push_back(client_id);
        }
        while g.kitty.len() > MAX_KITTY_IMAGES {
            match g.kitty_order.pop_front() {
                Some(old) => {
                    g.kitty.remove(&old);
                }
                None => break,
            }
        }
    }

    /// Drops every placement whose id is not in `keep` (they no longer appear in the grid).
    /// Returns how many were removed.
    pub fn retain_placements(&self, keep: &HashSet<u32>) -> usize {
        let mut g = self.lock();
        let gone: Vec<u32> = g.placements.keys().copied().filter(|id| !keep.contains(id)).collect();
        for id in &gone {
            if let Some(p) = g.placements.remove(id) {
                g.bytes = g.bytes.saturating_sub(p.data.rgba.len());
            }
        }
        g.order.retain(|id| keep.contains(id));
        gone.len()
    }

    pub fn get_kitty(&self, client_id: u32) -> Option<Arc<ImageData>> {
        self.lock().kitty.get(&client_id).cloned()
    }

    pub fn record_kitty_placement(&self, client_id: u32, client_pid: u32, placement: u32) {
        self.lock().kitty_placements.entry(client_id).or_default().push((client_pid, placement));
    }

    fn remove_placement_locked(g: &mut Inner, id: u32) {
        if let Some(p) = g.placements.remove(&id) {
            g.bytes = g.bytes.saturating_sub(p.data.rgba.len());
        }
        g.order.retain(|x| *x != id);
    }

    /// Deletes the placements of one kitty image (all of them, or just `client_pid`) while
    /// keeping the bitmap.
    pub fn delete_kitty_placements(&self, client_id: u32, client_pid: Option<u32>) {
        let mut g = self.lock();
        let Some(list) = g.kitty_placements.get_mut(&client_id) else { return };
        let (gone, keep): (Vec<_>, Vec<_>) =
            list.drain(..).partition(|(pid, _)| client_pid.is_none_or(|want| want == *pid));
        *list = keep;
        for (_, id) in gone {
            Self::remove_placement_locked(&mut g, id);
        }
    }

    /// Deletes every kitty placement but keeps all bitmaps.
    pub fn delete_all_kitty_placements(&self) {
        let mut g = self.lock();
        let all: Vec<u32> = g.kitty_placements.values().flatten().map(|(_, id)| *id).collect();
        g.kitty_placements.clear();
        for id in all {
            Self::remove_placement_locked(&mut g, id);
        }
    }

    /// Removes one kitty image and every placement that shows it.
    pub fn delete_kitty(&self, client_id: u32) {
        let mut g = self.lock();
        if let Some(data) = g.kitty.remove(&client_id) {
            let gone: Vec<u32> =
                g.placements.iter().filter(|(_, p)| Arc::ptr_eq(&p.data, &data)).map(|(k, _)| *k).collect();
            for id in gone {
                if let Some(p) = g.placements.remove(&id) {
                    g.bytes = g.bytes.saturating_sub(p.data.rgba.len());
                }
                g.order.retain(|x| *x != id);
            }
        }
    }

    pub fn clear(&self) {
        let mut g = self.lock();
        g.placements.clear();
        g.order.clear();
        g.kitty.clear();
        g.kitty_order.clear();
        g.kitty_placements.clear();
        g.bytes = 0;
    }
}

// ----- tile encoding --------------------------------------------------------------------

pub fn id_to_rgb(id: u32) -> (u8, u8, u8) {
    ((id >> 16) as u8, (id >> 8) as u8, id as u8)
}

pub fn rgb_to_id(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) << 16 | (g as u32) << 8 | b as u32
}

pub fn tile_to_rgb(row: u32, col: u32) -> (u8, u8, u8) {
    id_to_rgb((row.min(MAX_TILE) << 12) | col.min(MAX_TILE))
}

pub fn rgb_to_tile(r: u8, g: u8, b: u8) -> (u32, u32) {
    let v = rgb_to_id(r, g, b);
    (v >> 12, v & 0xFFF)
}

/// Chooses the cell footprint of an image.
///
/// `want_*` are explicit sizes in cells; when only one is given the other keeps the aspect
/// ratio. The result never exceeds `max_cols`.
pub fn fit_cells(
    px_w: u32,
    px_h: u32,
    cell_w: u32,
    cell_h: u32,
    max_cols: u32,
    want_cols: Option<u32>,
    want_rows: Option<u32>,
) -> (u32, u32) {
    let (cw, ch) = (cell_w.max(1) as f64, cell_h.max(1) as f64);
    let (w, h) = (px_w.max(1) as f64, px_h.max(1) as f64);
    let natural_cols = (w / cw).ceil();
    let natural_rows = (h / ch).ceil();
    let (mut cols, mut rows) = match (want_cols, want_rows) {
        (Some(c), Some(r)) => (c.max(1) as f64, r.max(1) as f64),
        (Some(c), None) => {
            let c = c.max(1) as f64;
            (c, (c * cw * h / (w * ch)).round().max(1.0))
        }
        (None, Some(r)) => {
            let r = r.max(1) as f64;
            ((r * ch * w / (h * cw)).round().max(1.0), r)
        }
        (None, None) => (natural_cols, natural_rows),
    };
    let max_cols = max_cols.clamp(1, MAX_TILE) as f64;
    if cols > max_cols {
        rows = (rows * max_cols / cols).ceil().max(1.0);
        cols = max_cols;
    }
    (cols as u32, (rows as u32).clamp(1, MAX_ROWS))
}

/// Writes the escape/text sequence that lays `cols × rows` placeholder cells at the cursor.
///
/// Row anchoring uses DECSC/DECRC + IND, so the image scrolls the screen when it reaches the
/// bottom and every row starts in the original column. Auto-wrap is disabled while writing so
/// an image wider than the screen is clipped instead of corrupting later rows.
pub fn emit_placeholders(out: &mut Vec<u8>, id: u32, cols: u32, rows: u32, keep_cursor: bool) {
    let (ir, ig, ib) = id_to_rgb(id);
    // DECRC also restores the colours saved by DECSC, so the image colour is re-applied per row.
    let set_fg = format!("\x1b[0m\x1b[38;2;{ir};{ig};{ib}m");
    out.extend_from_slice(b"\x1b7\x1b[?7l");
    out.extend_from_slice(set_fg.as_bytes());
    let mut ch = [0u8; 4];
    let glyph = PLACEHOLDER.encode_utf8(&mut ch).as_bytes().to_vec();
    for row in 0..rows {
        for col in 0..cols {
            let (r, g, b) = tile_to_rgb(row, col);
            out.extend_from_slice(format!("\x1b[58;2;{r};{g};{b}m").as_bytes());
            out.extend_from_slice(&glyph);
        }
        if row + 1 < rows {
            // back to the row's start, one line down (scrolling at the bottom), re-anchor
            out.extend_from_slice(b"\x1b8\x1bD\x1b7");
            out.extend_from_slice(set_fg.as_bytes());
        }
    }
    out.extend_from_slice(b"\x1b[39m\x1b[59m\x1b[?7h\x1b8");
    if keep_cursor {
        if rows > 1 {
            out.extend_from_slice(format!("\x1b[{}A", rows - 1).as_bytes());
        }
    } else {
        out.extend_from_slice(b"\r\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_and_id_round_trip() {
        for id in [1u32, 255, 256, 0xABCDEF, 0xFFFFFF] {
            let (r, g, b) = id_to_rgb(id);
            assert_eq!(rgb_to_id(r, g, b), id);
        }
        let (r, g, b) = tile_to_rgb(37, 199);
        assert_eq!(rgb_to_tile(r, g, b), (37, 199));
        let (r, g, b) = tile_to_rgb(MAX_TILE, MAX_TILE);
        assert_eq!(rgb_to_tile(r, g, b), (MAX_TILE, MAX_TILE));
    }

    #[test]
    fn natural_size_and_explicit_sizes() {
        // 80x40 px image, 8x16 cells -> 10 x 3 (40/16 = 2.5 -> 3)
        assert_eq!(fit_cells(80, 40, 8, 16, 100, None, None), (10, 3));
        assert_eq!(fit_cells(80, 40, 8, 16, 100, Some(20), Some(5)), (20, 5));
        // only columns: keep aspect: 20 cols = 160px wide -> 80px tall = 5 rows
        assert_eq!(fit_cells(80, 40, 8, 16, 100, Some(20), None), (20, 5));
        assert_eq!(fit_cells(80, 40, 8, 16, 100, None, Some(5)), (20, 5));
    }

    #[test]
    fn wide_images_are_scaled_to_the_terminal_width() {
        let (c, r) = fit_cells(1600, 800, 8, 16, 100, None, None); // natural 200 x 50
        assert_eq!(c, 100);
        assert_eq!(r, 25);
    }

    #[test]
    fn store_evicts_oldest_beyond_budget() {
        let store = ImageStore::new();
        let big = Arc::new(ImageData { width: 1, height: 1, rgba: vec![0; MAX_STORE_BYTES / 2 + 10] });
        let a = store.add_placement(big.clone(), 1, 1);
        let b = store.add_placement(big.clone(), 1, 1);
        assert!(store.get(a).is_some() || store.get(b).is_some());
        let c = store.add_placement(big, 1, 1);
        assert!(store.get(a).is_none(), "oldest evicted");
        assert!(store.get(c).is_some());
    }

    #[test]
    fn kitty_delete_removes_placements() {
        let store = ImageStore::new();
        let d = Arc::new(ImageData::new(1, 1, vec![1, 2, 3, 4]).unwrap());
        store.put_kitty(7, d.clone());
        let p = store.add_placement(d, 2, 2);
        store.delete_kitty(7);
        assert!(store.get_kitty(7).is_none());
        assert!(store.get(p).is_none());
    }

    #[test]
    fn crop_selects_the_requested_rectangle() {
        // 4x2 image, pixel value = its index
        let rgba: Vec<u8> = (0..8u8).flat_map(|i| [i, i, i, 255]).collect();
        let img = ImageData::new(4, 2, rgba).unwrap();
        let c = crop(&img, 2, 1, 2, 1).unwrap();
        assert_eq!((c.width, c.height), (2, 1));
        assert_eq!(c.rgba[0], 6);
        assert_eq!(c.rgba[4], 7);
        let clamped = crop(&img, 3, 0, 99, 99).unwrap();
        assert_eq!((clamped.width, clamped.height), (1, 2));
        assert!(crop(&img, 4, 0, 1, 1).is_none());
    }

    #[test]
    fn retain_drops_unreferenced_placements() {
        let store = ImageStore::new();
        let d = Arc::new(ImageData::new(1, 1, vec![0; 4]).unwrap());
        let a = store.add_placement(d.clone(), 1, 1);
        let b = store.add_placement(d.clone(), 1, 1);
        let c = store.add_placement(d, 1, 1);
        let keep: HashSet<u32> = [b].into_iter().collect();
        assert_eq!(store.retain_placements(&keep), 2);
        assert!(store.get(a).is_none() && store.get(c).is_none() && store.get(b).is_some());
    }

    #[test]
    fn image_data_validates_dimensions() {
        assert!(ImageData::new(2, 2, vec![0; 16]).is_some());
        assert!(ImageData::new(2, 2, vec![0; 15]).is_none());
        assert!(ImageData::new(0, 2, vec![]).is_none());
        assert!(ImageData::new(MAX_DIM + 1, 1, vec![0; 4]).is_none());
    }
}
