//! Safe + raw FFI bindings to `libbaku.so` (Blender 5.4.0 in-process C ABI shim).
//!
//! All calls must occur on Blender's main thread (the thread that called `ba_init`).

#![allow(non_camel_case_types)]

mod cycles;
mod exact;
pub mod freestyle;
mod rna_reg;
pub use exact::ExactSave;

use libc::{c_char, c_double, c_float, c_int, c_void};
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};

pub const BA_OK: i32 = 0;
pub const BA_ERR_NOT_INIT: i32 = 1;
pub const BA_ERR_INVALID_ARG: i32 = 2;
pub const BA_ERR_NOT_FOUND: i32 = 3;
pub const BA_ERR_INVALID_STATE: i32 = 4;
pub const BA_ERR_BLENDER: i32 = 5;
pub const BA_ERR_DRIVER_UNSAFE: i32 = 6;
pub const BA_ERR_IO: i32 = 7;
pub const BA_ERR_INTERNAL: i32 = 8;
/// The operator is refused: it runs Python, and this lib has no interpreter (see
/// `ba_op_call_json` in ba_shim.h).
pub const BA_ERR_OP_REFUSED: i32 = 9;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BaRenderOpts {
    pub filepath: *const c_char,
    pub engine: *const c_char,
    pub frame: i32,
    pub use_frame: i32,
    pub width: i32,
    pub height: i32,
    pub percentage: i32,
    pub samples: i32,
    pub simplify_subdiv: i32,
    pub png_compression: i32,
    pub write_still: i32,
}

impl Default for BaRenderOpts {
    fn default() -> Self {
        Self {
            filepath: std::ptr::null(),
            engine: std::ptr::null(),
            frame: 1,
            use_frame: 0,
            width: 0,
            height: 0,
            percentage: 0,
            samples: 0,
            simplify_subdiv: -1,
            png_compression: -1,
            write_still: 1,
        }
    }
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct BaRenderResult {
    pub frame: i32,
    pub width: i32,
    pub height: i32,
    pub render_ms: c_double,
    pub bytes: u64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BaAnimOpts {
    pub filepath_pattern: *const c_char,
    pub engine: *const c_char,
    pub frame_start: i32,
    pub frame_end: i32,
    pub frame_step: i32,
    pub width: i32,
    pub height: i32,
    pub percentage: i32,
    pub samples: i32,
    pub simplify_subdiv: i32,
    pub png_compression: i32,
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct BaAnimResult {
    pub frame_start: i32,
    pub frame_end: i32,
    pub frame_step: i32,
    pub frames_rendered: i32,
    pub total_ms: c_double,
}

pub type BaProgressCb = Option<
    unsafe extern "C" fn(
        frame: i32,
        frames_done: i32,
        total_frames: i32,
        progress: c_float,
        user_data: *mut c_void,
    ),
>;

/// One frame of [`BlenderEngine::render_frames_rgba`]: top-down RGBA8, valid only during the call.
/// What [`BlenderEngine::render_frames_rgba`] hands each frame to: (frame, rgba, width, height).
pub type FrameSink<'a> = dyn FnMut(i32, &[u8], i32, i32) + 'a;

pub type BaFrameRgbaCb = Option<
    unsafe extern "C" fn(
        frame: i32,
        rgba: *const u8,
        width: i32,
        height: i32,
        user_data: *mut c_void,
    ),
>;

unsafe extern "C" {
    pub fn ba_init(program_path: *const c_char, init_gpu: i32) -> c_int;
    pub fn ba_gpu_initialized() -> c_int;
    pub fn ba_shutdown();
    pub fn ba_version() -> *const c_char;
    pub fn ba_lib_patch() -> *const c_char;
    pub fn ba_last_error() -> *const c_char;
    pub fn ba_free_string(s: *mut c_char);
    pub fn ba_free_bytes(buf: *mut u8);
    pub fn ba_external_paths_json(out_json: *mut *mut c_char) -> c_int;
    pub fn ba_gpu_info_json(out_json: *mut *mut c_char) -> c_int;
    pub fn ba_gpu_release() -> c_int;
    pub fn ba_tempdir_session(out_path: *mut *mut c_char) -> c_int;
    pub fn ba_app_json(out_json: *mut *mut c_char) -> c_int;
    pub fn ba_app_set(name: *const c_char, value_json: *const c_char) -> c_int;
    pub fn ba_app_is_job_running(job_type: *const c_char, out_running: *mut c_int) -> c_int;
    pub fn ba_app_memory_usage_undo(out_bytes: *mut u64) -> c_int;
    pub fn ba_movie_begin(opts: *const BaMovieOpts) -> c_int;
    pub fn ba_movie_append_files(image_paths: *const *const c_char, count: i32) -> c_int;
    pub fn ba_movie_end(out_encode_ms: *mut f64) -> c_int;

    pub fn ba_file_reset(width: i32, height: i32, samples: i32, fps: i32) -> c_int;
    pub fn ba_file_open_copy(filepath: *const c_char, out_object_count: *mut i32) -> c_int;
    pub fn ba_file_open(filepath: *const c_char, out_object_count: *mut i32) -> c_int;
    pub fn ba_file_save(
        filepath: *const c_char,
        copy: i32,
        compress: i32,
        exact: i32,
        out_bytes: *mut u64,
    ) -> c_int;
    pub fn ba_file_set_filepath(path: *const c_char) -> c_int;
    pub fn ba_image_save(
        image_name: *const c_char,
        filepath: *const c_char,
        file_format: *const c_char,
    ) -> c_int;
    pub fn ba_file_save_exact_to(
        filepath: *const c_char,
        sink: extern "C" fn(*mut libc::c_void, *const u8, u64) -> i32,
        sink_user: *mut libc::c_void,
        out_bytes: *mut u64,
    ) -> c_int;

    pub fn ba_mesh_upload(
        obj_name: *const c_char,
        verts_xyz: *const c_float,
        num_verts: u32,
        face_verts: *const i32,
        num_face_verts: u32,
        face_sizes: *const i32,
        num_faces: u32,
        smooth: i32,
    ) -> c_int;

    pub fn ba_rna_get_json(path: *const c_char, out_json: *mut *mut c_char) -> c_int;
    pub fn ba_rna_set_f64(path: *const c_char, value: c_double) -> c_int;
    pub fn ba_rna_set_i32(path: *const c_char, value: i32) -> c_int;
    pub fn ba_rna_set_bool(path: *const c_char, value: i32) -> c_int;
    pub fn ba_rna_set_str(path: *const c_char, value: *const c_char) -> c_int;
    pub fn ba_rna_set_f32_array(path: *const c_char, values: *const c_float, len: u32) -> c_int;

    pub fn ba_scene_set_frame(frame: i32) -> c_int;
    pub fn ba_depsgraph_update() -> c_int;
    pub fn ba_scene_inspect_json(out_json: *mut *mut c_char) -> c_int;

    pub fn ba_render_frame(opts: *const BaRenderOpts, out_res: *mut BaRenderResult) -> c_int;
    pub fn ba_render_anim(
        opts: *const BaAnimOpts,
        cb: BaProgressCb,
        user_data: *mut c_void,
        out_res: *mut BaAnimResult,
    ) -> c_int;
    pub fn ba_render_cancel();

    pub fn ba_cycles_set_device(device_type: *const c_char, out_json: *mut *mut c_char) -> c_int;
    pub fn ba_cycles_warm_kernels() -> c_int;
    pub fn ba_cycles_kernels_state() -> *const c_char;
    pub fn ba_cycles_get_device(out_json: *mut *mut c_char) -> c_int;
    pub fn ba_op_refused_json(out_json: *mut *mut c_char) -> c_int;
    pub fn ba_op_poll(op_idname: *const c_char, out_can_run: *mut i32) -> c_int;

    pub fn ba_custom_props_op_json(
        op: *const c_char,
        obj_name: *const c_char,
        payload_json: *const c_char,
        out_json: *mut *mut c_char,
    ) -> c_int;
    pub fn ba_rna_set_any_json(
        path: *const c_char,
        value_json: *const c_char,
        out_json: *mut *mut c_char,
    ) -> c_int;
    pub fn ba_mesh_set_smooth(obj_name: *const c_char, smooth: i32) -> c_int;
    pub fn ba_bmesh_ops_json(
        obj_name: *const c_char,
        ops_json: *const c_char,
        out_json: *mut *mut c_char,
    ) -> c_int;
    pub fn ba_rig_op_json(
        op: *const c_char,
        payload_json: *const c_char,
        out_json: *mut *mut c_char,
    ) -> c_int;
    pub fn ba_vertex_group_assign(
        obj_name: *const c_char,
        group: *const c_char,
        indices: *const i32,
        num_indices: u32,
        weights: *const c_float,
        num_weights: u32,
        mode: i32,
        out_assigned: *mut i32,
    ) -> c_int;
    pub fn ba_vertex_group_weights(
        obj_name: *const c_char,
        group: *const c_char,
        out_weights: *mut c_float,
        num_verts: u32,
    ) -> c_int;
    pub fn ba_node_tree_op_json(
        op: *const c_char,
        payload_json: *const c_char,
        out_json: *mut *mut c_char,
    ) -> c_int;
    pub fn ba_anim_op_json(
        op: *const c_char,
        payload_json: *const c_char,
        out_json: *mut *mut c_char,
    ) -> c_int;
    pub fn ba_inspect_op_json(
        op: *const c_char,
        payload_json: *const c_char,
        out_json: *mut *mut c_char,
    ) -> c_int;
    pub fn ba_oracle_introspect_json(
        request_json: *const c_char,
        out_json: *mut *mut c_char,
    ) -> c_int;
    pub fn ba_render_frames(
        opts: *const BaAnimOpts,
        frames: *const i32,
        frames_len: u32,
        cb: BaProgressCb,
        user_data: *mut c_void,
        out_res: *mut BaAnimResult,
    ) -> c_int;
    pub fn ba_render_frames_rgba(
        opts: *const BaAnimOpts,
        frames: *const i32,
        frames_len: u32,
        cb: BaFrameRgbaCb,
        user_data: *mut c_void,
        out_res: *mut BaAnimResult,
    ) -> c_int;
    pub fn ba_render_result_rgba(
        out_rgba: *mut *mut u8,
        out_len: *mut u32,
        out_width: *mut i32,
        out_height: *mut i32,
    ) -> c_int;
    pub fn ba_op_call_json(
        op_idname: *const c_char,
        args_json: *const c_char,
        override_json: *const c_char,
        out_json: *mut *mut c_char,
    ) -> c_int;
    pub fn ba_bake_op_json(
        op: *const c_char,
        payload_json: *const c_char,
        out_json: *mut *mut c_char,
    ) -> c_int;
    pub fn ba_asset_io_json(
        op: *const c_char,
        payload_json: *const c_char,
        out_json: *mut *mut c_char,
    ) -> c_int;
    pub fn ba_library_json(
        op: *const c_char,
        payload_json: *const c_char,
        out_json: *mut *mut c_char,
    ) -> c_int;

    /* --- ABI manifest and file generation ------------------------------------------------ */
    /// The ABI revision of the library, matching ba_shim.h's manifest.
    pub fn ba_abi_version() -> u32;
    /// The library's ABI manifest: {"abi_version", "struct_sizes", "features"} as JSON, freed with
    /// ba_free_string.
    pub fn ba_abi_manifest(out_json: *mut *mut c_char) -> c_int;
    /// The process's current file generation: it changes whenever the main database is replaced
    /// (file open, reset, undo step that reloads), so callers can tell a stale handle from a live
    /// one. Never reset, only incremented.
    pub fn ba_file_generation() -> u64;

    /* --- Scoped library and edit-mesh work ----------------------------------------------- */
    /// Write one action (and what it needs) to a .blend library, as the pose library does: only
    /// the requested data-block, never the whole file.
    pub fn ba_library_write_action(action_name: *const c_char, filepath: *const c_char) -> c_int;
    /// The action names of a .blend library, as JSON, without appending anything to the session.
    pub fn ba_library_read_action_names(
        filepath: *const c_char,
        out_json: *mut *mut c_char,
    ) -> c_int;
    /// Append a single action from a .blend library into the session and return its name (which
    /// differs from the request when the name is already taken), freed with ba_free_string.
    pub fn ba_library_append_single_action(
        filepath: *const c_char,
        action_name: *const c_char,
        out_name: *mut *mut c_char,
    ) -> c_int;
    /// Step the edit-mesh selection history of an object (BKE's ordered history), as
    /// mesh.select_next_item / select_prev_item do; *out_moved says whether a step happened.
    pub fn ba_bmesh_select_history_step(
        obj_name: *const c_char,
        is_next: i32,
        out_moved: *mut i32,
    ) -> c_int;
    /// Repair invalid UTF-8 in string fields of the file's data; *out_changed counts the fields
    /// repaired and *out_json lists them.
    pub fn ba_blend_strings_utf8_validate(
        out_changed: *mut i32,
        out_json: *mut *mut c_char,
    ) -> c_int;
    /// Set one ID property with an explicit type instead of a temporary half-value guess:
    /// type_tag is one of "int", "float", "string", "bool", "int[]", "float[]".
    pub fn ba_rna_idprop_set_typed(
        handle: u64,
        prop_name: *const c_char,
        type_tag: *const c_char,
        value_json: *const c_char,
    ) -> c_int;
}

#[derive(Debug, Clone)]
pub struct ShimError {
    pub code: i32,
    pub message: String,
}

impl std::fmt::Display for ShimError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[ba_status={}] {}", self.code, self.message)
    }
}

impl std::error::Error for ShimError {}

pub type Result<T> = std::result::Result<T, ShimError>;

/// File name of the in-process Blender library on this platform
/// (`libbaku.so`, `libbaku.dylib` or `baku.dll`).
pub fn lib_file_name() -> String {
    format!(
        "{}baku{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    )
}

/// The sha256 (hex) of the Baku patch the loaded library was built from, as the build recorded it in
/// the library; None for a library built without one.
pub fn lib_patch() -> Option<String> {
    let hash = unsafe { CStr::from_ptr(ba_lib_patch()) }.to_string_lossy();
    (!hash.is_empty()).then(|| hash.into_owned())
}

/// Path of the library this process loaded, as the dynamic loader found it (the executable's
/// ../lib, or LD_LIBRARY_PATH / DYLD_LIBRARY_PATH). On Windows the DLL can come from
/// the executable directory (release) or PATH (a development build).
pub fn loaded_lib_path() -> PathBuf {
    #[cfg(unix)]
    {
        let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
        let found = unsafe { libc::dladdr(ba_version as *const c_void, &mut info) } != 0;
        if found && !info.dli_fname.is_null() {
            let name = unsafe { CStr::from_ptr(info.dli_fname) }.to_string_lossy();
            return std::fs::canonicalize(&*name).unwrap_or_else(|_| PathBuf::from(&*name));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};

        // The static import keeps this module loaded for the lifetime of the process.
        let module = unsafe { GetModuleHandleW(windows_sys::w!("baku.dll")) };
        if !module.is_null() {
            let mut path = vec![0u16; 32768];
            let len = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) };
            if len > 0 && (len as usize) < path.len() {
                return std::ffi::OsString::from_wide(&path[..len as usize]).into();
            }
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(lib_file_name())))
        .unwrap_or_else(|| PathBuf::from(lib_file_name()))
}

fn cstr(s: &str) -> Result<CString> {
    CString::new(s).map_err(|e| ShimError {
        code: BA_ERR_INVALID_ARG,
        message: e.to_string(),
    })
}

fn last_error_msg() -> String {
    unsafe {
        let p = ba_last_error();
        if p.is_null() {
            "unknown error".to_string()
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    }
}

fn check(rc: i32) -> Result<()> {
    if rc == BA_OK {
        Ok(())
    } else {
        Err(ShimError {
            code: rc,
            message: last_error_msg(),
        })
    }
}

/// A status as a plain message, for the accessors that report errors as text.
fn check_msg(rc: i32) -> std::result::Result<(), String> {
    if rc == BA_OK {
        Ok(())
    } else {
        Err(last_error_msg())
    }
}

/// A string as a C string, with a plain message error.
fn cstr_msg(s: &str) -> std::result::Result<CString, String> {
    CString::new(s).map_err(|err| err.to_string())
}

/// The result of a ba_ccl_* call that reports through char **out_err (freed with ba_free_string).
fn ccl_result(rc: i32, err: *mut c_char) -> std::result::Result<(), String> {
    if rc == 0 {
        return Ok(());
    }
    if err.is_null() {
        return Err("the Cycles call failed without a message".to_string());
    }
    let message = unsafe { CStr::from_ptr(err) }
        .to_string_lossy()
        .into_owned();
    unsafe { ba_free_string(err) };
    Err(message)
}

unsafe fn take_owned_string(ptr: *mut c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let s = unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() };
    unsafe { ba_free_string(ptr) };
    s
}

/// Whether `ba_init` brought up a GPU backend (Vulkan/Metal): asked to, and one initialised.
static GPU_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Where this process is in Blender's one life: `ba_init` is not reentrant, and Blender
/// cannot be brought up again after `ba_shutdown`.
#[derive(Clone, Copy, PartialEq)]
enum EngineLife {
    Fresh,
    Live,
    ShutDown,
}

static ENGINE_LIFE: std::sync::Mutex<EngineLife> = std::sync::Mutex::new(EngineLife::Fresh);

fn engine_life() -> std::sync::MutexGuard<'static, EngineLife> {
    ENGINE_LIFE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The ABI revision this crate is written against. The manifest of a differently numbered library
/// is refused at startup rather than used with a layout this crate does not know.
pub const ABI_VERSION: u32 = 1;

/// Registers the Mantaflow driver for the lifetime of the engine and takes it back out if Blender
/// does not come up: a failed init must not leave the process holding a half-installed driver.
struct FluidDriverGuard {
    registered: bool,
}

impl FluidDriverGuard {
    fn register() -> Self {
        ba_fluid::register();
        Self { registered: true }
    }

    /// Keep the driver installed: the engine owns it from here on.
    fn disarm(&mut self) {
        self.registered = false;
    }
}

impl Drop for FluidDriverGuard {
    fn drop(&mut self) {
        if self.registered {
            ba_fluid::unregister();
        }
    }
}

/// The C layout this crate mirrors, struct by struct: the size and alignment `ba_shim.h` gives each
/// one. Every entry is required from the library's manifest - a struct it does not report is one
/// whose layout this crate cannot check, which is not the same thing as one that matches.
fn expected_struct_layouts() -> [(&'static str, usize, usize); 6] {
    use std::mem::{align_of, size_of};
    [
        (
            "BaEnumItem",
            size_of::<cycles::ffi::BaEnumItem>(),
            align_of::<cycles::ffi::BaEnumItem>(),
        ),
        (
            "BaRenderEngineDesc",
            size_of::<cycles::ffi::BaRenderEngineDesc>(),
            align_of::<cycles::ffi::BaRenderEngineDesc>(),
        ),
        (
            "BaRnaPtr",
            size_of::<cycles::ffi::BaRnaPtr>(),
            align_of::<cycles::ffi::BaRnaPtr>(),
        ),
        (
            "BaMantaVal",
            size_of::<ba_fluid::ffi::BaMantaVal>(),
            align_of::<ba_fluid::ffi::BaMantaVal>(),
        ),
        (
            "BaFluidPointers",
            size_of::<ba_fluid::ffi::BaFluidPointers>(),
            align_of::<ba_fluid::ffi::BaFluidPointers>(),
        ),
        (
            "BaFrsLineSetPod",
            size_of::<freestyle::BaFrsLineSetPod>(),
            align_of::<freestyle::BaFrsLineSetPod>(),
        ),
    ]
}

/// One dotted field of the manifest document, `None` when it is absent.
fn manifest_field<'a>(
    manifest: &'a serde_json::Value,
    path: &str,
) -> Option<&'a serde_json::Value> {
    let mut current = manifest;
    for key in path.split('.') {
        current = current.get(key)?;
    }
    Some(current)
}

/// A manifest that does not report a required field: the library is older than this crate's ABI, or
/// its build dropped the field, and neither is something to guess around.
fn abi_incomplete(path: &str, what: &str) -> ShimError {
    ShimError {
        code: BA_ERR_INTERNAL,
        message: format!(
            "libbaku's ABI manifest does not report '{path}' ({what}); this crate requires the \
             whole ABI {ABI_VERSION} manifest. Rebuild the library from the same source tree as \
             the client."
        ),
    }
}

fn abi_u64(manifest: &serde_json::Value, path: &str) -> Result<u64> {
    manifest_field(manifest, path)
        .and_then(|value| value.as_u64())
        .ok_or_else(|| abi_incomplete(path, "an integer"))
}

fn abi_bool(manifest: &serde_json::Value, path: &str) -> Result<bool> {
    manifest_field(manifest, path)
        .and_then(|value| value.as_bool())
        .ok_or_else(|| abi_incomplete(path, "a boolean"))
}

/// Check the loaded library's ABI manifest against this crate before Blender is brought up.
///
/// The manifest is JSON: {"abi_version": 1, "blender_version": "5.4.0", "struct_sizes": {...},
/// "struct_alignments": {...}, "features": {...}}. Every field of this ABI version is required and
/// compared - a missing field is a hard error, never a skipped check: a library that omits a
/// struct's size is exactly the library whose layout this crate cannot trust. Only additional
/// fields are tolerated, so a newer library that still speaks this ABI works.
fn check_abi_manifest() -> Result<()> {
    let mismatch = |what: String| ShimError {
        code: BA_ERR_INTERNAL,
        message: format!(
            "libbaku's ABI does not match this crate: {what}. Rebuild the library from the same \
             source tree as the client."
        ),
    };

    /* The version symbol itself, not only the document: the two must agree and both must be this
     * crate's revision. */
    let version = unsafe { ba_abi_version() };
    if version != ABI_VERSION {
        return Err(mismatch(format!(
            "the library speaks ABI version {version}, this crate speaks {ABI_VERSION}"
        )));
    }

    let mut out: *mut c_char = std::ptr::null_mut();
    let rc = unsafe { ba_abi_manifest(&mut out) };
    if rc != BA_OK {
        return Err(ShimError {
            code: rc,
            message: format!(
                "libbaku does not report an ABI manifest ({}): rebuild it from this source tree",
                last_error_msg()
            ),
        });
    }
    let raw = unsafe { take_owned_string(out) };
    let manifest: serde_json::Value = serde_json::from_str(&raw).map_err(|e| ShimError {
        code: BA_ERR_INTERNAL,
        message: format!("libbaku's ABI manifest is not JSON ({e}): {raw}"),
    })?;

    let reported = abi_u64(&manifest, "abi_version")?;
    if reported != u64::from(ABI_VERSION) {
        return Err(mismatch(format!(
            "the manifest says ABI version {reported}, this crate speaks {ABI_VERSION}"
        )));
    }

    /* The Blender version the library was built against: a string at the time the manifest is
     * asked for, before ba_init, because the bridge composes it from its build macros. */
    let blender_version = manifest_field(&manifest, "blender_version")
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| abi_incomplete("blender_version", "a non-empty version string"))?;
    if !blender_version.contains('.') {
        return Err(mismatch(format!(
            "it reports Blender version '{blender_version}', which is not a version"
        )));
    }

    for (name, size, align) in expected_struct_layouts() {
        let reported_size = abi_u64(&manifest, &format!("struct_sizes.{name}"))?;
        if reported_size != size as u64 {
            return Err(mismatch(format!(
                "struct {name} is {reported_size} bytes there and {size} bytes here"
            )));
        }
        let reported_align = abi_u64(&manifest, &format!("struct_alignments.{name}"))?;
        if reported_align != align as u64 {
            return Err(mismatch(format!(
                "struct {name} is {reported_align}-byte aligned there and {align}-byte aligned here"
            )));
        }
    }

    /* The features this client is built for, by name: a library without KTX cannot answer the
     * glTF KTX calls, and any library that reports an interpreter is not a no-python build. */
    for (feature, expected) in [("python", false), ("ktx", true)] {
        let reported = abi_bool(&manifest, &format!("features.{feature}"))?;
        if reported != expected {
            return Err(mismatch(format!(
                "feature '{feature}' is {reported} there and must be {expected} for this client"
            )));
        }
    }
    /* The rest are required to be reported, so an incomplete feature table is visible. */
    for feature in ["cycles", "fluid", "freestyle", "usd", "osl"] {
        abi_bool(&manifest, &format!("features.{feature}"))?;
    }
    Ok(())
}

/// Safe RAII handle to the in-process Blender engine: one per process, used and dropped on
/// the thread that created it (neither `Send` nor `Sync`).
pub struct BlenderEngine {
    _thread_bound: std::marker::PhantomData<*const ()>,
}

impl BlenderEngine {
    /// Bring Blender up on this thread. Concurrent calls are serialised; a second engine while
    /// one is live, or any engine after one was dropped, is refused with BA_ERR_INVALID_STATE.
    pub fn init(program_path: impl AsRef<Path>, init_gpu: bool) -> Result<Self> {
        let mut life = engine_life();
        let refused = |message: &str| ShimError {
            code: BA_ERR_INVALID_STATE,
            message: message.to_string(),
        };
        match *life {
            EngineLife::Live => {
                return Err(refused(
                    "a BlenderEngine is already live in this process; Blender runs once per process, so share that engine (blender_sys::shared_engine in tests)",
                ));
            }
            EngineLife::ShutDown => {
                return Err(refused(
                    "this process already shut Blender down; it cannot be initialised again in the same process",
                ));
            }
            EngineLife::Fresh => {}
        }
        /* Validate the program path before anything is registered: a path that cannot be a C
         * string has to fail without the Mantaflow driver or the hooks installed. */
        let program = program_path.as_ref().to_string_lossy().into_owned();
        let c_prog = cstr(&program)?;
        /* What this crate expects of the loaded library's ABI: a library built from another header
         * revision must fail here, not corrupt memory later. */
        check_abi_manifest()?;
        let mut fluid = FluidDriverGuard::register();
        cycles::install_hooks();
        /* On failure the guard drops and takes the Mantaflow driver back out, and the hooks come
         * back out here: a failed init must leave nothing of this crate installed, or the startup
         * hook would register Cycles into a Blender that never came up. */
        if let Err(error) = check(unsafe { ba_init(c_prog.as_ptr(), if init_gpu { 1 } else { 0 }) })
        {
            cycles::uninstall_hooks();
            return Err(error);
        }
        fluid.disarm();
        *life = EngineLife::Live;
        // Asked for the GPU, a machine without a usable backend (no Vulkan driver or device) still
        // comes up, GPU-free.
        let gpu = init_gpu && unsafe { ba_gpu_initialized() } != 0;
        GPU_ENABLED.store(gpu, std::sync::atomic::Ordering::Relaxed);
        Ok(Self {
            _thread_bound: std::marker::PhantomData,
        })
    }

    /// Whether this process has the GPU: initialised with it (`init(.., true)`) and a GPU backend
    /// came up.
    ///
    /// A GPU-free process (`false`, the daemon default) must never open a GPU device:
    /// the shim would otherwise bring Vulkan/CUDA up lazily on the first EEVEE/Workbench
    /// render or GPU Cycles device query and hold VRAM until exit.
    pub fn gpu_enabled(&self) -> bool {
        GPU_ENABLED.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn init_default(init_gpu: bool) -> Result<Self> {
        Self::init(loaded_lib_path(), init_gpu)
    }

    pub fn version(&self) -> String {
        unsafe { CStr::from_ptr(ba_version()).to_string_lossy().into_owned() }
    }

    pub fn external_paths_json(&self) -> Result<String> {
        let mut out = std::ptr::null_mut();
        check(unsafe { ba_external_paths_json(&mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    pub fn gpu_info_json(&self) -> Result<String> {
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_gpu_info_json(&mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    /// Give back the GPU memory kept for the next render (the persistent render engine with its
    /// render depsgraph, image GPU textures) and wait until Vulkan has returned it; the scene,
    /// the GPU context and compiled shaders stay. The next render rebuilds what it needs.
    pub fn gpu_release(&self) -> Result<()> {
        check(unsafe { ba_gpu_release() })
    }

    /// Blender's session temp directory (bpy.app.tempdir), which dropping the engine removes.
    pub fn tempdir_session(&self) -> Result<PathBuf> {
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_tempdir_session(&mut out) })?;
        Ok(PathBuf::from(unsafe { take_owned_string(out) }))
    }

    pub fn file_reset(&self, width: i32, height: i32, samples: i32, fps: i32) -> Result<()> {
        check(unsafe { ba_file_reset(width, height, samples, fps) })
    }

    /// Open a .blend; scripts it carries never run.
    pub fn file_open(&self, path: impl AsRef<Path>) -> Result<i32> {
        let c_path = cstr(&path.as_ref().to_string_lossy())?;
        let mut count: i32 = 0;
        check(unsafe { ba_file_open(c_path.as_ptr(), &mut count) })?;
        Ok(count)
    }

    /// Restore the scene from a copy [`Self::file_save_exact`] wrote: every path with native
    /// separators, as Blender loads it, and the file path the copy records (none for a scene
    /// that had no file).
    pub fn file_open_copy(&self, path: impl AsRef<Path>) -> Result<i32> {
        let c_path = cstr(&path.as_ref().to_string_lossy())?;
        let mut count: i32 = 0;
        check(unsafe { ba_file_open_copy(c_path.as_ptr(), &mut count) })?;
        Ok(count)
    }

    /// Write the scene as Blender's save does: its pre-save steps (override operations, edit-mode
    /// data, autopack) run, and data-blocks nothing uses (zero users, no fake user) are left out.
    pub fn file_save(&self, path: impl AsRef<Path>, copy: bool, compress: bool) -> Result<u64> {
        self.write_file(path.as_ref(), copy, compress, false)
    }

    /// Write an exact copy of the live scene, zero-user data-blocks included, nothing changed
    /// before the write and every path as it is, for ba's own restores (snapshots, the pre-run
    /// rollback copy): [`Self::file_open_copy`] gives back what was there.
    pub fn file_save_exact(&self, path: impl AsRef<Path>) -> Result<u64> {
        self.write_file(path.as_ref(), true, false, true)
    }

    /// The bytes [`Self::file_save_exact`] would write at `path`, in memory: no file is written.
    pub fn file_save_exact_bytes(&self, path: impl AsRef<Path>) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.save_exact_to(path.as_ref(), &mut |chunk: &[u8]| {
            bytes.extend_from_slice(chunk)
        })?;
        Ok(bytes)
    }

    /// Capture an exact save, borrowing unchanged bytes from `base` instead of copying them.
    pub fn file_save_exact_against<'a>(
        &self,
        path: impl AsRef<Path>,
        base: &'a [u8],
    ) -> Result<ExactSave<'a>> {
        let mut save = ExactSave::new(base);
        self.save_exact_to(path.as_ref(), &mut |chunk: &[u8]| save.append(chunk))?;
        Ok(save)
    }

    fn save_exact_to<F: FnMut(&[u8])>(&self, path: &Path, write: &mut F) -> Result<()> {
        extern "C" fn sink<F: FnMut(&[u8])>(
            user: *mut libc::c_void,
            data: *const u8,
            len: u64,
        ) -> i32 {
            // SAFETY: the writer and chunk both live through this synchronous call.
            let write = unsafe { &mut *user.cast::<F>() };
            write(unsafe { std::slice::from_raw_parts(data, len as usize) });
            1
        }
        let c_path = cstr(&path.to_string_lossy())?;
        let mut bytes = 0;
        check(unsafe {
            ba_file_save_exact_to(
                c_path.as_ptr(),
                sink::<F>,
                std::ptr::from_mut(write).cast(),
                &mut bytes,
            )
        })
    }

    fn write_file(&self, path: &Path, copy: bool, compress: bool, exact: bool) -> Result<u64> {
        let c_path = cstr(&path.to_string_lossy())?;
        let mut bytes: u64 = 0;
        check(unsafe {
            ba_file_save(
                c_path.as_ptr(),
                if copy { 1 } else { 0 },
                if compress { 1 } else { 0 },
                if exact { 1 } else { 0 },
                &mut bytes,
            )
        })?;
        Ok(bytes)
    }

    /// The .blend path the file reports: bpy.data.filepath itself, the only place it lives
    /// ("" when the scene was never opened from or saved to a file).
    pub fn file_path(&self) -> String {
        self.rna_get_json("data.filepath")
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default()
    }

    /// The .blend path the file reports (bpy.data.filepath), relative paths rebased onto its
    /// folder: a restored copy reports the file it was taken in, which may not be the session's
    /// own any more. None clears it (a scene that was never opened from or saved to a file).
    pub fn file_set_filepath(&self, path: Option<&str>) -> Result<()> {
        let c_path = match path {
            Some(path) => Some(cstr(path)?),
            None => None,
        };
        check(unsafe {
            ba_file_set_filepath(c_path.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()))
        })?;
        Ok(())
    }

    pub fn mesh_upload(
        &self,
        obj_name: &str,
        verts_xyz: &[f32],
        face_verts: &[i32],
        face_sizes: &[i32],
        smooth: bool,
    ) -> Result<()> {
        if !verts_xyz.len().is_multiple_of(3) {
            return Err(ShimError {
                code: BA_ERR_INVALID_ARG,
                message: "verts_xyz length must be a multiple of 3".to_string(),
            });
        }
        let c_name = cstr(obj_name)?;
        check(unsafe {
            ba_mesh_upload(
                c_name.as_ptr(),
                verts_xyz.as_ptr(),
                (verts_xyz.len() / 3) as u32,
                face_verts.as_ptr(),
                face_verts.len() as u32,
                face_sizes.as_ptr(),
                face_sizes.len() as u32,
                if smooth { 1 } else { 0 },
            )
        })
    }

    pub fn rna_get_json(&self, path: &str) -> Result<String> {
        let c_path = cstr(path)?;
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_rna_get_json(c_path.as_ptr(), &mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    pub fn rna_set_f64(&self, path: &str, value: f64) -> Result<()> {
        let c_path = cstr(path)?;
        check(unsafe { ba_rna_set_f64(c_path.as_ptr(), value) })
    }

    pub fn rna_set_i32(&self, path: &str, value: i32) -> Result<()> {
        let c_path = cstr(path)?;
        check(unsafe { ba_rna_set_i32(c_path.as_ptr(), value) })
    }

    pub fn rna_set_bool(&self, path: &str, value: bool) -> Result<()> {
        let c_path = cstr(path)?;
        check(unsafe { ba_rna_set_bool(c_path.as_ptr(), if value { 1 } else { 0 }) })
    }

    pub fn rna_set_str(&self, path: &str, value: &str) -> Result<()> {
        let c_path = cstr(path)?;
        let c_val = cstr(value)?;
        check(unsafe { ba_rna_set_str(c_path.as_ptr(), c_val.as_ptr()) })
    }

    pub fn rna_set_f32_array(&self, path: &str, values: &[f32]) -> Result<()> {
        let c_path = cstr(path)?;
        check(unsafe {
            ba_rna_set_f32_array(c_path.as_ptr(), values.as_ptr(), values.len() as u32)
        })
    }

    pub fn scene_set_frame(&self, frame: i32) -> Result<()> {
        check(unsafe { ba_scene_set_frame(frame) })
    }

    pub fn depsgraph_update(&self) -> Result<()> {
        check(unsafe { ba_depsgraph_update() })
    }

    pub fn scene_inspect_json(&self) -> Result<String> {
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_scene_inspect_json(&mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_frame(
        &self,
        filepath: &str,
        engine: Option<&str>,
        frame: Option<i32>,
        width: i32,
        height: i32,
        samples: i32,
        simplify_subdiv: i32,
    ) -> Result<BaRenderResult> {
        let c_fp = cstr(filepath)?;
        let c_eng = match engine {
            Some(e) => Some(cstr(e)?),
            None => None,
        };
        let opts = BaRenderOpts {
            filepath: c_fp.as_ptr(),
            engine: c_eng.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
            frame: frame.unwrap_or(1),
            use_frame: if frame.is_some() { 1 } else { 0 },
            width,
            height,
            percentage: 100,
            samples,
            simplify_subdiv,
            png_compression: 15,
            write_still: 1,
        };
        let mut res = BaRenderResult::default();
        check(unsafe { ba_render_frame(&opts, &mut res) })?;
        Ok(res)
    }

    /// # Safety
    /// `user_data` must remain valid for the duration of the render if `cb` is `Some`.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn render_anim(
        &self,
        filepath_pattern: &str,
        engine: Option<&str>,
        frame_start: i32,
        frame_end: i32,
        frame_step: i32,
        width: i32,
        height: i32,
        samples: i32,
        simplify_subdiv: i32,
        cb: BaProgressCb,
        user_data: *mut c_void,
    ) -> Result<BaAnimResult> {
        let c_fp = cstr(filepath_pattern)?;
        let c_eng = match engine {
            Some(e) => Some(cstr(e)?),
            None => None,
        };
        let opts = BaAnimOpts {
            filepath_pattern: c_fp.as_ptr(),
            engine: c_eng.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
            frame_start,
            frame_end,
            frame_step,
            width,
            height,
            percentage: 100,
            samples,
            simplify_subdiv,
            png_compression: 15,
        };
        let mut res = BaAnimResult::default();
        check(unsafe { ba_render_anim(&opts, cb, user_data, &mut res) })?;
        Ok(res)
    }

    pub fn render_cancel() {
        unsafe { ba_render_cancel() };
    }

    /// Compile, on a background thread, the Cycles kernels a GPU render of the current scene
    /// will load, into Cycles' own caches; returns at once. Only Metal compiles kernels on first
    /// use; for other devices nothing happens. [`cycles_kernels_state`] reports progress.
    pub fn cycles_warm_kernels(&self) -> Result<()> {
        check(unsafe { ba_cycles_warm_kernels() })
    }

    pub fn cycles_set_device(&self, device_type: &str) -> Result<String> {
        let c_dev = cstr(device_type)?;
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_cycles_set_device(c_dev.as_ptr(), &mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    /// The Cycles device chosen in this process as JSON: `override` (set by
    /// [`Self::cycles_set_device`], "" when none) and the add-on preference
    /// `compute_device_type` ("NONE" = CPU).
    pub fn cycles_get_device(&self) -> Result<String> {
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_cycles_get_device(&mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    /// The lib's Python state and the operators the shim refuses, as JSON: {"interpreter": false
    /// (this lib has no Python interpreter), "refused": the registered native operators whose work
    /// is running Python}.
    pub fn op_refused_json(&self) -> Result<String> {
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_op_refused_json(&mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    pub fn op_poll(&self, op_idname: &str) -> Result<bool> {
        let c_op = cstr(op_idname)?;
        let mut can_run: i32 = 0;
        check(unsafe { ba_op_poll(c_op.as_ptr(), &mut can_run) })?;
        Ok(can_run != 0)
    }

    pub fn custom_props_op_json(&self, op: &str, obj: &str, payload: &str) -> Result<String> {
        let c_op = cstr(op)?;
        let c_obj = cstr(obj)?;
        let c_p = cstr(payload)?;
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe {
            ba_custom_props_op_json(c_op.as_ptr(), c_obj.as_ptr(), c_p.as_ptr(), &mut out)
        })?;
        Ok(unsafe { take_owned_string(out) })
    }

    pub fn rna_set_any_json(&self, path: &str, value_json: &str) -> Result<String> {
        let c_path = cstr(path)?;
        let c_val = cstr(value_json)?;
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_rna_set_any_json(c_path.as_ptr(), c_val.as_ptr(), &mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    pub fn mesh_set_smooth(&self, obj: &str, smooth: bool) -> Result<()> {
        let c_obj = cstr(obj)?;
        check(unsafe { ba_mesh_set_smooth(c_obj.as_ptr(), if smooth { 1 } else { 0 }) })
    }

    pub fn bmesh_ops_json(&self, obj: &str, ops_json: &str) -> Result<String> {
        let c_obj = cstr(obj)?;
        let c_ops = cstr(ops_json)?;
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_bmesh_ops_json(c_obj.as_ptr(), c_ops.as_ptr(), &mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    /// Rig ops: armature_create, bones (one edit pass), bones_inspect, vgroup_list/remove/clear.
    pub fn rig_op_json(&self, op: &str, payload: &str) -> Result<String> {
        let c_op = cstr(op)?;
        let c_p = cstr(payload)?;
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_rig_op_json(c_op.as_ptr(), c_p.as_ptr(), &mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    /// Assign weights to a vertex group (created when missing); returns how many vertices hold
    /// the group afterwards among those given. Empty `indices`: one weight per vertex, 0
    /// unassigns. `mode`: 0 replace, 1 add, 2 subtract.
    pub fn vertex_group_assign(
        &self,
        object: &str,
        group: &str,
        indices: &[i32],
        weights: &[f32],
        mode: i32,
    ) -> Result<i32> {
        let c_obj = cstr(object)?;
        let c_group = cstr(group)?;
        let mut assigned = 0;
        check(unsafe {
            ba_vertex_group_assign(
                c_obj.as_ptr(),
                c_group.as_ptr(),
                indices.as_ptr(),
                indices.len() as u32,
                weights.as_ptr(),
                weights.len() as u32,
                mode,
                &mut assigned,
            )
        })?;
        Ok(assigned)
    }

    /// One weight per vertex of a vertex group, 0 where unassigned.
    pub fn vertex_group_weights(
        &self,
        object: &str,
        group: &str,
        vertices: usize,
    ) -> Result<Vec<f32>> {
        let c_obj = cstr(object)?;
        let c_group = cstr(group)?;
        let mut out = vec![0.0f32; vertices];
        check(unsafe {
            ba_vertex_group_weights(
                c_obj.as_ptr(),
                c_group.as_ptr(),
                out.as_mut_ptr(),
                vertices as u32,
            )
        })?;
        Ok(out)
    }

    pub fn node_tree_op_json(&self, op: &str, payload: &str) -> Result<String> {
        let c_op = cstr(op)?;
        let c_p = cstr(payload)?;
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_node_tree_op_json(c_op.as_ptr(), c_p.as_ptr(), &mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    pub fn anim_op_json(&self, op: &str, payload: &str) -> Result<String> {
        let c_op = cstr(op)?;
        let c_p = cstr(payload)?;
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_anim_op_json(c_op.as_ptr(), c_p.as_ptr(), &mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    pub fn inspect_op_json(&self, op: &str, payload: &str) -> Result<String> {
        let c_op = cstr(op)?;
        let c_p = cstr(payload)?;
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_inspect_op_json(c_op.as_ptr(), c_p.as_ptr(), &mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    pub fn oracle_introspect_json(&self, request: &str) -> Result<String> {
        let c_req = cstr(request)?;
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_oracle_introspect_json(c_req.as_ptr(), &mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    /// # Safety
    /// `user_data` must remain valid for the duration of the render if `cb` is `Some`.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn render_frames(
        &self,
        filepath_pattern: &str,
        engine: Option<&str>,
        frames: &[i32],
        width: i32,
        height: i32,
        samples: i32,
        simplify_subdiv: i32,
        cb: BaProgressCb,
        user_data: *mut c_void,
    ) -> Result<BaAnimResult> {
        let c_fp = cstr(filepath_pattern)?;
        let c_eng = match engine {
            Some(e) => Some(cstr(e)?),
            None => None,
        };
        let opts = BaAnimOpts {
            filepath_pattern: c_fp.as_ptr(),
            engine: c_eng.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
            frame_start: *frames.first().unwrap_or(&1),
            frame_end: *frames.last().unwrap_or(&1),
            frame_step: 1,
            width,
            height,
            percentage: 100,
            samples,
            simplify_subdiv,
            png_compression: 15,
        };
        let mut res = BaAnimResult::default();
        check(unsafe {
            ba_render_frames(
                &opts,
                frames.as_ptr(),
                frames.len() as u32,
                cb,
                user_data,
                &mut res,
            )
        })?;
        Ok(res)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_result_pixels(
        &self,
        engine: Option<&str>,
        frame: Option<i32>,
        width: i32,
        height: i32,
        samples: i32,
        simplify_subdiv: i32,
    ) -> Result<(Vec<u8>, BaRenderResult)> {
        let c_eng = match engine {
            Some(e) => Some(cstr(e)?),
            None => None,
        };
        let opts = BaRenderOpts {
            filepath: std::ptr::null(),
            engine: c_eng.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
            frame: frame.unwrap_or(1),
            use_frame: if frame.is_some() { 1 } else { 0 },
            width,
            height,
            percentage: 100,
            samples,
            simplify_subdiv,
            png_compression: 0,
            write_still: 0,
        };
        let mut res = BaRenderResult::default();
        check(unsafe { ba_render_frame(&opts, &mut res) })?;
        let (data, width, height) = self.render_result_rgba()?;
        res.width = width;
        res.height = height;
        Ok((data, res))
    }

    /// `frames` rendered as one render (one setup, persistent data across them), each frame's
    /// top-down 8-bit RGBA, colour-managed as [`Self::render_result_rgba`] gives it, handed to
    /// `on_frame(frame, rgba, width, height)` instead of written: the scene's output path, format
    /// and colour settings are never touched.
    #[allow(clippy::too_many_arguments)]
    pub fn render_frames_rgba(
        &self,
        engine: Option<&str>,
        frames: &[i32],
        width: i32,
        height: i32,
        samples: i32,
        simplify_subdiv: i32,
        on_frame: &mut FrameSink<'_>,
    ) -> Result<BaAnimResult> {
        unsafe extern "C" fn trampoline(
            frame: i32,
            rgba: *const u8,
            width: i32,
            height: i32,
            user_data: *mut c_void,
        ) {
            // SAFETY: user_data is the `&mut &mut dyn FnMut` below, alive for the whole call; the
            // shim passes width * height * 4 bytes valid for this call.
            let on_frame = unsafe { &mut *(user_data as *mut &mut FrameSink<'_>) };
            let len = (width.max(0) as usize) * (height.max(0) as usize) * 4;
            let pixels = if rgba.is_null() {
                &[][..]
            } else {
                unsafe { std::slice::from_raw_parts(rgba, len) }
            };
            on_frame(frame, pixels, width, height);
        }
        let c_eng = match engine {
            Some(e) => Some(cstr(e)?),
            None => None,
        };
        let opts = BaAnimOpts {
            filepath_pattern: std::ptr::null(),
            engine: c_eng.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
            frame_start: *frames.first().unwrap_or(&1),
            frame_end: *frames.last().unwrap_or(&1),
            frame_step: 1,
            width,
            height,
            percentage: 100,
            samples,
            simplify_subdiv,
            png_compression: -1,
        };
        let mut res = BaAnimResult::default();
        let mut on_frame = on_frame;
        check(unsafe {
            ba_render_frames_rgba(
                &opts,
                frames.as_ptr(),
                frames.len() as u32,
                Some(trampoline),
                &mut on_frame as *mut &mut FrameSink<'_> as *mut c_void,
                &mut res,
            )
        })?;
        Ok(res)
    }

    /// The last render's result as top-down 8-bit RGBA with its width and height, colour-managed
    /// as Blender saves a still (the scene's view settings and color_mode); renders nothing.
    pub fn render_result_rgba(&self) -> Result<(Vec<u8>, i32, i32)> {
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len: u32 = 0;
        let (mut width, mut height) = (0, 0);
        check(unsafe { ba_render_result_rgba(&mut ptr, &mut len, &mut width, &mut height) })?;
        let data = if ptr.is_null() || len == 0 {
            Vec::new()
        } else {
            let slice = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
            let vec = slice.to_vec();
            unsafe { ba_free_bytes(ptr) };
            vec
        };
        Ok((data, width, height))
    }

    pub fn op_call_json(
        &self,
        op: &str,
        args: &str,
        override_json: Option<&str>,
    ) -> Result<String> {
        let c_op = cstr(op)?;
        let c_args = cstr(args)?;
        let c_ov = match override_json {
            Some(s) => Some(cstr(s)?),
            None => None,
        };
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe {
            ba_op_call_json(
                c_op.as_ptr(),
                c_args.as_ptr(),
                c_ov.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
                &mut out,
            )
        })?;
        Ok(unsafe { take_owned_string(out) })
    }

    pub fn bake_op_json(&self, op: &str, payload: &str) -> Result<String> {
        let c_op = cstr(op)?;
        let c_p = cstr(payload)?;
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_bake_op_json(c_op.as_ptr(), c_p.as_ptr(), &mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    pub fn asset_io_json(&self, op: &str, payload: &str) -> Result<String> {
        let c_op = cstr(op)?;
        let c_p = cstr(payload)?;
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_asset_io_json(c_op.as_ptr(), c_p.as_ptr(), &mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    /// Image.save_render of bpy.data.images[`image`] to `path`, with the scene's file format set
    /// to `file_format` ("PNG", "OPEN_EXR", "JPEG", "WEBP", "TIFF") first.
    pub fn image_save(&self, image: &str, path: &Path, file_format: &str) -> Result<()> {
        let c_image = cstr(image)?;
        let c_path = cstr(&path.to_string_lossy())?;
        let c_format = cstr(file_format)?;
        check(unsafe { ba_image_save(c_image.as_ptr(), c_path.as_ptr(), c_format.as_ptr()) })
    }

    /// Library .blend access: op "list" (contents of a .blend) and "load" (append/link).
    pub fn library_json(&self, op: &str, payload: &str) -> Result<String> {
        let c_op = cstr(op)?;
        let c_p = cstr(payload)?;
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_library_json(c_op.as_ptr(), c_p.as_ptr(), &mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    /* --- ABI manifest and file generation -------------------------------------------- */

    /// The library's ABI manifest as JSON (see ABI_VERSION). The same document is checked against
    /// this crate at init; this accessor is for diagnostics.
    pub fn abi_manifest(&self) -> std::result::Result<serde_json::Value, String> {
        let mut out: *mut c_char = std::ptr::null_mut();
        check_msg(unsafe { ba_abi_manifest(&mut out) })?;
        let raw = unsafe { take_owned_string(out) };
        serde_json::from_str(&raw).map_err(|err| format!("ABI manifest is not JSON: {err}: {raw}"))
    }

    /// The library's declared ABI revision.
    pub fn abi_version(&self) -> u32 {
        unsafe { ba_abi_version() }
    }

    /// The process's file generation: it changes whenever the main database is replaced (a file
    /// open or reset), so a handle captured before an operation can be checked afterwards.
    pub fn file_generation(&self) -> u64 {
        unsafe { ba_file_generation() }
    }

    /* --- Scoped library and edit-mesh work ------------------------------------------- */

    /// Write one action, and what it needs, to a .blend library, as the pose library does: a
    /// scoped partial write, not a copy of the whole session.
    pub fn library_write_action(
        &self,
        action_name: &str,
        filepath: &str,
    ) -> std::result::Result<(), String> {
        let c_action = cstr_msg(action_name)?;
        let c_path = cstr_msg(filepath)?;
        check_msg(unsafe { ba_library_write_action(c_action.as_ptr(), c_path.as_ptr()) })
    }

    /// The action names of a .blend library as a JSON array, without appending anything.
    pub fn library_read_action_names(
        &self,
        filepath: &str,
    ) -> std::result::Result<serde_json::Value, String> {
        let c_path = cstr_msg(filepath)?;
        let mut out: *mut c_char = std::ptr::null_mut();
        check_msg(unsafe { ba_library_read_action_names(c_path.as_ptr(), &mut out) })?;
        let raw = unsafe { take_owned_string(out) };
        serde_json::from_str(&raw).map_err(|err| format!("action names are not JSON: {err}: {raw}"))
    }

    /// Append one action of a .blend library to the session. Returns the name it got, which
    /// differs from the request when that name is already taken.
    pub fn library_append_single_action(
        &self,
        filepath: &str,
        action_name: &str,
    ) -> std::result::Result<String, String> {
        let c_path = cstr_msg(filepath)?;
        let c_action = cstr_msg(action_name)?;
        let mut out: *mut c_char = std::ptr::null_mut();
        check_msg(unsafe {
            ba_library_append_single_action(c_path.as_ptr(), c_action.as_ptr(), &mut out)
        })?;
        Ok(unsafe { take_owned_string(out) })
    }

    /// Step an object's edit-mesh selection history (mesh.select_next_item and
    /// mesh.select_prev_item). Returns whether a step happened: at the ends of the history it
    /// does not move.
    pub fn bmesh_select_history_step(
        &self,
        obj_name: &str,
        is_next: bool,
    ) -> std::result::Result<bool, String> {
        let c_obj = cstr_msg(obj_name)?;
        let mut moved = 0i32;
        check_msg(unsafe {
            ba_bmesh_select_history_step(c_obj.as_ptr(), i32::from(is_next), &mut moved)
        })?;
        Ok(moved != 0)
    }

    /// Repair invalid UTF-8 in string fields of the file's data. Returns how many fields changed
    /// and the JSON report of them.
    pub fn blend_strings_utf8_validate(
        &self,
    ) -> std::result::Result<(i32, serde_json::Value), String> {
        let mut changed = 0i32;
        let mut out: *mut c_char = std::ptr::null_mut();
        check_msg(unsafe { ba_blend_strings_utf8_validate(&mut changed, &mut out) })?;
        let raw = unsafe { take_owned_string(out) };
        let report = serde_json::from_str(&raw)
            .map_err(|err| format!("UTF-8 repair report is not JSON: {err}: {raw}"))?;
        Ok((changed, report))
    }

    /// Set one ID property with an explicit type, instead of writing a temporary half-value to
    /// make Blender guess it: type_tag is "int", "float", "string", "bool", "int[]" or "float[]",
    /// and value_json holds the value.
    pub fn rna_idprop_set_typed(
        &self,
        handle: u64,
        prop_name: &str,
        type_tag: &str,
        value_json: &str,
    ) -> std::result::Result<(), String> {
        let c_name = cstr_msg(prop_name)?;
        let c_tag = cstr_msg(type_tag)?;
        let c_value = cstr_msg(value_json)?;
        check_msg(unsafe {
            ba_rna_idprop_set_typed(handle, c_name.as_ptr(), c_tag.as_ptr(), c_value.as_ptr())
        })
    }

    /* --- Cycles offline denoise and merge -------------------------------------------- */

    /// Denoise one rendered image, or a frame range of a sequence (a frame tag in the paths is
    /// substituted, as render.frame_path does; pass the same frame for both to denoise the one
    /// file). radius, strength, feature_strength and relative_pca must be neutral: this build's
    /// denoisers take no such tuning, and anything else is an explicit error rather than a
    /// silently ignored option.
    #[allow(clippy::too_many_arguments)]
    pub fn ccl_denoise(
        &self,
        input_filepath: &str,
        output_filepath: &str,
        frame_start: i32,
        frame_end: i32,
        radius: i32,
        strength: f32,
        feature_strength: f32,
        relative_pca: bool,
    ) -> std::result::Result<(), String> {
        let c_in = cstr_msg(input_filepath)?;
        let c_out = cstr_msg(output_filepath)?;
        let mut err: *mut c_char = std::ptr::null_mut();
        let rc = unsafe {
            cycles::ffi::ba_ccl_denoise(
                std::ptr::null_mut(),
                c_in.as_ptr(),
                c_out.as_ptr(),
                frame_start,
                frame_end,
                radius,
                strength,
                feature_strength,
                i32::from(relative_pca),
                &mut err,
            )
        };
        ccl_result(rc, err)
    }

    /// Merge multi-layer OpenEXR renders of different sample ranges into one image.
    pub fn ccl_merge(
        &self,
        input_filepaths: &[String],
        output_filepath: &str,
    ) -> std::result::Result<(), String> {
        if input_filepaths.is_empty() {
            return Err("merge: no input images".to_string());
        }
        let inputs = input_filepaths
            .iter()
            .map(|path| cstr_msg(path))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let pointers = inputs.iter().map(|path| path.as_ptr()).collect::<Vec<_>>();
        let c_out = cstr_msg(output_filepath)?;
        let mut err: *mut c_char = std::ptr::null_mut();
        let rc = unsafe {
            cycles::ffi::ba_ccl_merge(
                pointers.as_ptr(),
                pointers.len() as i32,
                c_out.as_ptr(),
                &mut err,
            )
        };
        ccl_result(rc, err)
    }

    /* --- Freestyle script permission -------------------------------------------------- */

    /// Allow or refuse style scripts that come from the file being rendered (Freestyle style
    /// modules). Off by default: a file's styles are untrusted code.
    pub fn freestyle_set_allow_scripts(&self, allow: bool) {
        unsafe { freestyle::ba_freestyle_set_allow_scripts(i32::from(allow)) };
    }

    /// Whether file-provided Freestyle style scripts may run.
    pub fn freestyle_get_allow_scripts(&self) -> bool {
        unsafe { freestyle::ba_freestyle_get_allow_scripts() != 0 }
    }
}

impl Drop for BlenderEngine {
    fn drop(&mut self) {
        let mut life = engine_life();
        unsafe { ba_shutdown() };
        ba_fluid::unregister();
        *life = EngineLife::ShutDown;
    }
}

/// Compile an OSL shader file to `.oso` bytecode via Cycles' OSL compiler.
pub fn cycles_osl_compile(input: &Path, output: &Path) -> Result<bool> {
    let c_in = cstr(&input.to_string_lossy())?;
    let c_out = cstr(&output.to_string_lossy())?;
    Ok(unsafe { cycles::ffi::ba_ccl_osl_compile(c_in.as_ptr(), c_out.as_ptr()) } != 0)
}

/// The background Cycles kernel warm-up ([`BlenderEngine::cycles_warm_kernels`]): "none" (no
/// warm-up: a GPU-free session, or a device with no kernels to compile), "compiling", "ready" or
/// "failed". Readable from any thread.
pub fn cycles_kernels_state() -> &'static str {
    let state = unsafe { ba_cycles_kernels_state() };
    if state.is_null() {
        return "none";
    }
    unsafe { CStr::from_ptr(state) }.to_str().unwrap_or("none")
}

/// Run `f` with this process's shared engine, for test binaries whose tests run in parallel:
/// one engine, created by the first call and kept by one thread for the rest of the process,
/// so Blender keeps the thread it was initialised on and calls run one at a time. A panic in
/// `f` resumes on the caller.
///
/// The engine is never shut down: Blender's teardown cannot run from an exit handler, because
/// it frees static data that exit() may already have destroyed (statics Blender creates lazily
/// register their destructors after any handler registered before them). At exit only the
/// session temp directory, which the teardown would remove, is removed. So it is GPU-free: a
/// GPU engine left to exit keeps GHOST's Vulkan instance, a static whose destructor then frees
/// device memory through a driver exit has already finalised (SIGSEGV). A GPU test owns its
/// engine ([`BlenderEngine::init_default`]`(true)`) and drops it before the process ends.
pub fn shared_engine<R, F>(f: F) -> R
where
    R: Send + 'static,
    F: FnOnce(&BlenderEngine) -> R + Send + 'static,
{
    use std::sync::OnceLock;
    use std::sync::mpsc::{self, Sender};
    type Task = Box<dyn FnOnce(&BlenderEngine) + Send>;
    type Shared = std::result::Result<(Sender<Task>, PathBuf), String>;
    static SHARED: OnceLock<Shared> = OnceLock::new();

    extern "C" fn remove_tempdir_at_exit() {
        if let Some(Ok((_, tempdir))) = SHARED.get() {
            let _ = std::fs::remove_dir_all(tempdir);
        }
    }

    let shared = SHARED.get_or_init(|| {
        let (tasks, queue) = mpsc::channel::<Task>();
        let (ready, started) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("blender".into())
            .spawn(move || {
                match BlenderEngine::init_default(false)
                    .and_then(|engine| Ok((engine.tempdir_session()?, engine)))
                {
                    Ok((tempdir, engine)) => {
                        let _ = ready.send(Ok(tempdir));
                        for task in queue {
                            task(&engine);
                        }
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error.to_string()));
                    }
                }
            });
        match spawned.map_err(|e| e.to_string()).and_then(|_| {
            started
                .recv()
                .unwrap_or_else(|_| Err("the engine thread ended".into()))
        }) {
            Ok(tempdir) => {
                unsafe { libc::atexit(remove_tempdir_at_exit) };
                Ok((tasks, tempdir))
            }
            Err(error) => Err(format!("shared engine: ba_init failed: {error}")),
        }
    });
    let (tasks, _) = match shared {
        Ok(shared) => shared,
        Err(error) => panic!("{error}"),
    };
    let (reply, answer) = mpsc::channel();
    tasks
        .send(Box::new(move |engine: &BlenderEngine| {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(engine)));
            let _ = reply.send(outcome);
        }))
        .expect("the shared engine thread is gone");
    match answer.recv().expect("the shared engine thread is gone") {
        Ok(value) => value,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

/// A movie for ba_movie_begin (ba_shim.h): Blender's movie writer as stock sets it up for FFMPEG
/// output, an MP4 of H.264 at CRF 20 with the audio file as AAC.
#[repr(C)]
pub struct BaMovieOpts {
    pub filepath: *const c_char,
    pub width: i32,
    pub height: i32,
    pub fps: i32,
    pub fps_base: f32,
    pub frame_count: i32,
    pub audio_path: *const c_char,
}

/// The movie writer (ba_movie_*): one movie at a time, given its frames from image files or, while
/// it is open, from each frame ba_render_anim renders.
pub mod movie {
    use super::{
        BaMovieOpts, Result, ba_movie_append_files, ba_movie_begin, ba_movie_end, check, cstr,
    };
    use std::path::Path;

    /// Opens the movie at `path`; `fps / fps_base` frames per second, as scene.render.
    pub fn begin(
        path: &Path,
        [width, height]: [i32; 2],
        (fps, fps_base): (i32, f32),
        frame_count: i32,
        audio: Option<&Path>,
    ) -> Result<()> {
        let path = cstr(&path.to_string_lossy())?;
        let audio = audio.map(|a| cstr(&a.to_string_lossy())).transpose()?;
        let opts = BaMovieOpts {
            filepath: path.as_ptr(),
            width,
            height,
            fps,
            fps_base,
            frame_count,
            audio_path: audio.as_ref().map_or(std::ptr::null(), |a| a.as_ptr()),
        };
        check(unsafe { ba_movie_begin(&opts) })
    }

    /// Appends the image files as the next frames, in order (the library decodes them in
    /// parallel).
    pub fn append_files(images: &[impl AsRef<Path>]) -> Result<()> {
        let images = images
            .iter()
            .map(|image| cstr(&image.as_ref().to_string_lossy()))
            .collect::<Result<Vec<_>>>()?;
        let pointers: Vec<*const libc::c_char> = images.iter().map(|c| c.as_ptr()).collect();
        check(unsafe { ba_movie_append_files(pointers.as_ptr(), pointers.len() as i32) })
    }

    /// Closes the movie (an error when it did not get all its frames) and returns the
    /// milliseconds spent encoding it.
    pub fn end() -> Result<f64> {
        let mut encode_ms = 0.0;
        check(unsafe { ba_movie_end(&mut encode_ms) })?;
        Ok(encode_ms)
    }
}

/// bpy.app: the shim computes its values as bpy_app*.cc does, without Python. A refused write
/// or call fails with the message "<Python exception type>: <message>".
pub mod app {
    use super::{
        Result, ba_app_is_job_running, ba_app_json, ba_app_memory_usage_undo, ba_app_set, check,
        cstr, take_owned_string,
    };
    use libc::{c_char, c_int};

    /// Every member that is a value, read now, as a JSON object.
    pub fn values_json() -> Result<String> {
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_app_json(&mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    /// Sets a writable member (debug flags, debug_value, use_*) to a JSON value.
    pub fn set(name: &str, value_json: &str) -> Result<()> {
        let (name, value) = (cstr(name)?, cstr(value_json)?);
        check(unsafe { ba_app_set(name.as_ptr(), value.as_ptr()) })
    }

    /// bpy.app.is_job_running(job_type).
    pub fn is_job_running(job_type: &str) -> Result<bool> {
        let job_type = cstr(job_type)?;
        let mut running: c_int = 0;
        check(unsafe { ba_app_is_job_running(job_type.as_ptr(), &mut running) })?;
        Ok(running != 0)
    }

    /// bpy.app.memory_usage_undo().
    pub fn memory_usage_undo() -> Result<u64> {
        let mut bytes = 0;
        check(unsafe { ba_app_memory_usage_undo(&mut bytes) })?;
        Ok(bytes)
    }
}

/// Handle-based RNA access for scripts (ba_shim_rna.cc): bpy's layer without Python. Free
/// functions rather than [BlenderEngine] methods, because a script's host functions cannot
/// borrow the engine; like every shim call they must run on the engine's thread, between
/// [rna::begin] and [rna::end].
pub mod rna {
    use super::{BA_ERR_INVALID_ARG, Result, ShimError, check, take_owned_string};
    use libc::{c_char, c_int, c_void};
    use std::ffi::{CStr, CString};

    pub const UNSET: i32 = -1;
    pub const NONE: i32 = 0;
    pub const BOOL: i32 = 1;
    pub const NUMBER: i32 = 2;
    pub const STRING: i32 = 3;
    pub const FLAGS: i32 = 4;
    pub const HANDLE: i32 = 5;
    pub const ARRAY: i32 = 6;
    pub const BOOL_ARRAY: i32 = 7;
    pub const TUPLE: i32 = 8;

    /// A value crossing the RNA ABI. Strings and arrays the shim returns stay valid until the
    /// next rna call; ones passed in must outlive the call.
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct Value {
        pub tag: i32,
        pub len: i32,
        pub num: f64,
        pub str_: *const c_char,
        pub arr: *const f64,
    }

    impl Default for Value {
        fn default() -> Self {
            Self {
                tag: NONE,
                len: 0,
                num: 0.0,
                str_: std::ptr::null(),
                arr: std::ptr::null(),
            }
        }
    }

    impl Value {
        pub fn number(tag: i32, num: f64) -> Self {
            Self {
                tag,
                num,
                ..Self::default()
            }
        }

        /// A STRING or FLAGS value of text, which must outlive the call it is passed to.
        pub fn text_of(tag: i32, text: &CStr) -> Self {
            Self {
                tag,
                len: text.count_bytes() as i32,
                str_: text.as_ptr(),
                ..Self::default()
            }
        }

        /// An ARRAY value of numbers, which must outlive the call it is passed to.
        pub fn array_of(numbers: &[f64]) -> Self {
            Self {
                tag: ARRAY,
                len: numbers.len() as i32,
                arr: numbers.as_ptr(),
                ..Self::default()
            }
        }

        /// The text of a STRING or FLAGS value the shim returned (until the next rna call).
        pub fn text(&self) -> std::borrow::Cow<'_, str> {
            if self.str_.is_null() {
                return "".into();
            }
            // SAFETY: the shim keeps len bytes at str_ until the next rna call.
            let bytes =
                unsafe { std::slice::from_raw_parts(self.str_.cast::<u8>(), self.len as usize) };
            String::from_utf8_lossy(bytes)
        }

        /// The numbers of an ARRAY or BOOL_ARRAY value the shim returned (until the next rna
        /// call).
        pub fn numbers(&self) -> &[f64] {
            if self.arr.is_null() {
                return &[];
            }
            // SAFETY: the shim keeps len doubles at arr until the next rna call.
            unsafe { std::slice::from_raw_parts(self.arr, self.len as usize) }
        }
    }

    // The library's ba_rna_* functions (ba_shim.h), linked like every other ba_* function.
    unsafe extern "C" {
        fn ba_rna_begin() -> c_int;
        fn ba_rna_end(out_mutated: *mut i32) -> c_int;
        fn ba_rna_invalidate(scene_changed: i32) -> c_int;
        fn ba_rna_root(root: i32, out_handle: *mut f64) -> c_int;
        fn ba_rna_type_json(type_id: u32, out_json: *mut *const c_char) -> c_int;
        fn ba_rna_get(handle: u64, prop: u32, out: *mut Value) -> c_int;
        fn ba_rna_get_index(handle: u64, prop: u32, index: i32, out: *mut f64) -> c_int;
        fn ba_rna_plan_location(
            handle: u64,
            prop: u32,
            index: i32,
            value: *const Value,
            xyz: *mut f32,
            changed_name: *mut *const c_char,
        ) -> c_int;
        fn ba_rna_set(handle: u64, prop: u32, index: i32, value: *const Value) -> c_int;
        fn ba_rna_coll_len(handle: u64, out_len: *mut i32) -> c_int;
        fn ba_rna_coll_get(
            handle: u64,
            index: i32,
            name: *const c_char,
            out_handle: *mut f64,
        ) -> c_int;
        fn ba_rna_coll_set_item(handle: u64, index: i32, value: *const Value) -> c_int;
        fn ba_rna_coll_add(handle: u64, out_item: *mut f64) -> c_int;
        fn ba_rna_coll_remove(handle: u64, index: i32) -> c_int;
        fn ba_rna_coll_move(handle: u64, old_index: i32, new_index: i32) -> c_int;
        fn ba_rna_coll_clear(handle: u64) -> c_int;
        fn ba_rna_coll_items(handle: u64, out_items: *mut *const f64, out_len: *mut i32) -> c_int;
        fn ba_rna_call(
            handle: u64,
            func: u32,
            args: *const Value,
            num_args: u32,
            out: *mut Value,
        ) -> c_int;
        fn ba_rna_foreach(
            handle: u64,
            attr: *const c_char,
            set: i32,
            buf: *mut c_void,
            raw_type: i32,
            count: u32,
        ) -> c_int;
        fn ba_rna_prop_len(handle: u64, prop: u32, out_len: *mut u32) -> c_int;
        fn ba_rna_prop_foreach(
            handle: u64,
            prop: u32,
            set: i32,
            buf: *mut c_void,
            raw_type: i32,
            count: u32,
        ) -> c_int;
        fn ba_rna_orphans_purge(
            do_local_ids: i32,
            do_linked_ids: i32,
            do_recursive: i32,
            out_removed: *mut u32,
        ) -> c_int;
        fn ba_rna_keyframe_insert(
            handle: u64,
            data_path: *const c_char,
            index: i32,
            frame: f64,
            use_frame: i32,
        ) -> c_int;
        fn ba_rna_tuple_data(out_len: *mut u32) -> *const Value;
        fn ba_rna_id_data(handle: u64, out: *mut Value) -> c_int;
        fn ba_rna_socket_links(handle: u64, out: *mut Value) -> c_int;
        fn ba_rna_driver_add(
            handle: u64,
            data_path: *const c_char,
            index: i32,
            out: *mut Value,
        ) -> c_int;
        fn ba_rna_driver_remove(
            handle: u64,
            data_path: *const c_char,
            index: i32,
            out_removed: *mut i32,
        ) -> c_int;
        fn ba_rna_keyframe_delete(
            handle: u64,
            data_path: *const c_char,
            index: i32,
            frame: f64,
            use_frame: i32,
            out_deleted: *mut i32,
        ) -> c_int;
        fn ba_rna_idprop_ui_update(
            handle: u64,
            key: *const c_char,
            spec_json: *const c_char,
        ) -> c_int;
        fn ba_rna_idprop_ui_get(
            handle: u64,
            key: *const c_char,
            out_json: *mut *mut c_char,
        ) -> c_int;
        fn ba_rna_idprop_ui_clear(handle: u64, key: *const c_char) -> c_int;
        fn ba_rna_is_property_set(
            handle: u64,
            prop_name: *const c_char,
            out_is_set: *mut i32,
        ) -> c_int;
        fn ba_rna_is_property_overridable_library(
            handle: u64,
            prop_name: *const c_char,
            out_overridable: *mut i32,
        ) -> c_int;
        fn ba_rna_property_overridable_library_set(
            handle: u64,
            prop_name: *const c_char,
            overridable: i32,
            out_set: *mut i32,
        ) -> c_int;
        fn ba_rna_path_from_id(
            handle: u64,
            prop_name: *const c_char,
            out_path: *mut *mut c_char,
        ) -> c_int;
        fn ba_rna_path_resolve(
            handle: u64,
            path: *const c_char,
            coerce: i32,
            out: *mut Value,
        ) -> c_int;
        fn ba_rna_animated_writes(out_json: *mut *mut c_char) -> c_int;
        fn ba_rna_clobbered_keys(out_json: *mut *mut c_char) -> c_int;
        fn ba_rna_idprop_get(handle: u64, key: *const c_char, out: *mut Value) -> c_int;
        fn ba_rna_idprop_set(handle: u64, key: *const c_char, value: *const Value) -> c_int;
        fn ba_rna_idprop_keys(handle: u64, out_json: *mut *const c_char) -> c_int;
        fn ba_rna_idprop_remove(handle: u64, key: *const c_char) -> c_int;
        fn ba_rna_error_code() -> *const c_char;
    }

    /// The ID property key of a struct (NONE when it has none).
    pub fn idprop_get(h: f64, key: &str) -> Result<Value> {
        let key = cstring(key)?;
        let mut out = Value::default();
        check(unsafe { ba_rna_idprop_get(handle(h), key.as_ptr(), &mut out) })?;
        Ok(out)
    }

    /// Set, or with NONE remove, the ID property key of a struct.
    pub fn idprop_set(h: f64, key: &str, value: &Value) -> Result<()> {
        let key = cstring(key)?;
        check(unsafe { ba_rna_idprop_set(handle(h), key.as_ptr(), value) })
    }

    /// Remove a struct's ID property (bpy_struct.pop); NOT_FOUND, changing nothing, when missing.
    pub fn idprop_remove(h: f64, key: &str) -> Result<()> {
        let key = cstring(key)?;
        check(unsafe { ba_rna_idprop_remove(handle(h), key.as_ptr()) })
    }

    /// The names of a struct's ID properties, as a JSON array.
    pub fn idprop_keys(h: f64) -> Result<String> {
        let mut out: *const c_char = std::ptr::null();
        check(unsafe { ba_rna_idprop_keys(handle(h), &mut out) })?;
        Ok(unsafe { CStr::from_ptr(out) }
            .to_string_lossy()
            .into_owned())
    }

    /// The kind of the last failure (RNA_REMOVED, RNA_READ_ONLY, RNA_TYPE, RNA_CALL, RNA_DENIED,
    /// RNA_THREAD, RNA_INVALID).
    pub fn error_code() -> String {
        unsafe { CStr::from_ptr(ba_rna_error_code()) }
            .to_string_lossy()
            .into_owned()
    }

    /// Encoded handles are handle * 65536 + type id.
    fn handle(encoded: f64) -> u64 {
        if !encoded.is_finite() || encoded < 0.0 || encoded >= ((u64::MAX - 1) as f64) {
            return u64::MAX;
        }
        (encoded / 65536.0) as u64
    }

    fn cstring(s: &str) -> Result<CString> {
        CString::new(s).map_err(|e| ShimError {
            code: BA_ERR_INVALID_ARG,
            message: e.to_string(),
        })
    }

    /// Start a script's handle table.
    pub fn begin() -> Result<()> {
        check(unsafe { ba_rna_begin() })
    }

    /// Drop the handle table; whether RNA writes happened (the scene is then marked changed).
    pub fn end() -> bool {
        let mut mutated = 0;
        unsafe { ba_rna_end(&mut mutated) };
        mutated != 0
    }

    /// Whether RNA writes happened since the last call (the scene is then marked changed). With
    /// scene_changed, something outside the binding changed the scene: every handle is checked
    /// again before its next use.
    pub fn sync(scene_changed: bool) -> bool {
        unsafe { ba_rna_invalidate(i32::from(scene_changed)) != 0 }
    }

    /// The file was replaced (opened, reset or restored): like [`sync`], and a handle made in
    /// the old file is stale even when the data it names lives at the same address, so every use
    /// says so rather than reading the new file's data through it.
    pub fn file_replaced() -> bool {
        unsafe { ba_rna_invalidate(FILE_REPLACED) != 0 }
    }

    /// The shim's mode for [`file_replaced`]: 1 is a changed scene, 2 a replaced file.
    const FILE_REPLACED: i32 = 2;

    /// An encoded handle to 0 = BlendData (bpy.data) or 1 = Context.
    pub fn root(root: i32) -> Result<f64> {
        let mut out = 0.0;
        check(unsafe { ba_rna_root(root, &mut out) })?;
        Ok(out)
    }

    /// The JSON description of a type id: properties and functions by index.
    pub fn type_json(ty: u32) -> Result<String> {
        let mut out: *const c_char = std::ptr::null();
        check(unsafe { ba_rna_type_json(ty, &mut out) })?;
        Ok(unsafe { CStr::from_ptr(out) }
            .to_string_lossy()
            .into_owned())
    }

    pub fn get(h: f64, prop: u32) -> Result<Value> {
        let mut out = Value::default();
        check(unsafe { ba_rna_get(handle(h), prop, &mut out) })?;
        Ok(out)
    }

    pub fn get_index(h: f64, prop: u32, index: i32) -> Result<f64> {
        let mut out = 0.0;
        check(unsafe { ba_rna_get_index(handle(h), prop, index, &mut out) })?;
        Ok(out)
    }

    /// The exact stored value of a plain location edit and the name of the ID that
    /// would change (none for a no-op). None when the edit needs normal execution.
    pub fn plan_location(
        h: f64,
        prop: u32,
        index: i32,
        value: &Value,
    ) -> Option<([f64; 3], Option<String>)> {
        let mut xyz = [0.0f32; 3];
        let mut name = std::ptr::null();
        // SAFETY: both outputs live for the call and the returned name is copied immediately.
        let ok = unsafe {
            ba_rna_plan_location(handle(h), prop, index, value, xyz.as_mut_ptr(), &mut name)
        };
        if ok == 0 {
            return None;
        }
        let changed = (!name.is_null()).then(|| {
            unsafe { CStr::from_ptr(name) }
                .to_string_lossy()
                .into_owned()
        });
        Some((xyz.map(f64::from), changed))
    }

    /// Write a property, or one element of an array property when index >= 0.
    pub fn set(h: f64, prop: u32, index: i32, value: &Value) -> Result<()> {
        check(unsafe { ba_rna_set(handle(h), prop, index, value) })
    }

    pub fn coll_len(h: f64) -> Result<i32> {
        let mut out = 0;
        check(unsafe { ba_rna_coll_len(handle(h), &mut out) })?;
        Ok(out)
    }

    /// An item by name, else by index (negative from the end): its encoded handle, or None.
    pub fn coll_get(h: f64, index: i32, name: Option<&str>) -> Result<Option<f64>> {
        let name = name.map(cstring).transpose()?;
        let mut out = -1.0;
        check(unsafe {
            ba_rna_coll_get(
                handle(h),
                index,
                name.as_ref().map_or(std::ptr::null(), |n| n.as_ptr()),
                &mut out,
            )
        })?;
        Ok((out >= 0.0).then_some(out))
    }

    /// collection[index] = value, as bpy's: an assignable collection's slot takes the item, an
    /// index of -1 its last, NONE a null clears it. A collection that is not assignable (bpy.data
    /// .objects and the like) is refused by the shim.
    pub fn coll_set_item(h: f64, index: i32, value: &Value) -> Result<()> {
        check(unsafe { ba_rna_coll_set_item(handle(h), index, value) })
    }

    pub fn coll_add(h: f64) -> Result<f64> {
        let mut out = 0.0;
        check(unsafe { ba_rna_coll_add(handle(h), &mut out) })?;
        Ok(out)
    }

    pub fn coll_remove(h: f64, index: i32) -> Result<()> {
        check(unsafe { ba_rna_coll_remove(handle(h), index) })
    }

    pub fn coll_move(h: f64, old_index: i32, new_index: i32) -> Result<()> {
        check(unsafe { ba_rna_coll_move(handle(h), old_index, new_index) })
    }

    pub fn coll_clear(h: f64) -> Result<()> {
        check(unsafe { ba_rna_coll_clear(handle(h)) })
    }

    /// Every item's encoded handle.
    pub fn coll_items<R>(h: f64, f: impl FnOnce(&[f64]) -> R) -> Result<R> {
        let mut items: *const f64 = std::ptr::null();
        let mut len = 0;
        check(unsafe { ba_rna_coll_items(handle(h), &mut items, &mut len) })?;
        if items.is_null() {
            return Ok(f(&[]));
        }
        // SAFETY: the shim keeps len doubles at items until the next rna call.
        Ok(f(unsafe {
            std::slice::from_raw_parts(items, len as usize)
        }))
    }

    /// Call function func of the handle's type with arguments in parameter order (UNSET for one
    /// not given); its first output.
    pub fn call(h: f64, func: u32, args: &[Value]) -> Result<Value> {
        let mut out = Value::default();
        check(unsafe { ba_rna_call(handle(h), func, args.as_ptr(), args.len() as u32, &mut out) })?;
        Ok(out)
    }

    /// foreach_get (set false) or foreach_set of attr over count elements of RNA raw type
    /// raw_type in buf.
    pub fn foreach(
        h: f64,
        attr: &str,
        set: bool,
        buf: &mut [u8],
        raw_type: i32,
        count: u32,
    ) -> Result<()> {
        let attr = cstring(attr)?;
        check(unsafe {
            ba_rna_foreach(
                handle(h),
                attr.as_ptr(),
                set as i32,
                buf.as_mut_ptr().cast(),
                raw_type,
                count,
            )
        })
    }

    /// The live length of a struct's own array property (Image.pixels, a shape key's co); 0 when
    /// the property is not an array.
    pub fn prop_len(h: f64, prop: u32) -> Result<u32> {
        let mut out = 0;
        check(unsafe { ba_rna_prop_len(handle(h), prop, &mut out) })?;
        Ok(out)
    }

    /// foreach_get (set false) or foreach_set of a struct's own array property over count
    /// elements of RNA raw type raw_type in buf.
    pub fn prop_foreach(
        h: f64,
        prop: u32,
        set: bool,
        buf: &mut [u8],
        raw_type: i32,
        count: u32,
    ) -> Result<()> {
        check(unsafe {
            ba_rna_prop_foreach(
                handle(h),
                prop,
                set as i32,
                buf.as_mut_ptr().cast(),
                raw_type,
                count,
            )
        })
    }

    /// bpy.data.orphans_purge(...): the number of unused data-blocks removed.
    pub fn orphans_purge(
        do_local_ids: bool,
        do_linked_ids: bool,
        do_recursive: bool,
    ) -> Result<u32> {
        let mut out = 0;
        check(unsafe {
            ba_rna_orphans_purge(
                i32::from(do_local_ids),
                i32::from(do_linked_ids),
                i32::from(do_recursive),
                &mut out,
            )
        })?;
        Ok(out)
    }

    /// bpy's keyframe_insert: index -1 keys every element; frame None is the current frame.
    pub fn keyframe_insert(h: f64, data_path: &str, index: i32, frame: Option<f64>) -> Result<()> {
        let path = cstring(data_path)?;
        check(unsafe {
            ba_rna_keyframe_insert(
                handle(h),
                path.as_ptr(),
                index,
                frame.unwrap_or(0.0),
                frame.is_some() as i32,
            )
        })
    }

    /// The values of a TUPLE result (a function's several outputs), in declaration order;
    /// strings and arrays stay valid until the next rna call.
    pub fn tuple_data() -> Vec<Value> {
        let mut len = 0;
        let data = unsafe { ba_rna_tuple_data(&mut len) };
        if data.is_null() || len == 0 {
            return Vec::new();
        }
        // SAFETY: the shim keeps len values at data until the next rna call.
        unsafe { std::slice::from_raw_parts(data, len as usize) }.to_vec()
    }

    /// The ID a struct belongs to (an ID handle for an ID itself); NONE when it has none.
    pub fn id_data(h: f64) -> Result<Value> {
        let mut out = Value::default();
        check(unsafe { ba_rna_id_data(handle(h), &mut out) })?;
        Ok(out)
    }

    /// A NodeSocket's links, as a TUPLE of NodeLink handles; an input socket's links come in
    /// multi-input order (last connected first), as bpy's socket.links does.
    pub fn socket_links(h: f64) -> Result<Value> {
        let mut out = Value::default();
        check(unsafe { ba_rna_socket_links(handle(h), &mut out) })?;
        Ok(out)
    }

    /// bpy_struct.driver_add: one FCurve handle, or a TUPLE of them for index -1 on an array.
    pub fn driver_add(h: f64, data_path: &str, index: i32) -> Result<Value> {
        let path = cstring(data_path)?;
        let mut out = Value::default();
        check(unsafe { ba_rna_driver_add(handle(h), path.as_ptr(), index, &mut out) })?;
        Ok(out)
    }

    /// bpy_struct.driver_remove: whether a driver was removed.
    pub fn driver_remove(h: f64, data_path: &str, index: i32) -> Result<bool> {
        let path = cstring(data_path)?;
        let mut removed = 0;
        check(unsafe { ba_rna_driver_remove(handle(h), path.as_ptr(), index, &mut removed) })?;
        Ok(removed != 0)
    }

    /// bpy_struct.keyframe_delete: whether a keyframe was deleted. frame None is the current
    /// frame.
    pub fn keyframe_delete(
        h: f64,
        data_path: &str,
        index: i32,
        frame: Option<f64>,
    ) -> Result<bool> {
        let path = cstring(data_path)?;
        let mut deleted = 0;
        check(unsafe {
            ba_rna_keyframe_delete(
                handle(h),
                path.as_ptr(),
                index,
                frame.unwrap_or(0.0),
                frame.is_some() as i32,
                &mut deleted,
            )
        })?;
        Ok(deleted != 0)
    }

    /// id_properties_ui(key).update(**spec): min, max, soft_min, soft_max, step, precision,
    /// default, description, subtype, id_type; unknown keys are an error.
    pub fn idprop_ui_update(h: f64, key: &str, spec_json: &str) -> Result<()> {
        let key = cstring(key)?;
        let spec = cstring(spec_json)?;
        check(unsafe { ba_rna_idprop_ui_update(handle(h), key.as_ptr(), spec.as_ptr()) })
    }

    /// id_properties_ui(key).as_dict(), as JSON.
    pub fn idprop_ui_get(h: f64, key: &str) -> Result<String> {
        let key = cstring(key)?;
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe { ba_rna_idprop_ui_get(handle(h), key.as_ptr(), &mut out) })?;
        Ok(unsafe { take_owned_string(out) })
    }

    /// id_properties_ui(key).clear(): drop the ID property's UI data.
    pub fn idprop_ui_clear(h: f64, key: &str) -> Result<()> {
        let key = cstring(key)?;
        check(unsafe { ba_rna_idprop_ui_clear(handle(h), key.as_ptr()) })
    }

    /// bpy_struct.is_property_set: an RNA property set explicitly, or a custom property present.
    pub fn is_property_set(h: f64, prop_name: &str) -> Result<bool> {
        let name = cstring(prop_name)?;
        let mut is_set = 0;
        check(unsafe { ba_rna_is_property_set(handle(h), name.as_ptr(), &mut is_set) })?;
        Ok(is_set != 0)
    }

    /// bpy_struct.is_property_overridable_library: whether the property is overridable.
    pub fn is_property_overridable_library(h: f64, prop_name: &str) -> Result<bool> {
        let name = cstring(prop_name)?;
        let mut overridable = 0;
        check(unsafe {
            ba_rna_is_property_overridable_library(handle(h), name.as_ptr(), &mut overridable)
        })?;
        Ok(overridable != 0)
    }

    /// bpy_struct.property_overridable_library_set: whether the flag was set (custom
    /// properties only).
    pub fn property_overridable_library_set(
        h: f64,
        prop_name: &str,
        overridable: bool,
    ) -> Result<bool> {
        let name = cstring(prop_name)?;
        let mut set = 0;
        check(unsafe {
            ba_rna_property_overridable_library_set(
                handle(h),
                name.as_ptr(),
                i32::from(overridable),
                &mut set,
            )
        })?;
        Ok(set != 0)
    }

    /// struct.path_from_id(property) / collection.path_from_id(): the data path from the ID.
    pub fn path_from_id(h: f64, prop_name: Option<&str>) -> Result<String> {
        let name = prop_name.map(cstring).transpose()?;
        let mut out: *mut c_char = std::ptr::null_mut();
        check(unsafe {
            ba_rna_path_from_id(
                handle(h),
                name.as_ref().map_or(std::ptr::null(), |n| n.as_ptr()),
                &mut out,
            )
        })?;
        Ok(unsafe { take_owned_string(out) })
    }

    /// struct.path_resolve(path): the value when coerce, else a handle to the struct it ends
    /// at.
    pub fn path_resolve(h: f64, path: &str, coerce: bool) -> Result<Value> {
        let path = cstring(path)?;
        let mut out = Value::default();
        check(unsafe {
            ba_rna_path_resolve(handle(h), path.as_ptr(), i32::from(coerce), &mut out)
        })?;
        Ok(out)
    }

    /// Properties an earlier write overrode that an F-curve still animates and no evaluation of
    /// the animation has replaced since (bpy keeps such a value until then): the shim's list,
    /// with id, data_path, index and action per entry. Edits that keyframe the property clear
    /// their entry. Called at script exit.
    pub fn animated_writes() -> Vec<serde_json::Value> {
        let mut out: *mut c_char = std::ptr::null_mut();
        unsafe { ba_rna_animated_writes(&mut out) };
        let json = unsafe { take_owned_string(out) };
        match serde_json::from_str(&json) {
            Ok(serde_json::Value::Array(entries)) => entries,
            _ => Vec::new(),
        }
    }

    /// Keys keyframe_insert stored over a write a frame change or update had already replaced
    /// with a different F-curve value (the key holds the old value): the shim's list, with id,
    /// data_path, index, frame, written and keyed per key. Called at script exit.
    pub fn clobbered_keys() -> Vec<serde_json::Value> {
        let mut out: *mut c_char = std::ptr::null_mut();
        unsafe { ba_rna_clobbered_keys(&mut out) };
        let json = unsafe { take_owned_string(out) };
        match serde_json::from_str(&json) {
            Ok(serde_json::Value::Array(entries)) => entries,
            _ => Vec::new(),
        }
    }
}
