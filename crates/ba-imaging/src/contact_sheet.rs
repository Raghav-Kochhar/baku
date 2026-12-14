//! Contact-sheet compositor: tile rendered frames onto a dark plate and stamp
//! crisp 5x7 bitmap labels in pure Rust (RS-02).

use crate::font;
use crate::thumbnail::{PngChannels, write_png_rgb8, write_png_rgba8};
use image::{GrayImage, Luma, Rgb, RgbImage};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The work composing did, for this crate's tests (feature test-hooks): a pathology (a tile
/// decoded twice, an opaque sheet building alpha) shows here, where a timing would only be noise.
#[cfg(feature = "test-hooks")]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SheetWork {
    /// Tile files decoded.
    pub decodes: usize,
    /// Tile alpha planes built (only for an alpha sheet).
    pub alpha_planes: usize,
}

#[cfg(feature = "test-hooks")]
thread_local! {
    static WORK: std::cell::Cell<SheetWork> = const {
        std::cell::Cell::new(SheetWork { decodes: 0, alpha_planes: 0 })
    };
}

/// The work done on this thread since the last call, and starts counting again.
#[cfg(feature = "test-hooks")]
pub fn take_sheet_work() -> SheetWork {
    WORK.replace(SheetWork::default())
}

fn count_work(decodes: usize, alpha_planes: usize) {
    #[cfg(feature = "test-hooks")]
    WORK.set({
        let mut work = WORK.get();
        work.decodes += decodes;
        work.alpha_planes += alpha_planes;
        work
    });
    let _ = (decodes, alpha_planes);
}

/// Default background/border colour (dark neutral plate).
pub const DEFAULT_BACKGROUND: [u8; 3] = [12, 12, 14];
/// Default label glyph colour (warm off-white).
pub const DEFAULT_LABEL_COLOR: [u8; 3] = [255, 237, 140];
/// Default label plate colour (near black).
pub const DEFAULT_LABEL_PLATE: [u8; 3] = [5, 5, 6];
/// Safety cap matching the daemon's contact-sheet limit.
pub const DEFAULT_MAX_PIXELS: u64 = 64_000_000;

/// One rendered frame to place on a contact sheet.
#[derive(Debug, Clone)]
pub struct ContactSheetTile {
    /// Path to the rendered PNG/JPEG tile.
    pub path: PathBuf,
    /// Frame number used for the default F001-style label.
    pub frame: i64,
    /// Optional explicit label overriding the frame-derived one.
    pub label: Option<String>,
}

impl ContactSheetTile {
    pub fn new(path: impl Into<PathBuf>, frame: i64) -> Self {
        Self {
            path: path.into(),
            frame,
            label: None,
        }
    }

    /// Create a tile with a custom label (rendered with the built-in 5x7 font).
    pub fn with_label(path: impl Into<PathBuf>, label: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            frame: 0,
            label: Some(label.into()),
        }
    }

    fn text(&self) -> TileText {
        match self.label.as_deref().filter(|l| !l.is_empty()) {
            Some(label) => TileText::Custom(label.to_string()),
            None => TileText::Frame(frame_label(self.frame)),
        }
    }
}

/// An already-decoded tile: row-major, top-down RGB8 pixels plus an optional
/// label. Used by callers that decode their own raster format (e.g. TGA).
#[derive(Debug, Clone)]
pub struct RgbTile {
    pub width: u32,
    pub height: u32,
    /// width * height * 3 bytes.
    pub rgb: Vec<u8>,
    /// Frame number used for the default F001-style label.
    pub frame: i64,
    /// Optional explicit label; empty or None falls back to the frame label.
    pub label: Option<String>,
    /// width * height alpha bytes, kept on a sheet with [`ContactSheetOptions::alpha`]; None is
    /// opaque.
    pub alpha: Option<Vec<u8>>,
}

/// Label text for one tile. Custom labels get a full-width dark strip so
/// arbitrary text stays readable; frame labels keep the compact plate.
enum TileText {
    Frame(String),
    Custom(String),
}

/// Where tile labels are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LabelPosition {
    /// On a dark strip/plate over the top of the tile (covers tile pixels).
    Over,
    /// In a dedicated band above each tile; the tile stays fully visible and
    /// every row grows by label_band_height.
    #[default]
    Above,
    /// No tile labels.
    None,
}

impl LabelPosition {
    /// Parse "over" | "above" | "none".
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "over" => Some(Self::Over),
            "above" => Some(Self::Above),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Over => "over",
            Self::Above => "above",
            Self::None => "none",
        }
    }
}

/// Result of compositing a contact sheet.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContactSheetInfo {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub cols: u32,
    pub rows: u32,
    pub tiles: usize,
    pub bytes: u64,
    /// Each tile in order: where it landed and its luma, measured on its pixels while composing.
    #[serde(default)]
    pub cells: Vec<CellInfo>,
}

/// One tile of a composed sheet.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CellInfo {
    /// Pixel rectangle of the tile image on the sheet: [x, y, width, height].
    pub rect: [u32; 4],
    pub luma: crate::stats::TileLuma,
}

/// Layout and styling options for compose_contact_sheet_with.
#[derive(Debug, Clone)]
pub struct ContactSheetOptions {
    /// Number of columns; 0 selects ceil(sqrt(tiles)).
    pub cols: usize,
    /// Border between tiles and around the sheet, in pixels.
    pub border: u32,
    /// Integer scale for the 5x7 font; 0 selects an automatic scale.
    pub label_scale: u32,
    /// Fixed cell size. None uses the largest decoded tile.
    pub cell: Option<(u32, u32)>,
    pub background: [u8; 3],
    pub label_color: [u8; 3],
    pub label_plate: [u8; 3],
    pub draw_labels: bool,
    pub max_pixels: u64,
    /// Optional title drawn in a dark header strip across the top of the sheet.
    pub title: Option<String>,
    /// Where tile labels go; Above adds a label band per row.
    pub label_position: LabelPosition,
    /// An RGBA sheet: tiles keep their alpha, gutters, margins and empty cells are transparent,
    /// label and title plates stay opaque. Off: an RGB sheet on the background colour.
    pub alpha: bool,
}

impl Default for ContactSheetOptions {
    fn default() -> Self {
        Self {
            cols: 0,
            border: 2,
            label_scale: 0,
            cell: None,
            background: DEFAULT_BACKGROUND,
            label_color: DEFAULT_LABEL_COLOR,
            label_plate: DEFAULT_LABEL_PLATE,
            draw_labels: true,
            max_pixels: DEFAULT_MAX_PIXELS,
            title: None,
            label_position: LabelPosition::default(),
            alpha: false,
        }
    }
}

/// Automatic column count for n tiles.
pub fn auto_cols(n: usize) -> usize {
    if n == 0 {
        return 1;
    }
    let mut cols = 1usize;
    while cols * cols < n {
        cols += 1;
    }
    cols
}

/// Frame label used when a tile has no explicit label: F001, F012, F1234.
pub fn frame_label(frame: i64) -> String {
    if frame > 999 {
        format!("F{frame:04}")
    } else {
        format!("F{frame:03}")
    }
}

/// Two pixels per font dot at 320x180, four at 640x360 (about 26 glyphs before shrinking).
pub fn auto_label_scale(cell_w: u32, cell_h: u32) -> u32 {
    (cell_w / 160).min(cell_h / 90).max(1)
}

/// Height of the title header strip for a resolved label scale (0 without a
/// title). The title is drawn at the label scale, shrunk only to fit the width.
pub fn title_strip_height(title: Option<&str>, label_scale: u32) -> u32 {
    match title {
        Some(t) if !t.trim().is_empty() => 11 * label_scale.max(1),
        _ => 0,
    }
}

/// Height of the per-row label band for LabelPosition::Above at a resolved
/// label scale (0 for the other positions). Matches the custom-label strip.
pub fn label_band_height(position: LabelPosition, label_scale: u32) -> u32 {
    match position {
        LabelPosition::Above => 11 * label_scale.max(1),
        LabelPosition::Over | LabelPosition::None => 0,
    }
}

/// Composite tiles into a contact sheet.
///
/// cols == 0 auto-selects a near-square grid, border is the gutter in pixels,
/// label_scale == 0 auto-selects a readable scale, and out_path is written as
/// an RGB PNG (parent directories are created).
pub fn compose_contact_sheet(
    tiles: &[ContactSheetTile],
    cols: usize,
    border: u32,
    label_scale: u32,
    out_path: &Path,
) -> Result<ContactSheetInfo, String> {
    let options = ContactSheetOptions {
        cols,
        border,
        label_scale,
        ..ContactSheetOptions::default()
    };
    compose_contact_sheet_with(tiles, &options, out_path)
}

/// Composite tiles with full layout/styling control.
pub fn compose_contact_sheet_with(
    tiles: &[ContactSheetTile],
    options: &ContactSheetOptions,
    out_path: &Path,
) -> Result<ContactSheetInfo, String> {
    if tiles.is_empty() {
        return Err("contact sheet requires at least one tile".to_string());
    }

    // Decode all tiles up-front: we need their dimensions for the layout and
    // keeping them in memory avoids a second decode pass.
    let mut frames: Vec<RgbImage> = Vec::with_capacity(tiles.len());
    let mut alphas = Vec::with_capacity(tiles.len());
    for tile in tiles {
        let img = image::open(&tile.path)
            .map_err(|e| format!("failed to open tile {}: {e}", tile.path.display()))?;
        if img.width() == 0 || img.height() == 0 {
            return Err(format!("tile {} has an empty size", tile.path.display()));
        }
        count_work(1, usize::from(options.alpha));
        alphas.push(options.alpha.then(|| alpha_plane(&img.to_rgba8())));
        frames.push(img.to_rgb8());
    }
    let names: Vec<String> = tiles.iter().map(|t| t.path.display().to_string()).collect();
    let texts: Vec<TileText> = tiles.iter().map(ContactSheetTile::text).collect();
    compose_frames(&frames, &alphas, &names, &texts, options, out_path)
}

/// Composite already-decoded RGB8 tiles with full layout/styling control.
pub fn compose_contact_sheet_rgb8(
    tiles: Vec<RgbTile>,
    options: &ContactSheetOptions,
    out_path: &Path,
) -> Result<ContactSheetInfo, String> {
    if tiles.is_empty() {
        return Err("contact sheet requires at least one tile".to_string());
    }
    let mut frames = Vec::with_capacity(tiles.len());
    let mut alphas = Vec::with_capacity(tiles.len());
    let mut names = Vec::with_capacity(tiles.len());
    let mut texts = Vec::with_capacity(tiles.len());
    for tile in tiles {
        let name = format!("frame {}", tile.frame);
        texts.push(
            ContactSheetTile {
                path: PathBuf::new(),
                frame: tile.frame,
                label: tile.label,
            }
            .text(),
        );
        if tile.width == 0 || tile.height == 0 {
            return Err(format!("tile {name} has an empty size"));
        }
        let alpha = match tile.alpha.filter(|_| options.alpha) {
            Some(alpha) => Some(
                GrayImage::from_raw(tile.width, tile.height, alpha).ok_or_else(|| {
                    format!(
                        "tile {name} alpha buffer does not match {}x{}",
                        tile.width, tile.height
                    )
                })?,
            ),
            None => None,
        };
        alphas.push(alpha);
        let img = RgbImage::from_raw(tile.width, tile.height, tile.rgb).ok_or_else(|| {
            format!(
                "tile {name} pixel buffer does not match {}x{} RGB8",
                tile.width, tile.height
            )
        })?;
        frames.push(img);
        names.push(name);
    }
    compose_frames(&frames, &alphas, &names, &texts, options, out_path)
}

/// Composite already-decoded RGB8 tiles into an image in memory, laid out and labelled as
/// compose_contact_sheet_rgb8 lays out a sheet.
pub fn compose_contact_sheet_image(
    tiles: Vec<RgbTile>,
    options: &ContactSheetOptions,
) -> Result<RgbImage, String> {
    let mut frames = Vec::with_capacity(tiles.len());
    let mut names = Vec::with_capacity(tiles.len());
    let mut texts = Vec::with_capacity(tiles.len());
    for tile in tiles {
        let name = format!("frame {}", tile.frame);
        texts.push(
            ContactSheetTile {
                path: PathBuf::new(),
                frame: tile.frame,
                label: tile.label,
            }
            .text(),
        );
        let img = RgbImage::from_raw(tile.width, tile.height, tile.rgb)
            .ok_or_else(|| format!("tile {name} pixel buffer does not match its size"))?;
        frames.push(img);
        names.push(name);
    }
    if frames.is_empty() {
        return Err("contact sheet requires at least one tile".to_string());
    }
    let alphas = vec![None; frames.len()];
    Ok(compose_canvas(&frames, &alphas, &names, &texts, options)?
        .0
        .rgb)
}

/// The alpha channel of an RGBA image.
fn alpha_plane(rgba: &image::RgbaImage) -> GrayImage {
    GrayImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        Luma([rgba.get_pixel(x, y)[3]])
    })
}

/// The sheet being drawn: its RGB, and its alpha for an RGBA sheet.
struct Canvas {
    rgb: RgbImage,
    alpha: Option<GrayImage>,
}

fn compose_frames(
    frames: &[RgbImage],
    alphas: &[Option<GrayImage>],
    names: &[String],
    texts: &[TileText],
    options: &ContactSheetOptions,
    out_path: &Path,
) -> Result<ContactSheetInfo, String> {
    let (canvas, cols, rows, cells) = compose_canvas(frames, alphas, names, texts, options)?;
    let (width, height) = canvas.rgb.dimensions();
    if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| {
            format!(
                "failed to create contact-sheet directory {}: {e}",
                parent.display()
            )
        })?;
    }
    let written = match &canvas.alpha {
        Some(alpha) => {
            let rgba: Vec<u8> = canvas
                .rgb
                .pixels()
                .zip(alpha.pixels())
                .flat_map(|(c, a)| [c[0], c[1], c[2], a[0]])
                .collect();
            write_png_rgba8(out_path, width, height, &rgba, PngChannels::Rgba)
        }
        None => write_png_rgb8(out_path, &canvas.rgb),
    };
    let bytes = written
        .map_err(|e| format!("failed to write contact sheet {}: {e}", out_path.display()))?;

    Ok(ContactSheetInfo {
        path: out_path.to_path_buf(),
        width,
        height,
        cols: cols as u32,
        rows: rows as u32,
        tiles: frames.len(),
        bytes,
        cells,
    })
}

/// The sheet's canvas, its columns and rows and where each tile landed.
fn compose_canvas(
    frames: &[RgbImage],
    alphas: &[Option<GrayImage>],
    names: &[String],
    texts: &[TileText],
    options: &ContactSheetOptions,
) -> Result<(Canvas, usize, usize, Vec<CellInfo>), String> {
    let cell_w = options
        .cell
        .map(|c| c.0)
        .unwrap_or_else(|| frames.iter().map(|f| f.width()).max().unwrap_or(1));
    let cell_h = options
        .cell
        .map(|c| c.1)
        .unwrap_or_else(|| frames.iter().map(|f| f.height()).max().unwrap_or(1));
    if cell_w == 0 || cell_h == 0 {
        return Err("contact sheet cell size must be greater than 0".to_string());
    }
    for (name, frame) in names.iter().zip(frames) {
        if frame.width() > cell_w || frame.height() > cell_h {
            return Err(format!(
                "tile {} is {}x{} but the contact sheet cell is {}x{}",
                name,
                frame.width(),
                frame.height(),
                cell_w,
                cell_h
            ));
        }
    }

    let cols = if options.cols == 0 {
        auto_cols(frames.len())
    } else {
        options.cols.min(frames.len()).max(1)
    };
    let rows = frames.len().div_ceil(cols);

    let label_scale = if options.label_scale == 0 {
        auto_label_scale(cell_w, cell_h)
    } else {
        options.label_scale
    };
    let title = options.title.as_deref().map(str::trim).unwrap_or("");
    let header = title_strip_height(Some(title), label_scale) as u64;
    let draw_labels = options.draw_labels && options.label_position != LabelPosition::None;
    let band = if draw_labels {
        label_band_height(options.label_position, label_scale)
    } else {
        0
    };

    let border = options.border as u64;
    let width = cols as u64 * cell_w as u64 + (cols as u64 + 1) * border;
    let height = header + rows as u64 * (band as u64 + cell_h as u64) + (rows as u64 + 1) * border;
    if width == 0 || height == 0 {
        return Err("contact sheet has an empty size".to_string());
    }
    if width * height > options.max_pixels {
        return Err(format!(
            "contact sheet would be {width}x{height} ({} pixels), above the {} pixel safety limit",
            width * height,
            options.max_pixels
        ));
    }
    let (width, height) = (width as u32, height as u32);

    let mut canvas = Canvas {
        rgb: RgbImage::from_pixel(width, height, Rgb(options.background)),
        alpha: options.alpha.then(|| GrayImage::new(width, height)),
    };
    let header = header as u32;
    if header > 0 {
        draw_title(
            &mut canvas,
            header,
            title,
            label_scale,
            options.label_color,
            options.label_plate,
        );
    }

    let mut cells = Vec::with_capacity(frames.len());
    for (index, ((text, frame), alpha)) in texts.iter().zip(frames).zip(alphas).enumerate() {
        let row = index / cols;
        let col = index % cols;
        let cell_x = border as u32 + col as u32 * (cell_w + border as u32);
        let band_y = header + border as u32 + row as u32 * (band + cell_h + border as u32);
        let cell_y = band_y + band;

        // Centre tiles inside their cells; uniform tiles land exactly.
        let px = cell_x + (cell_w - frame.width()) / 2;
        let py = cell_y + (cell_h - frame.height()) / 2;
        image::imageops::replace(&mut canvas.rgb, frame, px as i64, py as i64);
        if let Some(sheet_alpha) = &mut canvas.alpha {
            let opaque;
            let tile_alpha = match alpha {
                Some(alpha) => alpha,
                None => {
                    opaque = GrayImage::from_pixel(frame.width(), frame.height(), Luma([255]));
                    &opaque
                }
            };
            image::imageops::replace(sheet_alpha, tile_alpha, px as i64, py as i64);
        }
        cells.push(CellInfo {
            rect: [px, py, frame.width(), frame.height()],
            luma: crate::stats::tile_luma(frame),
        });

        if draw_labels {
            // Above: the label is drawn and clipped inside its own band.
            let label_cell = if band > 0 {
                (cell_x, band_y, cell_w, band)
            } else {
                (cell_x, cell_y, cell_w, cell_h)
            };
            draw_label(
                &mut canvas,
                label_cell,
                text,
                label_scale,
                options.label_color,
                options.label_plate,
            );
        }
    }

    Ok((canvas, cols, rows, cells))
}

/// Fill an axis-aligned rectangle, clipped to the canvas and to an optional
/// cell rectangle so labels can never bleed into a neighbouring tile.
fn fill_rect(
    canvas: &mut Canvas,
    rect: (i64, i64, i64, i64),
    clip: (i64, i64, i64, i64),
    color: [u8; 3],
) {
    let w = canvas.rgb.width() as i64;
    let h = canvas.rgb.height() as i64;
    let x0 = rect.0.max(clip.0).clamp(0, w);
    let x1 = rect.2.min(clip.2).clamp(0, w);
    let y0 = rect.1.max(clip.1).clamp(0, h);
    let y1 = rect.3.min(clip.3).clamp(0, h);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let raw = canvas.rgb.as_mut();
    for y in y0..y1 {
        let start = (y * w + x0) as usize * 3;
        let end = (y * w + x1) as usize * 3;
        for px in raw[start..end].as_chunks_mut::<3>().0 {
            *px = color;
        }
    }
    // Plates and glyphs are opaque on an RGBA sheet.
    if let Some(alpha) = &mut canvas.alpha {
        let raw = alpha.as_mut();
        for y in y0..y1 {
            raw[(y * w + x0) as usize..(y * w + x1) as usize].fill(255);
        }
    }
}

/// Width in pixels of n glyphs at a scale (no trailing gap).
fn text_width(chars: usize, scale: i64) -> i64 {
    (chars as i64 * 6 * scale - scale).max(0)
}

/// Fit text into max_w pixels: shrink the scale down to half the requested
/// one, then clip with a ".." suffix. Returns the visible text and its scale.
/// The text is folded first, so measured and drawn characters are the same.
fn fit_text(text: &str, max_w: i64, scale: u32) -> (String, u32) {
    let text = font::normalize(text);
    let chars: Vec<char> = text.chars().collect();
    let min_scale = (scale / 2).max(1);
    let mut s = scale.max(1);
    while s > min_scale && text_width(chars.len(), s as i64) > max_w {
        s -= 1;
    }
    if text_width(chars.len(), s as i64) <= max_w {
        return (text.to_string(), s);
    }
    let fit = ((max_w + s as i64) / (6 * s as i64)).max(0) as usize;
    let clipped: String = if fit >= 3 {
        chars[..fit - 2].iter().chain(['.', '.'].iter()).collect()
    } else {
        chars[..fit.min(chars.len())].iter().collect()
    };
    (clipped, s)
}

/// Stamp glyphs with their top-left corner at (left, top), clipped to clip.
fn draw_glyphs(
    canvas: &mut Canvas,
    text: &str,
    (left, top): (i64, i64),
    scale: i64,
    clip: (i64, i64, i64, i64),
    color: [u8; 3],
) {
    let advance = 6 * scale;
    for (ci, ch) in text.chars().enumerate() {
        // Unknown characters render as '?' so a label never silently loses a slot.
        let Some(glyph) = font::glyph(ch).or_else(|| font::glyph('?')) else {
            continue;
        };
        let gx = left + ci as i64 * advance;
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..5i64 {
                if *bits & (1 << (4 - col) as u8) == 0 {
                    continue;
                }
                let px = gx + col * scale;
                let py = top + row as i64 * scale;
                fill_rect(canvas, (px, py, px + scale, py + scale), clip, color);
            }
        }
    }
}

/// Draw the sheet title centred in a dark header strip of height header.
fn draw_title(
    canvas: &mut Canvas,
    header: u32,
    title: &str,
    scale: u32,
    color: [u8; 3],
    plate: [u8; 3],
) {
    let width = canvas.rgb.width() as i64;
    let clip = (0, 0, width, header as i64);
    fill_rect(canvas, clip, clip, plate);
    let pad = 2 * scale.max(1) as i64;
    let (text, s) = fit_text(title, width - 2 * pad, scale);
    let s = s as i64;
    let text_w = text_width(text.chars().count(), s);
    let left = ((width - text_w) / 2).max(pad);
    let top = (header as i64 - 7 * s) / 2;
    draw_glyphs(canvas, &text, (left, top), s, clip, color);
}

/// Stamp a label at the top-left of a cell with a dark plate behind it.
/// Custom labels get a solid strip across the whole cell width and are shrunk
/// or clipped to fit; frame labels keep the compact plate.
fn draw_label(
    canvas: &mut Canvas,
    cell: (u32, u32, u32, u32),
    text: &TileText,
    scale: u32,
    color: [u8; 3],
    plate: [u8; 3],
) {
    let (raw, strip) = match text {
        TileText::Frame(t) => (font::normalize(t), false),
        TileText::Custom(t) => (font::normalize(t), true),
    };
    if raw.is_empty() || scale == 0 {
        return;
    }
    let (cell_x, cell_y, cell_w, cell_h) = cell;
    let clip = (
        cell_x as i64,
        cell_y as i64,
        cell_x as i64 + cell_w as i64,
        cell_y as i64 + cell_h as i64,
    );
    let (text, scale) = if strip {
        let pad = (2 * scale as i64).max(2);
        fit_text(&raw, cell_w as i64 - 2 * pad, scale)
    } else {
        (raw.to_string(), scale)
    };
    let scale = scale as i64;
    let pad = (2 * scale).max(2);
    let glyph_h = 7 * scale;
    let text_w = text_width(text.chars().count(), scale);

    let left = cell_x as i64 + pad;
    let top = cell_y as i64 + pad;
    let plate_rect = if strip {
        (clip.0, clip.1, clip.2, top + glyph_h + pad)
    } else {
        (
            left - scale,
            top - scale,
            left + text_w + scale,
            top + glyph_h + scale,
        )
    };
    fill_rect(canvas, plate_rect, clip, plate);
    draw_glyphs(canvas, &text, (left, top), scale, clip, color);
}

#[cfg(test)]
mod tests {
    use super::fit_text;

    #[test]
    fn medium_camera_title_fits_without_clipping() {
        let scale = super::auto_label_scale(640, 360);
        assert_eq!(scale, 4);
        let title = "Camera 03 - Courtyard tracking shot";
        assert_eq!(fit_text(title, 640 - 4 * i64::from(scale), scale).0, title);
    }

    #[test]
    fn fit_text_shrinks_then_clips() {
        // Fits at the requested scale.
        assert_eq!(fit_text("18mm", 200, 4), ("18mm".to_string(), 4));
        // 21 chars at 480 px (pad 2*6): shrink from 6 to 3.
        let (t, s) = fit_text("35mm f/2.8 h=0.9m 30°", 480 - 24, 6);
        assert_eq!((t.as_str(), s), ("35mm f/2.8 h=0.9m 30°", 3));
        // Too long even at half scale: clipped with "..".
        let (t, s) = fit_text("a very long label that cannot fit", 60, 2);
        assert_eq!(s, 1);
        assert!(t.ends_with(".."), "{t}");
        assert!(super::text_width(t.chars().count(), 1) <= 60);
    }

    #[test]
    fn typographic_text_folds_before_measuring_and_drawing() {
        // What fit_text measures is what draw_glyphs stamps: the folded text.
        assert_eq!(fit_text("café — 1×", 400, 4), ("cafe -- 1×".to_string(), 4));
        assert_eq!(fit_text("—…→", 400, 4), ("--...->".to_string(), 4));
        // '°' keeps its glyph; a snowman is unrenderable but never shifts a cell.
        assert_eq!(
            fit_text("30° \u{2603}", 400, 4),
            ("30° \u{2603}".to_string(), 4)
        );
        let (t, s) = fit_text("—", 100, 2);
        assert_eq!((t.as_str(), s), ("--", 2));
        assert_eq!(super::text_width(t.chars().count(), s as i64), 22);
    }
}
