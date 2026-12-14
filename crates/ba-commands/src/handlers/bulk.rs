//! Owned snapshots of Blender mesh arrays, without per-element JS or JSON.
use super::asset::rna::R;
use ba_protocol::{CommandError, ErrorCode};
use psychoscript::{HostValue, TypedArray, TypedKind};

/// Psychoscript owns the buffers after the call. In particular, no RNA pointer
/// can escape a depsgraph update, nor can writing a result change Blender.
fn array<T: bytemuck::Pod>(kind: TypedKind, values: &[T]) -> HostValue {
    let bytes = bytemuck::cast_slice(values).to_vec();
    HostValue::TypedArray(TypedArray::new(kind, bytes).expect("whole typed elements"))
}

fn snapshot(mesh: R, normals: bool) -> Result<HostValue, String> {
    let floats = |v: Vec<f32>| array(TypedKind::F32, &v);
    let ints = |v: Vec<i32>| array(TypedKind::I32, &v);
    let vertices = mesh.ptr("vertices")?;
    let faces = mesh.ptr("polygons")?;
    let mut fields = vec![
        ("positions".into(), floats(vertices.floats("co", 3)?)),
        (
            "face_vertices".into(),
            ints(mesh.ptr("loops")?.ints("vertex_index", 1)?),
        ),
        ("face_sizes".into(), ints(faces.ints("loop_total", 1)?)),
        (
            "material_indices".into(),
            ints(faces.ints("material_index", 1)?),
        ),
    ];
    if normals {
        fields.push(("normals".into(), floats(vertices.floats("normal", 3)?)));
    }
    if let Some(uv) = mesh.ptr("uv_layers")?.opt("active")? {
        fields.push(("uv_name".into(), HostValue::from(uv.string("name")?)));
        fields.push(("uvs".into(), floats(uv.ptr("uv")?.floats("vector", 2)?)));
    }
    if let Some(color) = mesh.ptr("color_attributes")?.opt("active_color")? {
        fields.push(("color_name".into(), HostValue::from(color.string("name")?)));
        fields.push((
            "color_domain".into(),
            HostValue::from(color.string("domain")?),
        ));
        fields.push((
            "colors".into(),
            floats(color.ptr("data")?.floats("color", 4)?),
        ));
    }
    Ok(HostValue::Object(fields))
}

pub(super) fn mesh_read(
    name: &str,
    evaluated: bool,
    normals: bool,
) -> Result<HostValue, CommandError> {
    let failed = |message: String| {
        CommandError::new(
            ErrorCode::BlenderError,
            format!("Reading mesh '{name}': {message}"),
        )
    };
    let ob = R::data()
        .and_then(|d| d.ptr("objects")?.named(name))
        .map_err(&failed)?
        .ok_or_else(|| {
            CommandError::new(ErrorCode::NotFound, format!("No object named '{name}'"))
        })?;
    if ob.string("type").map_err(&failed)? != "MESH" {
        return Err(CommandError::new(
            ErrorCode::ValidationError,
            format!("'{name}' is not a mesh object"),
        ));
    }
    // Borrow the evaluated object's mesh directly, never replace or clear
    // a temporary to_mesh() result that belongs to the calling program.
    let source = if evaluated {
        let graph = R::context()
            .and_then(|c| c.call("evaluated_depsgraph_get", &[]))
            .map_err(&failed)?;
        ob.call("evaluated_get", &[graph]).map_err(&failed)?
    } else {
        ob
    };
    snapshot(source.ptr("data").map_err(&failed)?, normals).map_err(failed)
}
