//! Native properties over ba-imaging (RS-02).
//!
//!   P-IMG-1  contact sheet: auto_cols and sheet dimensions follow the documented formula, every
//!            solid tile keeps its colour inside its cell, labels stay inside their tile, and the
//!            pixel guard rejects oversized sheets.
//!   P-IMG-2  model_image_size: longest side min(MODEL_IMAGE_MAX_EDGE, longest), sides >= 1,
//!            aspect kept to one pixel, no upscaling.
//!   P-IMG-3  image statistics: exact values for solid and two-colour images, ranges, and
//!            is_blank matching the documented rule.
//!
//! Tiles are small solid PNGs written into a per-case temporary directory that Drop removes.

use ba_imaging::{
    ContactSheetOptions, ContactSheetTile, DEFAULT_BACKGROUND, DEFAULT_LABEL_COLOR,
    DEFAULT_LABEL_PLATE, ImageStats, MODEL_IMAGE_MAX_EDGE, auto_cols, compose_contact_sheet_with,
    compute_image_stats, compute_image_stats_from_rgb8, encode_png_rgb8, model_image_size,
};
use image::{Rgb, RgbImage};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tear_pbt::prelude::*;

/// Distinct opaque tile colours that never collide with the plate, label or background.
const PALETTE: [[u8; 3]; 12] = [
    [200, 30, 40],
    [30, 180, 60],
    [40, 80, 220],
    [220, 200, 20],
    [160, 40, 200],
    [20, 200, 200],
    [240, 120, 20],
    [120, 120, 120],
    [90, 40, 20],
    [10, 90, 50],
    [70, 10, 90],
    [200, 150, 220],
];

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("ba-tear-pbt-{tag}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create per-case temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_png(dir: &Path, name: &str, img: &RgbImage) -> PathBuf {
    let path = dir.join(name);
    let png = encode_png_rgb8(img).expect("encode test PNG");
    std::fs::write(&path, png).expect("write test PNG");
    path
}

/// Independent ceil(sqrt(n)) with the documented n == 0 -> 1 rule.
fn ceil_sqrt(n: usize) -> usize {
    if n == 0 {
        return 1;
    }
    let mut c = (n as f64).sqrt() as usize;
    while c * c < n {
        c += 1;
    }
    while c > 1 && (c - 1) * (c - 1) >= n {
        c -= 1;
    }
    c
}

#[derive(Clone, Debug)]
struct LayoutCase {
    n: usize,
    tile_w: u32,
    tile_h: u32,
    border: u32,
    cols: usize,
    label_scale: u32,
}

#[tear_pbt::test(profile = "pr")]
fn p_img_1_auto_cols() {
    property(r#gen::usize_range(0..=10_000), |cx, n| {
        cx.collect(if n == 0 { "zero" } else { "positive" });
        let expected = ceil_sqrt(n);
        assert_eq!(auto_cols(n), expected, "P-IMG-1: auto_cols({n})");
        if n > 0 {
            assert!(
                expected * expected >= n,
                "P-IMG-1: auto_cols({n}) is too small"
            );
            assert!(
                (expected - 1) * (expected - 1) < n,
                "P-IMG-1: auto_cols({n}) is not the minimum"
            );
        }
    })
    .property_id("P-IMG-1")
    .title("auto_cols(n) is ceil(sqrt(n))")
    .check();
}

fn layout_case_gen() -> Gen<LayoutCase> {
    r#gen::tuple((
        r#gen::usize_range(1..=9),
        r#gen::u32_range(40..=72),
        r#gen::u32_range(40..=72),
        r#gen::u32_range(0..=5),
        r#gen::usize_range(0..=10),
        r#gen::u32_range(0..=2),
    ))
    .map(
        |(n, tile_w, tile_h, border, cols, label_scale)| LayoutCase {
            n,
            tile_w,
            tile_h,
            border,
            cols,
            label_scale,
        },
    )
}

#[tear_pbt::test(profile = "pr")]
fn p_img_1_layout_and_labels() {
    // Pinned edge cases: tightest tile with the largest label scale (labels must clip inside the
    // cell), auto columns with no gutter, and the default auto label scale.
    let tight = LayoutCase {
        n: 3,
        tile_w: 40,
        tile_h: 40,
        border: 4,
        cols: 1,
        label_scale: 2,
    };
    let no_gutter = LayoutCase {
        n: 5,
        tile_w: 40,
        tile_h: 40,
        border: 0,
        cols: 0,
        label_scale: 2,
    };
    let auto_scale = LayoutCase {
        n: 1,
        tile_w: 64,
        tile_h: 48,
        border: 2,
        cols: 0,
        label_scale: 0,
    };
    property(layout_case_gen(), |cx, c| {
        cx.collect(if c.cols == 0 {
            "auto-cols"
        } else {
            "fixed-cols"
        });
        cx.collect(if c.border == 0 { "no-gutter" } else { "gutter" });
        let dir = TempDir::new("layout");
        let mut tiles = Vec::with_capacity(c.n);
        for (i, color) in PALETTE.iter().take(c.n).enumerate() {
            let img = RgbImage::from_pixel(c.tile_w, c.tile_h, Rgb(*color));
            let path = write_png(dir.path(), &format!("tile-{i}.png"), &img);
            tiles.push(ContactSheetTile::new(path, i as i64));
        }
        let options = ContactSheetOptions {
            cols: c.cols,
            border: c.border,
            label_scale: c.label_scale,
            label_position: ba_imaging::LabelPosition::Over,
            cell: None,
            ..ContactSheetOptions::default()
        };
        let out = dir.path().join("sheet.png");
        let info = compose_contact_sheet_with(&tiles, &options, &out)
            .unwrap_or_else(|e| panic!("P-IMG-1: compose failed for {c:?}: {e}"));

        let cols = if c.cols == 0 {
            ceil_sqrt(c.n)
        } else {
            c.cols.min(c.n).max(1)
        };
        let rows = c.n.div_ceil(cols);
        let width = cols as u64 * c.tile_w as u64 + (cols as u64 + 1) * c.border as u64;
        let height = rows as u64 * c.tile_h as u64 + (rows as u64 + 1) * c.border as u64;
        assert_eq!(
            (info.cols as usize, info.rows as usize, info.tiles),
            (cols, rows, c.n),
            "P-IMG-1: grid for {c:?}"
        );
        assert_eq!(
            (info.width as u64, info.height as u64),
            (width, height),
            "P-IMG-1: sheet size for {c:?}"
        );
        assert_eq!(
            info.bytes,
            std::fs::metadata(&out).expect("sheet metadata").len(),
            "P-IMG-1: byte count for {c:?}"
        );

        let sheet = image::open(&out).expect("open sheet").to_rgb8();
        assert_eq!(
            (sheet.width() as u64, sheet.height() as u64),
            (width, height),
            "P-IMG-1: decoded sheet size for {c:?}"
        );
        if c.border > 0 {
            assert_eq!(
                sheet.get_pixel(0, 0).0,
                DEFAULT_BACKGROUND,
                "P-IMG-1: top-left plate for {c:?}"
            );
            assert_eq!(
                sheet.get_pixel(width as u32 - 1, height as u32 - 1).0,
                DEFAULT_BACKGROUND,
                "P-IMG-1: bottom-right plate for {c:?}"
            );
        }

        for (i, color) in PALETTE.iter().take(c.n).enumerate() {
            let col = (i % cols) as u32;
            let row = (i / cols) as u32;
            let x = c.border + col * (c.tile_w + c.border);
            let y = c.border + row * (c.tile_h + c.border);
            // Labels sit in the top-left corner; centre and lower-right stay pure tile colour.
            for (dx, dy) in [
                (c.tile_w / 2, c.tile_h / 2),
                (3 * c.tile_w / 4, 3 * c.tile_h / 4),
            ] {
                assert_eq!(
                    sheet.get_pixel(x + dx, y + dy).0,
                    *color,
                    "P-IMG-1: tile {i} colour at ({dx},{dy}) in cell for {c:?}"
                );
            }
            let mut glyphs = 0usize;
            for yy in y..y + c.tile_h {
                for xx in x..x + c.tile_w {
                    if sheet.get_pixel(xx, yy).0 == DEFAULT_LABEL_COLOR {
                        glyphs += 1;
                    }
                }
            }
            assert!(
                glyphs > 0,
                "P-IMG-1: tile {i} has no label glyphs for {c:?}"
            );
        }

        // No label ink anywhere outside the tile rectangles (gutters are background).
        let stride_x = c.tile_w + c.border;
        let stride_y = c.tile_h + c.border;
        let in_tile = |px: u32, py: u32| -> bool {
            let Some(rx) = px.checked_sub(c.border) else {
                return false;
            };
            let Some(ry) = py.checked_sub(c.border) else {
                return false;
            };
            let col = rx / stride_x;
            let row = ry / stride_y;
            if col >= cols as u32 || row >= rows as u32 {
                return false;
            }
            if rx % stride_x >= c.tile_w || ry % stride_y >= c.tile_h {
                return false;
            }
            (row as usize * cols + col as usize) < c.n
        };
        let mut outside = 0usize;
        for py in 0..sheet.height() {
            for px in 0..sheet.width() {
                let pixel = sheet.get_pixel(px, py).0;
                if (pixel == DEFAULT_LABEL_COLOR || pixel == DEFAULT_LABEL_PLATE)
                    && !in_tile(px, py)
                {
                    outside += 1;
                }
            }
        }
        assert_eq!(
            outside, 0,
            "P-IMG-1: {outside} label pixels outside the tiles for {c:?}"
        );
    })
    .property_id("P-IMG-1")
    .title("contact sheet grid, tile placement and label containment")
    .example(tight)
    .example(no_gutter)
    .example(auto_scale)
    .check();
}

#[derive(Clone, Debug)]
struct VariedCase {
    cell_w: u32,
    cell_h: u32,
    dims: Vec<(u32, u32)>,
    border: u32,
    cols: usize,
}

#[tear_pbt::test(profile = "pr")]
fn p_img_1_varied_tiles_in_cells() {
    let case = r#gen::tuple((r#gen::u32_range(40..=64), r#gen::u32_range(40..=64))).flat_map(
        |(cell_w, cell_h)| {
            r#gen::vec(
                r#gen::tuple((r#gen::u32_range(1..=cell_w), r#gen::u32_range(1..=cell_h))),
                1..=6,
            )
            .flat_map(move |dims| {
                r#gen::tuple((r#gen::u32_range(0..=4), r#gen::usize_range(0..=8))).map(
                    move |(border, cols)| VariedCase {
                        cell_w,
                        cell_h,
                        dims: dims.clone(),
                        border,
                        cols,
                    },
                )
            })
        },
    );
    property(case, |cx, c| {
        cx.collect(if c.dims.len() == 1 {
            "single"
        } else {
            "several"
        });
        let dir = TempDir::new("varied");
        let mut tiles = Vec::with_capacity(c.dims.len());
        for (i, (w, h)) in c.dims.iter().enumerate() {
            let color = PALETTE[i % PALETTE.len()];
            let img = RgbImage::from_pixel(*w, *h, Rgb(color));
            let path = write_png(dir.path(), &format!("tile-{i}.png"), &img);
            tiles.push(ContactSheetTile::new(path, i as i64));
        }
        let options = ContactSheetOptions {
            cols: c.cols,
            border: c.border,
            label_scale: 1,
            cell: Some((c.cell_w, c.cell_h)),
            draw_labels: false,
            ..ContactSheetOptions::default()
        };
        let out = dir.path().join("sheet.png");
        let info = compose_contact_sheet_with(&tiles, &options, &out)
            .unwrap_or_else(|e| panic!("P-IMG-1: compose failed for {c:?}: {e}"));

        let n = c.dims.len();
        let cols = if c.cols == 0 {
            ceil_sqrt(n)
        } else {
            c.cols.min(n).max(1)
        };
        let rows = n.div_ceil(cols);
        let width = cols as u64 * c.cell_w as u64 + (cols as u64 + 1) * c.border as u64;
        let height = rows as u64 * c.cell_h as u64 + (rows as u64 + 1) * c.border as u64;
        assert_eq!(
            (
                info.cols as usize,
                info.rows as usize,
                info.width as u64,
                info.height as u64
            ),
            (cols, rows, width, height),
            "P-IMG-1: cell grid for {c:?}"
        );
        let sheet = image::open(&out).expect("open sheet").to_rgb8();
        for (i, (w, h)) in c.dims.iter().enumerate() {
            let col = (i % cols) as u32;
            let row = (i / cols) as u32;
            let x = c.border + col * (c.cell_w + c.border) + (c.cell_w - *w) / 2;
            let y = c.border + row * (c.cell_h + c.border) + (c.cell_h - *h) / 2;
            let color = PALETTE[i % PALETTE.len()];
            for (px, py) in [(x, y), (x + *w - 1, y + *h - 1), (x + *w / 2, y + *h / 2)] {
                assert_eq!(
                    sheet.get_pixel(px, py).0,
                    color,
                    "P-IMG-1: varied tile {i} pixel ({px},{py}) for {c:?}"
                );
            }
        }
        if c.border > 0 {
            assert_eq!(
                sheet.get_pixel(width as u32 - 1, height as u32 - 1).0,
                DEFAULT_BACKGROUND,
                "P-IMG-1: varied bottom-right plate for {c:?}"
            );
        }
    })
    .property_id("P-IMG-1")
    .title("varied tile sizes are centred in their fixed cells")
    .example(VariedCase {
        cell_w: 40,
        cell_h: 40,
        dims: vec![(10, 10), (20, 20)],
        border: 3,
        cols: 0,
    })
    .example(VariedCase {
        cell_w: 48,
        cell_h: 32,
        dims: vec![(1, 1)],
        border: 0,
        cols: 1,
    })
    .example(VariedCase {
        cell_w: 40,
        cell_h: 40,
        dims: vec![(40, 40), (39, 1), (1, 39)],
        border: 4,
        cols: 2,
    })
    .check();
}

#[derive(Clone, Debug)]
struct GuardCase {
    n: usize,
    tile: u32,
    border: u32,
    cols: usize,
}

#[tear_pbt::test(profile = "pr")]
fn p_img_1_pixel_guard() {
    let case = r#gen::tuple((
        r#gen::usize_range(1..=4),
        r#gen::u32_range(6..=14),
        r#gen::u32_range(0..=3),
        r#gen::usize_range(0..=6),
    ))
    .map(|(n, tile, border, cols)| GuardCase {
        n,
        tile,
        border,
        cols,
    });
    property(case, |cx, c| {
        let dir = TempDir::new("guard");
        let mut tiles = Vec::with_capacity(c.n);
        for (i, color) in PALETTE.iter().take(c.n).enumerate() {
            let img = RgbImage::from_pixel(c.tile, c.tile, Rgb(*color));
            let path = write_png(dir.path(), &format!("tile-{i}.png"), &img);
            tiles.push(ContactSheetTile::new(path, i as i64));
        }
        let cols = if c.cols == 0 {
            ceil_sqrt(c.n)
        } else {
            c.cols.min(c.n).max(1)
        };
        let rows = c.n.div_ceil(cols);
        let width = cols as u64 * c.tile as u64 + (cols as u64 + 1) * c.border as u64;
        let height = rows as u64 * c.tile as u64 + (rows as u64 + 1) * c.border as u64;
        let pixels = width * height;
        let out = dir.path().join("sheet.png");

        let over = ContactSheetOptions {
            cols: c.cols,
            border: c.border,
            draw_labels: false,
            max_pixels: pixels - 1,
            ..ContactSheetOptions::default()
        };
        assert!(
            compose_contact_sheet_with(&tiles, &over, &out).is_err(),
            "P-IMG-1: {pixels}-pixel sheet accepted under a {}-pixel cap for {c:?}",
            pixels - 1
        );

        let exact = ContactSheetOptions {
            max_pixels: pixels,
            ..over.clone()
        };
        let info = compose_contact_sheet_with(&tiles, &exact, &out)
            .unwrap_or_else(|e| panic!("P-IMG-1: exact-cap sheet rejected for {c:?}: {e}"));
        assert_eq!(
            (info.width as u64, info.height as u64),
            (width, height),
            "P-IMG-1: exact-cap dims for {c:?}"
        );
        cx.collect(if c.border == 0 { "no-gutter" } else { "gutter" });
    })
    .property_id("P-IMG-1")
    .title("contact-sheet pixel cap rejects only sheets above it")
    .check();
}

#[tear_pbt::test(profile = "pr")]
fn p_img_2_model_image_size_rules() {
    property(
        r#gen::tuple((r#gen::u32_range(1..=20_000), r#gen::u32_range(1..=20_000))),
        |cx, (width, height)| {
            let longest = width.max(height);
            let cap = MODEL_IMAGE_MAX_EDGE;
            cx.collect(if longest <= cap { "fits" } else { "downscale" });
            let (tw, th) = model_image_size(width, height);
            assert!(
                tw >= 1 && th >= 1,
                "P-IMG-2: zero side {tw}x{th} for {width}x{height}"
            );
            assert_eq!(
                tw.max(th),
                cap.min(longest),
                "P-IMG-2: longest side for {width}x{height}"
            );
            if longest <= cap {
                assert_eq!(
                    (tw, th),
                    (width, height),
                    "P-IMG-2: resized {width}x{height}, which fits"
                );
                return;
            }
            let scale = cap as f64 / longest as f64;
            for (got, exact, axis) in [
                (tw, width as f64 * scale, "width"),
                (th, height as f64 * scale, "height"),
            ] {
                let got = got as f64;
                assert!(
                    (got - exact).abs() < 1.0,
                    "P-IMG-2: {axis} more than one pixel from its aspect for {width}x{height}: {got} vs {exact}"
                );
                if exact >= 0.5 {
                    assert!(
                        (got - exact).abs() <= 0.5 + 1e-9,
                        "P-IMG-2: {axis} not rounded to the nearest pixel for {width}x{height}: {got} vs {exact}"
                    );
                }
            }
        },
    )
    .property_id("P-IMG-2")
    .title("model_image_size caps the longest side, keeps the aspect and never upscales")
    .example((3840, 2160))
    .example((1920, 1080))
    .example((512, 512))
    .example((1568, 1568))
    .example((1569, 1))
    .example((1, 20_000))
    .check();
}
#[derive(Debug)]
struct RefStats {
    width: u32,
    height: u32,
    mean_luma: f32,
    min_luma: f32,
    max_luma: f32,
    std_luma: f32,
    clipped_pct: f32,
    is_blank: bool,
}

fn round4(value: f64) -> f32 {
    (value * 10_000.0).round() as f32 / 10_000.0
}

/// Reference implementation of the documented statistics: mean relative luminance over sRGB
/// values normalised to 0..1, population standard deviation, clipped at luma >= 0.995, and
/// blank when the frame is near black or has no variance.
fn ref_stats(width: u32, height: u32, pixels: &[[u8; 3]]) -> RefStats {
    let n = pixels.len() as f64;
    if n == 0.0 {
        return RefStats {
            width,
            height,
            mean_luma: 0.0,
            min_luma: 0.0,
            max_luma: 0.0,
            std_luma: 0.0,
            clipped_pct: 0.0,
            is_blank: true,
        };
    }
    let mut sum = 0.0f64;
    let mut sum_sq = 0.0f64;
    let mut min_l = 1.0f64;
    let mut max_l = 0.0f64;
    let mut clipped: u64 = 0;
    for px in pixels {
        let l = (0.2126 * px[0] as f64 + 0.7152 * px[1] as f64 + 0.0722 * px[2] as f64) / 255.0;
        sum += l;
        sum_sq += l * l;
        if l < min_l {
            min_l = l;
        }
        if l > max_l {
            max_l = l;
        }
        if l >= 0.995 {
            clipped += 1;
        }
    }
    let mean = sum / n;
    let variance = (sum_sq / n - mean * mean).max(0.0);
    let std = variance.sqrt();
    RefStats {
        width,
        height,
        mean_luma: round4(mean),
        min_luma: round4(min_l),
        max_luma: round4(max_l),
        std_luma: round4(std),
        clipped_pct: ((clipped as f64 / n * 100.0) * 100.0).round() as f32 / 100.0,
        is_blank: max_l < 0.002 || std < 1e-5,
    }
}

fn assert_stats_match(stats: &ImageStats, reference: &RefStats, case: &str) {
    assert_eq!(
        (stats.width, stats.height),
        (reference.width, reference.height),
        "P-IMG-3: size {case}"
    );
    assert_eq!(
        stats.mean_luma, reference.mean_luma,
        "P-IMG-3: mean_luma {case}"
    );
    assert_eq!(
        stats.min_luma, reference.min_luma,
        "P-IMG-3: min_luma {case}"
    );
    assert_eq!(
        stats.max_luma, reference.max_luma,
        "P-IMG-3: max_luma {case}"
    );
    assert_eq!(
        stats.std_luma, reference.std_luma,
        "P-IMG-3: std_luma {case}"
    );
    assert_eq!(
        stats.clipped_pct, reference.clipped_pct,
        "P-IMG-3: clipped_pct {case}"
    );
    assert_eq!(
        stats.is_blank, reference.is_blank,
        "P-IMG-3: is_blank {case}"
    );
}

fn rgb_gen() -> Gen<[u8; 3]> {
    r#gen::tuple((
        r#gen::u8_range(0..=255),
        r#gen::u8_range(0..=255),
        r#gen::u8_range(0..=255),
    ))
    .map(|(r, g, b)| [r, g, b])
}

#[tear_pbt::test(profile = "pr")]
fn p_img_3_stats_solid() {
    let case = r#gen::tuple((
        r#gen::u32_range(1..=12),
        r#gen::u32_range(1..=12),
        rgb_gen(),
    ));
    property(case, |cx, (width, height, color)| {
        cx.collect(if color == [0, 0, 0] {
            "black"
        } else if color == [255, 255, 255] {
            "white"
        } else {
            "colour"
        });
        let dir = TempDir::new("stats-solid");
        let img = RgbImage::from_pixel(width, height, Rgb(color));
        let path = write_png(dir.path(), "solid.png", &img);
        let stats = compute_image_stats(&path).expect("solid stats");
        let pixels = vec![color; (width * height) as usize];
        let reference = ref_stats(width, height, &pixels);
        assert_stats_match(
            &stats,
            &reference,
            &format!("solid {color:?} {width}x{height}"),
        );
        assert_eq!(stats.std_luma, 0.0, "P-IMG-3: solid std {color:?}");
        assert!(stats.is_blank, "P-IMG-3: solid {color:?} has no variance");
    })
    .property_id("P-IMG-3")
    .title("stats are exact for a solid image")
    .example((1, 1, [0, 0, 0]))
    .example((1, 1, [255, 255, 255]))
    .example((2, 3, [255, 0, 0]))
    .example((2, 3, [0, 255, 0]))
    .example((2, 3, [0, 0, 255]))
    .example((7, 5, [254, 255, 255]))
    .check();
}

#[derive(Clone, Debug)]
struct TwoColourCase {
    width: u32,
    height: u32,
    first: [u8; 3],
    second: [u8; 3],
    first_count: usize,
}

#[tear_pbt::test(profile = "pr")]
fn p_img_3_stats_two_colour() {
    let case = r#gen::tuple((
        r#gen::u32_range(1..=12),
        r#gen::u32_range(1..=12),
        rgb_gen(),
        rgb_gen(),
    ))
    .flat_map(|(width, height, first, second)| {
        let n = (width * height) as usize;
        r#gen::usize_range(0..=n).map(move |first_count| TwoColourCase {
            width,
            height,
            first,
            second,
            first_count,
        })
    });
    property(case, |cx, c| {
        cx.collect(match c.first_count {
            0 => "all-second",
            n if n == (c.width * c.height) as usize => "all-first",
            _ => "mixed",
        });
        let n = (c.width * c.height) as usize;
        let pixels: Vec<[u8; 3]> = (0..n)
            .map(|i| if i < c.first_count { c.first } else { c.second })
            .collect();
        let img = RgbImage::from_fn(c.width, c.height, |x, y| {
            Rgb(pixels[(y * c.width + x) as usize])
        });
        let stats = compute_image_stats_from_rgb8(&img);
        let reference = ref_stats(c.width, c.height, &pixels);
        assert_stats_match(
            &stats,
            &reference,
            &format!(
                "two-colour {}x{} {} of {:?}/{:?}",
                c.width, c.height, c.first_count, c.first, c.second
            ),
        );
    })
    .property_id("P-IMG-3")
    .title("stats are exact for a two-colour image")
    .example(TwoColourCase {
        width: 2,
        height: 2,
        first: [0, 0, 0],
        second: [255, 255, 255],
        first_count: 2,
    })
    .example(TwoColourCase {
        width: 3,
        height: 1,
        first: [255, 255, 255],
        second: [0, 0, 0],
        first_count: 1,
    })
    .example(TwoColourCase {
        width: 1,
        height: 1,
        first: [0, 0, 0],
        second: [255, 255, 255],
        first_count: 0,
    })
    .check();
}

#[tear_pbt::test(profile = "pr")]
fn p_img_3_stats_ranges_and_blank() {
    let case = r#gen::tuple((r#gen::u32_range(1..=8), r#gen::u32_range(1..=8))).flat_map(
        |(width, height)| {
            r#gen::vec(rgb_gen(), (width * height) as usize)
                .map(move |pixels| (width, height, pixels))
        },
    );
    property(case, |cx, (width, height, pixels)| {
        let img = RgbImage::from_fn(width, height, |x, y| Rgb(pixels[(y * width + x) as usize]));
        let stats = compute_image_stats_from_rgb8(&img);
        let reference = ref_stats(width, height, &pixels);
        assert_stats_match(&stats, &reference, &format!("random {width}x{height}"));
        assert!(
            (0.0..=1.0).contains(&stats.mean_luma),
            "P-IMG-3: mean_luma {} out of range",
            stats.mean_luma
        );
        assert!(
            (0.0..=1.0).contains(&stats.min_luma),
            "P-IMG-3: min_luma {} out of range",
            stats.min_luma
        );
        assert!(
            (0.0..=1.0).contains(&stats.max_luma),
            "P-IMG-3: max_luma {} out of range",
            stats.max_luma
        );
        assert!(
            (0.0..=0.5).contains(&stats.std_luma),
            "P-IMG-3: std_luma {} out of range",
            stats.std_luma
        );
        assert!(
            (0.0..=100.0).contains(&stats.clipped_pct),
            "P-IMG-3: clipped_pct {} out of range",
            stats.clipped_pct
        );
        assert!(
            stats.min_luma <= stats.mean_luma && stats.mean_luma <= stats.max_luma,
            "P-IMG-3: min/mean/max out of order {} {} {}",
            stats.min_luma,
            stats.mean_luma,
            stats.max_luma
        );
        cx.collect(if stats.is_blank { "blank" } else { "content" });
    })
    .property_id("P-IMG-3")
    .title("stats stay in range for arbitrary images")
    .example((2, 2, vec![[255, 255, 255]; 4]))
    .example((2, 2, vec![[0, 0, 0]; 4]))
    .example((2, 2, vec![[9, 9, 9]; 4]))
    .check();
}
