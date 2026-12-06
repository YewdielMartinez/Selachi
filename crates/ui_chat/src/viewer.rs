//! The in-chat image viewer: a thumbnail opens it over the conversation, one image at a time,
//! with zoom, pan and ←/→ between the images of the thread.
//!
//! Memory: like [`crate::thumb`], the image is decoded off the UI thread and downscaled to at most
//! the window size × scale before it ever reaches gpui's global image cache (a 4K screenshot is
//! 33 MB of pixels kept for the life of the process). The decoded image is dropped when the viewer
//! closes or moves to another image.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::RenderImage;

/// Smallest and largest zoom the viewer allows (multiplier over the fit-to-window size).
pub(crate) const MIN_ZOOM: f32 = 0.1;
pub(crate) const MAX_ZOOM: f32 = 8.0;

/// The fit scale that shows a `natural`-sized image inside `area`.
pub(crate) fn fit_zoom(natural: (f32, f32), area: (f32, f32)) -> f32 {
    if natural.0 <= 0.0 || natural.1 <= 0.0 {
        return 1.0;
    }
    (area.0 / natural.0)
        .min(area.1 / natural.1)
        .clamp(MIN_ZOOM, MAX_ZOOM)
}

/// Clamps a zoom multiplier to the viewer's range.
pub(crate) fn clamp_zoom(zoom: f32) -> f32 {
    zoom.clamp(MIN_ZOOM, MAX_ZOOM)
}

/// The index that follows `ix` in a list of `len` images (wrapping).
pub(crate) fn next_index(ix: usize, len: usize) -> usize {
    if len == 0 { 0 } else { (ix + 1) % len }
}

/// The index that precedes `ix` in a list of `len` images (wrapping).
pub(crate) fn prev_index(ix: usize, len: usize) -> usize {
    if len == 0 { 0 } else { (ix + len - 1) % len }
}

/// The long edge of the decoded image: never bigger than the window (`max_w` × `max_h`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DecodeLimit {
    pub max_w: u32,
    pub max_h: u32,
}

impl DecodeLimit {
    pub fn new(window_w: f32, window_h: f32, scale: f32) -> Self {
        Self {
            max_w: ((window_w * scale).round() as u32).max(1),
            max_h: ((window_h * scale).round() as u32).max(1),
        }
    }
}

/// Decodes `path` and downscales it to at most `limit`, in gpui's BGRA pixel order. `None` when the
/// file cannot be decoded.
pub(crate) fn load_view_image(
    path: &Path,
    limit: DecodeLimit,
) -> Option<(Arc<RenderImage>, (u32, u32))> {
    let decoded = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?;
    let mut small = decoded.thumbnail(limit.max_w, limit.max_h).into_rgba8();
    drop(decoded);
    for px in small.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let size = (small.width(), small.height());
    Some((
        Arc::new(RenderImage::new(vec![image::Frame::new(small)])),
        size,
    ))
}

/// The viewer state: which image of which thread is open, its zoom and pan, and the decoded bitmap.
pub(crate) struct Viewer {
    /// Every image of the thread (composer attachments, message attachments and local Markdown).
    pub images: Vec<PathBuf>,
    pub index: usize,
    /// Zoom over the fit-to-window size (`1.0` = fits).
    pub zoom: f32,
    /// The zoom that makes the decoded image fit the viewer area.
    pub fit: f32,
    /// Pan offset in logical px (only meaningful when zoomed in).
    pub pan: (f32, f32),
    /// The drag origin of a pan in progress.
    pub dragging: Option<(f32, f32)>,
    /// The decoded, downscaled bitmap and its size (logical px).
    pub image: Option<Arc<RenderImage>>,
    pub image_size: (f32, f32),
    /// The limit used to decode (re-decoded when the window resizes above it).
    pub limit: DecodeLimit,
    /// The logical size of the viewer area (to compute the fit zoom once decoded).
    pub area: (f32, f32),
}

impl Viewer {
    pub fn new(images: Vec<PathBuf>, index: usize, limit: DecodeLimit, area: (f32, f32)) -> Self {
        Self {
            images,
            index,
            zoom: 1.0,
            fit: 1.0,
            pan: (0.0, 0.0),
            dragging: None,
            image: None,
            image_size: (0.0, 0.0),
            limit,
            area,
        }
    }

    pub fn current(&self) -> Option<&PathBuf> {
        self.images.get(self.index)
    }

    pub fn len(&self) -> usize {
        self.images.len()
    }

    /// Moves to the following image (wrapping). Returns whether the image changed.
    pub fn next(&mut self) -> bool {
        let n = next_index(self.index, self.images.len());
        if n == self.index {
            return false;
        }
        self.jump(n);
        true
    }

    /// Moves to the previous image (wrapping). Returns whether the image changed.
    pub fn prev(&mut self) -> bool {
        let n = prev_index(self.index, self.images.len());
        if n == self.index {
            return false;
        }
        self.jump(n);
        true
    }

    fn jump(&mut self, index: usize) {
        self.index = index;
        self.zoom = 1.0;
        self.fit = 1.0;
        self.pan = (0.0, 0.0);
        self.dragging = None;
        self.image = None;
        self.image_size = (0.0, 0.0);
    }

    /// Sets the zoom (clamped) and the pan, resetting the pan when the image fits again.
    pub fn set_zoom(&mut self, zoom: f32) {
        self.zoom = clamp_zoom(zoom);
        if self.zoom <= 1.0 {
            self.pan = (0.0, 0.0);
        }
    }

    /// Zoom by a wheel delta (positive zooms in).
    pub fn zoom_by(&mut self, delta: f32) {
        let next = self.zoom * (1.0 + delta * 0.12);
        self.set_zoom(next);
    }

    /// "Ajustar": the image fits the window again.
    pub fn fit_to_window(&mut self) {
        self.zoom = 1.0;
        self.pan = (0.0, 0.0);
    }

    /// "100 %": the decoded image at one logical pixel per image pixel.
    pub fn actual_size(&mut self) {
        self.zoom = clamp_zoom(1.0 / self.fit.max(MIN_ZOOM));
        self.pan = (0.0, 0.0);
    }

    /// The size the image is painted at, in logical px (`1.0` zoom = fit to the viewer area).
    pub fn display_size(&self) -> (f32, f32) {
        let scale = self.fit * self.zoom;
        (
            (self.image_size.0 * scale).max(1.0),
            (self.image_size.1 * scale).max(1.0),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_limit_never_exceeds_the_window() {
        let limit = DecodeLimit::new(1280.0, 800.0, 2.0);
        assert_eq!(limit.max_w, 2560);
        assert_eq!(limit.max_h, 1600);
        let small = DecodeLimit::new(0.0, 0.0, 1.0);
        assert_eq!((small.max_w, small.max_h), (1, 1));
    }

    #[test]
    fn a_4k_image_is_downscaled_to_the_window() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.png");
        image::RgbaImage::from_fn(3840, 2160, |x, y| image::Rgba([x as u8, y as u8, 9, 255]))
            .save(&path)
            .unwrap();
        let limit = DecodeLimit::new(1280.0, 800.0, 1.0);
        let (img, size) = load_view_image(&path, limit).expect("decodes");
        assert!(size.0 <= 1280 && size.1 <= 800, "{size:?}");
        assert!(size.0 >= 1 && size.1 >= 1);
        let painted = img.size(0);
        assert!(painted.width.0 <= 1280 && painted.height.0 <= 800);
    }

    #[test]
    fn undecodable_files_give_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.png");
        std::fs::write(&path, b"not an image").unwrap();
        assert!(load_view_image(&path, DecodeLimit::new(800.0, 600.0, 1.0)).is_none());
    }

    #[test]
    fn navigation_wraps_and_zoom_is_clamped() {
        assert_eq!(next_index(0, 3), 1);
        assert_eq!(next_index(2, 3), 0);
        assert_eq!(prev_index(0, 3), 2);
        assert_eq!(prev_index(2, 3), 1);
        assert_eq!(next_index(0, 0), 0);
        assert_eq!(clamp_zoom(0.0001), MIN_ZOOM);
        assert_eq!(clamp_zoom(1_000.0), MAX_ZOOM);
        let mut v = Viewer::new(
            vec![PathBuf::from("a.png"), PathBuf::from("b.png")],
            0,
            DecodeLimit::new(800.0, 600.0, 1.0),
            (800.0, 600.0),
        );
        assert!(v.next());
        assert_eq!(v.index, 1);
        assert!(v.prev());
        assert_eq!(v.index, 0);
        v.set_zoom(100.0);
        assert_eq!(v.zoom, MAX_ZOOM);
        v.fit_to_window();
        assert_eq!(v.zoom, 1.0);
    }

    #[test]
    fn fit_zoom_keeps_the_aspect() {
        assert!((fit_zoom((1000.0, 500.0), (500.0, 500.0)) - 0.5).abs() < 0.001);
        assert!((fit_zoom((100.0, 100.0), (800.0, 600.0)) - 6.0).abs() < 0.001);
        assert_eq!(fit_zoom((0.0, 0.0), (800.0, 600.0)), 1.0);
    }
}
