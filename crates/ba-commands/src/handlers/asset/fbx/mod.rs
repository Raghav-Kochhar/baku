//! Native FBX 7.4 binary export over `ufbx-write`, reusing shared RNA extraction
//! in `asset::scene`.

mod animation;
mod camera;
mod material;
mod mesh;
mod morph;
mod skin;

use std::collections::{HashMap, HashSet};
use std::f64::consts::FRAC_PI_2;
use std::path::Path;

use blender_sys::BlenderEngine;
use glam::{DMat4, DQuat, DVec3, DVec4, Mat4};
use serde_json::{Value, json};
use ufbx_write::{
    BLENDER_COMPAT_CREATOR, Camera, CoordinateAxes, CoordinateAxis, FBX_VERSION_7400, InheritType,
    Matrix, Node, PropType, Quat as FbxQuat, RotationOrder, Scene, TimeMode, Vec3,
    quat_to_euler_deg,
};

use super::ExportRequest;
use super::scene::{self, Result, rna::R};

/// Blender (+Y forward, +Z up) -> FBX default (-Z forward, +Y up): Rx(-90°).
const AXIS: DMat4 = DMat4::from_cols(DVec4::X, DVec4::NEG_Z, DVec4::Y, DVec4::W);

fn mat_convert_camera() -> DMat4 {
    DMat4::from_rotation_y(FRAC_PI_2)
}

fn mat_convert_light() -> DMat4 {
    DMat4::from_rotation_x(FRAC_PI_2)
}

fn type_convert(ob_type: &str) -> DMat4 {
    match ob_type {
        "CAMERA" => mat_convert_camera(),
        "LIGHT" => mat_convert_light(),
        _ => DMat4::IDENTITY,
    }
}

fn f32_to_dmat4(m: Mat4) -> DMat4 {
    DMat4::from_cols_array(&m.to_cols_array().map(|v| v as f64))
}

fn dinverse(m: DMat4) -> DMat4 {
    if m.determinant() == 0.0 {
        DMat4::IDENTITY
    } else {
        m.inverse()
    }
}

fn to_vec3(v: DVec3) -> Vec3 {
    Vec3 {
        x: v.x,
        y: v.y,
        z: v.z,
    }
}

fn to_matrix(m: DMat4) -> Matrix {
    Matrix {
        m: m.to_cols_array(),
    }
}

fn decompose_dmat4(m: DMat4) -> (DVec3, DQuat, DVec3) {
    let (scale, rotation, translation) = m.to_scale_rotation_translation();
    let rotation = if rotation.is_finite() {
        rotation.normalize()
    } else {
        DQuat::IDENTITY
    };
    (translation, rotation, scale)
}

fn decompose_fbx(m: DMat4) -> (Vec3, Vec3, Vec3) {
    let (t, q, s) = decompose_dmat4(m);
    let rot = quat_to_euler_deg(
        FbxQuat {
            x: q.x,
            y: q.y,
            z: q.z,
            w: q.w,
        },
        RotationOrder::Xyz,
    );
    (to_vec3(t), rot, to_vec3(s))
}

struct FbxCtx<'a> {
    pub fbx: Scene,
    pub export_dir: &'a Path,
    pub global_matrix: DMat4,
    pub global_scale: f64,
    pub warnings: Vec<String>,
    pub materials: HashMap<String, ufbx_write::Material>,
    /// Video by source identity, with the portable path it was given.
    pub videos: HashMap<String, (ufbx_write::Video, String)>,
    /// Relative texture names already taken, so two images never overwrite one sidecar.
    pub used_texture_names: HashSet<String>,
    /// Texture sidecars staged during gather; published only after the whole gather succeeds.
    pub sidecars: Vec<material::Sidecar>,
    /// `use_custom_props`: export each object's ID properties as FBX properties.
    pub custom_props: bool,
}

impl<'a> FbxCtx<'a> {
    pub fn set_node_trs(&mut self, node: Node, m: DMat4) {
        let (t, r, s) = decompose_fbx(m);
        self.fbx.node_set_translation(node, t);
        self.fbx.node_set_rotation_order(node, RotationOrder::Xyz);
        self.fbx.node_set_rotation(node, r);
        self.fbx.node_set_scaling(node, s);
        self.fbx.node_set_inherit_type(node, InheritType::Normal);
    }
}

/// `use_custom_props`: an object's ID properties become FBX properties on its node.
///
/// Blender's exporter maps scalar ID properties to the matching FBX property type; groups and
/// arrays have no single-value equivalent and are reported instead of silently dropped.
fn write_custom_props(ctx: &mut FbxCtx<'_>, ob: R, node: Node) -> Result<()> {
    if !ctx.custom_props {
        return Ok(());
    }
    let name = ob.string("name").unwrap_or_default();
    let keys = blender_sys::rna::idprop_keys(ob.0).map_err(|error| error.message)?;
    let keys: Vec<String> = serde_json::from_str(&keys)
        .map_err(|error| format!("{name}: malformed custom property names: {error}"))?;
    for key in keys {
        if key.is_empty() {
            continue;
        }
        let value = match blender_sys::rna::idprop_get(ob.0, &key) {
            Ok(value) => value,
            Err(error) => {
                // A property group is an ID handle reached through a path, not a value.
                if let Ok(found) =
                    blender_sys::rna::path_resolve(ob.0, &format!("[{}]", json!(key)), true)
                    && found.tag == blender_sys::rna::HANDLE
                {
                    ctx.warnings.push(format!(
                        "{name}: custom property group '{key}' is not exported to FBX"
                    ));
                    continue;
                }
                return Err(format!(
                    "{name}: custom property '{key}': {}",
                    error.message
                ));
            }
        };
        use blender_sys::rna;
        match value.tag {
            rna::BOOL => ctx.fbx.add_bool(
                node.0,
                &key,
                PropType::Bool,
                value.num != 0.,
            )?,
            rna::NUMBER if value.num.is_finite() => {
                ctx.fbx.add_real(node.0, &key, PropType::Number, value.num)?
            }
            rna::STRING => {
                ctx.fbx
                    .add_string(node.0, &key, PropType::String, &value.text())?
            }
            rna::ARRAY if value.numbers().len() == 3 => {
                let values = value.numbers();
                ctx.fbx.add_vec3(
                    node.0,
                    &key,
                    PropType::Vector,
                    Vec3 {
                        x: values[0],
                        y: values[1],
                        z: values[2],
                    },
                )?
            }
            rna::NUMBER => {
                ctx.warnings.push(format!(
                    "{name}: custom property '{key}' is not finite and was not exported"
                ))
            }
            _ => ctx.warnings.push(format!(
                "{name}: custom property '{key}' has no single-value FBX equivalent and was not exported"
            )),
        }
    }
    Ok(())
}

struct FbxObject {
    pub ob: R,
    pub ob_type: String,
    pub name: String,
    pub node: Node,
    pub parent_idx: Option<usize>,
    pub bone_parent_length: Option<f64>,
    pub skinned: bool,
    pub camera: Option<Camera>,
    pub joints: Vec<skin::FbxJoint>,
    pub morphs: Vec<morph::FbxMorphChannel>,
}

/// Computes an object's FBX transform matrix matching Blender's `ObjectWrapper.fbx_object_matrix`
/// (`fbx_utils.py:1752-1816`):
/// - Root or skinned mesh (`is_global`): `global_matrix * ob.matrix_world * type_convert(ob)`
/// - Bone-parented child: `Translation(0, parent_bone_length, 0) * ob.matrix_local * type_convert(ob)`
/// - Normal child: `inv(type_convert(parent)) * ob.matrix_local * type_convert(ob)`
fn object_fbx_matrix(
    global_matrix: DMat4,
    ob: R,
    ob_type: &str,
    parent_type: Option<&str>,
    bone_parent_length: Option<f64>,
    is_global: bool,
) -> Result<DMat4> {
    let c_ob = type_convert(ob_type);
    if is_global {
        let world = f32_to_dmat4(ob.matrix("matrix_world")?);
        return Ok(global_matrix * world * c_ob);
    }
    let local = f32_to_dmat4(ob.matrix("matrix_local")?);
    if let Some(bone_len) = bone_parent_length {
        return Ok(DMat4::from_translation(DVec3::new(0.0, bone_len, 0.0)) * local * c_ob);
    }
    let c_parent = parent_type.map(type_convert).unwrap_or(DMat4::IDENTITY);
    Ok(dinverse(c_parent) * local * c_ob)
}

pub(super) fn export(engine: &BlenderEngine, request: &ExportRequest) -> Result<Value> {
    let out_path = Path::new(&request.path);
    let export_dir = out_path.parent().unwrap_or_else(|| Path::new(""));

    // One transaction owns the frame, mode and selection this export borrows from the user's
    // scene; its restoration errors are reported instead of dropped.
    let mut guard = scene::guard::SceneRestoreGuard::capture(engine, None)?;
    let scene_handle = guard.scene();
    let gathered = gather(
        engine,
        scene_handle,
        request,
        export_dir,
        out_path,
        &mut guard,
    );
    let (mut ctx, names) = scene::combine(gathered, guard.finish())?;

    // The whole gather succeeded: publish the staged texture sidecars now, so a failure while
    // sampling never leaves new textures behind and no filename points at a missing file.
    for sidecar in std::mem::take(&mut ctx.sidecars) {
        sidecar.publish(export_dir)?;
    }

    ctx.fbx.prepare(false);
    let api_errors = ctx.fbx.take_errors();
    for err in api_errors {
        ctx.warnings.push(err);
    }
    if let Some(fatal) = ctx.fbx.fatal_error() {
        return Err(format!("FBX scene error: {fatal}"));
    }

    let bytes = ctx.fbx.save_file(
        out_path,
        FBX_VERSION_7400,
        false,
        Some(BLENDER_COMPAT_CREATOR),
    )?;
    let mut result = json!({"objects": names, "bytes": bytes});
    ba_spec::deprecated::attach_warnings(&mut result, &ctx.warnings);
    Ok(result)
}

fn time_mode_for_fps(fps: f64) -> TimeMode {
    const TABLE: &[(f64, TimeMode)] = &[
        (120.0, TimeMode::Fps120),
        (100.0, TimeMode::Fps100),
        (60.0, TimeMode::Fps60),
        (50.0, TimeMode::Fps50),
        (48.0, TimeMode::Fps48),
        (30.0, TimeMode::Fps30),
        (30.0 / 1.001, TimeMode::NtscFullFrame),
        (25.0, TimeMode::Pal),
        (24.0, TimeMode::Fps24),
        (24.0 / 1.001, TimeMode::FilmFullFrame),
        (96.0, TimeMode::Fps96),
        (72.0, TimeMode::Fps72),
        (60.0 / 1.001, TimeMode::Fps59_94),
    ];
    for &(ref_fps, mode) in TABLE {
        if (fps - ref_fps).abs() <= 1e-4 * ref_fps.max(1.0) {
            return mode;
        }
    }
    TimeMode::Custom
}

fn find_armature_indices(
    modifiers: &[R],
    by_id: &HashMap<u64, usize>,
    objects: &[FbxObject],
    parent_idx: Option<usize>,
) -> Result<Vec<usize>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for modifier in modifiers {
        if modifier.string("type")? == "ARMATURE"
            && modifier.boolean("use_vertex_groups").unwrap_or(true)
            && let Some(rig) = modifier.opt("object")?
            && let Some(&idx) = by_id.get(&rig.0.to_bits())
            && !objects[idx].joints.is_empty()
            && seen.insert(idx)
        {
            out.push(idx);
        }
    }
    // If the mesh is parented to one of its armatures, emit that armature's SkinDeformer last
    // so Blender's importer (which parents the mesh to the last deformer's armature) restores
    // the original parent cleanly.
    if let Some(p) = parent_idx
        && let Some(pos) = out.iter().position(|&idx| idx == p)
        && pos + 1 < out.len()
    {
        let primary = out.remove(pos);
        out.push(primary);
    }
    Ok(out)
}

fn gather<'a>(
    engine: &BlenderEngine,
    scene: R,
    request: &ExportRequest,
    export_dir: &'a Path,
    out_path: &Path,
    guard: &mut scene::guard::SceneRestoreGuard<'_>,
) -> Result<(FbxCtx<'a>, Vec<String>)> {
    // Evaluate current frame and view layer so `matrix_world`, animated transforms,
    // pose bones, shape keys and material values are up to date (matching `export_fbx_bin.py`).
    let cur_frame = scene.int("frame_current")?;
    let cur_subframe = scene.num("frame_subframe")?;
    scene.frame_set(cur_frame, cur_subframe)?;
    if let Ok(vl) = R::context().and_then(|c| c.ptr("view_layer")) {
        let _ = vl.invoke("update");
    }

    let mut fbx = Scene::new(true)?;
    fbx.set_coordinate_axes(CoordinateAxes {
        right: CoordinateAxis::PositiveX,
        up: CoordinateAxis::PositiveY,
        front: CoordinateAxis::PositiveZ,
    });
    fbx.set_unit_scale_factor(1.0);
    let gs = fbx.global_settings_id();
    let _ = fbx.set_real(gs, "OriginalUnitScaleFactor", 1.0);

    let fps = scene::frames_per_second(scene) as f64;
    let time_mode = time_mode_for_fps(fps);
    fbx.set_time_mode(time_mode);
    fbx.set_custom_frame_rate(fps);

    let doc_url = out_path.to_string_lossy();
    let _ = fbx.set_save_info(&doc_url, "Baku", "Baku", ba_bl_ops::BLENDER_VERSION);

    let global_scale = scene::unit_scale_cm(scene);
    let global_matrix = DMat4::from_scale(DVec3::splat(global_scale)) * AXIS;

    let mut ctx = FbxCtx {
        fbx,
        export_dir,
        global_matrix,
        global_scale,
        warnings: Vec::new(),
        materials: HashMap::new(),
        videos: HashMap::new(),
        used_texture_names: HashSet::new(),
        sidecars: Vec::new(),
        custom_props: request.use_custom_props,
    };

    let mut objects = Vec::new();
    let mut names = Vec::new();
    let mut by_id = HashMap::new();
    for (ob, name) in scene::collect_objects(scene, request)? {
        let ob_type = ob.string("type")?;
        let node = ctx.fbx.create_node(&name);
        let visible = !ob.boolean("hide_viewport").unwrap_or(false)
            && !ob.call_bool("hide_get").unwrap_or(false);
        ctx.fbx.node_set_visibility(node, visible);
        by_id.insert(ob.0.to_bits(), objects.len());
        names.push(name.clone());
        objects.push(FbxObject {
            ob,
            ob_type,
            name,
            node,
            parent_idx: None,
            bone_parent_length: None,
            skinned: false,
            camera: None,
            joints: Vec::new(),
            morphs: Vec::new(),
        });
    }

    for obj in &mut objects {
        if obj.ob_type == "ARMATURE" {
            obj.joints = skin::build_skeleton(&mut ctx, obj.ob, obj.node)?;
        }
    }

    let mut skinned_armatures: HashSet<usize> = HashSet::new();

    for i in 0..objects.len() {
        let ob = objects[i].ob;
        let ob_type = objects[i].ob_type.clone();
        let node = objects[i].node;

        let parent_idx = ob
            .opt("parent")?
            .and_then(|p| by_id.get(&p.0.to_bits()).copied());
        objects[i].parent_idx = parent_idx;

        let mut parent_node = parent_idx.map(|p| objects[p].node);
        let mut bone_parent_length = None;
        if let Some(p) = parent_idx
            && ob.string("parent_type")? == "BONE"
        {
            let bone_name = ob.string("parent_bone")?;
            if let Some(joint) = objects[p].joints.iter().find(|j| j.name == bone_name) {
                parent_node = Some(joint.node);
                bone_parent_length = Some(joint.length as f64);
            }
        }
        objects[i].bone_parent_length = bone_parent_length;

        let mut skinned = false;
        match ob_type.as_str() {
            "MESH" | "CURVE" | "SURFACE" | "FONT" | "META" => {
                let modifiers = ob.ptr("modifiers")?.items()?;
                let arm_indices = find_armature_indices(&modifiers, &by_id, &objects, parent_idx)?;
                let has_non_arm_mod = request.apply_modifiers
                    && modifiers.iter().any(|m| {
                        m.string("type").ok().as_deref() != Some("ARMATURE")
                            && (m.boolean("show_viewport").unwrap_or(false)
                                || m.boolean("show_render").unwrap_or(false))
                    });
                let base = ob_type == "MESH" && !has_non_arm_mod;
                let raw_morphs = if base {
                    scene::morph::read_morphs(ob.ptr("data")?)?
                } else {
                    Vec::new()
                };

                let mut created_morphs = Vec::new();
                let mut write = |mesh_r: R| -> Result<()> {
                    let Some(fbx_mesh) = mesh::write(&mut ctx, ob, node, mesh_r)? else {
                        return Ok(());
                    };
                    for &a_idx in &arm_indices {
                        skin::bind(&mut ctx, ob, node, mesh_r, fbx_mesh, &objects[a_idx])?;
                        skinned_armatures.insert(a_idx);
                        skinned = true;
                    }
                    if !raw_morphs.is_empty() {
                        created_morphs = morph::write(&mut ctx, ob, mesh_r, fbx_mesh, &raw_morphs)?;
                    }
                    Ok(())
                };
                if base {
                    write(ob.ptr("data")?)?;
                } else {
                    scene::with_mesh(ob, &modifiers, request.apply_modifiers, write)?;
                }
                objects[i].morphs = created_morphs;
            }
            "CAMERA" => {
                let m = object_fbx_matrix(
                    ctx.global_matrix,
                    ob,
                    &ob_type,
                    parent_idx.map(|p| objects[p].ob_type.as_str()),
                    bone_parent_length,
                    parent_node.is_none(),
                )?;
                let cam = camera::write_camera(&mut ctx, ob, node, scene, m)?;
                objects[i].camera = Some(cam);
            }
            "LIGHT" => {
                camera::write_light(&mut ctx, ob, node)?;
            }
            _ => {}
        }

        objects[i].skinned = skinned;
        let final_parent = if skinned { None } else { parent_node };
        if let Some(p_node) = final_parent {
            ctx.fbx.node_set_parent(node, p_node);
        }
        let transform = object_fbx_matrix(
            ctx.global_matrix,
            ob,
            &ob_type,
            parent_idx.map(|p| objects[p].ob_type.as_str()),
            if skinned { None } else { bone_parent_length },
            final_parent.is_none(),
        )?;
        ctx.set_node_trs(node, transform);
        write_custom_props(&mut ctx, ob, node)?;
    }

    for (idx, obj) in objects.iter().enumerate() {
        if obj.ob_type == "ARMATURE" && !obj.joints.is_empty() && !skinned_armatures.contains(&idx)
        {
            skin::write_armature_bind_pose(&mut ctx, obj)?;
        }
    }

    if request.export_animations.unwrap_or(true) {
        animation::write(
            &mut ctx,
            engine,
            scene,
            &objects,
            request.frame_range,
            guard,
        )?;
    }

    Ok((ctx, names))
}
