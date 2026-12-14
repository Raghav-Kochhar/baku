//! Native Rust registration of all 13 Cycles RNA structs, 170+ properties,
//! 13 pointer attachments, dynamic enum callbacks, update callbacks, and device preferences.
//!
//! Matches stock Blender 5.4.0 `intern/cycles/blender/addon/properties.py` 1:1.

#![allow(
    clippy::excessive_precision,
    clippy::too_many_lines,
    unsafe_op_in_unsafe_fn,
    non_snake_case
)]

use std::ffi::c_void;
use std::sync::OnceLock;

use super::ffi::{self, BaEnumItem};
/// Run a callback body, turning a Rust panic into a logged error instead of an unwind into
/// Blender's C++ (undefined behaviour, an abort in practice).
fn guarded<T: Default>(what: &str, body: impl FnOnce() -> T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(value) => value,
        Err(payload) => {
            let detail = payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_string());
            eprintln!("ba: Cycles {what} panicked: {detail}");
            T::default()
        }
    }
}

const fn item(
    value: i32,
    id: &'static std::ffi::CStr,
    name: &'static std::ffi::CStr,
    desc: &'static std::ffi::CStr,
) -> BaEnumItem {
    BaEnumItem {
        value,
        identifier: id.as_ptr(),
        icon: 0,
        name: name.as_ptr(),
        description: desc.as_ptr(),
    }
}

/* --- Property update callbacks --- */

extern "C" fn update_render_passes(ctx: *mut c_void, _ptr: *mut c_void, _prop: *mut c_void) {
    guarded("update_render_passes", || unsafe {
        ffi::ba_ctx_update_render_passes(ctx)
    });
}

#[allow(dead_code)]
extern "C" fn update_render_engine(ctx: *mut c_void, _ptr: *mut c_void, _prop: *mut c_void) {
    guarded("update_render_engine", || unsafe {
        ffi::ba_ctx_update_render_engine(ctx)
    });
}

extern "C" fn update_world(ctx: *mut c_void, _ptr: *mut c_void, _prop: *mut c_void) {
    guarded("update_world", || unsafe { ffi::ba_ctx_update_world(ctx) });
}

/* --- Dynamic enum callbacks --- */

static SAMPLING_PATTERN_NORMAL: &[BaEnumItem] = &[
    item(5, c"AUTOMATIC", c"Automatic", c"Use a blue-noise sampling pattern, which optimizes the frequency distribution of noise, for random sampling. For viewport rendering, optimize first sample quality for interactive preview"),
    item(1, c"TABULATED_SOBOL", c"Classic", c"Use pre-computed tables of Owen-scrambled Sobol for random sampling"),
    item(2, c"BLUE_NOISE", c"Blue-Noise", c"Use a blue-noise pattern, which optimizes the frequency distribution of noise, for random sampling"),
    BaEnumItem::SENTINEL,
];

static SAMPLING_PATTERN_DEBUG: &[BaEnumItem] = &[
    item(5, c"AUTOMATIC", c"Automatic", c"Use a blue-noise sampling pattern, which optimizes the frequency distribution of noise, for random sampling. For viewport rendering, optimize first sample quality for interactive preview"),
    item(0, c"SOBOL_BURLEY", c"Sobol-Burley", c"Use on-the-fly computed Owen-scrambled Sobol for random sampling"),
    item(1, c"TABULATED_SOBOL", c"Tabulated Sobol", c"Use pre-computed tables of Owen-scrambled Sobol for random sampling"),
    item(2, c"BLUE_NOISE", c"Blue-Noise (pure)", c"Use a blue-noise pattern, which optimizes the frequency distribution of noise, for random sampling"),
    item(3, c"BLUE_NOISE_FIRST", c"Blue-Noise (first)", c"Use a blue-noise pattern for the first sample, then use Tabulated Sobol for the remaining samples, for random sampling"),
    item(4, c"BLUE_NOISE_ROUND", c"Blue-Noise (round)", c"Use a blue-noise sequence with a length rounded up to the next power of 2, for random sampling"),
    BaEnumItem::SENTINEL,
];

extern "C" fn enum_sampling_pattern(
    _ctx: *mut c_void,
    _ptr: *mut c_void,
    _prop: *mut c_void,
    r_free: *mut u8,
) -> *const BaEnumItem {
    guarded("enum_sampling_pattern", || {
        enum_sampling_pattern_inner(_ctx, _ptr, _prop, r_free)
    })
}

fn enum_sampling_pattern_inner(
    _ctx: *mut c_void,
    _ptr: *mut c_void,
    _prop: *mut c_void,
    r_free: *mut u8,
) -> *const BaEnumItem {
    unsafe {
        if !r_free.is_null() {
            *r_free = 0;
        }
        if ffi::ba_userpref_cycles_debug() != 0 {
            SAMPLING_PATTERN_DEBUG.as_ptr()
        } else {
            SAMPLING_PATTERN_NORMAL.as_ptr()
        }
    }
}

const ITEM_OPTIX_DENOISER: BaEnumItem = item(
    2,
    c"OPTIX",
    c"OptiX",
    c"Use the OptiX AI denoiser with GPU acceleration, only available on NVIDIA GPUs when configured in the system tab in the user preferences",
);
const ITEM_OIDN_DENOISER: BaEnumItem = item(
    4,
    c"OPENIMAGEDENOISE",
    c"OpenImageDenoise",
    c"Use Intel OpenImageDenoise AI denoiser",
);
const ITEM_DLSS_DENOISER: BaEnumItem =
    item(8, c"DLSS", c"DLSS", c"Use NVIDIA DLSS Ray Reconstruction");
const ITEM_AUTO_DENOISER: BaEnumItem = item(
    0,
    c"AUTO",
    c"Automatic",
    c"Use GPU accelerated denoising if supported, for the best performance. Prefer OpenImageDenoise over OptiX",
);
const ITEM_AUTO_NONE_DENOISER: BaEnumItem = item(
    0,
    c"AUTO",
    c"None",
    c"Blender was compiled without a viewport denoiser",
);

static DENOISER_00: &[BaEnumItem] = &[BaEnumItem::SENTINEL];
static DENOISER_01: &[BaEnumItem] = &[ITEM_OPTIX_DENOISER, BaEnumItem::SENTINEL];
static DENOISER_10: &[BaEnumItem] = &[ITEM_OIDN_DENOISER, BaEnumItem::SENTINEL];
static DENOISER_11: &[BaEnumItem] = &[
    ITEM_OPTIX_DENOISER,
    ITEM_OIDN_DENOISER,
    BaEnumItem::SENTINEL,
];

extern "C" fn enum_denoiser(
    ctx: *mut c_void,
    _ptr: *mut c_void,
    _prop: *mut c_void,
    r_free: *mut u8,
) -> *const BaEnumItem {
    guarded("enum_denoiser", || {
        enum_denoiser_inner(ctx, _ptr, _prop, r_free)
    })
}

fn enum_denoiser_inner(
    ctx: *mut c_void,
    _ptr: *mut c_void,
    _prop: *mut c_void,
    r_free: *mut u8,
) -> *const BaEnumItem {
    unsafe {
        if !r_free.is_null() {
            *r_free = 0;
        }
        let has_optix = ctx.is_null() || ffi::ba_ccl_has_device_type(c"OPTIX".as_ptr()) != 0;
        let has_oidn = (ffi::ba_ccl_build_flags() & ffi::BA_CCL_BUILD_OIDN) != 0;
        match (has_optix, has_oidn) {
            (false, false) => DENOISER_00.as_ptr(),
            (true, false) => DENOISER_01.as_ptr(),
            (false, true) => DENOISER_10.as_ptr(),
            (true, true) => DENOISER_11.as_ptr(),
        }
    }
}

static PREVIEW_DENOISER_000: &[BaEnumItem] = &[ITEM_AUTO_NONE_DENOISER, BaEnumItem::SENTINEL];
static PREVIEW_DENOISER_001: &[BaEnumItem] = &[
    ITEM_AUTO_DENOISER,
    ITEM_OPTIX_DENOISER,
    BaEnumItem::SENTINEL,
];
static PREVIEW_DENOISER_010: &[BaEnumItem] =
    &[ITEM_AUTO_DENOISER, ITEM_OIDN_DENOISER, BaEnumItem::SENTINEL];
static PREVIEW_DENOISER_011: &[BaEnumItem] = &[
    ITEM_AUTO_DENOISER,
    ITEM_OPTIX_DENOISER,
    ITEM_OIDN_DENOISER,
    BaEnumItem::SENTINEL,
];
static PREVIEW_DENOISER_100: &[BaEnumItem] =
    &[ITEM_AUTO_DENOISER, ITEM_DLSS_DENOISER, BaEnumItem::SENTINEL];
static PREVIEW_DENOISER_101: &[BaEnumItem] = &[
    ITEM_AUTO_DENOISER,
    ITEM_OPTIX_DENOISER,
    ITEM_DLSS_DENOISER,
    BaEnumItem::SENTINEL,
];
static PREVIEW_DENOISER_110: &[BaEnumItem] = &[
    ITEM_AUTO_DENOISER,
    ITEM_OIDN_DENOISER,
    ITEM_DLSS_DENOISER,
    BaEnumItem::SENTINEL,
];
static PREVIEW_DENOISER_111: &[BaEnumItem] = &[
    ITEM_AUTO_DENOISER,
    ITEM_OPTIX_DENOISER,
    ITEM_OIDN_DENOISER,
    ITEM_DLSS_DENOISER,
    BaEnumItem::SENTINEL,
];

extern "C" fn enum_preview_denoiser(
    ctx: *mut c_void,
    _ptr: *mut c_void,
    _prop: *mut c_void,
    r_free: *mut u8,
) -> *const BaEnumItem {
    guarded("enum_preview_denoiser", || {
        enum_preview_denoiser_inner(ctx, _ptr, _prop, r_free)
    })
}

fn enum_preview_denoiser_inner(
    ctx: *mut c_void,
    _ptr: *mut c_void,
    _prop: *mut c_void,
    r_free: *mut u8,
) -> *const BaEnumItem {
    unsafe {
        if !r_free.is_null() {
            *r_free = 0;
        }
        let build = ffi::ba_ccl_build_flags();
        let has_optix = ctx.is_null() || ffi::ba_ccl_has_device_type(c"OPTIX".as_ptr()) != 0;
        let has_oidn = (build & ffi::BA_CCL_BUILD_OIDN) != 0;
        let has_dlss = (build & ffi::BA_CCL_BUILD_DLSS) != 0
            && (ctx.is_null() || ffi::ba_ccl_has_device_type(c"CUDA".as_ptr()) != 0);
        match (has_dlss, has_oidn, has_optix) {
            (false, false, false) => PREVIEW_DENOISER_000.as_ptr(),
            (false, false, true) => PREVIEW_DENOISER_001.as_ptr(),
            (false, true, false) => PREVIEW_DENOISER_010.as_ptr(),
            (false, true, true) => PREVIEW_DENOISER_011.as_ptr(),
            (true, false, false) => PREVIEW_DENOISER_100.as_ptr(),
            (true, false, true) => PREVIEW_DENOISER_101.as_ptr(),
            (true, true, false) => PREVIEW_DENOISER_110.as_ptr(),
            (true, true, true) => PREVIEW_DENOISER_111.as_ptr(),
        }
    }
}

static DEVICE_TYPE_ITEMS: OnceLock<Vec<BaEnumItem>> = OnceLock::new();

extern "C" fn enum_compute_device_type(
    _ctx: *mut c_void,
    _ptr: *mut c_void,
    _prop: *mut c_void,
    r_free: *mut u8,
) -> *const BaEnumItem {
    guarded("enum_compute_device_type", || {
        enum_compute_device_type_inner(_ctx, _ptr, _prop, r_free)
    })
}

fn enum_compute_device_type_inner(
    _ctx: *mut c_void,
    _ptr: *mut c_void,
    _prop: *mut c_void,
    r_free: *mut u8,
) -> *const BaEnumItem {
    unsafe {
        if !r_free.is_null() {
            *r_free = 0;
        }
    }
    let items = DEVICE_TYPE_ITEMS.get_or_init(|| {
        let mask = unsafe { ffi::ba_ccl_device_types_mask() };
        let mut v = vec![item(0, c"NONE", c"None", c"Do not use compute device")];
        if (mask & ffi::BA_CCL_DEV_CUDA) != 0 {
            v.push(item(1, c"CUDA", c"CUDA", c"Use CUDA for GPU acceleration"));
        }
        if (mask & ffi::BA_CCL_DEV_OPTIX) != 0 {
            v.push(item(
                3,
                c"OPTIX",
                c"OptiX",
                c"Use OptiX for GPU acceleration",
            ));
        }
        if (mask & ffi::BA_CCL_DEV_HIP) != 0 {
            v.push(item(4, c"HIP", c"HIP", c"Use HIP for GPU acceleration"));
        }
        if (mask & ffi::BA_CCL_DEV_METAL) != 0 {
            v.push(item(
                5,
                c"METAL",
                c"Metal",
                c"Use Metal for GPU acceleration",
            ));
        }
        if (mask & ffi::BA_CCL_DEV_ONEAPI) != 0 {
            v.push(item(
                6,
                c"ONEAPI",
                c"oneAPI",
                c"Use oneAPI for GPU acceleration",
            ));
        }
        v.push(BaEnumItem::SENTINEL);
        v
    });
    items.as_ptr()
}

fn default_compute_device() -> i32 {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        5
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        0
    }
}

static ENUM_0: &[BaEnumItem] = &[
    item(0, c"CPU", c"CPU", c"Use CPU for rendering"),
    item(1, c"GPU", c"GPU Compute", c"Use GPU compute device for rendering, configured in the system tab in the user preferences"),
    BaEnumItem::SENTINEL,
];
static ENUM_1: &[BaEnumItem] = &[
    item(1, c"NONE", c"None", c"No prefiltering, use when guiding passes are noise-free"),
    item(2, c"FAST", c"Fast", c"Denoise color and guiding passes together. Improves quality when guiding passes are noisy using least amount of extra processing time"),
    item(3, c"ACCURATE", c"Accurate", c"Prefilter noisy guiding passes before denoising color. Improves quality when guiding passes are noisy using extra processing time"),
    BaEnumItem::SENTINEL,
];
static ENUM_2: &[BaEnumItem] = &[
    item(1, c"HIGH", c"High", c"High quality"),
    item(
        2,
        c"BALANCED",
        c"Balanced",
        c"Balanced between performance and quality",
    ),
    item(3, c"FAST", c"Fast", c"High performance"),
    BaEnumItem::SENTINEL,
];
static ENUM_3: &[BaEnumItem] = &[
    item(
        1,
        c"RGB",
        c"None",
        c"Do not use utility passes for denoising",
    ),
    item(
        2,
        c"RGB_ALBEDO",
        c"Albedo",
        c"Use albedo pass for denoising",
    ),
    item(
        3,
        c"RGB_ALBEDO_NORMAL",
        c"Albedo and Normal",
        c"Use albedo and normal passes for denoising",
    ),
    BaEnumItem::SENTINEL,
];
static ENUM_4: &[BaEnumItem] = &[
    item(1, c"NONE", c"None", c"No prefiltering, use when guiding passes are noise-free"),
    item(2, c"FAST", c"Fast", c"Denoise color and guiding passes together. Improves quality when guiding passes are noisy using least amount of extra processing time"),
    item(3, c"ACCURATE", c"Accurate", c"Prefilter noisy guiding passes before denoising color. Improves quality when guiding passes are noisy using extra processing time"),
    BaEnumItem::SENTINEL,
];
static ENUM_5: &[BaEnumItem] = &[
    item(1, c"HIGH", c"High", c"High quality"),
    item(
        2,
        c"BALANCED",
        c"Balanced",
        c"Balanced between performance and quality",
    ),
    item(3, c"FAST", c"Fast", c"High performance"),
    BaEnumItem::SENTINEL,
];
static ENUM_6: &[BaEnumItem] = &[
    item(
        1,
        c"RGB",
        c"None",
        c"Do not use utility passes for denoising",
    ),
    item(
        2,
        c"RGB_ALBEDO",
        c"Albedo",
        c"Use albedo pass for denoising",
    ),
    item(
        3,
        c"RGB_ALBEDO_NORMAL",
        c"Albedo and Normal",
        c"Use albedo and normal passes for denoising",
    ),
    BaEnumItem::SENTINEL,
];
static ENUM_7: &[BaEnumItem] = &[
    item(0, c"NONE", c"None", c"Highest quality without upscaling"),
    item(
        1,
        c"QUALITY",
        c"Quality",
        c"Offers higher image quality than balanced mode",
    ),
    item(
        2,
        c"BALANCED",
        c"Balanced",
        c"Offers both optimized performance and image quality",
    ),
    item(
        3,
        c"PERFORMANCE",
        c"Performance",
        c"Offers a higher performance boost than balanced mode",
    ),
    item(
        4,
        c"ULTRA_PERFORMANCE",
        c"Ultra Performance",
        c"Offers the highest performance boost",
    ),
    BaEnumItem::SENTINEL,
];
static ENUM_8: &[BaEnumItem] = &[
    item(
        0,
        c"USE",
        c"Use",
        c"Per render layer number of samples override scene samples",
    ),
    item(
        1,
        c"BOUNDED",
        c"Bounded",
        c"Bound per render layer number of samples by global samples",
    ),
    item(
        2,
        c"IGNORE",
        c"Ignore",
        c"Ignore per render layer number of samples",
    ),
    BaEnumItem::SENTINEL,
];
static ENUM_9: &[BaEnumItem] = &[
    item(0, c"MULTIPLE_IMPORTANCE_SAMPLING", c"Multiple Importance Sampling", c"Multiple importance sampling is used to combine direct light contributions from next-event estimation and forward path tracing"),
    item(1, c"FORWARD_PATH_TRACING", c"Forward Path Tracing", c"Direct light contributions are only sampled using forward path tracing"),
    item(2, c"NEXT_EVENT_ESTIMATION", c"Next-Event Estimation", c"Direct light contributions are only sampled using next-event estimation"),
    BaEnumItem::SENTINEL,
];
static ENUM_10: &[BaEnumItem] = &[
    item(
        0,
        c"PARALLAX_AWARE_VMM",
        c"Parallax-Aware VMM",
        c"Use Parallax-aware von Mises-Fisher models as directional distribution",
    ),
    item(
        1,
        c"DIRECTIONAL_QUAD_TREE",
        c"Directional Quad Tree",
        c"Use Directional Quad Trees as directional distribution",
    ),
    item(
        2,
        c"VMM",
        c"VMM",
        c"Use von Mises-Fisher models as directional distribution",
    ),
    BaEnumItem::SENTINEL,
];
static ENUM_11: &[BaEnumItem] = &[
    item(0, c"MIS", c"Diffuse Product MIS", c"Guided diffuse BSDF component based on the incoming light distribution and the cosine product (closed form product)"),
    item(1, c"RIS", c"Re-sampled Importance Sampling", c"Perform RIS sampling to guided based on the product of the incoming light distribution and the BSDF"),
    item(2, c"ROUGHNESS", c"Roughness-based", c"Adjust the guiding probability based on the roughness of the material components"),
    BaEnumItem::SENTINEL,
];
static ENUM_12: &[BaEnumItem] = &[
    item(0, c"BOX", c"Box", c"Box filter"),
    item(1, c"GAUSSIAN", c"Gaussian", c"Gaussian filter"),
    item(
        2,
        c"BLACKMAN_HARRIS",
        c"Blackman-Harris",
        c"Blackman-Harris filter",
    ),
    BaEnumItem::SENTINEL,
];
static ENUM_13: &[BaEnumItem] = &[
    item(
        0,
        c"DYNAMIC_BVH",
        c"Dynamic BVH",
        c"Objects can be individually updated, at the cost of slower render time",
    ),
    item(
        1,
        c"STATIC_BVH",
        c"Static BVH",
        c"Any object modification requires a complete BVH rebuild, but renders faster",
    ),
    BaEnumItem::SENTINEL,
];
static ENUM_14: &[BaEnumItem] = &[
    item(0, c"COMBINED", c"Combined", c""),
    item(1, c"AO", c"Ambient Occlusion", c""),
    item(2, c"SHADOW", c"Shadow", c""),
    item(11, c"POSITION", c"Position", c""),
    item(3, c"NORMAL", c"Normal", c""),
    item(4, c"UV", c"UV", c""),
    item(5, c"ROUGHNESS", c"Roughness", c""),
    item(6, c"EMIT", c"Emission", c""),
    item(7, c"ENVIRONMENT", c"Environment", c""),
    item(8, c"DIFFUSE", c"Diffuse", c""),
    item(9, c"GLOSSY", c"Glossy", c""),
    item(10, c"TRANSMISSION", c"Transmission", c""),
    BaEnumItem::SENTINEL,
];
static ENUM_15: &[BaEnumItem] = &[
    item(0, c"NONE", c"None", c"No rolling shutter effect used"),
    item(
        1,
        c"TOP",
        c"Top-Bottom",
        c"Sensor is being scanned from top to bottom",
    ),
    BaEnumItem::SENTINEL,
];
static ENUM_16: &[BaEnumItem] = &[
    item(0, c"OFF", c"No Limit", c"No texture size limit"),
    item(1, c"128", c"128", c"Limit texture size to 128 pixels"),
    item(2, c"256", c"256", c"Limit texture size to 256 pixels"),
    item(3, c"512", c"512", c"Limit texture size to 512 pixels"),
    item(4, c"1024", c"1024", c"Limit texture size to 1024 pixels"),
    item(5, c"2048", c"2048", c"Limit texture size to 2048 pixels"),
    item(6, c"4096", c"4096", c"Limit texture size to 4096 pixels"),
    item(7, c"8192", c"8192", c"Limit texture size to 8192 pixels"),
    BaEnumItem::SENTINEL,
];
static ENUM_17: &[BaEnumItem] = &[
    item(0, c"OFF", c"No Limit", c"No texture size limit"),
    item(1, c"128", c"128", c"Limit texture size to 128 pixels"),
    item(2, c"256", c"256", c"Limit texture size to 256 pixels"),
    item(3, c"512", c"512", c"Limit texture size to 512 pixels"),
    item(4, c"1024", c"1024", c"Limit texture size to 1024 pixels"),
    item(5, c"2048", c"2048", c"Limit texture size to 2048 pixels"),
    item(6, c"4096", c"4096", c"Limit texture size to 4096 pixels"),
    item(7, c"8192", c"8192", c"Limit texture size to 8192 pixels"),
    BaEnumItem::SENTINEL,
];
static ENUM_18: &[BaEnumItem] = &[
    item(
        0,
        c"REPLACE",
        c"Replace",
        c"Replace global illumination with ambient occlusion after a specified number of bounces",
    ),
    item(
        1,
        c"ADD",
        c"Add",
        c"Add ambient occlusion to diffuse surfaces",
    ),
    BaEnumItem::SENTINEL,
];
static ENUM_19: &[BaEnumItem] = &[
    item(1, c"BVH2", c"BVH2", c""),
    item(4, c"EMBREE", c"Embree", c""),
    BaEnumItem::SENTINEL,
];
static ENUM_20: &[BaEnumItem] = &[
    item(0, c"NONE", c"None", c"Do not use this surface as a light for sampling"),
    item(1, c"AUTO", c"Auto", c"Automatically determine if the surface should be treated as a light for sampling, based on estimated emission intensity"),
    item(2, c"FRONT", c"Front", c"Treat only front side of the surface as a light, usually for closed meshes whose interior is not visible"),
    item(3, c"BACK", c"Back", c"Treat only back side of the surface as a light for sampling"),
    item(4, c"FRONT_BACK", c"Front and Back", c"Treat surface as a light for sampling, emitting from both the front and back side"),
    BaEnumItem::SENTINEL,
];
static ENUM_21: &[BaEnumItem] = &[
    item(0, c"DISTANCE", c"Distance", c"Use distance sampling, best for dense volumes with lights far away"),
    item(1, c"EQUIANGULAR", c"Equiangular", c"Use equiangular sampling, best for volumes with low density with light inside or near the volume"),
    item(2, c"MULTIPLE_IMPORTANCE", c"Multiple Importance", c"Combine distance and equiangular sampling for volumes where neither method is ideal"),
    BaEnumItem::SENTINEL,
];
static ENUM_22: &[BaEnumItem] = &[
    item(0, c"LINEAR", c"Linear", c"Good smoothness and speed"),
    item(
        1,
        c"CUBIC",
        c"Cubic",
        c"Smoothed high quality interpolation, but slower",
    ),
    BaEnumItem::SENTINEL,
];
static ENUM_23: &[BaEnumItem] = &[
    item(0, c"NONE", c"None", c"Do not sample the background, faster but might cause noise for non-solid backgrounds"),
    item(1, c"AUTOMATIC", c"Auto", c"Automatically try to determine the best setting"),
    item(2, c"MANUAL", c"Manual", c"Manually set the resolution of the sampling map, higher values are slower and require more memory but reduce noise"),
    BaEnumItem::SENTINEL,
];
static ENUM_24: &[BaEnumItem] = &[
    item(0, c"DISTANCE", c"Distance", c"Use distance sampling, best for dense volumes with lights far away"),
    item(1, c"EQUIANGULAR", c"Equiangular", c"Use equiangular sampling, best for volumes with low density with light inside or near the volume"),
    item(2, c"MULTIPLE_IMPORTANCE", c"Multiple Importance", c"Combine distance and equiangular sampling for volumes where neither method is ideal"),
    BaEnumItem::SENTINEL,
];
static ENUM_25: &[BaEnumItem] = &[
    item(0, c"LINEAR", c"Linear", c"Good smoothness and speed"),
    item(
        1,
        c"CUBIC",
        c"Cubic",
        c"Smoothed high quality interpolation, but slower",
    ),
    BaEnumItem::SENTINEL,
];
static ENUM_26: &[BaEnumItem] = &[
    item(0, c"RIBBONS", c"Rounded Ribbons", c"Render curves as flat ribbons with rounded normals, for fast rendering"),
    item(1, c"THICK", c"3D Curves", c"Render curves as circular 3D geometry, for accurate results when viewing closely"),
    item(2, c"THICK_LINEAR", c"Linear 3D Curves", c"Render curves as circular 3D geometry, with linear interpolation between control points, for fast rendering"),
    BaEnumItem::SENTINEL,
];
static ENUM_27: &[BaEnumItem] = &[
    item(0, c"CPU", c"CPU", c"CPU"),
    item(1, c"CUDA", c"CUDA", c"CUDA"),
    item(3, c"OPTIX", c"OptiX", c"OptiX"),
    item(4, c"HIP", c"HIP", c"HIP"),
    item(5, c"METAL", c"Metal", c"Metal"),
    item(6, c"ONEAPI", c"oneAPI", c"oneAPI"),
    BaEnumItem::SENTINEL,
];
static ENUM_28: &[BaEnumItem] = &[
    item(
        0,
        c"OFF",
        c"Off",
        c"Disable MetalRT (uses BVH2 layout for intersection queries)",
    ),
    item(1, c"ON", c"On", c"Enable MetalRT for intersection queries"),
    item(
        2,
        c"AUTO",
        c"Auto",
        c"Automatically pick the fastest intersection method",
    ),
    BaEnumItem::SENTINEL,
];
static ENUM_29: &[BaEnumItem] = &[
    item(0, c"OFF", c"Off", c"Disable kernel optimization. Slowest rendering, no extra background CPU usage"),
    item(1, c"INTERSECT", c"Intersection only", c"Optimize only intersection kernels. Faster rendering, negligible extra background CPU usage"),
    item(2, c"FULL", c"Full", c"Optimize all kernels. Fastest rendering, may result in extra background CPU usage"),
    BaEnumItem::SENTINEL,
];
static ENUM_30: &[BaEnumItem] = &[
    item(
        1,
        c"COMBINED",
        c"Combined",
        c"Show the Combined Render pass",
    ),
    item(
        2,
        c"EMISSION",
        c"Emission",
        c"Show the Emission render pass",
    ),
    item(
        3,
        c"BACKGROUND",
        c"Background",
        c"Show the Background render pass",
    ),
    item(
        4,
        c"AO",
        c"Ambient Occlusion",
        c"Show the Ambient Occlusion render pass",
    ),
    item(
        5,
        c"SHADOW_CATCHER",
        c"Shadow Catcher",
        c"Show the Shadow Catcher render pass",
    ),
    item(
        7,
        c"DIFFUSE_DIRECT",
        c"Diffuse Direct",
        c"Show the Diffuse Direct render pass",
    ),
    item(
        8,
        c"DIFFUSE_INDIRECT",
        c"Diffuse Indirect",
        c"Show the Diffuse Indirect render pass",
    ),
    item(
        9,
        c"DIFFUSE_COLOR",
        c"Diffuse Color",
        c"Show the Diffuse Color render pass",
    ),
    item(
        10,
        c"GLOSSY_DIRECT",
        c"Glossy Direct",
        c"Show the Glossy Direct render pass",
    ),
    item(
        11,
        c"GLOSSY_INDIRECT",
        c"Glossy Indirect",
        c"Show the Glossy Indirect render pass",
    ),
    item(
        12,
        c"GLOSSY_COLOR",
        c"Glossy Color",
        c"Show the Glossy Color render pass",
    ),
    item(
        14,
        c"TRANSMISSION_DIRECT",
        c"Transmission Direct",
        c"Show the Transmission Direct render pass",
    ),
    item(
        15,
        c"TRANSMISSION_INDIRECT",
        c"Transmission Indirect",
        c"Show the Transmission Indirect render pass",
    ),
    item(
        16,
        c"TRANSMISSION_COLOR",
        c"Transmission Color",
        c"Show the Transmission Color render pass",
    ),
    item(
        17,
        c"VOLUME_DIRECT",
        c"Volume Direct",
        c"Show the Volume Direct render pass",
    ),
    item(
        18,
        c"VOLUME_INDIRECT",
        c"Volume Indirect",
        c"Show the Volume Indirect render pass",
    ),
    item(
        20,
        c"POSITION",
        c"Position",
        c"Show the Position render pass",
    ),
    item(21, c"NORMAL", c"Normal", c"Show the Normal render pass"),
    item(22, c"UV", c"UV", c"Show the UV render pass"),
    item(23, c"MIST", c"Mist", c"Show the Mist render pass"),
    item(
        24,
        c"DENOISING_ALBEDO",
        c"Denoising Albedo",
        c"Albedo pass used by denoiser",
    ),
    item(
        25,
        c"DENOISING_SPECULAR_ALBEDO",
        c"Denoising Specular Albedo",
        c"Specular albedo pass used by denoiser",
    ),
    item(
        26,
        c"DENOISING_NORMAL",
        c"Denoising Normal",
        c"Normal pass used by denoiser",
    ),
    item(
        27,
        c"DENOISING_ROUGHNESS",
        c"Denoising Roughness",
        c"Roughness pass used by denoiser",
    ),
    item(
        28,
        c"DENOISING_DEPTH",
        c"Denoising Depth",
        c"Depth pass used by denoiser",
    ),
    item(
        29,
        c"DENOISING_BACKWARD_MOTION",
        c"Denoising Backward Motion",
        c"Backward motion pass used by denoiser",
    ),
    item(
        30,
        c"DENOISING_SPECULAR_MOTION",
        c"Denoising Specular Motion",
        c"Specular motion pass used by denoiser",
    ),
    item(
        31,
        c"SAMPLE_COUNT",
        c"Sample Count",
        c"Per-pixel number of samples",
    ),
    BaEnumItem::SENTINEL,
];

unsafe fn reg_CyclesRenderSettings(srna: *mut c_void) {
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"device".as_ptr(),
            ENUM_0.as_ptr(),
            0,
            c"Device".as_ptr(),
            c"Device to use for rendering".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_render_passes));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"shading_system".as_ptr(),
            0,
            c"Open Shading Language".as_ptr(),
            c"Use Open Shading Language".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"preview_pause".as_ptr(),
            0,
            c"Pause Preview".as_ptr(),
            c"Deprecated, this has no effect anymore. Use RegionView3D.pause_render instead"
                .as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_denoising".as_ptr(),
            1,
            c"Use Denoising".as_ptr(),
            c"Denoise the rendered image".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_render_passes));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum_dynamic(srna, c"denoiser".as_ptr(), 4, Some(enum_denoiser), c"Denoiser".as_ptr(), c"Denoise the image with the selected denoiser. For denoising the image after rendering".as_ptr(), 0);
        ffi::ba_rna_prop_set_update(prop, Some(update_render_passes));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(srna, c"denoising_prefilter".as_ptr(), ENUM_1.as_ptr(), 3, c"Denoising Prefilter".as_ptr(), c"Prefilter noisy guiding (albedo and normal) passes to improve denoising quality when using OpenImageDenoise".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"denoising_quality".as_ptr(),
            ENUM_2.as_ptr(),
            1,
            c"Denoising Quality".as_ptr(),
            c"Overall denoising quality when using OpenImageDenoise".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"denoising_input_passes".as_ptr(),
            ENUM_3.as_ptr(),
            3,
            c"Denoising Input Passes".as_ptr(),
            c"Passes used by the denoiser to distinguish noise from shader and geometry detail"
                .as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"denoising_use_gpu".as_ptr(), 0, c"Denoise on GPU".as_ptr(), c"Perform denoising on GPU devices configured in the system tab in the user preferences. This is significantly faster than on CPU, but requires additional GPU memory. When large scenes need more GPU memory, this option can be disabled".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_preview_denoising".as_ptr(),
            0,
            c"Use Viewport Denoising".as_ptr(),
            c"Denoise the image in the 3D viewport".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum_dynamic(
            srna,
            c"preview_denoiser".as_ptr(),
            0,
            Some(enum_preview_denoiser),
            c"Viewport Denoiser".as_ptr(),
            c"Denoise the image after each preview update with the selected denoiser".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(srna, c"preview_denoising_prefilter".as_ptr(), ENUM_4.as_ptr(), 2, c"Viewport Denoising Prefilter".as_ptr(), c"Prefilter noisy guiding (albedo and normal) passes to improve denoising quality when using OpenImageDenoise".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"preview_denoising_quality".as_ptr(),
            ENUM_5.as_ptr(),
            2,
            c"Viewport Denoising Quality".as_ptr(),
            c"Overall denoising quality when using OpenImageDenoise".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"preview_denoising_input_passes".as_ptr(),
            ENUM_6.as_ptr(),
            2,
            c"Viewport Denoising Input Passes".as_ptr(),
            c"Passes used by the denoiser to distinguish noise from shader and geometry detail"
                .as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(
            srna,
            c"preview_denoising_start_sample".as_ptr(),
            1,
            0,
            16777216,
            0,
            16777216,
            1,
            c"Start Denoising".as_ptr(),
            c"Sample to start denoising the preview at".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"preview_denoising_use_gpu".as_ptr(), 1, c"Denoise Preview on GPU".as_ptr(), c"Perform denoising on GPU devices configured in the system tab in the user preferences. This is significantly faster than on CPU, but requires additional GPU memory. When large scenes need more GPU memory, this option can be disabled".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"preview_denoising_upscale_quality".as_ptr(),
            ENUM_7.as_ptr(),
            2,
            c"Viewport Denoising Upscale Quality".as_ptr(),
            c"Overall upscale factor and denoising quality when using DLSS".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(
            srna,
            c"samples".as_ptr(),
            4096,
            1,
            16777216,
            1,
            16777216,
            1,
            c"Samples".as_ptr(),
            c"Number of samples to render for each pixel".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(
            srna,
            c"preview_samples".as_ptr(),
            1024,
            0,
            16777216,
            1,
            16777216,
            1,
            c"Viewport Samples".as_ptr(),
            c"Number of samples to render in the viewport, unlimited if 0".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"use_sample_subset".as_ptr(), 0, c"Use Sample Subset".as_ptr(), c"Render a subset of the specified max samples. Typically used for distributed rendering across multiple devices".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(
            srna,
            c"sample_offset".as_ptr(),
            0,
            0,
            16777216,
            0,
            16777216,
            1,
            c"Sample Subset Offset".as_ptr(),
            c"0-based index of sample to start rendering from".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(
            srna,
            c"sample_subset_length".as_ptr(),
            2048,
            1,
            16777216,
            1,
            16777216,
            1,
            c"Sample Subset Length".as_ptr(),
            c"The number of samples to render in this subset".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(
            srna,
            c"time_limit".as_ptr(),
            0.0_f32,
            0.0_f64,
            f32::MAX as f64,
            0.0_f64,
            f32::MAX as f64,
            100.0_f64,
            2,
            c"Time Limit".as_ptr(),
            c"Limit the render time (excluding synchronization time). Zero disables the limit"
                .as_ptr(),
            7 << 16,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum_dynamic(
            srna,
            c"sampling_pattern".as_ptr(),
            5,
            Some(enum_sampling_pattern),
            c"Sampling Pattern".as_ptr(),
            c"Random sampling pattern used by the integrator".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(srna, c"scrambling_distance".as_ptr(), 1.0_f32, 0.0_f64, f32::MAX as f64, 0.0_f64, 1.0_f64, 3.0_f64, 2, c"Scrambling Distance".as_ptr(), c"Reduce randomization between pixels to improve GPU rendering performance, at the cost of possible rendering artifacts if set too low".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"preview_scrambling_distance".as_ptr(),
            0,
            c"Scrambling Distance viewport".as_ptr(),
            c"Uses the Scrambling Distance value for the viewport. Faster but may flicker".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"auto_scrambling_distance".as_ptr(), 0, c"Automatic Scrambling Distance".as_ptr(), c"Automatically reduce the randomization between pixels to improve GPU rendering performance, at the cost of possible rendering artifacts".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"use_layer_samples".as_ptr(),
            ENUM_8.as_ptr(),
            0,
            c"Layer Samples".as_ptr(),
            c"How to use per view layer sample settings".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(srna, c"light_sampling_threshold".as_ptr(), 0.009999999776482582_f32, 0.0_f64, 1.0_f64, 0.0_f64, 1.0_f64, 3.0_f64, 2, c"Light Sampling Threshold".as_ptr(), c"Probabilistically terminate light samples when the light contribution is below this threshold (more noise but faster rendering). Zero disables the test and never ignores lights".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_adaptive_sampling".as_ptr(),
            1,
            c"Use Adaptive Sampling".as_ptr(),
            c"Automatically reduce the number of samples per pixel based on estimated noise level"
                .as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(srna, c"adaptive_threshold".as_ptr(), 0.009999999776482582_f32, 0.0_f64, 1.0_f64, 0.0010000000474974513_f64, 1.0_f64, 3.0_f64, 4, c"Adaptive Sampling Threshold".as_ptr(), c"Noise level step to stop sampling at, lower values reduce noise at the cost of render time. Zero for automatic setting based on number of AA samples".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(srna, c"adaptive_min_samples".as_ptr(), 0, 0, 4096, 0, 4096, 1, c"Adaptive Min Samples".as_ptr(), c"Minimum AA samples for adaptive sampling, to discover noisy features before stopping sampling. Zero for automatic setting based on noise threshold".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"use_preview_adaptive_sampling".as_ptr(), 1, c"Use Adaptive Sampling".as_ptr(), c"Automatically reduce the number of samples per pixel based on estimated noise level, for viewport renders".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(srna, c"preview_adaptive_threshold".as_ptr(), 0.10000000149011612_f32, 0.0_f64, 1.0_f64, 0.0010000000474974513_f64, 1.0_f64, 3.0_f64, 4, c"Adaptive Sampling Threshold".as_ptr(), c"Noise level step to stop sampling at, lower values reduce noise at the cost of render time. Zero for automatic setting based on number of AA samples, for viewport renders".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(srna, c"preview_adaptive_min_samples".as_ptr(), 0, 0, 4096, 0, 4096, 1, c"Adaptive Min Samples".as_ptr(), c"Minimum AA samples for adaptive sampling, to discover noisy features before stopping sampling. Zero for automatic setting based on noise threshold, for viewport renders".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"direct_light_sampling_type".as_ptr(),
            ENUM_9.as_ptr(),
            0,
            c"Direct Light Sampling".as_ptr(),
            c"The type of strategy used for sampling direct light contributions".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"use_light_tree".as_ptr(), 1, c"Light Tree".as_ptr(), c"Sample multiple lights more efficiently based on estimated contribution at every shading point".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(srna, c"min_light_bounces".as_ptr(), 0, 0, 1024, 0, 1024, 1, c"Min Light Bounces".as_ptr(), c"Minimum number of light bounces. Setting this higher reduces noise in the first bounces, but can also be less efficient for more complex geometry like curves and volumes".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(srna, c"min_transparent_bounces".as_ptr(), 0, 0, 1024, 0, 1024, 1, c"Min Transparent Bounces".as_ptr(), c"Minimum number of transparent bounces. Setting this higher reduces noise in the first bounces, but can also be less efficient for more complex geometry like curves and volumes".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"caustics_reflective".as_ptr(), 1, c"Reflective Caustics".as_ptr(), c"Use reflective caustics, resulting in a brighter image (more noise but added realism)".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"caustics_refractive".as_ptr(), 1, c"Refractive Caustics".as_ptr(), c"Use refractive caustics, resulting in a brighter image (more noise but added realism)".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(srna, c"blur_glossy".as_ptr(), 1.0_f32, 0.0_f64, 10.0_f64, 0.0_f64, 10.0_f64, 3.0_f64, 2, c"Filter Glossy".as_ptr(), c"Adaptively blur glossy shaders and image textures after blurry bounces, to reduce noise and improve texture cache efficiency at the cost of accuracy. Lower this value to render caustics".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"use_guiding".as_ptr(), 0, c"Guiding".as_ptr(), c"Use path guiding for sampling paths. Path guiding incrementally learns the light distribution of the scene and guides path into directions with high direct and indirect light contributions".as_ptr(), 0);
        ffi::ba_rna_prop_set_update(prop, Some(update_render_passes));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"use_deterministic_guiding".as_ptr(), 1, c"Deterministic".as_ptr(), c"Makes path guiding deterministic which means renderings will be reproducible with the same pixel values every time. This feature slows down training".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"guiding_distribution_type".as_ptr(),
            ENUM_10.as_ptr(),
            0,
            c"Guiding Distribution Type".as_ptr(),
            c"Type of representation for the guiding distribution".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"guiding_directional_sampling_type".as_ptr(),
            ENUM_11.as_ptr(),
            1,
            c"Directional Sampling Type".as_ptr(),
            c"Type of the directional sampling used for guiding".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_surface_guiding".as_ptr(),
            1,
            c"Surface Guiding".as_ptr(),
            c"Use guiding when sampling directions on a surface".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(
            srna,
            c"surface_guiding_probability".as_ptr(),
            0.5_f32,
            0.0_f64,
            1.0_f64,
            0.0_f64,
            1.0_f64,
            3.0_f64,
            2,
            c"Surface Guiding Probability".as_ptr(),
            c"The probability of guiding a direction on a surface".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_volume_guiding".as_ptr(),
            1,
            c"Volume Guiding".as_ptr(),
            c"Use guiding when sampling directions inside a volume".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(srna, c"guiding_training_samples".as_ptr(), 128, 0, 2147483647, 1, 2147483647, 1, c"Training Samples".as_ptr(), c"The maximum number of samples used for training path guiding. Higher samples lead to more accurate guiding, however may also unnecessarily slow down rendering once guiding is accurate enough. A value of 0 will continue training until the last sample".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(
            srna,
            c"volume_guiding_probability".as_ptr(),
            0.5_f32,
            0.0_f64,
            1.0_f64,
            0.0_f64,
            1.0_f64,
            3.0_f64,
            2,
            c"Volume Guiding Probability".as_ptr(),
            c"The probability of guiding a direction inside a volume".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_guiding_direct_light".as_ptr(),
            1,
            c"Guide Direct Light".as_ptr(),
            c"Consider the contribution of directly visible light sources during guiding".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"use_guiding_mis_weights".as_ptr(), 1, c"Use MIS Weights".as_ptr(), c"Use the MIS weight to weight the contribution of directly visible light sources during guiding".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(
            srna,
            c"guiding_roughness_threshold".as_ptr(),
            0.05000000074505806_f32,
            0.0_f64,
            1.0_f64,
            0.0_f64,
            1.0_f64,
            3.0_f64,
            2,
            c"Guiding Roughness Threshold".as_ptr(),
            c"The minimal roughness value of a material to apply guiding".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(
            srna,
            c"max_bounces".as_ptr(),
            12,
            0,
            1024,
            0,
            1024,
            1,
            c"Max Bounces".as_ptr(),
            c"Total maximum number of bounces".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(
            srna,
            c"diffuse_bounces".as_ptr(),
            4,
            0,
            1024,
            0,
            1024,
            1,
            c"Diffuse Bounces".as_ptr(),
            c"Maximum number of diffuse reflection bounces, bounded by total maximum".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(
            srna,
            c"glossy_bounces".as_ptr(),
            4,
            0,
            1024,
            0,
            1024,
            1,
            c"Glossy Bounces".as_ptr(),
            c"Maximum number of glossy reflection bounces, bounded by total maximum".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(
            srna,
            c"transmission_bounces".as_ptr(),
            12,
            0,
            1024,
            0,
            1024,
            1,
            c"Transmission Bounces".as_ptr(),
            c"Maximum number of transmission bounces, bounded by total maximum".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(
            srna,
            c"volume_bounces".as_ptr(),
            4,
            0,
            1024,
            0,
            1024,
            1,
            c"Volume Bounces".as_ptr(),
            c"Maximum number of volumetric scattering events".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(srna, c"transparent_max_bounces".as_ptr(), 8, 0, 1024, 0, 1024, 1, c"Transparent Max Bounces".as_ptr(), c"Maximum number of transparent bounces. This is independent of maximum number of other bounces".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(srna, c"volume_step_rate".as_ptr(), 1.0_f32, 0.009999999776482582_f64, 100.0_f64, 0.10000000149011612_f64, 10.0_f64, 3.0_f64, 2, c"Step Rate".as_ptr(), c"Globally adjust detail for volume rendering, on top of automatically estimated step size. Higher values reduce render time, lower values render with more detail".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(srna, c"volume_preview_step_rate".as_ptr(), 1.0_f32, 0.009999999776482582_f64, 100.0_f64, 0.10000000149011612_f64, 10.0_f64, 3.0_f64, 2, c"Step Rate".as_ptr(), c"Globally adjust detail for volume rendering, on top of automatically estimated step size. Higher values reduce render time, lower values render with more detail".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(srna, c"volume_max_steps".as_ptr(), 1024, 2, 65536, 2, 65536, 1, c"Max Steps".as_ptr(), c"Maximum number of steps through the volume before giving up, to avoid extremely long render times with big objects or small step sizes".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"volume_biased".as_ptr(), 0, c"Biased".as_ptr(), c"Default volume rendering uses null scattering, which is unbiased and has less artifacts, but could be noisier. Biased option uses ray marching, with controls for steps size and max steps".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(
            srna,
            c"dicing_rate".as_ptr(),
            1.0_f32,
            0.10000000149011612_f64,
            1000.0_f64,
            0.5_f64,
            1000.0_f64,
            3.0_f64,
            2,
            c"Dicing Rate".as_ptr(),
            c"Multiplier for per object adaptive subdivision size".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(
            srna,
            c"preview_dicing_rate".as_ptr(),
            8.0_f32,
            0.10000000149011612_f64,
            1000.0_f64,
            0.5_f64,
            1000.0_f64,
            3.0_f64,
            2,
            c"Viewport Dicing Rate".as_ptr(),
            c"Multiplier for per object adaptive subdivision size in the viewport".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(srna, c"max_subdivisions".as_ptr(), 12, 0, 16, 0, 16, 1, c"Max Subdivisions".as_ptr(), c"Stop subdividing when this level is reached even if the dicing rate would produce finer tessellation".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let target = ffi::ba_rna_find_struct(c"Object".as_ptr());
        let prop = ffi::ba_rna_def_pointer(srna, c"dicing_camera".as_ptr(), target, c"Dicing Camera".as_ptr(), c"Camera to use as reference point when subdividing geometry, useful to avoid crawling artifacts in animations when the scene camera is moving".as_ptr());
        ffi::ba_rna_def_pointer_poll_camera(prop);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(srna, c"offscreen_dicing_scale".as_ptr(), 4.0_f32, 1.0_f64, f32::MAX as f64, 1.0_f64, 25.0_f64, 3.0_f64, 2, c"Offscreen Dicing Scale".as_ptr(), c"Multiplier for dicing rate of geometry outside of the camera view. The dicing rate of objects is gradually increased the further they are outside the camera view. Lower values provide higher quality reflections and shadows for off screen objects, while higher values use less memory".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(
            srna,
            c"film_exposure".as_ptr(),
            1.0_f32,
            0.0_f64,
            4294967296.0_f64,
            0.0_f64,
            1024.0_f64,
            3.0_f64,
            2,
            c"Exposure".as_ptr(),
            c"Image brightness scale".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"film_transparent_glass".as_ptr(), 0, c"Transparent Glass".as_ptr(), c"Render transmissive surfaces as transparent, for compositing glass over another background".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(srna, c"film_transparent_roughness".as_ptr(), 0.10000000149011612_f32, 0.0_f64, 1.0_f64, 0.0_f64, 1.0_f64, 3.0_f64, 2, c"Transparent Roughness Threshold".as_ptr(), c"For transparent transmission, keep surfaces with roughness above the threshold opaque".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"pixel_filter_type".as_ptr(),
            ENUM_12.as_ptr(),
            2,
            c"Filter Type".as_ptr(),
            c"Pixel filter type".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(
            srna,
            c"filter_width".as_ptr(),
            1.5_f32,
            0.009999999776482582_f64,
            10.0_f64,
            0.009999999776482582_f64,
            10.0_f64,
            3.0_f64,
            2,
            c"Filter Width".as_ptr(),
            c"Pixel filter width".as_ptr(),
            12,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_pixel_jitter".as_ptr(),
            0,
            c"Use Pixel Jitter".as_ptr(),
            c"".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(
            srna,
            c"seed".as_ptr(),
            0,
            0,
            2147483647,
            0,
            2147483647,
            1,
            c"Seed".as_ptr(),
            c"Seed value for integrator to get different noise patterns".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_animated_seed".as_ptr(),
            0,
            c"Use Animated Seed".as_ptr(),
            c"Use different seed values (and hence noise patterns) at different frames".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(srna, c"sample_clamp_direct".as_ptr(), 0.0_f32, 0.0_f64, 100000000.0_f64, 0.0_f64, 100000000.0_f64, 3.0_f64, 2, c"Clamp Direct".as_ptr(), c"If non-zero, the maximum value for a direct sample, higher values will be scaled down to avoid too much noise and slow convergence at the cost of accuracy".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(srna, c"sample_clamp_indirect".as_ptr(), 10.0_f32, 0.0_f64, 100000000.0_f64, 0.0_f64, 100000000.0_f64, 3.0_f64, 2, c"Clamp Indirect".as_ptr(), c"If non-zero, the maximum value for an indirect sample, higher values will be scaled down to avoid too much noise and slow convergence at the cost of accuracy".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"debug_bvh_type".as_ptr(),
            ENUM_13.as_ptr(),
            0,
            c"Viewport BVH Type".as_ptr(),
            c"Choose between faster updates, or faster render".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"debug_use_spatial_splits".as_ptr(),
            0,
            c"Use Spatial Splits".as_ptr(),
            c"Use BVH spatial splits: longer builder time, faster render".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"debug_use_hair_bvh".as_ptr(),
            1,
            c"Use Curves BVH".as_ptr(),
            c"Use special type BVH optimized for curves (uses more ram but renders faster)"
                .as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"debug_use_compact_bvh".as_ptr(),
            0,
            c"Use Compact BVH".as_ptr(),
            c"Use compact BVH structure (uses less ram but renders slower)".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(srna, c"debug_bvh_time_steps".as_ptr(), 0, 0, 16, 0, 16, 1, c"BVH Time Steps".as_ptr(), c"Split BVH primitives by this number of time steps to speed up render time in cost of memory".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"bake_type".as_ptr(),
            ENUM_14.as_ptr(),
            0,
            c"Bake Type".as_ptr(),
            c"Type of pass to bake".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_camera_cull".as_ptr(),
            0,
            c"Use Camera Cull".as_ptr(),
            c"Allow objects to be culled based on the camera frustum".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(
            srna,
            c"camera_cull_margin".as_ptr(),
            0.10000000149011612_f32,
            0.0_f64,
            5.0_f64,
            0.0_f64,
            5.0_f64,
            3.0_f64,
            2,
            c"Camera Cull Margin".as_ptr(),
            c"Margin for the camera space culling".as_ptr(),
            15,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_distance_cull".as_ptr(),
            0,
            c"Use Distance Cull".as_ptr(),
            c"Allow objects to be culled based on the distance from camera".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(
            srna,
            c"distance_cull_margin".as_ptr(),
            50.0_f32,
            0.0_f64,
            f32::MAX as f64,
            0.0_f64,
            f32::MAX as f64,
            3.0_f64,
            2,
            c"Cull Distance".as_ptr(),
            c"Cull objects which are further away from camera than this distance".as_ptr(),
            1 << 16,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"rolling_shutter_type".as_ptr(),
            ENUM_15.as_ptr(),
            0,
            c"Shutter Type".as_ptr(),
            c"Type of rolling shutter effect matching CMOS-based cameras".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(
            srna,
            c"rolling_shutter_duration".as_ptr(),
            0.10000000149011612_f32,
            0.0_f64,
            1.0_f64,
            0.0_f64,
            1.0_f64,
            3.0_f64,
            2,
            c"Rolling Shutter Duration".as_ptr(),
            c"Scanline \"exposure\" time for the rolling shutter effect".as_ptr(),
            15,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(
            srna,
            c"texture_resolution".as_ptr(),
            1.0_f32,
            9.999999747378752e-06_f64,
            1.0_f64,
            9.999999747378752e-06_f64,
            1.0_f64,
            3.0_f64,
            2,
            c"Viewport Texture Resolution".as_ptr(),
            c"Scale factor for texture resolution used by viewport rendering".as_ptr(),
            15,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(
            srna,
            c"texture_resolution_render".as_ptr(),
            1.0_f32,
            9.999999747378752e-06_f64,
            1.0_f64,
            9.999999747378752e-06_f64,
            1.0_f64,
            3.0_f64,
            2,
            c"Render Texture Resolution".as_ptr(),
            c"Scale factor for texture resolution used by final rendering".as_ptr(),
            15,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"texture_limit".as_ptr(),
            ENUM_16.as_ptr(),
            0,
            c"Viewport Texture Limit".as_ptr(),
            c"Limit texture size used by viewport rendering".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"texture_limit_render".as_ptr(),
            ENUM_17.as_ptr(),
            0,
            c"Render Texture Limit".as_ptr(),
            c"Limit texture size used by final rendering".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"use_fast_gi".as_ptr(), 0, c"Fast GI Approximation".as_ptr(), c"Approximate diffuse indirect light with background tinted ambient occlusion. This provides fast alternative to full global illumination, for interactive viewport rendering or final renders with reduced quality".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"fast_gi_method".as_ptr(),
            ENUM_18.as_ptr(),
            0,
            c"Fast GI Method".as_ptr(),
            c"Fast GI approximation method".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(srna, c"ao_bounces".as_ptr(), 1, 0, 1024, 0, 1024, 1, c"AO Bounces".as_ptr(), c"After this number of light bounces, use approximate global illumination. 0 disables this feature".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(srna, c"ao_bounces_render".as_ptr(), 1, 0, 1024, 0, 1024, 1, c"AO Bounces Render".as_ptr(), c"After this number of light bounces, use approximate global illumination. 0 disables this feature".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_auto_tile".as_ptr(),
            1,
            c"Auto Tile".as_ptr(),
            c"Deprecated, tiling is always enabled".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(srna, c"tile_size".as_ptr(), 2048, 8, 8192, 8, 8192, 1, c"Tile Size".as_ptr(), c"Render high resolution images in tiles of this size, to reduce memory usage. Tiles are cached to disk while rendering to save memory".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"debug_use_cpu_avx2".as_ptr(),
            1,
            c"AVX2".as_ptr(),
            c"".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"debug_use_cpu_sse42".as_ptr(),
            1,
            c"SSE42".as_ptr(),
            c"".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"debug_bvh_layout".as_ptr(),
            ENUM_19.as_ptr(),
            4,
            c"BVH Layout".as_ptr(),
            c"".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"debug_use_cuda_adaptive_compile".as_ptr(), 0, c"Adaptive Compile".as_ptr(), c"Compile the Cycles GPU kernel with only the feature set required for the current scene".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"debug_use_optix_debug".as_ptr(), 0, c"OptiX Module Debug".as_ptr(), c"Load OptiX module in debug mode: lower logging verbosity level, enable validations, and lower optimization level".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"debug_use_hip_adaptive_compile".as_ptr(), 0, c"Adaptive Compile".as_ptr(), c"Compile the Cycles GPU kernel with only the feature set required for the current scene".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"debug_use_metal_adaptive_compile".as_ptr(), 0, c"Adaptive Compile".as_ptr(), c"Compile the Cycles GPU kernel with only the feature set required for the current scene".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"debug_use_texture_cache_eviction".as_ptr(),
            1,
            c"Cache Eviction".as_ptr(),
            c"Evict unused tiles from the texture cache to free up memory".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(
            srna,
            c"debug_texture_cache_preserve_unused".as_ptr(),
            0,
            0,
            2147483647,
            0,
            2147483647,
            1,
            c"Preserve Unused MB".as_ptr(),
            c"Preserve unused texture cache data, up to this amount of memory".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
}
unsafe fn reg_CyclesCustomCameraSettings(_srna: *mut c_void) {}
unsafe fn reg_CyclesMaterialSettings(srna: *mut c_void) {
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"emission_sampling".as_ptr(),
            ENUM_20.as_ptr(),
            1,
            c"Emission Sampling".as_ptr(),
            c"Sampling strategy for emissive surfaces".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_translation_context(prop, c"Light".as_ptr());
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_bump_map_correction".as_ptr(),
            1,
            c"Bump Map Correction".as_ptr(),
            c"Apply corrections to solve shadow terminator artifacts caused by bump mapping"
                .as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"volume_sampling".as_ptr(),
            ENUM_21.as_ptr(),
            2,
            c"Volume Sampling".as_ptr(),
            c"Sampling method to use for volumes".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"volume_interpolation".as_ptr(),
            ENUM_22.as_ptr(),
            0,
            c"Volume Interpolation".as_ptr(),
            c"Interpolation method to use for smoke/fire volumes".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(srna, c"volume_step_rate".as_ptr(), 1.0_f32, 0.0010000000474974513_f64, 1000.0_f64, 0.10000000149011612_f64, 10.0_f64, 3.0_f64, 4, c"Step Rate".as_ptr(), c"Scale the distance between volume shader samples when rendering the volume (lower values give more accurate and detailed results, but also increased render time)".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
}
unsafe fn reg_CyclesLightSettings(srna: *mut c_void) {
    {
        let prop = ffi::ba_rna_def_int(
            srna,
            c"max_bounces".as_ptr(),
            1024,
            0,
            1024,
            0,
            1024,
            1,
            c"Max Bounces".as_ptr(),
            c"Maximum number of bounces the light will contribute to the render".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"use_multiple_importance_sampling".as_ptr(), 1, c"Multiple Importance Sample".as_ptr(), c"Use multiple importance sampling for the light, reduces noise for area lights and sharp glossy materials".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"is_portal".as_ptr(), 0, c"Is Portal".as_ptr(), c"Use this area light to guide sampling of the background, note that this will make the light invisible".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"is_caustics_light".as_ptr(), 0, c"Shadow Caustics".as_ptr(), c"Generate approximate caustics in shadows of refractive surfaces. Lights, caster and receiver objects must have shadow caustics options set to enable this".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
}
unsafe fn reg_CyclesWorldSettings(srna: *mut c_void) {
    {
        let prop = ffi::ba_rna_def_bool(srna, c"is_caustics_light".as_ptr(), 0, c"Shadow Caustics".as_ptr(), c"Generate approximate caustics in shadows of refractive surfaces. Lights, caster and receiver objects must have shadow caustics options set to enable this".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"sampling_method".as_ptr(),
            ENUM_23.as_ptr(),
            1,
            c"Sampling Method".as_ptr(),
            c"How to sample the background light".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(srna, c"sample_map_resolution".as_ptr(), 1024, 4, 8192, 4, 8192, 1, c"Map Resolution".as_ptr(), c"Importance map size is resolution x resolution/2; higher values potentially produce less noise, at the cost of memory and speed".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(
            srna,
            c"max_bounces".as_ptr(),
            1024,
            0,
            1024,
            0,
            1024,
            1,
            c"Max Bounces".as_ptr(),
            c"Maximum number of bounces the background light will contribute to the render"
                .as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"volume_sampling".as_ptr(),
            ENUM_24.as_ptr(),
            1,
            c"Volume Sampling".as_ptr(),
            c"Sampling method to use for volumes".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"volume_interpolation".as_ptr(),
            ENUM_25.as_ptr(),
            0,
            c"Volume Interpolation".as_ptr(),
            c"Interpolation method to use for volumes".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(srna, c"volume_step_size".as_ptr(), 1.0_f32, 1.0000000116860974e-07_f64, 100000.0_f64, 0.10000000149011612_f64, 100.0_f64, 3.0_f64, 4, c"Step Size".as_ptr(), c"Distance between volume shader samples when rendering the volume (lower values give more accurate and detailed results, but also increased render time)".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_shadows".as_ptr(),
            1,
            c"Shadows".as_ptr(),
            c"Enable shadow casting from the world".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
}
unsafe fn reg_CyclesVisibilitySettings(srna: *mut c_void) {
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"camera".as_ptr(),
            1,
            c"Camera".as_ptr(),
            c"World visibility for camera rays".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_world));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"diffuse".as_ptr(),
            1,
            c"Diffuse".as_ptr(),
            c"World visibility for diffuse reflection rays".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_world));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"glossy".as_ptr(),
            1,
            c"Glossy".as_ptr(),
            c"World visibility for glossy reflection rays".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_world));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"transmission".as_ptr(),
            1,
            c"Transmission".as_ptr(),
            c"World visibility for transmission rays".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_world));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"shadow".as_ptr(),
            1,
            c"Shadow".as_ptr(),
            c"World visibility for shadow rays".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_world));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"scatter".as_ptr(),
            1,
            c"Volume Scatter".as_ptr(),
            c"World visibility for volume scatter rays".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_world));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
}
unsafe fn reg_CyclesMeshSettings(_srna: *mut c_void) {}
unsafe fn reg_CyclesObjectSettings(srna: *mut c_void) {
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_motion_blur".as_ptr(),
            1,
            c"Use Motion Blur".as_ptr(),
            c"Use motion blur for this object".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_deform_motion".as_ptr(),
            1,
            c"Use Deformation Motion".as_ptr(),
            c"Use deformation motion blur for this object".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(srna, c"motion_steps".as_ptr(), 1, 1, 7, 1, 7, 1, c"Motion Steps".as_ptr(), c"Control accuracy of motion blur, more steps gives more memory usage (actual number of steps is 2^(steps - 1))".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_camera_cull".as_ptr(),
            0,
            c"Use Camera Cull".as_ptr(),
            c"Allow this object and its duplicators to be culled by camera space culling".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_distance_cull".as_ptr(),
            0,
            c"Use Distance Cull".as_ptr(),
            c"Allow this object and its duplicators to be culled by distance from camera".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(
            srna,
            c"shadow_terminator_offset".as_ptr(),
            0.0_f32,
            0.0_f64,
            1.0_f64,
            0.0_f64,
            1.0_f64,
            3.0_f64,
            2,
            c"Shadow Terminator Shading Offset".as_ptr(),
            c"Push the shadow terminator towards the light to hide artifacts on low poly geometry"
                .as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(srna, c"shadow_terminator_geometry_offset".as_ptr(), 0.10000000149011612_f32, 0.0_f64, 1.0_f64, 0.0_f64, 1.0_f64, 3.0_f64, 2, c"Shadow Terminator Geometry Offset".as_ptr(), c"Offset rays from the surface to reduce shadow terminator artifact on low poly geometry. Only affects triangles at grazing angles to light".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_float(
            srna,
            c"ao_distance".as_ptr(),
            0.0_f32,
            0.0_f64,
            f32::MAX as f64,
            0.0_f64,
            f32::MAX as f64,
            3.0_f64,
            2,
            c"AO Distance".as_ptr(),
            c"AO distance used for approximate global illumination (0 means use world setting)"
                .as_ptr(),
            18 | (1 << 16),
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"is_caustics_caster".as_ptr(), 0, c"Cast Shadow Caustics".as_ptr(), c"With refractive materials, generate approximate caustics in shadows of this object. Up to 10 bounces inside this object are taken into account. Lights, caster and receiver objects must have shadow caustics options set to enable this".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"is_caustics_receiver".as_ptr(), 0, c"Receive Shadow Caustics".as_ptr(), c"Receive approximate caustics from refractive materials in shadows on this object. Lights, caster and receiver objects must have shadow caustics options set to enable this".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
}
unsafe fn reg_CyclesCurveRenderSettings(srna: *mut c_void) {
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"shape".as_ptr(),
            ENUM_26.as_ptr(),
            0,
            c"Shape".as_ptr(),
            c"Form of curves".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_int(
            srna,
            c"subdivisions".as_ptr(),
            2,
            0,
            24,
            0,
            24,
            1,
            c"Subdivisions".as_ptr(),
            c"Number of subdivisions used in Cardinal curve intersection (power of 2)".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
}
unsafe fn reg_CyclesRenderLayerSettings(srna: *mut c_void) {
    {
        let prop = ffi::ba_rna_def_bool(srna, c"pass_debug_sample_count".as_ptr(), 0, c"Debug Sample Count".as_ptr(), c"Number of samples per pixel taken, divided by the maximum number of samples. To analyze adaptive sampling".as_ptr(), 0);
        ffi::ba_rna_prop_set_update(prop, Some(update_render_passes));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"pass_render_time".as_ptr(),
            0,
            c"Render Time".as_ptr(),
            c"Reports time per pixel in milliseconds. Supported only on CPU render devices"
                .as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_render_passes));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_pass_volume_direct".as_ptr(),
            0,
            c"Volume Direct".as_ptr(),
            c"Deliver direct volumetric scattering pass".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_render_passes));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_pass_volume_indirect".as_ptr(),
            0,
            c"Volume Indirect".as_ptr(),
            c"Deliver indirect volumetric scattering pass".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_render_passes));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_pass_volume_scatter".as_ptr(),
            0,
            c"Volume Scatter".as_ptr(),
            c"Contribution of paths that scattered in the volume at the primary ray".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_render_passes));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_pass_volume_transmit".as_ptr(),
            0,
            c"Volume Transmit".as_ptr(),
            c"Contribution of paths that transmitted through the volume at the primary ray"
                .as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_render_passes));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_pass_volume_majorant".as_ptr(),
            0,
            c"Volume Majorant".as_ptr(),
            c"Majorant transmittance of the volume".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_render_passes));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_pass_shadow_catcher".as_ptr(),
            0,
            c"Shadow Catcher".as_ptr(),
            c"Pass containing shadows and light which is to be multiplied into backdrop".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_render_passes));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_denoising".as_ptr(),
            1,
            c"Use Denoising".as_ptr(),
            c"Denoise the rendered image".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_render_passes));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"denoising_store_passes".as_ptr(), 0, c"Store Denoising Passes".as_ptr(), c"Store the denoising feature passes and the noisy image. The passes adapt to the denoiser selected for rendering".as_ptr(), 0);
        ffi::ba_rna_prop_set_update(prop, Some(update_render_passes));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"denoising_store_motion_passes".as_ptr(),
            0,
            c"Store Denoising Motion Passes".as_ptr(),
            c"Store the denoising motion passes, for temporal denoisers".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_render_passes));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"denoising_pass_follow_reflections".as_ptr(),
            1,
            c"Denoising Pass Reflections".as_ptr(),
            c"Follow reflections for the denoising feature passes".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_render_passes));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"denoising_pass_use_albedo_roughness_weighting".as_ptr(),
            1,
            c"Denoising Pass Albedo Roughness Weighting".as_ptr(),
            c"Use roughness-based weighting of the albedo for the denoising feature passes"
                .as_ptr(),
            0,
        );
        ffi::ba_rna_prop_set_update(prop, Some(update_render_passes));
        ffi::ba_rna_prop_finalize(srna, prop);
    }
}
unsafe fn reg_CyclesDeviceSettings(srna: *mut c_void) {
    {
        let prop = ffi::ba_rna_def_string(
            srna,
            c"name".as_ptr(),
            c"".as_ptr(),
            0,
            c"Name".as_ptr(),
            c"Name of the device".as_ptr(),
            0,
        );
        ffi::ba_rna_def_struct_name_prop(srna, prop);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_string(
            srna,
            c"id".as_ptr(),
            c"".as_ptr(),
            0,
            c"ID".as_ptr(),
            c"Unique identifier of the device".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use".as_ptr(),
            1,
            c"Use".as_ptr(),
            c"Use device for rendering".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"type".as_ptr(),
            ENUM_27.as_ptr(),
            1,
            c"Type".as_ptr(),
            c"".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
}
unsafe fn reg_CyclesPreferences(srna: *mut c_void, device_settings_srna: *mut c_void) {
    {
        let prop = ffi::ba_rna_def_enum_dynamic(
            srna,
            c"compute_device_type".as_ptr(),
            default_compute_device(),
            Some(enum_compute_device_type),
            c"Compute Device Type".as_ptr(),
            c"Device to use for computation (rendering with Cycles)".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let target = device_settings_srna;
        let prop = ffi::ba_rna_def_collection(
            srna,
            c"devices".as_ptr(),
            target,
            c"devices".as_ptr(),
            c"".as_ptr(),
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"peer_memory".as_ptr(), 0, c"Distribute memory across devices".as_ptr(), c"Make more room for large scenes to fit by distributing memory across interconnected devices (e.g. via NVLink) rather than duplicating it".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(srna, c"metalrt".as_ptr(), ENUM_28.as_ptr(), 2, c"MetalRT".as_ptr(), c"MetalRT for ray tracing uses less memory for scenes which use curves extensively, and can give better performance in specific cases".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"use_hiprt".as_ptr(),
            1,
            c"HIP RT".as_ptr(),
            c"HIP RT enables AMD hardware ray tracing on RDNA2 and above".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(srna, c"use_oneapirt".as_ptr(), 1, c"Embree on GPU".as_ptr(), c"Embree on GPU enables the use of hardware ray tracing on Intel GPUs, providing better overall performance".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_enum(srna, c"kernel_optimization_level".as_ptr(), ENUM_29.as_ptr(), 2, c"Kernel Optimization".as_ptr(), c"Kernels can be optimized based on scene content. Optimized kernels are requested at the start of a render. If optimized kernels are not available, rendering will proceed using generic kernels until the optimized set is available in the cache. This can result in additional CPU usage for a brief time (tens of seconds)".as_ptr(), 0);
        ffi::ba_rna_prop_finalize(srna, prop);
    }
}
unsafe fn reg_CyclesView3DShadingSettings(srna: *mut c_void) {
    {
        let prop = ffi::ba_rna_def_enum(
            srna,
            c"render_pass".as_ptr(),
            ENUM_30.as_ptr(),
            1,
            c"Render Pass".as_ptr(),
            c"Render pass to show in the 3D Viewport".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
    {
        let prop = ffi::ba_rna_def_bool(
            srna,
            c"show_active_pixels".as_ptr(),
            0,
            c"Show Active Pixels".as_ptr(),
            c"When using adaptive sampling highlight pixels which are being sampled".as_ptr(),
            0,
        );
        ffi::ba_rna_prop_finalize(srna, prop);
    }
}

unsafe fn def_pg_name(srna: *mut c_void) {
    let prop = ffi::ba_rna_def_string(
        srna,
        c"name".as_ptr(),
        c"".as_ptr(),
        0,
        c"Name".as_ptr(),
        c"Unique name used in the code and scripting".as_ptr(),
        0,
    );
    ffi::ba_rna_def_struct_name_prop(srna, prop);
    ffi::ba_rna_prop_finalize(srna, prop);
}

pub(super) fn register() {
    unsafe {
        let prop_group = ffi::ba_rna_find_struct(c"PropertyGroup".as_ptr());

        let s_CyclesRenderSettings = ffi::ba_rna_def_struct(
            c"CyclesRenderSettings".as_ptr(),
            prop_group,
            c"CyclesRenderSettings".as_ptr(),
            c"".as_ptr(),
        );
        def_pg_name(s_CyclesRenderSettings);
        reg_CyclesRenderSettings(s_CyclesRenderSettings);
        let s_CyclesCustomCameraSettings = ffi::ba_rna_def_struct(
            c"CyclesCustomCameraSettings".as_ptr(),
            prop_group,
            c"CyclesCustomCameraSettings".as_ptr(),
            c"".as_ptr(),
        );
        def_pg_name(s_CyclesCustomCameraSettings);
        reg_CyclesCustomCameraSettings(s_CyclesCustomCameraSettings);
        let s_CyclesMaterialSettings = ffi::ba_rna_def_struct(
            c"CyclesMaterialSettings".as_ptr(),
            prop_group,
            c"CyclesMaterialSettings".as_ptr(),
            c"".as_ptr(),
        );
        def_pg_name(s_CyclesMaterialSettings);
        reg_CyclesMaterialSettings(s_CyclesMaterialSettings);
        let s_CyclesLightSettings = ffi::ba_rna_def_struct(
            c"CyclesLightSettings".as_ptr(),
            prop_group,
            c"CyclesLightSettings".as_ptr(),
            c"".as_ptr(),
        );
        def_pg_name(s_CyclesLightSettings);
        reg_CyclesLightSettings(s_CyclesLightSettings);
        let s_CyclesWorldSettings = ffi::ba_rna_def_struct(
            c"CyclesWorldSettings".as_ptr(),
            prop_group,
            c"CyclesWorldSettings".as_ptr(),
            c"".as_ptr(),
        );
        def_pg_name(s_CyclesWorldSettings);
        reg_CyclesWorldSettings(s_CyclesWorldSettings);
        let s_CyclesVisibilitySettings = ffi::ba_rna_def_struct(
            c"CyclesVisibilitySettings".as_ptr(),
            prop_group,
            c"CyclesVisibilitySettings".as_ptr(),
            c"".as_ptr(),
        );
        def_pg_name(s_CyclesVisibilitySettings);
        reg_CyclesVisibilitySettings(s_CyclesVisibilitySettings);
        let s_CyclesMeshSettings = ffi::ba_rna_def_struct(
            c"CyclesMeshSettings".as_ptr(),
            prop_group,
            c"CyclesMeshSettings".as_ptr(),
            c"".as_ptr(),
        );
        def_pg_name(s_CyclesMeshSettings);
        reg_CyclesMeshSettings(s_CyclesMeshSettings);
        let s_CyclesObjectSettings = ffi::ba_rna_def_struct(
            c"CyclesObjectSettings".as_ptr(),
            prop_group,
            c"CyclesObjectSettings".as_ptr(),
            c"".as_ptr(),
        );
        def_pg_name(s_CyclesObjectSettings);
        reg_CyclesObjectSettings(s_CyclesObjectSettings);
        let s_CyclesCurveRenderSettings = ffi::ba_rna_def_struct(
            c"CyclesCurveRenderSettings".as_ptr(),
            prop_group,
            c"CyclesCurveRenderSettings".as_ptr(),
            c"".as_ptr(),
        );
        def_pg_name(s_CyclesCurveRenderSettings);
        reg_CyclesCurveRenderSettings(s_CyclesCurveRenderSettings);
        let s_CyclesRenderLayerSettings = ffi::ba_rna_def_struct(
            c"CyclesRenderLayerSettings".as_ptr(),
            prop_group,
            c"CyclesRenderLayerSettings".as_ptr(),
            c"".as_ptr(),
        );
        def_pg_name(s_CyclesRenderLayerSettings);
        reg_CyclesRenderLayerSettings(s_CyclesRenderLayerSettings);
        let s_CyclesDeviceSettings = ffi::ba_rna_def_struct(
            c"CyclesDeviceSettings".as_ptr(),
            prop_group,
            c"CyclesDeviceSettings".as_ptr(),
            c"".as_ptr(),
        );
        reg_CyclesDeviceSettings(s_CyclesDeviceSettings);
        let s_CyclesPreferences =
            ffi::ba_addon_register_prefs(c"cycles".as_ptr(), c"CyclesPreferences".as_ptr());
        reg_CyclesPreferences(s_CyclesPreferences, s_CyclesDeviceSettings);
        let s_CyclesView3DShadingSettings = ffi::ba_rna_def_struct(
            c"CyclesView3DShadingSettings".as_ptr(),
            prop_group,
            c"CyclesView3DShadingSettings".as_ptr(),
            c"".as_ptr(),
        );
        def_pg_name(s_CyclesView3DShadingSettings);
        reg_CyclesView3DShadingSettings(s_CyclesView3DShadingSettings);

        // Attach all 13 PointerProperties onto built-in Blender structs.
        {
            let owner = ffi::ba_rna_find_struct(c"Scene".as_ptr());
            let prop = ffi::ba_rna_def_pointer(
                owner,
                c"cycles".as_ptr(),
                s_CyclesRenderSettings,
                c"Cycles Render Settings".as_ptr(),
                c"Cycles render settings".as_ptr(),
            );
            ffi::ba_rna_prop_finalize(owner, prop);
        }
        {
            let owner = ffi::ba_rna_find_struct(c"Scene".as_ptr());
            let prop = ffi::ba_rna_def_pointer(
                owner,
                c"cycles_curves".as_ptr(),
                s_CyclesCurveRenderSettings,
                c"Cycles Curves Rendering Settings".as_ptr(),
                c"Cycles curves rendering settings".as_ptr(),
            );
            ffi::ba_rna_prop_finalize(owner, prop);
        }
        {
            let owner = ffi::ba_rna_find_struct(c"Camera".as_ptr());
            let prop = ffi::ba_rna_def_pointer(
                owner,
                c"cycles_custom".as_ptr(),
                s_CyclesCustomCameraSettings,
                c"Cycles Custom Camera Settings".as_ptr(),
                c"Parameters for custom (OSL-based) cameras".as_ptr(),
            );
            ffi::ba_rna_prop_finalize(owner, prop);
        }
        {
            let owner = ffi::ba_rna_find_struct(c"Material".as_ptr());
            let prop = ffi::ba_rna_def_pointer(
                owner,
                c"cycles".as_ptr(),
                s_CyclesMaterialSettings,
                c"Cycles Material Settings".as_ptr(),
                c"Cycles material settings".as_ptr(),
            );
            ffi::ba_rna_prop_finalize(owner, prop);
        }
        {
            let owner = ffi::ba_rna_find_struct(c"Light".as_ptr());
            let prop = ffi::ba_rna_def_pointer(
                owner,
                c"cycles".as_ptr(),
                s_CyclesLightSettings,
                c"Cycles Light Settings".as_ptr(),
                c"Cycles light settings".as_ptr(),
            );
            ffi::ba_rna_prop_finalize(owner, prop);
        }
        {
            let owner = ffi::ba_rna_find_struct(c"World".as_ptr());
            let prop = ffi::ba_rna_def_pointer(
                owner,
                c"cycles".as_ptr(),
                s_CyclesWorldSettings,
                c"Cycles World Settings".as_ptr(),
                c"Cycles world settings".as_ptr(),
            );
            ffi::ba_rna_prop_finalize(owner, prop);
        }
        {
            let owner = ffi::ba_rna_find_struct(c"World".as_ptr());
            let prop = ffi::ba_rna_def_pointer(
                owner,
                c"cycles_visibility".as_ptr(),
                s_CyclesVisibilitySettings,
                c"Cycles Visibility Settings".as_ptr(),
                c"Cycles visibility settings".as_ptr(),
            );
            ffi::ba_rna_prop_finalize(owner, prop);
        }
        {
            let owner = ffi::ba_rna_find_struct(c"Mesh".as_ptr());
            let prop = ffi::ba_rna_def_pointer(
                owner,
                c"cycles".as_ptr(),
                s_CyclesMeshSettings,
                c"Cycles Mesh Settings".as_ptr(),
                c"Cycles mesh settings".as_ptr(),
            );
            ffi::ba_rna_prop_finalize(owner, prop);
        }
        {
            let owner = ffi::ba_rna_find_struct(c"Curve".as_ptr());
            let prop = ffi::ba_rna_def_pointer(
                owner,
                c"cycles".as_ptr(),
                s_CyclesMeshSettings,
                c"Cycles Mesh Settings".as_ptr(),
                c"Cycles mesh settings".as_ptr(),
            );
            ffi::ba_rna_prop_finalize(owner, prop);
        }
        {
            let owner = ffi::ba_rna_find_struct(c"MetaBall".as_ptr());
            let prop = ffi::ba_rna_def_pointer(
                owner,
                c"cycles".as_ptr(),
                s_CyclesMeshSettings,
                c"Cycles Mesh Settings".as_ptr(),
                c"Cycles mesh settings".as_ptr(),
            );
            ffi::ba_rna_prop_finalize(owner, prop);
        }
        {
            let owner = ffi::ba_rna_find_struct(c"Object".as_ptr());
            let prop = ffi::ba_rna_def_pointer(
                owner,
                c"cycles".as_ptr(),
                s_CyclesObjectSettings,
                c"Cycles Object Settings".as_ptr(),
                c"Cycles object settings".as_ptr(),
            );
            ffi::ba_rna_prop_finalize(owner, prop);
        }
        {
            let owner = ffi::ba_rna_find_struct(c"ViewLayer".as_ptr());
            let prop = ffi::ba_rna_def_pointer(
                owner,
                c"cycles".as_ptr(),
                s_CyclesRenderLayerSettings,
                c"Cycles ViewLayer Settings".as_ptr(),
                c"Cycles ViewLayer Settings".as_ptr(),
            );
            ffi::ba_rna_prop_finalize(owner, prop);
        }
        {
            let owner = ffi::ba_rna_find_struct(c"View3DShading".as_ptr());
            let prop = ffi::ba_rna_def_pointer(
                owner,
                c"cycles".as_ptr(),
                s_CyclesView3DShadingSettings,
                c"Cycles Settings".as_ptr(),
                c"".as_ptr(),
            );
            ffi::ba_rna_prop_finalize(owner, prop);
        }
    }
}
