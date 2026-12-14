//! Pure-Rust image luminance stats, model images, and contact-sheet compositor
//! (owned by RS-02).
//!
//! The crate deliberately has no Blender dependency: render handlers hand it
//! plain image files on disk and it returns plain Rust structs/bytes. This
//! keeps the hot imaging path in-process, fast, and free of embedded Python.
//!
//! Public surface used by the render/MCP packages:
//!
//! - compute_image_stats(path) -> ImageStats
//! - model_image_rgba8 / model_image_file -> the model-sized JPEG or PNG of a render
//! - compose_contact_sheet(tiles, cols, border, label_scale, out_path)
//! - diff_rgba8(a, b, width, alpha) -> PixelDiff, judged by a PixelTolerance (tests)

pub mod align;
mod compare;
mod contact_sheet;
mod font;
mod model_image;
pub mod sequence;
mod stats;
pub mod texture_cap;
mod thumbnail;

pub use compare::{PixelDiff, PixelTolerance, diff_rgba8};
pub use contact_sheet::{
    CellInfo, ContactSheetInfo, ContactSheetOptions, ContactSheetTile, DEFAULT_BACKGROUND,
    DEFAULT_LABEL_COLOR, DEFAULT_LABEL_PLATE, DEFAULT_MAX_PIXELS, LabelPosition, RgbTile,
    auto_cols, auto_label_scale, compose_contact_sheet, compose_contact_sheet_image,
    compose_contact_sheet_rgb8, compose_contact_sheet_with, frame_label, label_band_height,
    title_strip_height,
};
#[cfg(feature = "test-hooks")]
pub use contact_sheet::{SheetWork, take_sheet_work};
pub use model_image::{
    MODEL_IMAGE_MAX_BASE64_BYTES, MODEL_IMAGE_MAX_EDGE, ModelImage, base64_len, is_transparent,
    model_image_extension, model_image_file, model_image_rgb8, model_image_rgba8,
    model_image_rgba8_capped, model_image_size, reaches_model_unchanged,
};
pub use stats::{
    ImageStats, TileLuma, compute_image_stats, compute_image_stats_from_pixels,
    compute_image_stats_from_rgb8, tile_luma,
};
pub use thumbnail::{
    PngChannels, decode_rgba8, decode_tga, encode_png_rgb8, encode_png_rgba8, fit_image_rgb8,
    fit_image_rgba8, image_dimensions, write_png_rgba8,
};
