//! Native seek + portable Blender playback. Keyed objects are ordinary local
//! meshes: variable topology, empty intervals and visibility survive a .blend
//! round trip and work in Blender's batched renderer without a frame callback.

use super::{
    DEFAULT_OUTPUT_OBJECT, count, fluid_error, get, option, output_name, round_ms, validation,
};
use crate::handlers::asset::{
    Handles,
    rna::{Arg, R},
};
use ba_fluid_gpu::sequence::{Layer, Sequence, Surface};
use ba_protocol::{CommandError, ErrorCode};
use blender_sys::{BlenderEngine, rna};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

const OWNER: &str = "baku_fluid_sequence";

fn error(message: String) -> CommandError {
    CommandError::new(
        ErrorCode::InvalidState,
        format!("Fluid playback: {message}"),
    )
}

fn field(mesh: R, name: &str, kind: &str, values: &mut [f32]) -> Result<(), String> {
    let attr = mesh
        .ptr("attributes")?
        .make("new", &[Arg::Str(name), Arg::Str(kind), Arg::Str("POINT")])?;
    attr.ptr("data")?
        .put(if kind == "FLOAT" { "value" } else { "vector" }, values)
}

/// The cache reader validates every index before it reaches this point. Reuse
/// the existing Mesh ID (and hence material slots, transforms and modifiers).
/// Blender 5.3 consumes POINT custom_normal float3s directly as vertex normals.
fn upload(engine: &BlenderEngine, name: &str, mut surface: Surface) -> Result<R, String> {
    let objects = R::data()?.ptr("objects")?;
    if let Some(ob) = objects.named(name)? {
        if ob.string("type")? != "MESH" || ob.string("mode")? != "OBJECT" {
            return Err(format!("'{name}' must be a mesh in Object mode"));
        }
        let data = ob.ptr("data")?;
        if data.opt("library")?.is_some() || data.opt("override_library")?.is_some() {
            return Err(format!("'{name}' requires a local mesh"));
        }
    }
    let mesh = &mut surface.mesh;
    if mesh.vertex_count() > i32::MAX as usize || mesh.indices.len() > i32::MAX as usize {
        return Err("mesh exceeds Blender index limits".into());
    }
    engine
        .mesh_upload(
            name,
            mesh.positions.as_flattened(),
            bytemuck::cast_slice(&mesh.indices),
            &vec![3; mesh.triangle_count()],
            true,
        )
        .map_err(|e| e.message)?;
    let object = objects
        .named(name)?
        .ok_or_else(|| format!("mesh '{name}' not found after upload"))?;
    if !mesh.is_empty() {
        let data = object.ptr("data")?;
        field(
            data,
            "custom_normal",
            "FLOAT_VECTOR",
            mesh.normals.as_flattened_mut(),
        )?;
        field(
            data,
            "velocity",
            "FLOAT_VECTOR",
            mesh.velocities.as_flattened_mut(),
        )?;
        for (key, mut values) in surface.scalars {
            field(data, key, "FLOAT", &mut values)?;
        }
    }
    Ok(object)
}

fn resolve_materials(names: &BTreeMap<Layer, String>) -> Result<BTreeMap<Layer, R>, String> {
    let materials = R::data()?.ptr("materials")?;
    names
        .iter()
        .map(|(&layer, name)| {
            let mat = materials
                .named(name)?
                .ok_or_else(|| format!("material '{name}' not found"))?;
            Ok((layer, mat))
        })
        .collect()
}

pub(super) fn last(
    engine: &BlenderEngine,
    base: &str,
    surfaces: BTreeMap<Layer, Surface>,
    materials: &BTreeMap<Layer, String>,
) -> Result<Vec<String>, CommandError> {
    let _handles = Handles::acquire().map_err(error)?;
    let materials = resolve_materials(materials).map_err(error)?;
    let mut names = vec![];
    for (layer, surface) in surfaces {
        let name = if layer == Layer::Liquid {
            base.to_owned()
        } else {
            format!("{base}.{}", layer.name())
        };
        let ob = upload(engine, &name, surface).map_err(error)?;
        if let Some(&mat) = materials.get(&layer) {
            ob.set_ptr("active_material", Some(mat)).map_err(error)?;
        }
        names.push(name);
    }
    Ok(names)
}

fn visibility(object: R, first: u32, after: u32) -> Result<(), String> {
    for property in ["hide_render", "hide_viewport"] {
        for (frame, hidden) in [
            (first as i64 - 1, true),
            (first as i64, false),
            (after as i64, true),
        ] {
            object.set_bool(property, hidden)?;
            rna::keyframe_insert(object.0, property, -1, Some(frame as f64))
                .map_err(|e| e.message)?;
        }
    }
    Ok(())
}

fn owned(id: R, base: &str) -> bool {
    rna::idprop_get(id.0, OWNER).is_ok_and(|v| v.tag == rna::STRING && v.text() == base)
}

/// Only replace our own unshared collection in this scene. An object added
/// by the caller, or now linked elsewhere as well, is not disposable.
fn replaceable(group: R, base: &str, children: R) -> Result<bool, String> {
    if !owned(group, base)
        || children.named(base)?.is_none()
        || group.int("users")? != 1
        || group.ptr("children")?.len()? != 0
    {
        return Ok(false);
    }
    for ob in group.ptr("objects")?.items()? {
        if !owned(ob, base) || ob.int("users")? != 1 || ob.string("mode")? != "OBJECT" {
            return Ok(false);
        }
    }
    Ok(true)
}

fn remove_track(group: R) -> Result<(), String> {
    let data = R::data()?;
    for ob in group.ptr("objects")?.items()? {
        let mesh = ob.ptr("data")?;
        let action = ob
            .opt("animation_data")?
            .map(|anim| anim.opt("action"))
            .transpose()?
            .flatten();
        data.ptr("objects")?
            .exec("remove", &[Arg::Ptr(ob), Arg::Bool(true)])?;
        for (kind, item) in [("meshes", Some(mesh)), ("actions", action)] {
            if let Some(id) = item
                && id.int("users")? == 0
            {
                data.ptr(kind)?.exec("remove", &[Arg::Ptr(id)])?;
            }
        }
    }
    data.ptr("collections")?
        .exec("remove", &[Arg::Ptr(group), Arg::Bool(true)])
}

/// Build unlinked, then swap the completed track into the scene. Missing or
/// damaged frames cannot leave partially visible animation or erase a retake.
pub(super) fn keyed(
    engine: &BlenderEngine,
    dir: &Path,
    seq: &Sequence,
    base: &str,
    materials: &BTreeMap<Layer, String>,
) -> Result<Vec<String>, CommandError> {
    if seq.frame_end > 1_048_574 || base.len() > 228 {
        return Err(validation(
            "Sequence exceeds Blender frame or name limits",
            "Use frames up to 1048574 and an output_object up to 228 bytes.",
        ));
    }
    let _handles = Handles::acquire().map_err(error)?;
    let materials = resolve_materials(materials).map_err(error)?;
    let scene = R::context().and_then(|c| c.ptr("scene")).map_err(error)?;
    let children = scene
        .ptr("collection")
        .and_then(|root| root.ptr("children"))
        .map_err(error)?;
    let data = R::data().map_err(error)?;
    let collections = data.ptr("collections").map_err(error)?;
    let previous = collections.named(base).map_err(error)?;
    if let Some(group) = previous
        && !replaceable(group, base, children).map_err(error)?
    {
        return Err(error(format!(
            "collection '{base}' is in use; choose a new output_object"
        )));
    }
    let group = collections.make("new", &[Arg::Str(base)]).map_err(error)?;
    let mut staged = Vec::new();
    let build = (|| {
        group.custom(OWNER, Arg::Str(base))?;
        let objects = data.ptr("objects")?;
        let meshes = data.ptr("meshes")?;
        for (&layer, track) in &seq.layers {
            if layer == Layer::Vdb {
                continue;
            }
            for sample in track {
                if crate::handlers::jobs::is_cancelled() {
                    return Err("cancelled".to_string());
                }
                let surface = seq
                    .load(dir, layer, sample.frame)
                    .map_err(|e| e.to_string())?;
                if surface.mesh.is_empty() {
                    continue;
                }
                let name = format!("{base}.{}.{:04}", layer.name(), sample.frame);
                let prior = objects.named(&name)?;
                if prior.is_some_and(|other| !owned(other, base)) {
                    return Err(format!(
                        "object '{name}' is in use; choose a new output_object"
                    ));
                }
                let mesh = meshes.make("new", &[Arg::Str(&name)])?;
                let ob = objects.make("new", &[Arg::Str(&name), Arg::Ptr(mesh)])?;
                group.ptr("objects")?.exec("link", &[Arg::Ptr(ob)])?;
                ob.custom(OWNER, Arg::Str(base))?;
                upload(engine, &ob.string("name")?, surface)?;
                let mat = match (materials.get(&layer), prior) {
                    (Some(&mat), _) => Some(mat),
                    (None, Some(old)) => old.opt("active_material")?,
                    (None, None) => None,
                };
                if let Some(mat) = mat {
                    ob.set_ptr("active_material", Some(mat))?;
                }
                let after = sample
                    .frame
                    .saturating_add(seq.output.stride)
                    .min(seq.frame_end + 1);
                visibility(ob, sample.frame, after)?;
                staged.push((ob, name));
            }
        }
        Ok(())
    })();
    if let Err(message) = build {
        remove_track(group).map_err(error)?;
        return Err(if crate::handlers::jobs::is_cancelled() {
            fluid_error(ba_fluid_gpu::FluidError::Cancelled)
        } else {
            error(message)
        });
    }
    if let Some(old) = previous {
        remove_track(old).map_err(error)?;
        group.set_str("name", base).map_err(error)?;
        for (ob, name) in &staged {
            ob.set_str("name", name).map_err(error)?;
        }
    }
    children.exec("link", &[Arg::Ptr(group)]).map_err(error)?;
    scene
        .frame_set(
            scene.int("frame_current").map_err(error)?,
            scene.num("frame_subframe").map_err(error)?,
        )
        .map_err(error)?;
    Ok(staged.into_iter().map(|(_, name)| name).collect())
}

pub(super) fn load(
    engine: &BlenderEngine,
    map: &Map<String, Value>,
    dir: &Path,
    import: bool,
) -> Result<Value, CommandError> {
    let started = Instant::now();
    let seq = Sequence::open(dir).map_err(fluid_error)?;
    if import {
        if seq.layers.keys().all(|&layer| layer == Layer::Vdb) {
            return Err(validation(
                "Sequence has no mesh layers",
                "Open a liquid, thin_film or shallow_water sequence.",
            ));
        }
        let base = output_name(map, "output_object")?;
        let materials = option(map, "materials")?.unwrap_or_default();
        let names = keyed(engine, dir, &seq, &base, &materials)?;
        return Ok(json!({
            "collection": base, "uploads": names.len(), "layers": seq.summary(),
            "frame_start": seq.frame_start, "frame_end": seq.frame_end, "stride": seq.output.stride,
            "elapsed_ms": round_ms(started.elapsed().as_secs_f64()*1000.0),
        }));
    }
    let frame = count(get(map, "frame").unwrap_or(&Value::Null), "frame")?;
    let layer = option(map, "layer")?.unwrap_or(Layer::Liquid);
    if get(map, "object").is_none() {
        return Err(validation(
            "Missing target object",
            format!("Pass object: \"{DEFAULT_OUTPUT_OBJECT}\" or a mesh name."),
        ));
    }
    let object = output_name(map, "object")?;
    let surface = seq.load(dir, layer, frame).map_err(fluid_error)?;
    let vertices = surface.mesh.vertex_count();
    let triangles = surface.mesh.triangle_count();
    let bounds = surface.mesh.positions.first().map(|first| {
        let mut lo = *first;
        let mut hi = *first;
        for p in &surface.mesh.positions {
            for axis in 0..3 {
                lo[axis] = lo[axis].min(p[axis]);
                hi[axis] = hi[axis].max(p[axis]);
            }
        }
        [lo, hi]
    });
    let decoded = started.elapsed();
    let _handles = Handles::acquire().map_err(error)?;
    upload(engine, &object, surface).map_err(error)?;
    let elapsed = started.elapsed();
    Ok(json!({
        "object":object, "frame":frame, "layer":layer, "vertices":vertices, "triangles":triangles,
        "attributes": layer.attributes(), "bounds":bounds, "uploads":1,
        "decode_ms":round_ms(decoded.as_secs_f64()*1000.0),
        "upload_ms":round_ms((elapsed-decoded).as_secs_f64()*1000.0),
        "elapsed_ms":round_ms(elapsed.as_secs_f64()*1000.0),
    }))
}
