pub mod anim;
pub mod asset;
pub mod asset_gltf;
pub mod asset_library;
pub mod bake;
#[cfg(feature = "script")]
mod bulk;
pub mod config;
pub mod fluid_gpu;
pub mod gpu;
pub(crate) mod health;
pub mod image;
pub mod jobs;
pub mod mesh;
pub mod render;
pub mod render_console;
pub mod scene;
mod scene_targets;
pub mod schema;
pub mod script;
#[cfg(feature = "script")]
pub mod script_fs;
#[cfg(feature = "script")]
pub mod script_modules;
pub mod session;
pub mod snapshot;
pub mod spatial;
#[cfg(test)]
mod spec_defaults;
#[cfg(feature = "script")]
pub(crate) mod texts;
pub(crate) mod wireframe;

use crate::HandlerRegistry;
use serde_json::Value;

/// Rename the mesh counts a shim op reports (verts, faces/polys, vertex_count/face_count) to
/// the canonical result keys vertices, edges and polygons.
pub(crate) fn canonical_mesh_counts(value: &mut Value) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    for (old, canonical) in [
        ("verts", "vertices"),
        ("faces", "polygons"),
        ("polys", "polygons"),
        ("vertex_count", "vertices"),
        ("face_count", "polygons"),
    ] {
        if let Some(count) = object.remove(old) {
            object.insert(canonical.to_string(), count);
        }
    }
}

pub fn register_all(reg: &mut HandlerRegistry) {
    session::register(reg);
    snapshot::register(reg);
    scene::register(reg);
    mesh::register(reg);
    render::register(reg);
    bake::register(reg);
    asset::register(reg);
    asset_library::register(reg);
    image::register(reg);
    schema::register(reg);
    script::register(reg);
    config::register(reg);
    jobs::register(reg);
    spatial::register(reg);
}
