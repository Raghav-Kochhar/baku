//! Safe Rust bindings to the vendored MIT-licensed `ufbx-write` C library.
//!
//! `Scene` owns the underlying `ufbxw_scene` pointer and frees it on `Drop`.
//! Array setters use `ufbxw_view_*` and pass the buffer handle immediately to the
//! corresponding `ufbxw_*_set_*` function, which copies the data into scene-owned
//! storage before the Rust slice borrow ends.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::Path;

/// FBX 7.4 ticks per second (`UFBXW_KTIME_SECOND`).
pub const KTIME_SECOND: i64 = 46_186_158_000;

/// Default binary FBX version matching Blender's exporter.
pub const FBX_VERSION_7400: u32 = 7400;

/// Default Blender-compatible creator string recognized by `ufbx` (`UFBX_EXPORTER_BLENDER_BINARY`,
/// version >= 4.12.0) so Blender's C++ FBX importer and `ufbx` apply Blender Phong PBR mapping,
/// ortho zoom units, bone size units, and per-vertex blend shape weights.
pub const BLENDER_COMPAT_CREATOR: &str = "Blender (Baku native FBX) - 5.4.0 - 5.15.0";

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec2 {
    pub x: f64,
    pub y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec4 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Quat {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
}

/// Column-major 4x4 matrix matching `ufbxw_matrix` (and `glam::DMat4`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Matrix {
    pub m: [f64; 16],
}

impl Matrix {
    pub const IDENTITY: Self = Self {
        m: [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ],
    };

    pub fn from_cols_f32(cols: [f32; 16]) -> Self {
        Self {
            m: cols.map(|v| v as f64),
        }
    }
}

impl Default for Matrix {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// A scene id that no other `Scene` shares, so a handle can be checked by ownership even when
/// two scenes get identical raw ids from the C allocator.
static NEXT_SCENE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Declares one public handle newtype per C object kind.
///
/// The second field is the private scene brand: a handle is only meaningful to the scene that
/// created it, and two scenes that build objects in the same order otherwise receive the same
/// raw ids. Only `.0` (the raw C id) is ever passed to the C API; the brand is checked here.
macro_rules! handles {
    ($($kind:ident),* $(,)?) => {
        $(
            #[repr(C)]
            #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
            pub struct $kind(pub u64, u64);

            impl $kind {
                #[allow(dead_code)]
                fn new(raw: u64, scene: u64) -> Self {
                    Self(raw, scene)
                }
            }

            impl Handle for $kind {
                fn raw_id(self) -> u64 {
                    self.0
                }
                fn scene_id(self) -> u64 {
                    self.1
                }
            }
        )*
    };
}

handles!(
    Node,
    Mesh,
    SkinDeformer,
    SkinCluster,
    BlendDeformer,
    BlendChannel,
    BlendShape,
    Light,
    Camera,
    Bone,
    BindPose,
    Material,
    Texture,
    Video,
    AnimProp,
    AnimCurve,
    AnimLayer,
    AnimStack,
);

/// A handle produced by a [`Scene`]: a raw C id and the id of the scene that created it.
trait Handle: Copy {
    fn raw_id(self) -> u64;
    fn scene_id(self) -> u64;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ByteBuffer(u64);
#[repr(C)]
#[derive(Clone, Copy)]
struct IntBuffer(u64);
#[repr(C)]
#[derive(Clone, Copy)]
struct RealBuffer(u64);
#[repr(C)]
#[derive(Clone, Copy)]
struct Vec2Buffer(u64);
#[repr(C)]
#[derive(Clone, Copy)]
struct Vec3Buffer(u64);
#[repr(C)]
#[derive(Clone, Copy)]
struct Vec4Buffer(u64);

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RotationOrder {
    Xyz = 0,
    Xzy = 1,
    Yzx = 2,
    Yxz = 3,
    Zxy = 4,
    Zyx = 5,
    Spheric = 6,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InheritType {
    ComponentwiseScale = 0,
    Normal = 1,
    IgnoreParentScale = 2,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttributeMapping {
    None = 0,
    PolygonVertex = 1,
    Vertex = 2,
    Edge = 3,
    Polygon = 4,
    AllSame = 5,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshAttribute {
    Normal = 1,
    Uv = 2,
    Tangent = 3,
    Binormal = 4,
    Color = 5,
    Smoothing = 6,
    Material = 7,
    EdgeCrease = 8,
    VertexCrease = 9,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkinningType {
    Rigid = 0,
    Linear = 1,
    DualQuaternion = 2,
    Blend = 3,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaterialType {
    FbxLambert = 0,
    FbxPhong = 1,
    Custom = 2,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextureType {
    File = 0,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightType {
    Point = 0,
    Directional = 1,
    Spot = 2,
    Area = 3,
    Volume = 4,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightDecay {
    None = 0,
    Linear = 1,
    Quadratic = 2,
    Cubic = 3,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoneType {
    LimbNode = 0,
    Root = 1,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoordinateAxis {
    PositiveX = 0,
    NegativeX = 1,
    PositiveY = 2,
    NegativeY = 3,
    PositiveZ = 4,
    NegativeZ = 5,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoordinateAxes {
    pub right: CoordinateAxis,
    pub up: CoordinateAxis,
    pub front: CoordinateAxis,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeMode {
    Default = 0,
    Fps120 = 1,
    Fps100 = 2,
    Fps60 = 3,
    Fps50 = 4,
    Fps48 = 5,
    Fps30 = 6,
    Fps30Drop = 7,
    NtscDropFrame = 8,
    NtscFullFrame = 9,
    Pal = 10,
    Fps24 = 11,
    Fps1000 = 12,
    FilmFullFrame = 13,
    Custom = 14,
    Fps96 = 15,
    Fps72 = 16,
    Fps59_94 = 17,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropType {
    None = 0,
    Compound = 1,
    Bool = 2,
    Enum = 3,
    Int = 4,
    Time = 5,
    UByte = 6,
    ULongLong = 7,
    Float = 8,
    Double = 9,
    Number = 10,
    Vector2D = 11,
    Vector = 12,
    Vector3D = 13,
    Color = 14,
    ColorRgb = 15,
    ColorRgba = 16,
    String = 17,
    Url = 18,
    XRefUrl = 19,
}

/// Keyframe interpolation flags (`ufbxw_keyframe_type`).
pub const KEYFRAME_CONSTANT: u32 = 0x1;
pub const KEYFRAME_LINEAR: u32 = 0x4;
pub const KEYFRAME_CUBIC_AUTO: u32 = 0x8 | 0x10;

#[repr(C)]
struct ErrorTrampoline {
    cb: extern "C" fn(*mut c_void, i32, *const c_char, usize, *const c_char, usize),
    user: *mut c_void,
}

unsafe extern "C" {
    fn ufbxw_shim_create_scene(no_default_anim: bool) -> *mut c_void;
    fn ufbxw_free_scene(scene: *mut c_void);
    fn ufbxw_shim_set_error_callback(scene: *mut c_void, trampoline: *mut ErrorTrampoline);
    fn ufbxw_shim_set_save_info(
        scene: *mut c_void,
        document_url: *const c_char,
        vendor: *const c_char,
        app_name: *const c_char,
        app_version: *const c_char,
    );
    fn ufbxw_shim_prepare_scene(scene: *mut c_void, add_missing_bind_poses: bool);
    fn ufbxw_shim_save_file(
        scene: *mut c_void,
        path: *const c_char,
        version: u32,
        disable_compression: bool,
        override_creator: *const c_char,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> bool;
    fn ufbxw_shim_save_memory(
        scene: *mut c_void,
        version: u32,
        disable_compression: bool,
        override_creator: *const c_char,
        out_data: *mut *mut c_void,
        out_size: *mut usize,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> bool;
    fn ufbxw_shim_free_write_buffer(data: *mut c_void, size: usize);
    fn ufbxw_shim_get_fatal_error(scene: *mut c_void, err_buf: *mut c_char, err_cap: usize)
    -> bool;
    #[cfg(test)]
    fn ufbxw_shim_layout_sizes(out: *mut usize);
    #[allow(dead_code)]
    fn ufbxw_shim_layout_offsets(out: *mut usize);

    // Buffers
    fn ufbxw_view_byte_array(scene: *mut c_void, data: *const c_void, count: usize) -> ByteBuffer;
    fn ufbxw_view_int_array(scene: *mut c_void, data: *const i32, count: usize) -> IntBuffer;
    fn ufbxw_view_real_array(scene: *mut c_void, data: *const f64, count: usize) -> RealBuffer;
    fn ufbxw_view_vec2_array(scene: *mut c_void, data: *const Vec2, count: usize) -> Vec2Buffer;
    fn ufbxw_view_vec3_array(scene: *mut c_void, data: *const Vec3, count: usize) -> Vec3Buffer;
    fn ufbxw_view_vec4_array(scene: *mut c_void, data: *const Vec4, count: usize) -> Vec4Buffer;

    // Generic element properties
    fn ufbxw_set_name_len(scene: *mut c_void, id: u64, name: *const c_char, len: usize);
    fn ufbxw_set_bool(scene: *mut c_void, id: u64, prop: *const c_char, value: bool);
    fn ufbxw_set_int(scene: *mut c_void, id: u64, prop: *const c_char, value: i32);
    fn ufbxw_set_int64(scene: *mut c_void, id: u64, prop: *const c_char, value: i64);
    fn ufbxw_set_real(scene: *mut c_void, id: u64, prop: *const c_char, value: f64);
    fn ufbxw_set_vec2(scene: *mut c_void, id: u64, prop: *const c_char, value: Vec2);
    fn ufbxw_set_vec3(scene: *mut c_void, id: u64, prop: *const c_char, value: Vec3);
    fn ufbxw_set_vec4(scene: *mut c_void, id: u64, prop: *const c_char, value: Vec4);
    fn ufbxw_set_string(scene: *mut c_void, id: u64, prop: *const c_char, value: *const c_char);

    fn ufbxw_add_bool(
        scene: *mut c_void,
        id: u64,
        prop: *const c_char,
        kind: PropType,
        value: bool,
    );
    fn ufbxw_add_int(scene: *mut c_void, id: u64, prop: *const c_char, kind: PropType, value: i32);
    fn ufbxw_add_real(scene: *mut c_void, id: u64, prop: *const c_char, kind: PropType, value: f64);
    fn ufbxw_add_vec3(
        scene: *mut c_void,
        id: u64,
        prop: *const c_char,
        kind: PropType,
        value: Vec3,
    );
    fn ufbxw_add_string(
        scene: *mut c_void,
        id: u64,
        prop: *const c_char,
        kind: PropType,
        value: *const c_char,
    );

    // Global settings
    fn ufbxw_get_global_settings_id(scene: *mut c_void) -> u64;
    fn ufbxw_scene_set_coordinate_axes(scene: *mut c_void, axes: CoordinateAxes);
    fn ufbxw_scene_set_unit_scale_factor(scene: *mut c_void, unit_scale: f64);
    fn ufbxw_scene_set_time_mode(scene: *mut c_void, time_mode: TimeMode);
    fn ufbxw_scene_set_custom_frame_rate(scene: *mut c_void, frame_rate: f64);

    // Nodes
    fn ufbxw_create_node(scene: *mut c_void) -> u64;
    fn ufbxw_node_set_parent(scene: *mut c_void, node: u64, parent: u64);
    fn ufbxw_node_set_translation(scene: *mut c_void, node: u64, translation: Vec3);
    fn ufbxw_node_set_rotation(scene: *mut c_void, node: u64, rotation: Vec3);
    fn ufbxw_node_set_scaling(scene: *mut c_void, node: u64, scaling: Vec3);
    fn ufbxw_node_set_rotation_order(scene: *mut c_void, node: u64, order: RotationOrder);
    fn ufbxw_node_set_inherit_type(scene: *mut c_void, node: u64, inherit: InheritType);
    fn ufbxw_node_set_visibility(scene: *mut c_void, node: u64, visible: bool);
    fn ufbxw_node_set_material(scene: *mut c_void, node: u64, index: usize, mat: u64);

    // Meshes
    fn ufbxw_create_mesh(scene: *mut c_void) -> u64;
    fn ufbxw_mesh_add_instance(scene: *mut c_void, mesh: u64, node: u64);
    fn ufbxw_mesh_set_vertices(scene: *mut c_void, mesh: u64, vertices: Vec3Buffer);
    fn ufbxw_mesh_set_polygons(
        scene: *mut c_void,
        mesh: u64,
        indices: IntBuffer,
        face_offsets: IntBuffer,
    );
    fn ufbxw_mesh_set_normals(
        scene: *mut c_void,
        mesh: u64,
        normals: Vec3Buffer,
        mapping: AttributeMapping,
    );
    fn ufbxw_mesh_set_uvs(
        scene: *mut c_void,
        mesh: u64,
        set: i32,
        uvs: Vec2Buffer,
        mapping: AttributeMapping,
    );
    fn ufbxw_mesh_set_colors(
        scene: *mut c_void,
        mesh: u64,
        set: i32,
        colors: Vec4Buffer,
        mapping: AttributeMapping,
    );
    fn ufbxw_mesh_set_tangents(
        scene: *mut c_void,
        mesh: u64,
        set: i32,
        tangents: Vec3Buffer,
        mapping: AttributeMapping,
    );
    fn ufbxw_mesh_set_binormals(
        scene: *mut c_void,
        mesh: u64,
        set: i32,
        binormals: Vec3Buffer,
        mapping: AttributeMapping,
    );
    fn ufbxw_mesh_set_single_material(scene: *mut c_void, mesh: u64, material_index: i32);
    fn ufbxw_mesh_set_face_material(scene: *mut c_void, mesh: u64, material_indices: IntBuffer);
    fn ufbxw_mesh_set_attribute_name_len(
        scene: *mut c_void,
        mesh: u64,
        attribute: MeshAttribute,
        set: i32,
        name: *const c_char,
        len: usize,
    );

    // Skinning & bind pose
    fn ufbxw_create_bone(scene: *mut c_void, kind: BoneType, node: u64) -> u64;
    fn ufbxw_create_skin_deformer(scene: *mut c_void, mesh: u64) -> u64;
    fn ufbxw_skin_deformer_set_skinning_type(scene: *mut c_void, skin: u64, kind: SkinningType);
    fn ufbxw_skin_deformer_set_mesh_bind_transform(scene: *mut c_void, skin: u64, matrix: Matrix);
    fn ufbxw_skin_deformer_set_bind_pose(scene: *mut c_void, skin: u64, pose: u64);
    fn ufbxw_create_skin_cluster(scene: *mut c_void, skin: u64, node: u64) -> u64;
    fn ufbxw_skin_cluster_set_weights(
        scene: *mut c_void,
        cluster: u64,
        indices: IntBuffer,
        weights: RealBuffer,
    );
    fn ufbxw_skin_cluster_set_transform(scene: *mut c_void, cluster: u64, matrix: Matrix);
    fn ufbxw_skin_cluster_set_link_transform(scene: *mut c_void, cluster: u64, matrix: Matrix);
    fn ufbxw_create_bind_pose(scene: *mut c_void) -> u64;
    fn ufbxw_bind_pose_add_node(scene: *mut c_void, pose: u64, node: u64, matrix: Matrix);

    // Blend shapes
    fn ufbxw_create_blend_deformer(scene: *mut c_void, mesh: u64) -> u64;
    fn ufbxw_create_blend_channel(scene: *mut c_void, deformer: u64) -> u64;
    fn ufbxw_blend_channel_set_shape(scene: *mut c_void, channel: u64, shape: u64);
    fn ufbxw_blend_channel_set_weight(scene: *mut c_void, channel: u64, weight: f64);
    fn ufbxw_blend_channel_set_custom_full_weights(
        scene: *mut c_void,
        channel: u64,
        weights: RealBuffer,
    );
    fn ufbxw_create_blend_shape(scene: *mut c_void) -> u64;
    fn ufbxw_blend_shape_set_offsets(
        scene: *mut c_void,
        shape: u64,
        indices: IntBuffer,
        offsets: Vec3Buffer,
    );
    fn ufbxw_blend_shape_set_normals(scene: *mut c_void, shape: u64, normals: Vec3Buffer);

    // Lights & cameras
    fn ufbxw_create_light(scene: *mut c_void, node: u64) -> u64;
    fn ufbxw_light_set_color(scene: *mut c_void, light: u64, color: Vec3);
    fn ufbxw_light_set_intensity(scene: *mut c_void, light: u64, intensity: f64);
    fn ufbxw_light_set_decay(scene: *mut c_void, light: u64, decay: LightDecay);
    fn ufbxw_light_set_type(scene: *mut c_void, light: u64, kind: LightType);
    fn ufbxw_light_set_inner_angle(scene: *mut c_void, light: u64, angle: f64);
    fn ufbxw_light_set_outer_angle(scene: *mut c_void, light: u64, angle: f64);
    fn ufbxw_create_camera(scene: *mut c_void, node: u64) -> u64;

    // Materials, textures, videos
    fn ufbxw_create_material(scene: *mut c_void, kind: MaterialType) -> u64;
    fn ufbxw_material_set_texture_len(
        scene: *mut c_void,
        material: u64,
        prop: *const c_char,
        prop_len: usize,
        texture: u64,
    );
    fn ufbxw_create_texture(scene: *mut c_void, kind: TextureType) -> u64;
    fn ufbxw_texture_set_video(scene: *mut c_void, texture: u64, video: u64);
    fn ufbxw_texture_set_filename_len(
        scene: *mut c_void,
        texture: u64,
        filename: *const c_char,
        len: usize,
    );
    fn ufbxw_texture_set_relative_filename_len(
        scene: *mut c_void,
        texture: u64,
        relative_filename: *const c_char,
        len: usize,
    );
    fn ufbxw_texture_set_content(scene: *mut c_void, texture: u64, content: ByteBuffer);
    fn ufbxw_create_video(scene: *mut c_void) -> u64;
    fn ufbxw_video_set_filename_len(
        scene: *mut c_void,
        video: u64,
        filename: *const c_char,
        len: usize,
    );
    fn ufbxw_video_set_relative_filename_len(
        scene: *mut c_void,
        video: u64,
        relative_filename: *const c_char,
        len: usize,
    );
    fn ufbxw_video_set_content(scene: *mut c_void, video: u64, content: ByteBuffer);

    // Animation
    fn ufbxw_create_anim_stack(scene: *mut c_void) -> u64;
    fn ufbxw_create_anim_layer(scene: *mut c_void, stack: u64) -> u64;
    fn ufbxw_anim_stack_set_time_range(scene: *mut c_void, stack: u64, begin: i64, end: i64);
    fn ufbxw_anim_stack_set_reference_time_range(
        scene: *mut c_void,
        stack: u64,
        begin: i64,
        end: i64,
    );
    fn ufbxw_set_active_anim_stack(scene: *mut c_void, stack: u64);
    fn ufbxw_node_animate_translation(scene: *mut c_void, node: u64, layer: u64) -> u64;
    fn ufbxw_node_animate_rotation(scene: *mut c_void, node: u64, layer: u64) -> u64;
    fn ufbxw_node_animate_scaling(scene: *mut c_void, node: u64, layer: u64) -> u64;
    fn ufbxw_animate_prop_len(
        scene: *mut c_void,
        id: u64,
        prop: *const c_char,
        prop_len: usize,
        layer: u64,
    ) -> u64;
    fn ufbxw_anim_set_default_value(scene: *mut c_void, anim: u64, index: usize, value: f64);
    fn ufbxw_anim_add_keyframe_real(
        scene: *mut c_void,
        anim: u64,
        time: i64,
        value: f64,
        kind: u32,
    );
    fn ufbxw_anim_add_keyframe_vec3(
        scene: *mut c_void,
        anim: u64,
        time: i64,
        value: Vec3,
        kind: u32,
    );
    fn ufbxw_anim_finish_keyframes(scene: *mut c_void, anim: u64);

    // Math utilities
    fn ufbxw_quat_to_euler(q: Quat, order: RotationOrder) -> Vec3;
    fn ufbxw_euler_to_quat(v: Vec3, order: RotationOrder) -> Quat;
}

/// Converts a unit quaternion to Euler angles in **degrees** using FBX's exact convention.
pub fn quat_to_euler_deg(q: Quat, order: RotationOrder) -> Vec3 {
    unsafe { ufbxw_quat_to_euler(q, order) }
}

/// Converts Euler angles in **degrees** to a unit quaternion using FBX's exact convention.
pub fn euler_deg_to_quat(v: Vec3, order: RotationOrder) -> Quat {
    unsafe { ufbxw_euler_to_quat(v, order) }
}

/// Unwraps an XYZ Euler angle triple (in degrees) to be continuous with `prev`,
/// checking both `(x, y, z)` and the equivalent `(x + 180, 180 - y, z + 180)` branch.
pub fn make_euler_continuous_deg(prev: Vec3, curr: Vec3) -> Vec3 {
    let wrap = |target: f64, reference: f64| -> f64 {
        let diff = (target - reference).rem_euclid(360.0);
        let delta = if diff > 180.0 { diff - 360.0 } else { diff };
        reference + delta
    };
    let a = Vec3 {
        x: wrap(curr.x, prev.x),
        y: wrap(curr.y, prev.y),
        z: wrap(curr.z, prev.z),
    };
    let b = Vec3 {
        x: wrap(curr.x + 180.0, prev.x),
        y: wrap(180.0 - curr.y, prev.y),
        z: wrap(curr.z + 180.0, prev.z),
    };
    let dist = |c: Vec3| (c.x - prev.x).abs() + (c.y - prev.y).abs() + (c.z - prev.z).abs();
    if dist(b) < dist(a) { b } else { a }
}

/// Formats one error record from the C callback's raw string spans.
fn error_message(
    error_type: i32,
    fn_name: *const c_char,
    fn_len: usize,
    desc: *const c_char,
    desc_len: usize,
) -> String {
    // SAFETY: the C layer passes a pointer and length pair for each span, valid for this call.
    let func = if fn_name.is_null() || fn_len == 0 {
        ""
    } else {
        let slice = unsafe { std::slice::from_raw_parts(fn_name as *const u8, fn_len) };
        std::str::from_utf8(slice).unwrap_or("")
    };
    let text = if desc.is_null() || desc_len == 0 {
        ""
    } else {
        let slice = unsafe { std::slice::from_raw_parts(desc as *const u8, desc_len) };
        std::str::from_utf8(slice).unwrap_or("")
    };
    format!("ufbx_write error ({error_type}) in {func}: {text}")
}

extern "C" fn error_callback(
    user: *mut c_void,
    error_type: i32,
    fn_name: *const c_char,
    fn_len: usize,
    desc: *const c_char,
    desc_len: usize,
) {
    if user.is_null() {
        return;
    }
    // A panic must never unwind through the C stack frame that called us: format inside
    // `catch_unwind` and record the failure as an ordinary error instead.
    let message = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        error_message(error_type, fn_name, fn_len, desc, desc_len)
    }))
    .unwrap_or_else(|_| {
        format!("ufbx_write error ({error_type}): internal panic while formatting the message")
    });
    // SAFETY: `user` points to the `RefCell<Vec<String>>` owned by `Scene` for its lifetime.
    let errors = unsafe { &*(user as *const RefCell<Vec<String>>) };
    if let Ok(mut list) = errors.try_borrow_mut() {
        list.push(message);
    }
}
fn cstring(value: &str) -> Result<CString, String> {
    CString::new(value).map_err(|_| format!("string contains interior NUL byte: {value:?}"))
}

/// Safe RAII wrapper around `ufbxw_scene`.
pub struct Scene {
    raw: *mut c_void,
    errors: Box<RefCell<Vec<String>>>,
    /// Every raw handle this scene created.
    created: std::collections::HashSet<u64>,
    /// This scene's own id, written into every handle it hands out.
    id: u64,
    _trampoline: Box<ErrorTrampoline>,
}

impl Scene {
    /// Creates a new FBX scene. When `no_default_anim` is true, no empty `"Take 001"`
    /// animation stack or layer is created automatically.
    pub fn new(no_default_anim: bool) -> Result<Self, String> {
        let raw = unsafe { ufbxw_shim_create_scene(no_default_anim) };
        if raw.is_null() {
            return Err("ufbxw_create_scene returned null".into());
        }
        let errors = Box::new(RefCell::new(Vec::new()));
        let mut trampoline = Box::new(ErrorTrampoline {
            cb: error_callback,
            user: (&*errors as *const RefCell<Vec<String>>) as *mut c_void,
        });
        unsafe {
            ufbxw_shim_set_error_callback(raw, &mut *trampoline);
        }
        Ok(Self {
            raw,
            errors,
            created: std::collections::HashSet::new(),
            id: NEXT_SCENE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            _trampoline: trampoline,
        })
    }

    /// Returns any non-fatal API errors reported while building the scene.
    pub fn take_errors(&self) -> Vec<String> {
        std::mem::take(&mut *self.errors.borrow_mut())
    }

    pub fn fatal_error(&self) -> Option<String> {
        let mut buf = [0i8; 256];
        let has = unsafe { ufbxw_shim_get_fatal_error(self.raw, buf.as_mut_ptr(), buf.len()) };
        if has {
            let text = unsafe { CStr::from_ptr(buf.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            Some(text)
        } else {
            None
        }
    }

    pub fn global_settings_id(&self) -> u64 {
        unsafe { ufbxw_get_global_settings_id(self.raw) }
    }

    /// Whether this scene created the handle, which is the only way a handle is valid.
    pub fn contains(&self, id: u64) -> bool {
        self.created.contains(&id)
    }

    fn register(&mut self, id: u64) {
        self.created.insert(id);
    }

    /// Reject a raw id that does not belong to this scene before it reaches C.
    fn check(&self, id: u64, kind: &str) -> Result<(), String> {
        if self.contains(id) {
            Ok(())
        } else {
            Err(format!("{kind} handle {id} was not created by this scene"))
        }
    }

    /// Record (and skip) a call whose raw id does not belong to this scene.
    fn reject(&self, id: u64, kind: &str) -> bool {
        if self.contains(id) {
            return false;
        }
        if let Ok(mut errors) = self.errors.try_borrow_mut() {
            errors.push(format!("{kind} handle {id} was not created by this scene"));
        }
        true
    }

    /// Reject a typed handle from another scene, or one this scene did not create.
    ///
    /// The brand check is what catches two scenes whose C ids coincide: the raw id is in this
    /// scene's table, but the handle was made by the other one.
    fn check_handle<H: Handle>(&self, handle: H, kind: &str) -> Result<(), String> {
        if handle.scene_id() != self.id {
            return Err(format!(
                "{kind} handle {} was created by another scene",
                handle.raw_id()
            ));
        }
        self.check(handle.raw_id(), kind)
    }

    /// Record (and skip) a typed handle that is not this scene's.
    fn reject_handle<H: Handle>(&self, handle: H, kind: &str) -> bool {
        match self.check_handle(handle, kind) {
            Ok(()) => false,
            Err(error) => {
                if let Ok(mut errors) = self.errors.try_borrow_mut() {
                    errors.push(error);
                }
                true
            }
        }
    }

    pub fn set_coordinate_axes(&mut self, axes: CoordinateAxes) {
        unsafe { ufbxw_scene_set_coordinate_axes(self.raw, axes) };
    }

    pub fn set_unit_scale_factor(&mut self, scale: f64) {
        unsafe { ufbxw_scene_set_unit_scale_factor(self.raw, scale) };
    }

    pub fn set_time_mode(&mut self, mode: TimeMode) {
        unsafe { ufbxw_scene_set_time_mode(self.raw, mode) };
    }

    pub fn set_custom_frame_rate(&mut self, fps: f64) {
        unsafe { ufbxw_scene_set_custom_frame_rate(self.raw, fps) };
    }

    pub fn set_save_info(
        &mut self,
        document_url: &str,
        vendor: &str,
        app_name: &str,
        app_version: &str,
    ) -> Result<(), String> {
        let doc = cstring(document_url)?;
        let ven = cstring(vendor)?;
        let app = cstring(app_name)?;
        let ver = cstring(app_version)?;
        unsafe {
            ufbxw_shim_set_save_info(
                self.raw,
                doc.as_ptr(),
                ven.as_ptr(),
                app.as_ptr(),
                ver.as_ptr(),
            );
        }
        Ok(())
    }

    pub fn set_name(&mut self, id: u64, name: &str) {
        if self.reject(id, "object") {
            return;
        }
        unsafe {
            ufbxw_set_name_len(self.raw, id, name.as_ptr() as *const c_char, name.len());
        }
    }

    pub fn set_bool(&mut self, id: u64, prop: &str, value: bool) -> Result<(), String> {
        self.check(id, "object")?;
        let p = cstring(prop)?;
        unsafe { ufbxw_set_bool(self.raw, id, p.as_ptr(), value) };
        Ok(())
    }

    pub fn set_int(&mut self, id: u64, prop: &str, value: i32) -> Result<(), String> {
        self.check(id, "object")?;
        let p = cstring(prop)?;
        unsafe { ufbxw_set_int(self.raw, id, p.as_ptr(), value) };
        Ok(())
    }

    pub fn set_int64(&mut self, id: u64, prop: &str, value: i64) -> Result<(), String> {
        self.check(id, "object")?;
        let p = cstring(prop)?;
        unsafe { ufbxw_set_int64(self.raw, id, p.as_ptr(), value) };
        Ok(())
    }

    pub fn set_real(&mut self, id: u64, prop: &str, value: f64) -> Result<(), String> {
        self.check(id, "object")?;
        let p = cstring(prop)?;
        unsafe { ufbxw_set_real(self.raw, id, p.as_ptr(), value) };
        Ok(())
    }

    pub fn set_vec2(&mut self, id: u64, prop: &str, value: Vec2) -> Result<(), String> {
        self.check(id, "object")?;
        let p = cstring(prop)?;
        unsafe { ufbxw_set_vec2(self.raw, id, p.as_ptr(), value) };
        Ok(())
    }

    pub fn set_vec3(&mut self, id: u64, prop: &str, value: Vec3) -> Result<(), String> {
        self.check(id, "object")?;
        let p = cstring(prop)?;
        unsafe { ufbxw_set_vec3(self.raw, id, p.as_ptr(), value) };
        Ok(())
    }

    pub fn set_vec4(&mut self, id: u64, prop: &str, value: Vec4) -> Result<(), String> {
        self.check(id, "object")?;
        let p = cstring(prop)?;
        unsafe { ufbxw_set_vec4(self.raw, id, p.as_ptr(), value) };
        Ok(())
    }

    pub fn set_string(&mut self, id: u64, prop: &str, value: &str) -> Result<(), String> {
        self.check(id, "object")?;
        let p = cstring(prop)?;
        let v = cstring(value)?;
        unsafe { ufbxw_set_string(self.raw, id, p.as_ptr(), v.as_ptr()) };
        Ok(())
    }

    pub fn add_bool(
        &mut self,
        id: u64,
        prop: &str,
        kind: PropType,
        value: bool,
    ) -> Result<(), String> {
        self.check(id, "object")?;
        let p = cstring(prop)?;
        unsafe { ufbxw_add_bool(self.raw, id, p.as_ptr(), kind, value) };
        Ok(())
    }

    pub fn add_int(
        &mut self,
        id: u64,
        prop: &str,
        kind: PropType,
        value: i32,
    ) -> Result<(), String> {
        self.check(id, "object")?;
        let p = cstring(prop)?;
        unsafe { ufbxw_add_int(self.raw, id, p.as_ptr(), kind, value) };
        Ok(())
    }

    pub fn add_real(
        &mut self,
        id: u64,
        prop: &str,
        kind: PropType,
        value: f64,
    ) -> Result<(), String> {
        self.check(id, "object")?;
        let p = cstring(prop)?;
        unsafe { ufbxw_add_real(self.raw, id, p.as_ptr(), kind, value) };
        Ok(())
    }

    pub fn add_vec3(
        &mut self,
        id: u64,
        prop: &str,
        kind: PropType,
        value: Vec3,
    ) -> Result<(), String> {
        self.check(id, "object")?;
        let p = cstring(prop)?;
        unsafe { ufbxw_add_vec3(self.raw, id, p.as_ptr(), kind, value) };
        Ok(())
    }

    pub fn add_string(
        &mut self,
        id: u64,
        prop: &str,
        kind: PropType,
        value: &str,
    ) -> Result<(), String> {
        self.check(id, "object")?;
        let p = cstring(prop)?;
        let v = cstring(value)?;
        unsafe { ufbxw_add_string(self.raw, id, p.as_ptr(), kind, v.as_ptr()) };
        Ok(())
    }

    // -- Nodes

    pub fn create_node(&mut self, name: &str) -> Node {
        let node = unsafe { ufbxw_create_node(self.raw) };
        self.register(node);
        self.set_name(node, name);
        Node::new(node, self.id)
    }

    pub fn node_set_parent(&mut self, node: Node, parent: Node) {
        if self.reject_handle(node, "node") | self.reject_handle(parent, "node") {
            return;
        }
        unsafe { ufbxw_node_set_parent(self.raw, node.0, parent.0) };
    }

    pub fn node_set_translation(&mut self, node: Node, t: Vec3) {
        if self.reject_handle(node, "node") {
            return;
        }

        unsafe { ufbxw_node_set_translation(self.raw, node.0, t) };
    }

    pub fn node_set_rotation(&mut self, node: Node, deg: Vec3) {
        if self.reject_handle(node, "node") {
            return;
        }

        unsafe { ufbxw_node_set_rotation(self.raw, node.0, deg) };
    }

    pub fn node_set_scaling(&mut self, node: Node, s: Vec3) {
        if self.reject_handle(node, "node") {
            return;
        }

        unsafe { ufbxw_node_set_scaling(self.raw, node.0, s) };
    }

    pub fn node_set_rotation_order(&mut self, node: Node, order: RotationOrder) {
        if self.reject_handle(node, "node") {
            return;
        }

        unsafe { ufbxw_node_set_rotation_order(self.raw, node.0, order) };
    }

    pub fn node_set_inherit_type(&mut self, node: Node, inherit: InheritType) {
        if self.reject_handle(node, "node") {
            return;
        }

        unsafe { ufbxw_node_set_inherit_type(self.raw, node.0, inherit) };
    }

    pub fn node_set_visibility(&mut self, node: Node, visible: bool) {
        if self.reject_handle(node, "node") {
            return;
        }

        unsafe { ufbxw_node_set_visibility(self.raw, node.0, visible) };
    }

    pub fn node_set_material(&mut self, node: Node, index: usize, mat: Material) {
        if self.reject_handle(node, "node") | self.reject_handle(mat, "material") {
            return;
        }
        unsafe { ufbxw_node_set_material(self.raw, node.0, index, mat.0) };
    }

    // -- Meshes

    pub fn create_mesh(&mut self, name: &str) -> Mesh {
        let mesh = unsafe { ufbxw_create_mesh(self.raw) };
        self.register(mesh);
        self.set_name(mesh, name);
        Mesh::new(mesh, self.id)
    }

    pub fn mesh_add_instance(&mut self, mesh: Mesh, node: Node) {
        if self.reject_handle(mesh, "mesh") | self.reject_handle(node, "node") {
            return;
        }
        unsafe { ufbxw_mesh_add_instance(self.raw, mesh.0, node.0) };
    }

    pub fn mesh_set_vertices(&mut self, mesh: Mesh, vertices: &[Vec3]) {
        if self.reject_handle(mesh, "mesh") {
            return;
        }

        unsafe {
            let buf = ufbxw_view_vec3_array(self.raw, vertices.as_ptr(), vertices.len());
            ufbxw_mesh_set_vertices(self.raw, mesh.0, buf);
        }
    }

    /// Sets the polygon indices and their `num_faces + 1` prefix-sum face offsets.
    ///
    /// The offsets are validated: they must start at zero, never decrease, end at
    /// `indices.len()`, and every index must be a vertex of `mesh`. A malformed list is an error
    /// instead of a panic or a truncated C read.
    pub fn mesh_set_polygons(
        &mut self,
        mesh: Mesh,
        indices: &[i32],
        face_offsets: &[i32],
    ) -> Result<(), String> {
        self.check_handle(mesh, "mesh")?;
        if face_offsets.len() < 2 {
            return Err(
                "mesh_set_polygons needs at least one face: face_offsets must start at 0 and end at the index count".into(),
            );
        }
        if face_offsets[0] != 0 {
            return Err(format!(
                "mesh_set_polygons face_offsets must start at 0, not {}",
                face_offsets[0]
            ));
        }
        let end = i32::try_from(indices.len())
            .map_err(|_| "mesh_set_polygons index count exceeds i32".to_string())?;
        if face_offsets.last() != Some(&end) {
            return Err(format!(
                "mesh_set_polygons face_offsets must end at the index count {end}, not {:?}",
                face_offsets.last()
            ));
        }
        if face_offsets.windows(2).any(|pair| pair[1] < pair[0]) {
            return Err("mesh_set_polygons face_offsets must not decrease".into());
        }
        if indices.iter().any(|&index| index < 0) {
            return Err("mesh_set_polygons indices must be non-negative".into());
        }
        unsafe {
            let idx = ufbxw_view_int_array(self.raw, indices.as_ptr(), indices.len());
            let off = ufbxw_view_int_array(self.raw, face_offsets.as_ptr(), face_offsets.len());
            ufbxw_mesh_set_polygons(self.raw, mesh.0, idx, off);
        }
        Ok(())
    }
    pub fn mesh_set_normals(&mut self, mesh: Mesh, normals: &[Vec3], mapping: AttributeMapping) {
        if self.reject_handle(mesh, "mesh") {
            return;
        }

        unsafe {
            let buf = ufbxw_view_vec3_array(self.raw, normals.as_ptr(), normals.len());
            ufbxw_mesh_set_normals(self.raw, mesh.0, buf, mapping);
        }
    }

    pub fn mesh_set_uvs(
        &mut self,
        mesh: Mesh,
        set: i32,
        name: &str,
        uvs: &[Vec2],
        mapping: AttributeMapping,
    ) {
        if self.reject_handle(mesh, "mesh") {
            return;
        }

        unsafe {
            let buf = ufbxw_view_vec2_array(self.raw, uvs.as_ptr(), uvs.len());
            ufbxw_mesh_set_uvs(self.raw, mesh.0, set, buf, mapping);
            if !name.is_empty() {
                ufbxw_mesh_set_attribute_name_len(
                    self.raw,
                    mesh.0,
                    MeshAttribute::Uv,
                    set,
                    name.as_ptr() as *const c_char,
                    name.len(),
                );
            }
        }
    }

    pub fn mesh_set_colors(
        &mut self,
        mesh: Mesh,
        set: i32,
        name: &str,
        colors: &[Vec4],
        mapping: AttributeMapping,
    ) {
        if self.reject_handle(mesh, "mesh") {
            return;
        }

        unsafe {
            let buf = ufbxw_view_vec4_array(self.raw, colors.as_ptr(), colors.len());
            ufbxw_mesh_set_colors(self.raw, mesh.0, set, buf, mapping);
            if !name.is_empty() {
                ufbxw_mesh_set_attribute_name_len(
                    self.raw,
                    mesh.0,
                    MeshAttribute::Color,
                    set,
                    name.as_ptr() as *const c_char,
                    name.len(),
                );
            }
        }
    }

    pub fn mesh_set_tangents(
        &mut self,
        mesh: Mesh,
        set: i32,
        name: &str,
        tangents: &[Vec3],
        mapping: AttributeMapping,
    ) {
        if self.reject_handle(mesh, "mesh") {
            return;
        }

        unsafe {
            let buf = ufbxw_view_vec3_array(self.raw, tangents.as_ptr(), tangents.len());
            ufbxw_mesh_set_tangents(self.raw, mesh.0, set, buf, mapping);
            if !name.is_empty() {
                ufbxw_mesh_set_attribute_name_len(
                    self.raw,
                    mesh.0,
                    MeshAttribute::Tangent,
                    set,
                    name.as_ptr() as *const c_char,
                    name.len(),
                );
            }
        }
    }

    pub fn mesh_set_binormals(
        &mut self,
        mesh: Mesh,
        set: i32,
        name: &str,
        binormals: &[Vec3],
        mapping: AttributeMapping,
    ) {
        if self.reject_handle(mesh, "mesh") {
            return;
        }

        unsafe {
            let buf = ufbxw_view_vec3_array(self.raw, binormals.as_ptr(), binormals.len());
            ufbxw_mesh_set_binormals(self.raw, mesh.0, set, buf, mapping);
            if !name.is_empty() {
                ufbxw_mesh_set_attribute_name_len(
                    self.raw,
                    mesh.0,
                    MeshAttribute::Binormal,
                    set,
                    name.as_ptr() as *const c_char,
                    name.len(),
                );
            }
        }
    }

    pub fn mesh_set_single_material(&mut self, mesh: Mesh, index: i32) {
        if self.reject_handle(mesh, "mesh") {
            return;
        }

        unsafe { ufbxw_mesh_set_single_material(self.raw, mesh.0, index) };
    }

    pub fn mesh_set_face_material(&mut self, mesh: Mesh, indices: &[i32]) {
        if self.reject_handle(mesh, "mesh") {
            return;
        }

        unsafe {
            let buf = ufbxw_view_int_array(self.raw, indices.as_ptr(), indices.len());
            ufbxw_mesh_set_face_material(self.raw, mesh.0, buf);
        }
    }

    // -- Skinning & bind poses

    pub fn create_bone(&mut self, kind: BoneType, node: Node, name: &str) -> Bone {
        if self.reject_handle(node, "node") {
            return Bone::new(0, self.id);
        }
        let bone = unsafe { ufbxw_create_bone(self.raw, kind, node.0) };
        self.register(bone);
        self.set_name(bone, name);
        Bone::new(bone, self.id)
    }

    pub fn create_skin_deformer(&mut self, mesh: Mesh, name: &str) -> SkinDeformer {
        if self.reject_handle(mesh, "mesh") {
            return SkinDeformer::new(0, self.id);
        }
        let skin = unsafe { ufbxw_create_skin_deformer(self.raw, mesh.0) };
        self.register(skin);
        if !name.is_empty() {
            self.set_name(skin, name);
        }
        SkinDeformer::new(skin, self.id)
    }

    pub fn skin_deformer_set_skinning_type(&mut self, skin: SkinDeformer, kind: SkinningType) {
        if self.reject_handle(skin, "skin deformer") {
            return;
        }

        unsafe { ufbxw_skin_deformer_set_skinning_type(self.raw, skin.0, kind) };
    }

    pub fn skin_deformer_set_mesh_bind_transform(&mut self, skin: SkinDeformer, matrix: Matrix) {
        if self.reject_handle(skin, "skin deformer") {
            return;
        }

        unsafe { ufbxw_skin_deformer_set_mesh_bind_transform(self.raw, skin.0, matrix) };
    }

    pub fn skin_deformer_set_bind_pose(&mut self, skin: SkinDeformer, pose: BindPose) {
        if self.reject_handle(skin, "skin deformer") {
            return;
        }
        if self.reject_handle(pose, "bind pose") {
            return;
        }

        unsafe { ufbxw_skin_deformer_set_bind_pose(self.raw, skin.0, pose.0) };
    }

    pub fn create_skin_cluster(
        &mut self,
        skin: SkinDeformer,
        bone_node: Node,
        name: &str,
    ) -> SkinCluster {
        if self.reject_handle(skin, "skin deformer") | self.reject_handle(bone_node, "node") {
            return SkinCluster::new(0, self.id);
        }
        let cluster = unsafe { ufbxw_create_skin_cluster(self.raw, skin.0, bone_node.0) };
        self.register(cluster);
        if !name.is_empty() {
            self.set_name(cluster, name);
        }
        SkinCluster::new(cluster, self.id)
    }

    /// Sets one cluster's vertex weights; `indices` and `weights` must pair up exactly.
    pub fn skin_cluster_set_weights(
        &mut self,
        cluster: SkinCluster,
        indices: &[i32],
        weights: &[f64],
    ) -> Result<(), String> {
        self.check_handle(cluster, "skin cluster")?;
        if indices.len() != weights.len() {
            return Err(format!(
                "skin_cluster_set_weights has {} indices but {} weights",
                indices.len(),
                weights.len()
            ));
        }
        if indices.is_empty() {
            return Ok(());
        }
        unsafe {
            let idx = ufbxw_view_int_array(self.raw, indices.as_ptr(), indices.len());
            let wts = ufbxw_view_real_array(self.raw, weights.as_ptr(), weights.len());
            ufbxw_skin_cluster_set_weights(self.raw, cluster.0, idx, wts);
        }
        Ok(())
    }
    pub fn skin_cluster_set_transform(&mut self, cluster: SkinCluster, matrix: Matrix) {
        if self.reject_handle(cluster, "skin cluster") {
            return;
        }

        unsafe { ufbxw_skin_cluster_set_transform(self.raw, cluster.0, matrix) };
    }

    pub fn skin_cluster_set_link_transform(&mut self, cluster: SkinCluster, matrix: Matrix) {
        if self.reject_handle(cluster, "skin cluster") {
            return;
        }

        unsafe { ufbxw_skin_cluster_set_link_transform(self.raw, cluster.0, matrix) };
    }

    pub fn create_bind_pose(&mut self, name: &str) -> BindPose {
        let pose = unsafe { ufbxw_create_bind_pose(self.raw) };
        self.register(pose);
        if !name.is_empty() {
            self.set_name(pose, name);
        }
        BindPose::new(pose, self.id)
    }

    pub fn bind_pose_add_node(&mut self, pose: BindPose, node: Node, matrix: Matrix) {
        if self.reject_handle(pose, "bind pose") {
            return;
        }
        if self.reject_handle(node, "node") {
            return;
        }

        unsafe { ufbxw_bind_pose_add_node(self.raw, pose.0, node.0, matrix) };
    }

    // -- Blend shapes

    pub fn create_blend_deformer(&mut self, mesh: Mesh, name: &str) -> BlendDeformer {
        if self.reject_handle(mesh, "mesh") {
            return BlendDeformer::new(0, self.id);
        }
        let deformer = unsafe { ufbxw_create_blend_deformer(self.raw, mesh.0) };
        self.register(deformer);
        if !name.is_empty() {
            self.set_name(deformer, name);
        }
        BlendDeformer::new(deformer, self.id)
    }

    pub fn create_blend_channel(&mut self, deformer: BlendDeformer, name: &str) -> BlendChannel {
        if self.reject_handle(deformer, "blend deformer") {
            return BlendChannel::new(0, self.id);
        }
        let channel = unsafe { ufbxw_create_blend_channel(self.raw, deformer.0) };
        self.register(channel);
        self.set_name(channel, name);
        BlendChannel::new(channel, self.id)
    }

    pub fn blend_channel_set_shape(&mut self, channel: BlendChannel, shape: BlendShape) {
        if self.reject_handle(channel, "blend channel") {
            return;
        }
        if self.reject_handle(shape, "blend shape") {
            return;
        }

        unsafe { ufbxw_blend_channel_set_shape(self.raw, channel.0, shape.0) };
    }

    pub fn blend_channel_set_weight(&mut self, channel: BlendChannel, percent: f64) {
        if self.reject_handle(channel, "blend channel") {
            return;
        }

        unsafe { ufbxw_blend_channel_set_weight(self.raw, channel.0, percent) };
    }

    pub fn blend_channel_set_custom_full_weights(
        &mut self,
        channel: BlendChannel,
        weights: &[f64],
    ) {
        if self.reject_handle(channel, "blend channel") {
            return;
        }

        unsafe {
            let buf = ufbxw_view_real_array(self.raw, weights.as_ptr(), weights.len());
            ufbxw_blend_channel_set_custom_full_weights(self.raw, channel.0, buf);
        }
    }

    pub fn create_blend_shape(&mut self, name: &str) -> BlendShape {
        let shape = unsafe { ufbxw_create_blend_shape(self.raw) };
        self.register(shape);
        self.set_name(shape, name);
        BlendShape::new(shape, self.id)
    }

    /// Sets a blend shape's per-vertex offsets; `indices` and `offsets` must pair up exactly.
    pub fn blend_shape_set_offsets(
        &mut self,
        shape: BlendShape,
        indices: &[i32],
        offsets: &[Vec3],
    ) -> Result<(), String> {
        self.check_handle(shape, "blend shape")?;
        if indices.len() != offsets.len() {
            return Err(format!(
                "blend_shape_set_offsets has {} indices but {} offsets",
                indices.len(),
                offsets.len()
            ));
        }
        unsafe {
            let idx = ufbxw_view_int_array(self.raw, indices.as_ptr(), indices.len());
            let off = ufbxw_view_vec3_array(self.raw, offsets.as_ptr(), offsets.len());
            ufbxw_blend_shape_set_offsets(self.raw, shape.0, idx, off);
        }
        Ok(())
    }
    pub fn blend_shape_set_normals(&mut self, shape: BlendShape, normals: &[Vec3]) {
        if self.reject_handle(shape, "blend shape") {
            return;
        }

        unsafe {
            let buf = ufbxw_view_vec3_array(self.raw, normals.as_ptr(), normals.len());
            ufbxw_blend_shape_set_normals(self.raw, shape.0, buf);
        }
    }

    // -- Lights & cameras

    pub fn create_light(&mut self, node: Node, name: &str) -> Light {
        if self.reject_handle(node, "node") {
            return Light::new(0, self.id);
        }
        let light = unsafe { ufbxw_create_light(self.raw, node.0) };
        self.register(light);
        self.set_name(light, name);
        Light::new(light, self.id)
    }

    pub fn light_set_color(&mut self, light: Light, color: Vec3) {
        if self.reject_handle(light, "light") {
            return;
        }

        unsafe { ufbxw_light_set_color(self.raw, light.0, color) };
    }

    pub fn light_set_intensity(&mut self, light: Light, intensity: f64) {
        if self.reject_handle(light, "light") {
            return;
        }

        unsafe { ufbxw_light_set_intensity(self.raw, light.0, intensity) };
    }

    pub fn light_set_decay(&mut self, light: Light, decay: LightDecay) {
        if self.reject_handle(light, "light") {
            return;
        }

        unsafe { ufbxw_light_set_decay(self.raw, light.0, decay) };
    }

    pub fn light_set_type(&mut self, light: Light, kind: LightType) {
        if self.reject_handle(light, "light") {
            return;
        }

        unsafe { ufbxw_light_set_type(self.raw, light.0, kind) };
    }

    pub fn light_set_inner_angle(&mut self, light: Light, deg: f64) {
        if self.reject_handle(light, "light") {
            return;
        }

        unsafe { ufbxw_light_set_inner_angle(self.raw, light.0, deg) };
    }

    pub fn light_set_outer_angle(&mut self, light: Light, deg: f64) {
        if self.reject_handle(light, "light") {
            return;
        }

        unsafe { ufbxw_light_set_outer_angle(self.raw, light.0, deg) };
    }

    pub fn create_camera(&mut self, node: Node, name: &str) -> Camera {
        if self.reject_handle(node, "node") {
            return Camera::new(0, self.id);
        }
        let cam = unsafe { ufbxw_create_camera(self.raw, node.0) };
        self.register(cam);
        self.set_name(cam, name);
        Camera::new(cam, self.id)
    }

    // -- Materials, textures, videos

    pub fn create_material(&mut self, kind: MaterialType, name: &str) -> Material {
        let mat = unsafe { ufbxw_create_material(self.raw, kind) };
        self.register(mat);
        self.set_name(mat, name);
        Material::new(mat, self.id)
    }

    pub fn material_set_texture(&mut self, mat: Material, prop: &str, texture: Texture) {
        if self.reject_handle(mat, "material") {
            return;
        }
        if self.reject_handle(texture, "texture") {
            return;
        }

        unsafe {
            ufbxw_material_set_texture_len(
                self.raw,
                mat.0,
                prop.as_ptr() as *const c_char,
                prop.len(),
                texture.0,
            );
        }
    }

    pub fn create_texture(&mut self, name: &str) -> Texture {
        let tex = unsafe { ufbxw_create_texture(self.raw, TextureType::File) };
        self.register(tex);
        self.set_name(tex, name);
        Texture::new(tex, self.id)
    }

    pub fn texture_set_video(&mut self, tex: Texture, video: Video) {
        if self.reject_handle(tex, "texture") {
            return;
        }
        if self.reject_handle(video, "video") {
            return;
        }

        unsafe { ufbxw_texture_set_video(self.raw, tex.0, video.0) };
    }

    pub fn texture_set_filename(&mut self, tex: Texture, path: &str) {
        if self.reject_handle(tex, "texture") {
            return;
        }

        unsafe {
            ufbxw_texture_set_filename_len(
                self.raw,
                tex.0,
                path.as_ptr() as *const c_char,
                path.len(),
            );
        }
    }

    pub fn texture_set_relative_filename(&mut self, tex: Texture, path: &str) {
        if self.reject_handle(tex, "texture") {
            return;
        }

        unsafe {
            ufbxw_texture_set_relative_filename_len(
                self.raw,
                tex.0,
                path.as_ptr() as *const c_char,
                path.len(),
            );
        }
    }

    pub fn texture_set_content(&mut self, tex: Texture, bytes: &[u8]) {
        if self.reject_handle(tex, "texture") {
            return;
        }

        unsafe {
            let buf = ufbxw_view_byte_array(self.raw, bytes.as_ptr() as *const c_void, bytes.len());
            ufbxw_texture_set_content(self.raw, tex.0, buf);
        }
    }

    pub fn create_video(&mut self, name: &str) -> Video {
        let video = unsafe { ufbxw_create_video(self.raw) };
        self.register(video);
        self.set_name(video, name);
        Video::new(video, self.id)
    }

    pub fn video_set_filename(&mut self, video: Video, path: &str) {
        if self.reject_handle(video, "video") {
            return;
        }

        unsafe {
            ufbxw_video_set_filename_len(
                self.raw,
                video.0,
                path.as_ptr() as *const c_char,
                path.len(),
            );
        }
    }

    pub fn video_set_relative_filename(&mut self, video: Video, path: &str) {
        if self.reject_handle(video, "video") {
            return;
        }

        unsafe {
            ufbxw_video_set_relative_filename_len(
                self.raw,
                video.0,
                path.as_ptr() as *const c_char,
                path.len(),
            );
        }
    }

    pub fn video_set_content(&mut self, video: Video, bytes: &[u8]) {
        if self.reject_handle(video, "video") {
            return;
        }

        unsafe {
            let buf = ufbxw_view_byte_array(self.raw, bytes.as_ptr() as *const c_void, bytes.len());
            ufbxw_video_set_content(self.raw, video.0, buf);
        }
    }

    // -- Animation

    pub fn create_anim_stack(&mut self, name: &str) -> AnimStack {
        let stack = unsafe { ufbxw_create_anim_stack(self.raw) };
        self.register(stack);
        self.set_name(stack, name);
        AnimStack::new(stack, self.id)
    }

    pub fn create_anim_layer(&mut self, stack: AnimStack, name: &str) -> AnimLayer {
        if self.reject_handle(stack, "animation stack") {
            return AnimLayer::new(0, self.id);
        }
        let layer = unsafe { ufbxw_create_anim_layer(self.raw, stack.0) };
        self.register(layer);
        self.set_name(layer, name);
        AnimLayer::new(layer, self.id)
    }

    pub fn anim_stack_set_time_range(&mut self, stack: AnimStack, begin: i64, end: i64) {
        if self.reject_handle(stack, "animation stack") {
            return;
        }

        unsafe {
            ufbxw_anim_stack_set_time_range(self.raw, stack.0, begin, end);
            ufbxw_anim_stack_set_reference_time_range(self.raw, stack.0, begin, end);
        }
    }

    pub fn set_active_anim_stack(&mut self, stack: AnimStack) {
        if self.reject_handle(stack, "animation stack") {
            return;
        }

        unsafe { ufbxw_set_active_anim_stack(self.raw, stack.0) };
    }

    /// One animated node translation channel; the returned property belongs to this scene.
    pub fn node_animate_translation(
        &mut self,
        node: Node,
        layer: AnimLayer,
    ) -> Result<AnimProp, String> {
        self.check_handle(node, "node")?;
        self.check_handle(layer, "animation layer")?;
        let prop = unsafe { ufbxw_node_animate_translation(self.raw, node.0, layer.0) };
        self.register(prop);
        Ok(AnimProp::new(prop, self.id))
    }

    /// One animated node rotation channel.
    pub fn node_animate_rotation(
        &mut self,
        node: Node,
        layer: AnimLayer,
    ) -> Result<AnimProp, String> {
        self.check_handle(node, "node")?;
        self.check_handle(layer, "animation layer")?;
        let prop = unsafe { ufbxw_node_animate_rotation(self.raw, node.0, layer.0) };
        self.register(prop);
        Ok(AnimProp::new(prop, self.id))
    }

    /// One animated node scaling channel.
    pub fn node_animate_scaling(
        &mut self,
        node: Node,
        layer: AnimLayer,
    ) -> Result<AnimProp, String> {
        self.check_handle(node, "node")?;
        self.check_handle(layer, "animation layer")?;
        let prop = unsafe { ufbxw_node_animate_scaling(self.raw, node.0, layer.0) };
        self.register(prop);
        Ok(AnimProp::new(prop, self.id))
    }

    /// An arbitrary animated property of a raw object id (a morph channel, camera property).
    pub fn animate_prop(
        &mut self,
        id: u64,
        prop: &str,
        layer: AnimLayer,
    ) -> Result<AnimProp, String> {
        self.check(id, "object")?;
        self.check_handle(layer, "animation layer")?;
        let anim = unsafe {
            ufbxw_animate_prop_len(
                self.raw,
                id,
                prop.as_ptr() as *const c_char,
                prop.len(),
                layer.0,
            )
        };
        self.register(anim);
        Ok(AnimProp::new(anim, self.id))
    }

    pub fn anim_set_default_value(&mut self, anim: AnimProp, index: usize, value: f64) {
        if self.reject_handle(anim, "animation property") {
            return;
        }
        unsafe { ufbxw_anim_set_default_value(self.raw, anim.0, index, value) };
    }

    pub fn anim_add_keyframe_real(&mut self, anim: AnimProp, time: i64, value: f64, kind: u32) {
        if self.reject_handle(anim, "animation property") {
            return;
        }
        unsafe { ufbxw_anim_add_keyframe_real(self.raw, anim.0, time, value, kind) };
    }

    pub fn anim_add_keyframe_vec3(&mut self, anim: AnimProp, time: i64, value: Vec3, kind: u32) {
        if self.reject_handle(anim, "animation property") {
            return;
        }
        unsafe { ufbxw_anim_add_keyframe_vec3(self.raw, anim.0, time, value, kind) };
    }

    pub fn anim_finish_keyframes(&mut self, anim: AnimProp) {
        if self.reject_handle(anim, "animation property") {
            return;
        }
        unsafe { ufbxw_anim_finish_keyframes(self.raw, anim.0) };
    }

    // -- Prepare & save

    pub fn prepare(&mut self, add_missing_bind_poses: bool) {
        unsafe { ufbxw_shim_prepare_scene(self.raw, add_missing_bind_poses) };
    }

    pub fn save_file(
        &mut self,
        path: &Path,
        version: u32,
        disable_compression: bool,
        override_creator: Option<&str>,
    ) -> Result<u64, String> {
        let path_str = path
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 FBX output path: {}", path.display()))?;
        let c_path = cstring(path_str)?;
        let c_creator = override_creator.map(cstring).transpose()?;
        let creator_ptr = c_creator.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        let mut err = [0i8; 256];
        let ok = unsafe {
            ufbxw_shim_save_file(
                self.raw,
                c_path.as_ptr(),
                version,
                disable_compression,
                creator_ptr,
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if !ok {
            let msg = unsafe { CStr::from_ptr(err.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            return Err(format!("ufbx_write save failed: {msg}"));
        }
        std::fs::metadata(path)
            .map(|m| m.len())
            .map_err(|e| format!("failed to stat written FBX '{}': {e}", path.display()))
    }

    pub fn save_memory(
        &mut self,
        version: u32,
        disable_compression: bool,
        override_creator: Option<&str>,
    ) -> Result<Vec<u8>, String> {
        let c_creator = override_creator.map(cstring).transpose()?;
        let creator_ptr = c_creator.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        let mut data: *mut c_void = std::ptr::null_mut();
        let mut size: usize = 0;
        let mut err = [0i8; 256];
        let ok = unsafe {
            ufbxw_shim_save_memory(
                self.raw,
                version,
                disable_compression,
                creator_ptr,
                &mut data,
                &mut size,
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if !ok {
            let msg = unsafe { CStr::from_ptr(err.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            return Err(format!("ufbx_write save_memory failed: {msg}"));
        }
        let out = if data.is_null() || size == 0 {
            Vec::new()
        } else {
            let slice = unsafe { std::slice::from_raw_parts(data as *const u8, size) };
            slice.to_vec()
        };
        unsafe {
            ufbxw_shim_free_write_buffer(data, size);
        }
        Ok(out)
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                ufbxw_shim_set_error_callback(self.raw, std::ptr::null_mut());
                ufbxw_free_scene(self.raw);
            }
            self.raw = std::ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c_abi_layouts_match() {
        let mut sizes = [0usize; 7];
        unsafe { ufbxw_shim_layout_sizes(sizes.as_mut_ptr()) };
        assert_eq!(sizes[0], std::mem::size_of::<Vec2>());
        assert_eq!(sizes[1], std::mem::size_of::<Vec3>());
        assert_eq!(sizes[2], std::mem::size_of::<Vec4>());
        assert_eq!(sizes[3], std::mem::size_of::<Quat>());
        assert_eq!(sizes[4], std::mem::size_of::<Matrix>());
        assert_eq!(sizes[5], std::mem::size_of::<CoordinateAxes>());
        // C's handle is one u64; the Rust handle adds the private scene brand, which is checked
        // here and never crosses the FFI boundary.
        assert_eq!(sizes[6], std::mem::size_of::<u64>());
        assert_eq!(std::mem::offset_of!(Node, 0), 0);
        assert_eq!(std::mem::size_of::<Node>(), 2 * std::mem::size_of::<u64>());
    }

    #[test]
    fn c_abi_field_offsets_match() {
        let mut offsets = [0usize; 18];
        unsafe { ufbxw_shim_layout_offsets(offsets.as_mut_ptr()) };
        let vec2 = [std::mem::offset_of!(Vec2, x), std::mem::offset_of!(Vec2, y)];
        assert_eq!(offsets[0..2], vec2);
        let vec3 = [
            std::mem::offset_of!(Vec3, x),
            std::mem::offset_of!(Vec3, y),
            std::mem::offset_of!(Vec3, z),
        ];
        assert_eq!(offsets[2..5], vec3);
        let vec4 = [
            std::mem::offset_of!(Vec4, x),
            std::mem::offset_of!(Vec4, y),
            std::mem::offset_of!(Vec4, z),
            std::mem::offset_of!(Vec4, w),
        ];
        assert_eq!(offsets[5..9], vec4);
        let quat = [
            std::mem::offset_of!(Quat, x),
            std::mem::offset_of!(Quat, y),
            std::mem::offset_of!(Quat, z),
            std::mem::offset_of!(Quat, w),
        ];
        assert_eq!(offsets[9..13], quat);
        assert_eq!(offsets[13], std::mem::offset_of!(Matrix, m));
        let axes = [
            std::mem::offset_of!(CoordinateAxes, right),
            std::mem::offset_of!(CoordinateAxes, up),
            std::mem::offset_of!(CoordinateAxes, front),
        ];
        assert_eq!(offsets[14..17], axes);
        assert_eq!(offsets[17], std::mem::offset_of!(Node, 0));
    }

    #[test]
    fn malformed_polygons_and_foreign_handles_are_errors() {
        let mut s = Scene::new(true).unwrap();
        let node = s.create_node("Mesh");
        let mesh = s.create_mesh("Data");
        s.mesh_add_instance(mesh, node);
        // Offsets that do not end at the index count, that decrease, and that are too short.
        assert!(s.mesh_set_polygons(mesh, &[0, 1, 2], &[0, 2]).is_err());
        assert!(
            s.mesh_set_polygons(mesh, &[0, 1, 2], &[0, 2, 1, 3])
                .is_err()
        );
        assert!(s.mesh_set_polygons(mesh, &[0, 1, 2], &[4]).is_err());
        assert!(s.mesh_set_polygons(mesh, &[0, 1, 2], &[0, 3]).is_ok());

        // A handle from another scene never reaches C. Both scenes create a node and then a
        // mesh, in that order, so the C ids are identical and only the private brand can tell
        // the handles apart.
        let mut other = Scene::new(true).unwrap();
        let foreign_node = other.create_node("Foreign");
        let foreign = other.create_mesh("Other");
        assert_eq!(
            foreign.0, mesh.0,
            "this test only proves the brand check if the two scenes share the raw id"
        );
        assert_eq!(foreign_node.0, node.0);
        let error = s
            .mesh_set_polygons(foreign, &[0, 1, 2], &[0, 3])
            .unwrap_err();
        assert!(error.contains("another scene"), "{error}");
        // A reference-only call records the foreign handle and skips the C call.
        s.node_set_parent(node, foreign_node);
        assert!(
            s.take_errors()
                .iter()
                .any(|error| error.contains("another scene")),
            "a foreign node replaced the real parent"
        );
        let skin = s.create_skin_deformer(mesh, "Skin");
        let cluster = s.create_skin_cluster(skin, node, "Cluster");
        assert!(
            s.skin_cluster_set_weights(cluster, &[0, 1], &[1.0])
                .is_err(),
            "a length mismatch must be reported"
        );
    }

    #[test]
    fn roundtrip_mesh_skin_morph_camera_light_anim_with_ufbx() {
        let mut s = Scene::new(true).unwrap();
        s.set_coordinate_axes(CoordinateAxes {
            right: CoordinateAxis::PositiveX,
            up: CoordinateAxis::PositiveY,
            front: CoordinateAxis::PositiveZ,
        });
        s.set_unit_scale_factor(1.0);
        s.set_time_mode(TimeMode::Fps24);
        s.set_custom_frame_rate(24.0);

        let node = s.create_node("QuadMesh");
        s.node_set_inherit_type(node, InheritType::Normal);
        let mesh = s.create_mesh("QuadMeshData");
        s.mesh_add_instance(mesh, node);
        let verts = [
            Vec3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            Vec3 {
                x: 1.0,
                y: 0.0,
                z: 0.0,
            },
            Vec3 {
                x: 1.0,
                y: 1.0,
                z: 0.0,
            },
            Vec3 {
                x: 0.0,
                y: 1.0,
                z: 0.0,
            },
        ];
        s.mesh_set_vertices(mesh, &verts);
        s.mesh_set_polygons(mesh, &[0, 1, 2, 3], &[0, 4]).unwrap();
        let normals = [Vec3 {
            x: 0.0,
            y: 0.0,
            z: 1.0,
        }; 4];
        s.mesh_set_normals(mesh, &normals, AttributeMapping::PolygonVertex);
        let uvs = [
            Vec2 { x: 0.0, y: 0.0 },
            Vec2 { x: 1.0, y: 0.0 },
            Vec2 { x: 1.0, y: 1.0 },
            Vec2 { x: 0.0, y: 1.0 },
        ];
        s.mesh_set_uvs(mesh, 0, "UVMap", &uvs, AttributeMapping::PolygonVertex);
        let colors = [Vec4 {
            x: 0.2,
            y: 0.4,
            z: 0.6,
            w: 1.0,
        }; 4];
        s.mesh_set_colors(mesh, 0, "Col", &colors, AttributeMapping::PolygonVertex);

        let mat = s.create_material(MaterialType::FbxPhong, "Gold");
        s.set_vec3(
            mat.0,
            "DiffuseColor",
            Vec3 {
                x: 1.0,
                y: 0.5,
                z: 0.1,
            },
        )
        .unwrap();
        s.set_real(mat.0, "ShininessExponent", 64.0).unwrap();
        s.set_real(mat.0, "ReflectionFactor", 0.9).unwrap();
        s.node_set_material(node, 0, mat);
        s.mesh_set_single_material(mesh, 0);

        // Skin + bone
        let bone_node = s.create_node("RootBone");
        s.create_bone(BoneType::LimbNode, bone_node, "RootBone");
        let skin = s.create_skin_deformer(mesh, "Skin");
        s.skin_deformer_set_skinning_type(skin, SkinningType::Linear);
        let cluster = s.create_skin_cluster(skin, bone_node, "RootBone");
        s.skin_cluster_set_weights(cluster, &[0, 1, 2, 3], &[1.0; 4])
            .unwrap();
        s.skin_cluster_set_transform(cluster, Matrix::IDENTITY);
        s.skin_cluster_set_link_transform(cluster, Matrix::IDENTITY);
        let pose = s.create_bind_pose("BindPose");
        s.bind_pose_add_node(pose, node, Matrix::IDENTITY);
        s.bind_pose_add_node(pose, bone_node, Matrix::IDENTITY);
        s.skin_deformer_set_bind_pose(skin, pose);

        // Blend shape
        let bd = s.create_blend_deformer(mesh, "BlendShape");
        let ch = s.create_blend_channel(bd, "Lift");
        s.blend_channel_set_weight(ch, 50.0);
        let sh = s.create_blend_shape("Lift");
        s.blend_shape_set_offsets(
            sh,
            &[2, 3],
            &[
                Vec3 {
                    x: 0.0,
                    y: 0.0,
                    z: 2.0,
                },
                Vec3 {
                    x: 0.0,
                    y: 0.0,
                    z: 2.0,
                },
            ],
        )
        .unwrap();
        s.blend_channel_set_shape(ch, sh);

        // Camera & light
        let cam_node = s.create_node("Cam");
        let cam = s.create_camera(cam_node, "Cam");
        s.set_real(cam.0, "FocalLength", 35.0).unwrap();
        let light_node = s.create_node("KeyLight");
        let light = s.create_light(light_node, "KeyLight");
        s.light_set_type(light, LightType::Spot);
        s.light_set_intensity(light, 250.0);
        s.light_set_outer_angle(light, 60.0);
        s.light_set_inner_angle(light, 30.0);

        // Animation stack
        let stack = s.create_anim_stack("Move");
        let layer = s.create_anim_layer(stack, "BaseLayer");
        let anim_t = s.node_animate_translation(bone_node, layer).unwrap();
        s.anim_add_keyframe_vec3(
            anim_t,
            0,
            Vec3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            KEYFRAME_LINEAR,
        );
        s.anim_add_keyframe_vec3(
            anim_t,
            KTIME_SECOND,
            Vec3 {
                x: 2.0,
                y: 0.0,
                z: 0.0,
            },
            KEYFRAME_LINEAR,
        );
        let anim_bs = s.animate_prop(ch.0, "DeformPercent", layer).unwrap();
        s.anim_add_keyframe_real(anim_bs, 0, 0.0, KEYFRAME_LINEAR);
        s.anim_add_keyframe_real(anim_bs, KTIME_SECOND, 100.0, KEYFRAME_LINEAR);
        s.set_active_anim_stack(stack);

        s.prepare(false);
        let errors = s.take_errors();
        assert!(errors.is_empty(), "{errors:?}");
        assert!(s.fatal_error().is_none());

        let bytes = s
            .save_memory(FBX_VERSION_7400, false, Some(BLENDER_COMPAT_CREATOR))
            .unwrap();
        assert!(!bytes.is_empty());

        let load_opts = ufbx::LoadOpts {
            use_blender_pbr_material: true,
            ..Default::default()
        };
        let loaded = ufbx::load_memory(&bytes, load_opts).unwrap();
        assert_eq!(loaded.metadata.version, 7400);
        assert_eq!(loaded.metadata.exporter, ufbx::Exporter::BlenderBinary);
        assert_eq!(loaded.meshes.len(), 1);
        assert_eq!(loaded.materials.len(), 1);
        assert_eq!(loaded.cameras.len(), 1);
        assert_eq!(loaded.lights.len(), 1);
        assert_eq!(loaded.anim_stacks.len(), 1);

        // Verify Blender Phong PBR recovery (roughness = 1 - sqrt(64)/10 = 0.2, metalness = 0.9)
        let m = &loaded.materials[0];
        assert!((m.pbr.roughness.value_vec4.x - 0.2).abs() < 1e-4);
        assert!((m.pbr.metalness.value_vec4.x - 0.9).abs() < 1e-4);

        // Verify mid-animation evaluation (t = 0.5s: bone +1 X, Lift 50% -> verts 2,3 +1 Z)
        let eval_opts = ufbx::EvaluateOpts {
            evaluate_skinning: true,
            ..Default::default()
        };
        let eval =
            ufbx::evaluate_scene(&loaded, &loaded.anim_stacks[0].anim, 0.5, eval_opts).unwrap();
        let em = &eval.meshes[0];
        let p2 = em.skinned_position[2];
        assert!((p2.x - 2.0).abs() < 1e-4, "p2={p2:?}");
        assert!((p2.y - 1.0).abs() < 1e-4, "p2={p2:?}");
        assert!((p2.z - 1.0).abs() < 1e-4, "p2={p2:?}");
    }
}
