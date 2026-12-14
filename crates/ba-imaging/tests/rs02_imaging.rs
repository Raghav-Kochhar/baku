//! RS-02 imaging acceptance tests: stats, model images, contact sheets, and the
//! 6-tile compositor benchmark. Pure Rust; no Blender initialization needed.

use ba_imaging::{
    ContactSheetOptions, ContactSheetTile, LabelPosition, MODEL_IMAGE_MAX_BASE64_BYTES,
    MODEL_IMAGE_MAX_EDGE, RgbTile, SheetWork, auto_cols, auto_label_scale, base64_len,
    compose_contact_sheet, compose_contact_sheet_rgb8, compose_contact_sheet_with,
    compute_image_stats, fit_image_rgb8, frame_label, is_transparent, label_band_height,
    model_image_extension, model_image_file, model_image_rgba8, reaches_model_unchanged,
    take_sheet_work, title_strip_height,
};
use image::{GenericImageView, GrayImage, Luma, Rgb, RgbImage, RgbaImage};
use std::path::{Path, PathBuf};
use std::time::Instant;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("ba-imaging-rs02-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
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

fn save(img: &RgbImage, path: &Path) {
    img.save(path).expect("save test png");
}

fn solid(width: u32, height: u32, color: [u8; 3]) -> RgbImage {
    RgbImage::from_pixel(width, height, Rgb(color))
}

fn gradient(width: u32, height: u32, seed: u8) -> RgbImage {
    RgbImage::from_fn(width, height, |x, y| {
        Rgb([
            ((x * 255) / width.max(1)) as u8,
            ((y * 255) / height.max(1)) as u8,
            seed,
        ])
    })
}

#[test]
fn stats_match_known_pixels_and_rounding() {
    let dir = TempDir::new("stats");
    let path = dir.path().join("checker.png");
    let mut img = RgbImage::new(2, 2);
    img.put_pixel(0, 0, Rgb([0, 0, 0]));
    img.put_pixel(1, 0, Rgb([255, 255, 255]));
    img.put_pixel(0, 1, Rgb([255, 255, 255]));
    img.put_pixel(1, 1, Rgb([0, 0, 0]));
    save(&img, &path);

    let s = compute_image_stats(&path).expect("stats");
    assert_eq!((s.width, s.height), (2, 2));
    assert!((s.mean_luma - 0.5).abs() < 1e-4, "mean {}", s.mean_luma);
    assert!((s.min_luma - 0.0).abs() < 1e-4);
    assert!((s.max_luma - 1.0).abs() < 1e-4);
    assert!((s.std_luma - 0.5).abs() < 1e-4, "std {}", s.std_luma);
    assert!((s.clipped_pct - 50.0).abs() < 1e-4);
    assert!(!s.is_blank);
}

#[test]
fn stats_flag_blank_black_and_white_frames() {
    let dir = TempDir::new("blank");

    let black_path = dir.path().join("black.png");
    save(&solid(8, 4, [0, 0, 0]), &black_path);
    let black = compute_image_stats(&black_path).expect("black stats");
    assert_eq!(black.mean_luma, 0.0);
    assert_eq!(black.max_luma, 0.0);
    assert!(black.is_blank);

    let white_path = dir.path().join("white.png");
    save(&solid(8, 4, [255, 255, 255]), &white_path);
    let white = compute_image_stats(&white_path).expect("white stats");
    assert!((white.mean_luma - 1.0).abs() < 1e-4);
    assert_eq!(white.clipped_pct, 100.0);
    assert!(white.is_blank, "uniform white has no variance");

    let gray_path = dir.path().join("gray.png");
    let mut gray = GrayImage::new(4, 4);
    for px in gray.pixels_mut() {
        *px = Luma([128]);
    }
    gray.save(&gray_path).expect("save gray");
    let g = compute_image_stats(&gray_path).expect("gray stats");
    assert_eq!((g.width, g.height), (4, 4));
    let expected = (0.2126 + 0.7152 + 0.0722) * (128.0 / 255.0);
    assert!((g.mean_luma - expected as f32).abs() < 1e-4);
}

#[test]
fn fit_keeps_aspect_inside_the_box() {
    let dir = TempDir::new("fit");
    let wide = dir.path().join("wide.png");
    save(&solid(400, 100, [200, 10, 10]), &wide);
    // Down: limited by width.
    assert_eq!(
        fit_image_rgb8(&wide, 200, 200).unwrap().dimensions(),
        (200, 50)
    );
    // Up: limited by height.
    assert_eq!(
        fit_image_rgb8(&wide, 2000, 200).unwrap().dimensions(),
        (800, 200)
    );
    assert_eq!(
        fit_image_rgb8(&wide, 400, 100).unwrap().dimensions(),
        (400, 100)
    );
    assert!(fit_image_rgb8(&dir.path().join("missing.png"), 10, 10).is_err());
    assert!(fit_image_rgb8(&wide, 0, 10).is_err());
}

#[test]
fn stats_error_for_missing_file() {
    let err = compute_image_stats(Path::new("/definitely/not/here.png")).unwrap_err();
    assert!(err.contains("failed to open image"), "{err}");
}

#[test]
fn model_images_fit_the_long_edge_and_never_upscale() {
    for ((w, h), want) in [
        ((3840, 2160), (MODEL_IMAGE_MAX_EDGE, 882)),
        ((1000, 3000), (523, MODEL_IMAGE_MAX_EDGE)),
        ((1568, 400), (1568, 400)),
        ((320, 180), (320, 180)),
    ] {
        let pixels = vec![90u8; w as usize * h as usize * 4];
        let image = model_image_rgba8(w, h, &pixels, false).unwrap();
        assert_eq!((image.width, image.height), want, "{w}x{h}");
        let decoded = image::load_from_memory(&image.bytes).unwrap();
        assert_eq!(decoded.dimensions(), want, "{w}x{h}");
    }
}

/// Pseudo-random RGBA bytes (xorshift), which no codec compresses.
fn noise(len: usize, seed: u32) -> Vec<u8> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect()
}

fn jpeg_len(rgb: &RgbImage, quality: u8) -> u64 {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
        .encode_image(rgb)
        .unwrap();
    bytes.len() as u64
}

#[test]
fn model_jpegs_take_the_highest_quality_that_fits_the_budget() {
    // A smooth image fits at quality 100.
    let smooth = gradient(MODEL_IMAGE_MAX_EDGE, 882, 7);
    let rgba = image::DynamicImage::ImageRgb8(smooth).to_rgba8();
    let image = model_image_rgba8(rgba.width(), rgba.height(), rgba.as_raw(), false).unwrap();
    assert_eq!((image.mime, image.quality), ("image/jpeg", Some(100)));

    // Noise at full size does not: the quality is the highest whose base64 fits, and the
    // choice is the same every time.
    let (w, h) = (MODEL_IMAGE_MAX_EDGE, MODEL_IMAGE_MAX_EDGE);
    let mut pixels = noise(w as usize * h as usize * 4, 0x2545_f491);
    for px in pixels.chunks_mut(4) {
        px[3] = 255;
    }
    let image = model_image_rgba8(w, h, &pixels, false).unwrap();
    let again = model_image_rgba8(w, h, &pixels, false).unwrap();
    assert_eq!(image.bytes, again.bytes, "deterministic");
    assert_eq!(
        (image.width, image.height),
        (w, h),
        "fits without shrinking"
    );
    let quality = image.quality.unwrap();
    assert!(quality < 100, "{quality}");
    assert!(base64_len(image.bytes.len() as u64) <= MODEL_IMAGE_MAX_BASE64_BYTES);
    let rgb = image::DynamicImage::ImageRgba8(RgbaImage::from_raw(w, h, pixels).unwrap()).to_rgb8();
    assert_eq!(jpeg_len(&rgb, quality), image.bytes.len() as u64);
    assert!(
        base64_len(jpeg_len(&rgb, quality + 1)) > MODEL_IMAGE_MAX_BASE64_BYTES,
        "quality {} would also fit",
        quality + 1
    );
    // OpenCode passes such a JPEG on unchanged.
    assert!(reaches_model_unchanged(
        image.mime,
        image.width,
        image.height,
        image.bytes.len() as u64,
        false
    ));
}

#[test]
fn model_images_are_png_only_when_transparent() {
    let dir = TempDir::new("model-image");
    let (w, h) = (64, 32);
    // Half the pixels transparent: a transparent image, kept as PNG with every pixel.
    let mut rgba = Vec::new();
    for i in 0..w * h {
        rgba.extend_from_slice(&[200, 100, 50, if i % 2 == 0 { 0 } else { 255 }]);
    }
    assert!(is_transparent(w, h, &rgba));
    let transparent = model_image_rgba8(w, h, &rgba, true).unwrap();
    assert_eq!((transparent.mime, transparent.quality), ("image/png", None));
    assert_eq!(model_image_extension(transparent.mime), "png");
    let decoded = image::load_from_memory(&transparent.bytes)
        .unwrap()
        .to_rgba8();
    assert_eq!(decoded.as_raw(), &rgba, "a same-size PNG keeps every pixel");

    // Without alpha the same pixels are a JPEG.
    let opaque = model_image_rgba8(w, h, &rgba, false).unwrap();
    assert_eq!(opaque.mime, "image/jpeg");
    assert_eq!(model_image_extension(opaque.mime), "jpg");

    // Alpha that is almost all opaque (OpenCode would make it a JPEG anyway) is a JPEG of the
    // pixels over black.
    let mut nearly = vec![255u8; (w * h * 4) as usize];
    nearly[3] = 0;
    assert!(!is_transparent(w, h, &nearly));
    let image = model_image_rgba8(w, h, &nearly, true).unwrap();
    assert_eq!(image.mime, "image/jpeg");

    // Files follow the same rule: a transparent PNG stays PNG, an RGB one becomes JPEG.
    let with_alpha = dir.path().join("alpha.png");
    RgbaImage::from_raw(w, h, rgba.clone())
        .unwrap()
        .save(&with_alpha)
        .unwrap();
    assert_eq!(model_image_file(&with_alpha).unwrap().mime, "image/png");
    let rgb = dir.path().join("rgb.png");
    save(&gradient(w, h, 0), &rgb);
    let from_rgb = model_image_file(&rgb).unwrap();
    assert_eq!(from_rgb.mime, "image/jpeg");
    assert_eq!((from_rgb.width, from_rgb.height), (w, h));
    // A one-channel greyscale PNG (Blender's BW) becomes a JPEG of its grey.
    let grey = dir.path().join("grey.png");
    GrayImage::from_fn(w, h, |x, _| Luma([(x * 255 / w) as u8]))
        .save(&grey)
        .unwrap();
    let from_grey = model_image_file(&grey).unwrap();
    assert_eq!(from_grey.mime, "image/jpeg");
    assert_eq!((from_grey.width, from_grey.height), (w, h));
    let decoded = image::load_from_memory(&from_grey.bytes).unwrap().to_rgb8();
    assert!(
        decoded
            .pixels()
            .all(|p| p[0].abs_diff(p[1]) <= 2 && p[1].abs_diff(p[2]) <= 2)
    );
    assert!(model_image_file(&dir.path().join("missing.png")).is_err());
}

#[test]
fn transparent_pngs_over_the_budget_shrink_until_they_fit() {
    // Noise with alpha does not compress: a full-size PNG of it is over the budget; it keeps its
    // alpha and shrinks instead.
    let (w, h) = (MODEL_IMAGE_MAX_EDGE, MODEL_IMAGE_MAX_EDGE);
    let noise = noise(w as usize * h as usize * 4, 0x2545_f491);
    assert!(is_transparent(w, h, &noise));
    let image = model_image_rgba8(w, h, &noise, true).unwrap();
    assert!(base64_len(image.bytes.len() as u64) <= MODEL_IMAGE_MAX_BASE64_BYTES);
    assert!(image.width < w && image.width == image.height);
    assert_eq!(image.mime, "image/png");
    let decoded = image::load_from_memory(&image.bytes).unwrap();
    assert_eq!(decoded.dimensions(), (image.width, image.height));
    assert!(reaches_model_unchanged(
        image.mime,
        image.width,
        image.height,
        image.bytes.len() as u64,
        true
    ));
}

/// What OpenCode v2.4.2 passes on unchanged (photon-normalize.ts normalize): any JPEG, and a PNG
/// of at most 384 KiB of base64 or 256x256 pixels, or a transparent one; nothing over the edge
/// cap or 5 MiB of base64.
#[test]
fn images_that_reach_the_model_unchanged_are_recognised() {
    let budget = MODEL_IMAGE_MAX_BASE64_BYTES / 4 * 3;
    let small_png = 384 * 1024 / 4 * 3;
    for (mime, w, h, bytes, transparent, want) in [
        ("image/jpeg", MODEL_IMAGE_MAX_EDGE, 882, budget, false, true),
        (
            "image/jpeg",
            MODEL_IMAGE_MAX_EDGE,
            882,
            budget + 1,
            false,
            false,
        ),
        ("image/jpeg", MODEL_IMAGE_MAX_EDGE + 1, 10, 1, false, false),
        ("image/png", 1024, 1024, small_png, false, true),
        ("image/png", 1024, 1024, small_png + 1, false, false),
        ("image/png", 1024, 1024, small_png + 1, true, true),
        ("image/png", 256, 256, budget, false, true),
        ("image/png", 256, 257, small_png + 1, false, false),
        ("image/png", 10, MODEL_IMAGE_MAX_EDGE + 1, 1, true, false),
    ] {
        assert_eq!(
            reaches_model_unchanged(mime, w, h, bytes, transparent),
            want,
            "{mime} {w}x{h} {bytes} B transparent={transparent}"
        );
    }
}
#[test]
fn contact_sheet_layout_colors_and_labels() {
    let dir = TempDir::new("sheet");
    let colors = [
        [220, 30, 30],
        [30, 220, 30],
        [30, 30, 220],
        [210, 210, 30],
        [30, 210, 210],
        [210, 30, 210],
    ];
    let mut tiles = Vec::new();
    for (i, color) in colors.iter().enumerate() {
        let path = dir.path().join(format!("tile_{i:02}.png"));
        save(&solid(320, 180, *color), &path);
        tiles.push(ContactSheetTile::new(path, i as i64 + 1));
    }

    let out = dir.path().join("sheet.png");
    let info = compose_contact_sheet(&tiles, 3, 2, 1, &out).expect("compose");
    assert_eq!(info.width, 968);
    assert_eq!(info.height, 388);
    assert_eq!((info.cols, info.rows, info.tiles), (3, 2, 6));
    assert_eq!(info.bytes, std::fs::metadata(&out).unwrap().len());

    let sheet = image::open(&out).expect("open sheet").to_rgb8();
    assert_eq!(sheet.dimensions(), (968, 388));
    assert_eq!(sheet.get_pixel(0, 0).0, [12, 12, 14]);
    assert_eq!(sheet.get_pixel(967, 387).0, [12, 12, 14]);

    // Tile centres keep the source colours (labels never reach the centre).
    for (i, color) in colors.iter().enumerate() {
        let col = (i % 3) as u32;
        let row = (i / 3) as u32;
        let cx = 2 + col * 322 + 160;
        let cy = 2 + row * 193 + 11 + 90;
        assert_eq!(sheet.get_pixel(cx, cy).0, *color, "tile {i} centre");
    }

    // Every cell has a crisp label: plate corner plus warm glyph pixels.
    let label = [255u8, 237, 140];
    for i in 0..6u32 {
        let x0 = 2 + (i % 3) * 322;
        let y0 = 2 + (i / 3) * 193;
        assert_eq!(sheet.get_pixel(x0 + 1, y0 + 1).0, [5, 5, 6], "plate {i}");
        let mut glyph_pixels = 0;
        for y in y0..y0 + 14 {
            for x in x0..x0 + 40 {
                if sheet.get_pixel(x, y).0 == label {
                    glyph_pixels += 1;
                }
            }
        }
        assert!(
            glyph_pixels >= 10,
            "cell {i} has {glyph_pixels} glyph pixels"
        );
    }
}

#[test]
fn contact_sheet_auto_scale_is_readable() {
    let dir = TempDir::new("autoscale");
    let path = dir.path().join("tile.png");
    save(&gradient(320, 180, 7), &path);
    let tiles = vec![ContactSheetTile::new(path, 1)];
    let out = dir.path().join("auto.png");
    let info = compose_contact_sheet(&tiles, 0, 2, 0, &out).expect("compose auto");
    assert_eq!(
        (info.width, info.height, info.cols, info.rows),
        (324, 206, 1, 1)
    );

    let sheet = image::open(&out).expect("open").to_rgb8();
    let label = [255u8, 237, 140];
    let mut glyph_pixels = 0;
    for y in 2..2 + 40 {
        for x in 2..2 + 160 {
            if sheet.get_pixel(x, y).0 == label {
                glyph_pixels += 1;
            }
        }
    }
    assert!(
        glyph_pixels >= 200,
        "auto label scale should be 2, got {glyph_pixels} pixels"
    );
}

#[test]
fn contact_sheet_labels_and_auto_cols() {
    assert_eq!(auto_cols(0), 1);
    assert_eq!(auto_cols(1), 1);
    assert_eq!(auto_cols(2), 2);
    assert_eq!(auto_cols(4), 2);
    assert_eq!(auto_cols(5), 3);
    assert_eq!(auto_cols(6), 3);
    assert_eq!(auto_cols(9), 3);
    assert_eq!(auto_cols(10), 4);
    assert_eq!(frame_label(1), "F001");
    assert_eq!(frame_label(12), "F012");
    assert_eq!(frame_label(1234), "F1234");
    assert_eq!(frame_label(-1), "F-01");
}

#[test]
fn contact_sheet_errors_are_actionable() {
    let dir = TempDir::new("errors");
    let path = dir.path().join("tile.png");
    save(&solid(64, 36, [10, 20, 30]), &path);
    let tiles = vec![ContactSheetTile::new(path.clone(), 1)];
    let out = dir.path().join("out.png");

    assert!(
        compose_contact_sheet(&[], 0, 2, 0, &out)
            .unwrap_err()
            .contains("at least one tile")
    );

    let missing = vec![ContactSheetTile::new(dir.path().join("missing.png"), 1)];
    assert!(
        compose_contact_sheet(&missing, 0, 2, 0, &out)
            .unwrap_err()
            .contains("failed to open tile")
    );

    let opts = ContactSheetOptions {
        max_pixels: 1024,
        ..ContactSheetOptions::default()
    };
    let err = compose_contact_sheet_with(&tiles, &opts, &out).unwrap_err();
    assert!(err.contains("safety limit"), "{err}");

    let opts = ContactSheetOptions {
        cell: Some((32, 32)),
        ..ContactSheetOptions::default()
    };
    let err = compose_contact_sheet_with(&tiles, &opts, &out).unwrap_err();
    assert!(err.contains("contact sheet cell"), "{err}");
}

/// Six 320x180 tiles: each file is decoded once, an opaque sheet builds no alpha plane and is
/// written as RGB, and an alpha sheet builds one plane a tile from the same decode. The work is
/// counted, not timed (a wall clock under a loaded test run only measures the load); the time is
/// printed for information.
#[test]
fn six_tile_320x180_contact_sheet_decodes_each_tile_once() {
    let dir = TempDir::new("bench");
    let mut tiles = Vec::new();
    for i in 0..6u8 {
        let path = dir.path().join(format!("bench_{i}.png"));
        save(&gradient(320, 180, i * 30), &path);
        tiles.push(ContactSheetTile::new(path, i as i64 + 1));
    }
    let out = dir.path().join("bench_sheet.png");
    take_sheet_work();
    let started = Instant::now();
    compose_contact_sheet(&tiles, 3, 2, 0, &out).expect("compose");
    eprintln!(
        "six-tile contact sheet: {:.2} ms",
        started.elapsed().as_secs_f64() * 1000.0
    );
    assert_eq!(
        take_sheet_work(),
        SheetWork {
            decodes: 6,
            alpha_planes: 0
        }
    );
    assert_eq!(image::open(&out).unwrap().color(), image::ColorType::Rgb8);
    let options = ContactSheetOptions {
        cols: 3,
        alpha: true,
        ..ContactSheetOptions::default()
    };
    compose_contact_sheet_with(&tiles, &options, &out).expect("compose");
    assert_eq!(
        take_sheet_work(),
        SheetWork {
            decodes: 6,
            alpha_planes: 6
        }
    );
    assert_eq!(image::open(&out).unwrap().color(), image::ColorType::Rgba8);
}

#[test]
fn contact_sheet_custom_labels_strip_and_title_header() {
    let labels = ["18mm wide", "35mm f/2.8 h=0.9m 30°", "", "85mm portrait"];
    let tiles: Vec<RgbTile> = labels
        .iter()
        .enumerate()
        .map(|(i, label)| RgbTile {
            width: 480,
            height: 270,
            rgb: [200u8, 200, 200].repeat(480 * 270),
            frame: i as i64 + 1,
            label: Some(label.to_string()),
            alpha: None,
        })
        .collect();
    let dir = TempDir::new("labels");
    let out = dir.path().join("labels.png");
    let opts = ContactSheetOptions {
        cols: 2,
        title: Some("Lens sweep".to_string()),
        label_position: LabelPosition::Over,
        ..ContactSheetOptions::default()
    };
    let info = compose_contact_sheet_rgb8(tiles, &opts, &out).expect("compose");
    let scale = auto_label_scale(480, 270);
    assert_eq!(scale, 3);
    let header = title_strip_height(Some("Lens sweep"), scale);
    assert_eq!(header, 33);
    assert_eq!((info.width, info.height), (966, header + 546));
    assert_eq!(info.bytes, std::fs::metadata(&out).unwrap().len());

    let sheet = image::open(&out).expect("open").to_rgb8();
    let label = [255u8, 237, 140];
    let plate = [5u8, 5, 6];
    let count = |x0: u32, y0: u32, x1: u32, y1: u32| {
        let mut n = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                if sheet.get_pixel(x, y).0 == label {
                    n += 1;
                }
            }
        }
        n
    };
    // Header: dark strip with title glyphs; tiles start below it.
    assert_eq!(sheet.get_pixel(0, 0).0, plate);
    assert_eq!(sheet.get_pixel(965, header - 1).0, plate);
    assert!(count(0, 0, 966, header) > 100, "title glyphs missing");

    // Custom labels: full-width strip at the top of the cell.
    let y0 = header + 2;
    assert_eq!(
        sheet.get_pixel(2 + 479, y0 + 1).0,
        plate,
        "strip spans cell"
    );
    assert!(count(2, y0, 482, y0 + 60) > 200, "18mm label glyphs");
    // The long label fits at the automatic scale; its tail still lands inside the cell.
    assert!(
        count(484 + 300, y0, 484 + 480, y0 + 40) > 20,
        "long label tail"
    );
    assert_eq!(sheet.get_pixel(484 + 240, y0 + 200).0, [200, 200, 200]);
    // An empty label falls back to the compact F003 plate, not a strip.
    let y1 = y0 + 272;
    assert_eq!(sheet.get_pixel(2 + 470, y1 + 5).0, [200, 200, 200]);
    assert!(count(2, y1, 160, y1 + 60) > 100, "F003 glyphs");
}

#[test]
fn contact_sheet_rgb8_rejects_bad_buffers() {
    let dir = TempDir::new("rgb8err");
    let out = dir.path().join("x.png");
    let bad = vec![RgbTile {
        width: 4,
        height: 4,
        rgb: vec![0; 10],
        frame: 1,
        label: None,
        alpha: None,
    }];
    let err = compose_contact_sheet_rgb8(bad, &ContactSheetOptions::default(), &out).unwrap_err();
    assert!(err.contains("pixel buffer"), "{err}");
}

/// A gradient tile whose every pixel is distinct per tile, so any overdraw shows.
fn gradient_tile(w: u32, h: u32, frame: i64, label: &str) -> (RgbImage, RgbTile) {
    let img = RgbImage::from_fn(w, h, |x, y| {
        Rgb([(x % 251) as u8, (y % 241) as u8, frame as u8 * 50])
    });
    let tile = RgbTile {
        width: w,
        height: h,
        rgb: img.as_raw().clone(),
        frame,
        label: Some(label.to_string()),
        alpha: None,
    };
    (img, tile)
}

#[test]
fn contact_sheet_label_position_above_keeps_tiles_intact() {
    let (w, h, scale, border) = (320u32, 180u32, 2u32, 2u32);
    let labels = ["a", "", "a long custom label", "d"];
    let (images, tiles): (Vec<RgbImage>, Vec<RgbTile>) = labels
        .iter()
        .enumerate()
        .map(|(i, l)| gradient_tile(w, h, i as i64 + 1, l))
        .unzip();
    let dir = TempDir::new("labelpos");
    let label_color = [255u8, 237, 140];

    let compose = |position: LabelPosition, title: Option<&str>| {
        let out = dir.path().join(format!("{}.png", position.as_str()));
        let opts = ContactSheetOptions {
            cols: 2,
            border,
            label_scale: scale,
            title: title.map(str::to_string),
            label_position: position,
            ..ContactSheetOptions::default()
        };
        let info = compose_contact_sheet_rgb8(tiles.clone(), &opts, &out).expect("compose");
        (info, image::open(&out).expect("open").to_rgb8())
    };
    let tile_matches = |sheet: &RgbImage, img: &RgbImage, x0: u32, y0: u32| {
        (0..h).all(|y| (0..w).all(|x| sheet.get_pixel(x0 + x, y0 + y) == img.get_pixel(x, y)))
    };

    // Over: label strips cover the top of the tile.
    let (info, over) = compose(LabelPosition::Over, None);
    assert_eq!(
        (info.width, info.height),
        (2 * w + 3 * border, 2 * h + 3 * border)
    );
    assert!(!tile_matches(&over, &images[0], border, border));

    assert_eq!(
        ContactSheetOptions::default().label_position,
        LabelPosition::Above
    );
    // Above: each row grows by the band; the tile area equals the rendered tile.
    let band = label_band_height(LabelPosition::Above, scale);
    assert_eq!(band, 22);
    let header = title_strip_height(Some("T"), scale);
    let (info, above) = compose(LabelPosition::Above, Some("T"));
    assert_eq!(
        (info.width, info.height),
        (2 * w + 3 * border, header + 2 * (band + h) + 3 * border)
    );
    for (i, img) in images.iter().enumerate() {
        let (row, col) = (i as u32 / 2, i as u32 % 2);
        let x0 = border + col * (w + border);
        let band_y = header + border + row * (band + h + border);
        assert!(
            tile_matches(&above, img, x0, band_y + band),
            "tile {i} overdrawn with label_position=above"
        );
        let glyphs = (band_y..band_y + band)
            .flat_map(|y| (x0..x0 + w).map(move |x| (x, y)))
            .filter(|&(x, y)| above.get_pixel(x, y).0 == label_color)
            .count();
        assert!(glyphs > 20, "tile {i} label missing from its band");
    }

    // None: no labels, tiles untouched, no extra height.
    let (info, none) = compose(LabelPosition::None, None);
    assert_eq!(
        (info.width, info.height),
        (2 * w + 3 * border, 2 * h + 3 * border)
    );
    for (i, img) in images.iter().enumerate() {
        let (row, col) = (i as u32 / 2, i as u32 % 2);
        assert!(tile_matches(
            &none,
            img,
            border + col * (w + border),
            border + row * (h + border)
        ));
    }
    assert!(!none.pixels().any(|p| p.0 == label_color));
}
