//! Physics/simulation bake handlers ("bake.physics", "bake.clear").
//!
//! Blender 5.3 exposes simulation caches only through operators. All parameter
//! parsing, type/frame validation, object filtering and result assembly are pure
//! Rust; the bakes themselves run in C through `ba_bake_op_json`, which walks
//! BKE_ptcache_* / BKE_fluid_* / simulation caches directly
//! (`bake_physics_via_blender`, `bake_clear_via_blender`).
//! kind=FLUID with solver="GPU" skips Mantaflow and runs the pure-Rust ba-fluid-gpu
//! solver instead (see `super::fluid_gpu`).
//!
//! Parameter contract (ba-spec bake.physics / bake.clear):
//!   bake.physics: {kind: AUTO|POINT_CACHE|RIGIDBODY|CLOTH|FLUID|PARTICLE|GEONODES,
//!                  objects: [string], frame_start: int, frame_end: int, step: int >= 1,
//!                  overwrite: bool}
//!   bake.clear:   {kind, objects: [string], all: bool}
//! Older direct-handler aliases are still read: type/types (lowercase families) and
//! frame_step.
//! Point caches, fluid domains and Geometry Nodes simulation zones all honour
//! objects and the requested frame range. A fluid domain bakes through Blender's
//! FLUID_OT_bake_all (synchronous when executed), with the domain's cache range set
//! to the request. Geometry Nodes simulation bakes use the scene range, so the
//! scene range is set to the request for the bake and restored afterwards.
//! A bake that matched caches but baked none of them fails instead of reporting
//! an empty success, and kind=FLUID without a fluid domain is INVALID_STATE.
//! One point cache can have several owners (the rigid-body world is a single scene-level
//! cache every rigid body reports), so the shim bakes each distinct cache once and lists its
//! owners; a baked row's `objects` carries them.
//! to_keyframes writes the baked rigid-body motion as location/rotation keys and removes the
//! baked bodies, like Blender's RIGIDBODY_OT_bake_to_keyframes (which cannot run headless:
//! its keying-set operator polls false without a window).

use super::scene::{identity4, invert4, mat4_mul};
use crate::handlers::session::map_shim_err;
use crate::{CommandContext, HandlerRegistry};
use ba_protocol::{CommandError, ErrorCode};
use blender_sys::BlenderEngine;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::f64::consts::{PI, TAU};
use std::time::Instant;

const BAKE_TYPES: [&str; 6] = [
    "point_cache",
    "cloth",
    "rigidbody",
    "fluid",
    "particle",
    "geometry_nodes",
];

/// Blender PTCACHE_TYPE_* ids each bake family selects; None = every point cache.
fn pt_types(types: &[&str]) -> Option<Vec<i64>> {
    if types.contains(&"point_cache") {
        return None;
    }
    let mut ids = Vec::new();
    for ty in types {
        ids.extend_from_slice(match *ty {
            "cloth" => &[2][..],
            "rigidbody" => &[6],
            "particle" => &[1, 7],
            _ => &[],
        });
    }
    Some(ids)
}

/// The spec's kind (BAKE_KINDS) for a Blender PTCACHE_TYPE_* id.
fn kind_of_pt_type(pt_type: i64) -> &'static str {
    match pt_type {
        1 | 7 => "PARTICLE",
        2 => "CLOTH",
        3 | 4 => "FLUID",
        6 => "RIGIDBODY",
        _ => "POINT_CACHE",
    }
}

struct BakeRequest<'a> {
    types: &'a [&'static str],
    objects: &'a [String],
    frame_start: i64,
    frame_end: i64,
    frame_step: i64,
    overwrite: bool,
}

/// Sampled frames of a request: frame_start, then every frame_step up to frame_end.
fn request_frames(request: &BakeRequest<'_>) -> Vec<f64> {
    let mut frames = Vec::new();
    let mut frame = request.frame_start;
    while frame <= request.frame_end {
        frames.push(frame as f64);
        frame += request.frame_step;
    }
    frames
}

struct ClearRequest<'a> {
    types: &'a [&'static str],
    objects: &'a [String],
}

fn invalid(message: impl Into<String>, hint: impl Into<String>) -> CommandError {
    CommandError::new(ErrorCode::ValidationError, message).with_hint(hint)
}

fn string_list(params: &Value, key: &str) -> Result<Vec<String>, CommandError> {
    let Some(value) = params.get(key) else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let Some(items) = value.as_array() else {
        return Err(invalid(
            format!("'{}' must be an array of object names", key),
            format!(
                "Pass '{}': [\"Cloth\", \"Flag\"] or omit it to target every object.",
                key
            ),
        ));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(name) = item.as_str() else {
            return Err(invalid(
                format!("'{}' must contain only strings", key),
                "Object names are exact Blender object names, e.g. \"Cube\".",
            ));
        };
        if name.trim().is_empty() {
            return Err(invalid(
                format!("'{}' contains an empty object name", key),
                "Use exact non-empty object names, or omit the filter.",
            ));
        }
        out.push(name.to_string());
    }
    Ok(out)
}

fn int_param(params: &Value, key: &str, default: i64) -> Result<i64, CommandError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value.as_i64().ok_or_else(|| {
            invalid(
                format!("'{}' must be an integer, got {}", key, value),
                "Frames and steps are whole numbers (e.g. frame_start: 1).",
            )
        }),
    }
}

fn canonical_bake_type(raw: &str) -> Option<&'static str> {
    let normalized = raw.trim().to_ascii_lowercase().replace('-', "_");
    match normalized.as_str() {
        "point_cache" | "pointcache" | "cache" | "caches" | "softbody" | "soft_body"
        | "dynamic_paint" => Some("point_cache"),
        "particle" | "particles" => Some("particle"),
        "cloth" => Some("cloth"),
        "rigidbody" | "rigid_body" | "rb" => Some("rigidbody"),
        "fluid" | "liquid" | "smoke" | "gas" => Some("fluid"),
        "geometry_nodes" | "geonodes" | "geometry_node" | "simulation" | "simulation_zone" => {
            Some("geometry_nodes")
        }
        "all" | "everything" | "auto" => Some("all"),
        _ => None,
    }
}

fn resolve_types(params: &Value) -> Result<Vec<&'static str>, CommandError> {
    let hint = || {
        format!(
            "Use kind: \"AUTO\" or one of POINT_CACHE, RIGIDBODY, CLOTH, FLUID, PARTICLE, GEONODES (older aliases {:?} are accepted).",
            BAKE_TYPES
        )
    };
    let mut requested: Vec<String> = Vec::new();
    // `kind` is the documented parameter; `types`/`type` are older aliases.
    if params.get("all").and_then(Value::as_bool) == Some(true) {
        requested.push("all".to_string());
    } else if let Some(value) = params.get("kind")
        && !value.is_null()
    {
        let Some(name) = value.as_str() else {
            return Err(invalid("'kind' must be a string", hint()));
        };
        requested.push(name.to_string());
    }
    if let Some(value) = params.get("types")
        && requested.is_empty()
        && !value.is_null()
    {
        let Some(items) = value.as_array() else {
            return Err(invalid("'types' must be an array of bake types", hint()));
        };
        for item in items {
            let Some(name) = item.as_str() else {
                return Err(invalid("'types' must contain only strings", hint()));
            };
            requested.push(name.to_string());
        }
    }
    if requested.is_empty() {
        match params.get("type") {
            None | Some(Value::Null) => requested.push("all".to_string()),
            Some(value) => {
                let Some(name) = value.as_str() else {
                    return Err(invalid("'type' must be a string", hint()));
                };
                requested.push(name.to_string());
            }
        }
    }

    let mut out: Vec<&'static str> = Vec::new();
    for raw in &requested {
        let Some(canonical) = canonical_bake_type(raw) else {
            return Err(invalid(format!("Unknown bake type '{}'", raw), hint()));
        };
        if canonical == "all" {
            for ty in BAKE_TYPES {
                if !out.contains(&ty) {
                    out.push(ty);
                }
            }
        } else if !out.contains(&canonical) {
            out.push(canonical);
        }
    }
    Ok(out)
}

pub(crate) fn scene_frame(engine: &BlenderEngine, path: &str, default: i64) -> i64 {
    engine
        .rna_get_json(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|value| value.as_i64())
        .unwrap_or(default)
}

#[allow(clippy::type_complexity)]
fn bake_common(
    ctx: &mut CommandContext<'_>,
    params: &Value,
) -> Result<(Vec<&'static str>, Vec<String>, i64, i64, i64), CommandError> {
    let types = resolve_types(params)?;
    let objects = string_list(params, "objects")?;
    let frame_start = int_param(
        params,
        "frame_start",
        scene_frame(ctx.engine, "scene.frame_start", 1),
    )?;
    let frame_end = int_param(
        params,
        "frame_end",
        scene_frame(ctx.engine, "scene.frame_end", 250),
    )?;
    let frame_step = int_param(params, "frame_step", 1)?;
    if frame_end < frame_start {
        return Err(invalid(
            format!(
                "frame_end ({}) must be greater than or equal to frame_start ({})",
                frame_end, frame_start
            ),
            "For a single-frame bake pass frame_start: 12, frame_end: 12.",
        ));
    }
    if frame_step < 1 {
        return Err(invalid(
            format!("frame_step must be >= 1, got {}", frame_step),
            "Use frame_step: 1 for every frame, or e.g. 2 to cache every second frame.",
        ));
    }
    Ok((types, objects, frame_start, frame_end, frame_step))
}

// `ba_bake_op_json("physics", ...)` bakes in C; parsing, type/frame validation,
// object filtering and result assembly already ran in Rust above.
fn bake_physics_via_blender(
    engine: &BlenderEngine,
    request: &BakeRequest<'_>,
) -> Result<Value, CommandError> {
    let mut payload = json!({
        "types": request.types,
        "objects": request.objects,
        "frame_start": request.frame_start,
        "frame_end": request.frame_end,
        "frame_step": request.frame_step,
        "overwrite": request.overwrite,
    });
    if let Some(ids) = pt_types(request.types) {
        payload["pt_types"] = json!(ids);
    }
    let want_gn = request.types.contains(&"geometry_nodes");
    let want_fluid = request.types.contains(&"fluid");
    let want_pt = request
        .types
        .iter()
        .any(|t| *t != "geometry_nodes" && *t != "fluid");
    let frames = (request.frame_end - request.frame_start) / request.frame_step + 1;
    let mut baked = Vec::new();
    let mut skipped = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    if want_pt {
        let raw = engine
            .bake_op_json("bake", &payload.to_string())
            .map_err(map_shim_err)?;
        let val: Value = serde_json::from_str(&raw).map_err(|e| {
            CommandError::new(
                ErrorCode::InternalError,
                format!("Invalid ba_bake_op_json output: {e}"),
            )
        })?;
        for c in val
            .get("caches")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let object = c.get("object").and_then(Value::as_str).unwrap_or("");
            let owners = c.get("objects").cloned().unwrap_or_else(|| json!([object]));
            let kind = kind_of_pt_type(c.get("type").and_then(Value::as_i64).unwrap_or(-1));
            if c.get("skipped").and_then(Value::as_bool) == Some(true) {
                skipped.push(json!({"object": object, "kind": kind, "reason": "already_baked"}));
                continue;
            }
            if c.get("baked").and_then(Value::as_bool) == Some(false) {
                errors.push(format!("{object}: {kind} cache did not bake"));
                continue;
            }
            baked.push(json!({
                "object": object,
                "objects": owners,
                "kind": kind,
                "frame_start": request.frame_start,
                "frame_end": request.frame_end,
                "frame_count": frames,
                "elapsed_ms": round_ms(c.get("ms").and_then(Value::as_f64).unwrap_or(0.0)),
            }));
        }
    }

    if want_fluid {
        bake_fluid(engine, request, &mut baked, &mut skipped, &mut errors)?;
    }

    if want_gn {
        for name in geonodes_objects(engine, request.objects) {
            let started = Instant::now();
            let outcome = with_scene_range(engine, request.frame_start, request.frame_end, || {
                engine.op_call_json(
                    "OBJECT_OT_simulation_nodes_cache_bake",
                    "{}",
                    Some(&json!({"active_object": name}).to_string()),
                )
            });
            match outcome {
                Ok(Ok(raw)) => match op_failed_because(&raw) {
                    None => baked.push(json!({
                        "object": name,
                        "objects": [name],
                        "kind": "GEONODES",
                        "frame_start": request.frame_start,
                        "frame_end": request.frame_end,
                        "frame_count": request.frame_end - request.frame_start + 1,
                        "elapsed_ms": round_ms(started.elapsed().as_secs_f64() * 1000.0),
                    })),
                    Some(reason) => {
                        errors.push(format!("{name}: GEONODES bake did not run: {reason}"))
                    }
                },
                Ok(Err(error)) => errors.push(format!("{name}: GEONODES bake failed: {error:?}")),
                Err(error) => return Err(error),
            }
        }
    }

    if baked.is_empty() && skipped.is_empty() && !errors.is_empty() {
        return Err(CommandError::new(
            ErrorCode::BlenderError,
            format!("Nothing baked: {}", errors.join("; ")),
        )
        .with_hint("Every matching simulation failed to bake; check the objects' physics settings and the frame range.")
        .with_details(json!({"errors": errors, "frame_start": request.frame_start, "frame_end": request.frame_end})));
    }

    let total_frames: i64 = baked
        .iter()
        .filter_map(|row| row.get("frame_count").and_then(Value::as_i64))
        .sum();
    Ok(json!({
        "count": baked.len(),
        "baked": baked,
        "skipped": skipped,
        "errors": errors,
        "frame_start": request.frame_start,
        "frame_end": request.frame_end,
        "frame_step": request.frame_step,
        "total_frames": total_frames,
    }))
}

/// Rotation mode of an object (object.rotation_mode; XYZ when unreadable).
fn rotation_mode(engine: &BlenderEngine, name: &str) -> Result<String, CommandError> {
    Ok(
        rna_value(engine, &format!("objects[{}].rotation_mode", rna_key(name)))
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| "XYZ".to_string()),
    )
}

// ---------------------------------------------------------------------------

type V3 = [f64; 3];
type M3 = [[f64; 3]; 3];

#[allow(dead_code)]
fn v_add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
#[allow(dead_code)]
fn v_sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn v_scale(a: V3, s: f64) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn v_dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn v_cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn v_len(a: V3) -> f64 {
    v_dot(a, a).sqrt()
}
#[allow(dead_code)]
fn v_norm(a: V3) -> Option<V3> {
    let l = v_len(a);
    if l < 1e-12 {
        return None;
    }
    Some(v_scale(a, 1.0 / l))
}

pub(crate) fn mat3_from_quat(q: [f64; 4]) -> M3 {
    let [w, x, y, z] = q;
    [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - w * z),
            2.0 * (x * z + w * y),
        ],
        [
            2.0 * (x * y + w * z),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - w * x),
        ],
        [
            2.0 * (x * z - w * y),
            2.0 * (y * z + w * x),
            1.0 - 2.0 * (x * x + y * y),
        ],
    ]
}

fn quat_from_mat3(m: M3) -> [f64; 4] {
    let trace = m[0][0] + m[1][1] + m[2][2];
    let mut q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [
            0.25 * s,
            (m[2][1] - m[1][2]) / s,
            (m[0][2] - m[2][0]) / s,
            (m[1][0] - m[0][1]) / s,
        ]
    } else if m[0][0] > m[1][1] && m[0][0] > m[2][2] {
        let s = (1.0 + m[0][0] - m[1][1] - m[2][2]).sqrt() * 2.0;
        [
            (m[2][1] - m[1][2]) / s,
            0.25 * s,
            (m[0][1] + m[1][0]) / s,
            (m[0][2] + m[2][0]) / s,
        ]
    } else if m[1][1] > m[2][2] {
        let s = (1.0 + m[1][1] - m[0][0] - m[2][2]).sqrt() * 2.0;
        [
            (m[0][2] - m[2][0]) / s,
            (m[0][1] + m[1][0]) / s,
            0.25 * s,
            (m[1][2] + m[2][1]) / s,
        ]
    } else {
        let s = (1.0 + m[2][2] - m[0][0] - m[1][1]).sqrt() * 2.0;
        [
            (m[1][0] - m[0][1]) / s,
            (m[0][2] + m[2][0]) / s,
            (m[1][2] + m[2][1]) / s,
            0.25 * s,
        ]
    };
    quat_normalize(&mut q);
    q
}

fn quat_normalize(q: &mut [f64; 4]) {
    let l = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if l > 1e-12 {
        for v in q.iter_mut() {
            *v /= l;
        }
    } else {
        *q = [1.0, 0.0, 0.0, 0.0];
    }
}

#[allow(dead_code)]
fn quat_mul(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[0] * b[0] - a[1] * b[1] - a[2] * b[2] - a[3] * b[3],
        a[0] * b[1] + a[1] * b[0] + a[2] * b[3] - a[3] * b[2],
        a[0] * b[2] - a[1] * b[3] + a[2] * b[0] + a[3] * b[1],
        a[0] * b[3] + a[1] * b[2] - a[2] * b[1] + a[3] * b[0],
    ]
}

#[allow(dead_code)]
fn quat_conj(q: [f64; 4]) -> [f64; 4] {
    [q[0], -q[1], -q[2], -q[3]]
}

#[allow(dead_code)]
fn rot_axis(axis: char, angle: f64) -> M3 {
    let (s, c) = angle.sin_cos();
    match axis {
        'X' => [[1.0, 0.0, 0.0], [0.0, c, -s], [0.0, s, c]],
        'Y' => [[c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c]],
        _ => [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]],
    }
}

#[allow(dead_code)]
fn mat3_mul(a: M3, b: M3) -> M3 {
    let mut out = [[0.0f64; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
    }
    out
}

#[allow(dead_code)]
pub(crate) fn euler_to_quat(e: V3, order: &str) -> [f64; 4] {
    let mut m = [[1.0f64, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    // Blender applies the axes in string order: "XYZ" = Rz * Ry * Rx.
    for (idx, axis) in order.chars().enumerate() {
        let angle = match axis {
            'X' => e[0],
            'Y' => e[1],
            _ => e[2],
        };
        let _ = idx;
        m = mat3_mul(rot_axis(axis, angle), m);
    }
    quat_from_mat3(m)
}

fn clamp_unit(v: f64) -> f64 {
    v.clamp(-1.0, 1.0)
}

/// Inverse of `euler_to_quat`: Blender's order "ABC" is R = Rc * Rb * Ra.
pub(crate) fn mat3_to_euler(m: M3, order: &str) -> V3 {
    let (m11, m12, m13) = (m[0][0], m[0][1], m[0][2]);
    let (m21, m22, m23) = (m[1][0], m[1][1], m[1][2]);
    let (m31, m32, m33) = (m[2][0], m[2][1], m[2][2]);
    match order {
        "YZX" => {
            let z = clamp_unit(-m12).asin();
            if m12.abs() < 0.999_999_9 {
                [m32.atan2(m22), m13.atan2(m11), z]
            } else {
                [0.0, (-m31).atan2(m33), z]
            }
        }
        "ZXY" => {
            let x = clamp_unit(-m23).asin();
            if m23.abs() < 0.999_999_9 {
                [x, m13.atan2(m33), m21.atan2(m22)]
            } else {
                [x, (-m31).atan2(m11), 0.0]
            }
        }
        "XZY" => {
            let z = clamp_unit(m21).asin();
            if m21.abs() < 0.999_999_9 {
                [(-m23).atan2(m22), (-m31).atan2(m11), z]
            } else {
                [0.0, m13.atan2(m33), z]
            }
        }
        "YXZ" => {
            let x = clamp_unit(m32).asin();
            if m32.abs() < 0.999_999_9 {
                [x, (-m31).atan2(m33), (-m12).atan2(m22)]
            } else {
                [x, 0.0, m21.atan2(m11)]
            }
        }
        "ZYX" => {
            let y = clamp_unit(m13).asin();
            if m13.abs() < 0.999_999_9 {
                [(-m23).atan2(m33), y, (-m12).atan2(m11)]
            } else {
                [m32.atan2(m22), y, 0.0]
            }
        }
        // "XYZ": R = Rz * Ry * Rx.
        _ => {
            let y = clamp_unit(-m31).asin();
            if m31.abs() < 0.999_999_9 {
                [m32.atan2(m33), y, m21.atan2(m11)]
            } else {
                [(-m23).atan2(m22), y, 0.0]
            }
        }
    }
}

fn mat3_from_cols(x: V3, y: V3, z: V3) -> M3 {
    [[x[0], y[0], z[0]], [x[1], y[1], z[1]], [x[2], y[2], z[2]]]
}

fn axis_angle_from_quat(q: [f64; 4]) -> [f64; 4] {
    let w = clamp_unit(q[0]);
    let angle = 2.0 * w.acos();
    let s = (1.0 - w * w).sqrt();
    if s < 1e-9 {
        [0.0, 0.0, 0.0, 1.0]
    } else {
        [angle, q[1] / s, q[2] / s, q[3] / s]
    }
}

fn decompose(m: [[f64; 4]; 4]) -> (V3, [f64; 4], V3) {
    let t = [m[0][3], m[1][3], m[2][3]];
    let mut c0 = [m[0][0], m[1][0], m[2][0]];
    let mut c1 = [m[0][1], m[1][1], m[2][1]];
    let c2 = [m[0][2], m[1][2], m[2][2]];
    let mut s = [v_len(c0), v_len(c1), v_len(c2)];
    let det = v_dot(c0, v_cross(c1, c2));
    if det < 0.0 {
        s[0] = -s[0];
        c0 = v_scale(c0, -1.0);
    }
    if s[0] == 0.0 {
        c0 = [1.0, 0.0, 0.0];
    } else {
        c0 = v_scale(c0, 1.0 / s[0].abs());
    }
    if s[1] == 0.0 {
        c1 = [0.0, 1.0, 0.0];
    } else {
        c1 = v_scale(c1, 1.0 / s[1]);
    }
    let c2n = if s[2] == 0.0 {
        v_cross(c0, c1)
    } else {
        v_scale(c2, 1.0 / s[2])
    };
    let q = quat_from_mat3(mat3_from_cols(c0, c1, c2n));
    (t, q, s)
}

/// `"name"` quoted for an RNA path subscript.
fn rna_key(name: &str) -> String {
    serde_json::to_string(name).unwrap_or_default()
}

fn rna_value(engine: &BlenderEngine, path: &str) -> Value {
    engine
        .rna_get_json(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(Value::Null)
}

/// Why a finished operator's outcome is not a success: its status vec, its `ok` flag, or the
/// reports (`message`) it carries. None is a success. A CANCELLED or RUNNING_MODAL run, or one
/// the shim already failed on an error report, is not a bake.
fn op_failed_because(raw: &str) -> Option<String> {
    // Malformed JSON is not a success: an operator whose outcome cannot be read says nothing about
    // what it did, and treating it as finished would report a failed bake as a bake.
    let outcome: Value = match serde_json::from_str(raw) {
        Ok(outcome) => outcome,
        Err(error) => {
            let shown: String = raw.chars().take(200).collect();
            return Some(format!(
                "the operator returned malformed JSON ({error}); it cannot be read as a success: {shown}"
            ));
        }
    };
    if outcome.get("ok").and_then(Value::as_bool) == Some(false) {
        let kind = outcome
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("operator_failed");
        let message = outcome
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("the operator failed");
        return Some(format!("{kind}: {message}"));
    }
    let status: Vec<String> = outcome
        .get("status")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let finished = status.iter().any(|s| s == "FINISHED");
    let stopped = status
        .iter()
        .find(|s| matches!(s.as_str(), "CANCELLED" | "RUNNING_MODAL"));
    if let Some(stopped) = stopped {
        return Some(format!("status {stopped} (status {status:?})"));
    }
    if !finished {
        return Some(format!("no FINISHED status (status {status:?})"));
    }
    outcome
        .get("warnings")
        .and_then(Value::as_array)
        .filter(|w| !w.is_empty())
        .map(|warnings| {
            let listed: Vec<&str> = warnings.iter().filter_map(Value::as_str).collect();
            format!("the operator reported problems: {}", listed.join("; "))
        })
}

/// The frames a cache file's stem names, Blender's `BLI_path_frame` naming: one frame
/// (`fluid_data_0007` → 7..=7), or a compressed cache's range (`fluid_data_0001_0007` → 1..=7).
fn cache_frames_of(path: &std::path::Path) -> Option<(i64, i64)> {
    let stem = path.file_stem()?.to_str()?;
    let frame = |part: &str| {
        (!part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            .then(|| part.parse::<i64>().ok())
            .flatten()
    };
    let mut parts = stem.rsplit('_');
    let last = frame(parts.next()?)?;
    match parts.next().and_then(frame) {
        Some(first) => Some((first, last)),
        None => Some((last, last)),
    }
}

/// Verify that a finished FLUID bake really wrote its payload: the domain's cache directory must
/// hold a non-empty, freshly written data file for EVERY frame of the range. The operator finishing
/// and the domain's flags (`has_cache_baked_data`, `cache_frame_pause_data`) say a bake ran, not
/// that the bytes reached the disk: a directory left from an earlier bake, a failed write, a
/// truncated close or a hole in the middle of the range would otherwise be reported as a
/// successful bake (Blender writes `<cache_directory>/data/<name>_####.<ext>`, MANTA::getFile).
fn fluid_cache_written(
    engine: &BlenderEngine,
    settings: &str,
    frame_start: i64,
    frame_end: i64,
    since: std::time::SystemTime,
) -> Result<(), String> {
    let raw = rna_value(engine, &format!("{settings}.cache_directory"));
    let raw = raw.as_str().unwrap_or("").trim();
    if raw.is_empty() {
        return Err(
            "the domain has no cache_directory, so the bake had nowhere to write its cache"
                .to_string(),
        );
    }
    let dir = crate::expand_path(raw, &engine.file_path())
        .map_err(|e| format!("cache_directory '{raw}': {}", e.message))?;
    let data = std::path::Path::new(&dir).join("data");
    if !data.is_dir() {
        return Err(format!(
            "the bake finished but wrote no cache: {} is not a directory",
            data.display()
        ));
    }
    // A little tolerance: a filesystem may round a modification time down, and a compressed
    // cache's writer closes the file a moment after the operator returns.
    let fresh = since
        .checked_sub(std::time::Duration::from_secs(2))
        .unwrap_or(since);
    let mut found: Vec<(i64, i64, u64)> = Vec::new();
    let mut stale: Vec<(i64, i64)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&data) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some((first, last)) = cache_frames_of(&path) else {
                continue;
            };
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.len() == 0 {
                continue;
            }
            let modified = metadata.modified().ok();
            if modified.is_some_and(|when| when < fresh) {
                stale.push((first, last));
                continue;
            }
            found.push((first, last, metadata.len()));
        }
    }
    let covers = |frame: &i64| {
        found
            .iter()
            .any(|(first, last, _)| *first <= *frame && *frame <= *last)
    };
    let mut missing: Vec<i64> = Vec::new();
    let mut frame = frame_start;
    while frame <= frame_end {
        if !covers(&frame) {
            if missing.len() < 32 {
                missing.push(frame);
            } else {
                // Still a failure, but the report stays bounded on a huge range.
                missing.push(frame_end);
                break;
            }
        }
        frame += 1;
    }
    if !missing.is_empty() {
        // Bounded lists: a cache with thousands of frames must not turn its failure into a
        // multi-megabyte message.
        let range = |first: i64, last: i64| {
            if first == last {
                first.to_string()
            } else {
                format!("{first}..{last}")
            }
        };
        let mut have: Vec<String> = found
            .iter()
            .take(32)
            .map(|(first, last, _)| range(*first, *last))
            .collect();
        if found.len() > have.len() {
            have.push(format!("... ({} in all)", found.len()));
        }
        let stale_total = stale.len();
        let mut stale: Vec<String> = stale
            .iter()
            .take(32)
            .map(|(first, last)| range(*first, *last))
            .collect();
        if stale_total > stale.len() {
            stale.push(format!("... ({stale_total} in all)"));
        }
        return Err(format!(
            "the bake finished but {} holds no non-empty fresh data file for frame(s) {:?} (fresh frames present: {:?}; older frames present: {:?})",
            data.display(),
            missing,
            have,
            stale
        ));
    }
    Ok(())
}

/// Scene objects (honouring the filter) with their modifier names.
fn scene_objects(engine: &BlenderEngine, filter: &[String]) -> Vec<(String, Vec<String>)> {
    let inspect: Value = engine
        .scene_inspect_json()
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(json!({}));
    let Some(objs) = inspect.get("objects").and_then(Value::as_array) else {
        return Vec::new();
    };
    objs.iter()
        .filter_map(|info| {
            let name = info.get("name").and_then(Value::as_str)?.to_string();
            if !filter.is_empty() && !filter.iter().any(|o| o == &name) {
                return None;
            }
            let modifiers = if info
                .get("modifiers_count")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                > 0
            {
                rna_value(engine, &format!("objects[{}].modifiers", rna_key(&name)))
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|m| m.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            Some((name, modifiers))
        })
        .collect()
}

fn geonodes_objects(engine: &BlenderEngine, filter: &[String]) -> Vec<String> {
    scene_objects(engine, filter)
        .into_iter()
        .filter(|(name, modifiers)| {
            !modifiers.is_empty()
                && engine
                    .node_tree_op_json(
                        "inspect",
                        &json!({"target_type": "geometry_nodes", "object": name}).to_string(),
                    )
                    .is_ok_and(|s| !s.contains("__ba_error__"))
        })
        .map(|(name, _)| name)
        .collect()
}

/// Fluid modifiers of the filtered objects: (object, RNA path of the modifier, fluid_type).
fn fluid_modifiers(engine: &BlenderEngine, filter: &[String]) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for (name, modifiers) in scene_objects(engine, filter) {
        for modifier in modifiers {
            let path = format!(
                "objects[{}].modifiers[{}]",
                rna_key(&name),
                rna_key(&modifier)
            );
            if rna_value(engine, &format!("{path}.type")) != "FLUID" {
                continue;
            }
            let fluid_type = rna_value(engine, &format!("{path}.fluid_type"));
            out.push((
                name.clone(),
                path,
                fluid_type.as_str().unwrap_or("NONE").to_string(),
            ));
        }
    }
    out
}

/// Run `f` with the scene frame range set to start..=end, then restore it.
/// Setting start before end is always valid (RNA keeps start <= end).
pub(crate) fn with_scene_range<T>(
    engine: &BlenderEngine,
    start: i64,
    end: i64,
    f: impl FnOnce() -> T,
) -> Result<T, CommandError> {
    let old_start = scene_frame(engine, "scene.frame_start", 1);
    let old_end = scene_frame(engine, "scene.frame_end", 250);
    let set = |s: i64, e: i64| -> Result<(), CommandError> {
        engine
            .rna_set_i32("scene.frame_start", s as i32)
            .and_then(|_| engine.rna_set_i32("scene.frame_end", e as i32))
            .map_err(map_shim_err)
    };
    set(start, end)?;
    let out = f();
    set(old_start, old_end)?;
    Ok(out)
}

/// Bake every fluid domain the request selects over the requested range.
fn bake_fluid(
    engine: &BlenderEngine,
    request: &BakeRequest<'_>,
    baked: &mut Vec<Value>,
    skipped: &mut Vec<Value>,
    errors: &mut Vec<String>,
) -> Result<(), CommandError> {
    let fluids = fluid_modifiers(engine, request.objects);
    let domains: Vec<&(String, String, String)> = fluids
        .iter()
        .filter(|(_, _, fluid_type)| fluid_type == "DOMAIN")
        .collect();
    if domains.is_empty() {
        // AUTO quietly skips scenes without fluid; an explicit FLUID bake must not
        // report success for nothing.
        if request.types == ["fluid"] {
            let others: Vec<Value> = fluids
                .iter()
                .map(|(object, _, fluid_type)| json!({"object": object, "fluid_type": fluid_type}))
                .collect();
            return Err(CommandError::new(
                ErrorCode::InvalidState,
                "kind=FLUID found no fluid domain to bake",
            )
            .with_hint("Fluid simulations bake through their DOMAIN object: pass the domain in objects (or omit objects), and add a Fluid modifier with fluid_type DOMAIN if the scene has none.")
            .with_details(json!({"requested_objects": request.objects, "fluid_objects": others})));
        }
        return Ok(());
    }
    for (object, path, _) in domains {
        let settings = format!("{path}.domain_settings");
        let active = json!({"active_object": object}).to_string();
        if rna_value(engine, &format!("{settings}.has_cache_baked_any")) == true {
            if !request.overwrite {
                skipped.push(json!({"object": object, "kind": "FLUID", "reason": "already_baked"}));
                continue;
            }
            if let Err(error) = engine.op_call_json("FLUID_OT_free_all", "{}", Some(&active)) {
                errors.push(format!(
                    "{object}: could not free the old FLUID cache: {error:?}"
                ));
                continue;
            }
        }
        let start_path = format!("{settings}.cache_frame_start");
        let end_path = format!("{settings}.cache_frame_end");
        // Each setter clamps against the other bound; start, end, start converges.
        for (p, v) in [
            (&start_path, request.frame_start),
            (&end_path, request.frame_end),
            (&start_path, request.frame_start),
        ] {
            engine.rna_set_i32(p, v as i32).map_err(map_shim_err)?;
        }
        if rna_value(engine, &start_path) != request.frame_start
            || rna_value(engine, &end_path) != request.frame_end
        {
            errors.push(format!(
                "{object}: FLUID domain rejected the frame range {}..{}",
                request.frame_start, request.frame_end
            ));
            continue;
        }
        let started = Instant::now();
        // Every cache file this bake claims must have been written from here on: a frame left from
        // an earlier bake is not this bake's payload.
        let since = std::time::SystemTime::now();
        let raw = match engine.op_call_json("FLUID_OT_bake_all", "{}", Some(&active)) {
            Ok(raw) => raw,
            Err(error) => {
                errors.push(format!("{object}: FLUID bake failed: {error:?}"));
                continue;
            }
        };
        // The status and the reports, not just "the call returned".
        if let Some(reason) = op_failed_because(&raw) {
            errors.push(format!("{object}: FLUID bake did not run: {reason}"));
            continue;
        }
        let reached = rna_value(engine, &format!("{settings}.cache_frame_pause_data"));
        if rna_value(engine, &format!("{settings}.has_cache_baked_data")) != true
            || reached != request.frame_end
        {
            errors.push(format!(
                "{object}: FLUID bake stopped at frame {reached} of {}",
                request.frame_end
            ));
            continue;
        }
        // The domain's flags say a bake ran; only the files say its payload was written.
        if let Err(reason) = fluid_cache_written(
            engine,
            &settings,
            request.frame_start,
            request.frame_end,
            since,
        ) {
            errors.push(format!("{object}: {reason}"));
            continue;
        }
        baked.push(json!({
            "object": object,
            "objects": [object],
            "kind": "FLUID",
            "frame_start": request.frame_start,
            "frame_end": request.frame_end,
            "frame_count": request.frame_end - request.frame_start + 1,
            "elapsed_ms": round_ms(started.elapsed().as_secs_f64() * 1000.0),
        }));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Rigid-body motion as keyframes
// ---------------------------------------------------------------------------

/// Members of the scene's rigid-body world (empty when the scene has none).
fn rigidbody_world_objects(engine: &BlenderEngine) -> Vec<String> {
    rna_value(engine, "scene.rigidbody_world.collection.objects")
        .as_array()
        .map(|names| {
            names
                .iter()
                .filter_map(|name| name.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Rigid bodies the filter selects whose body is ACTIVE. A PASSIVE body follows its own
/// animation, so keying it would overwrite that animation; Blender's bake-to-keyframes drops
/// those from the selection too.
fn active_rigid_bodies(engine: &BlenderEngine, filter: &[String]) -> Vec<String> {
    rigidbody_world_objects(engine)
        .into_iter()
        .filter(|name| filter.is_empty() || filter.iter().any(|o| o == name))
        .filter(|name| {
            rna_value(
                engine,
                &format!("objects[{}].rigid_body.type", rna_key(name)),
            ) == "ACTIVE"
        })
        .collect()
}

/// A 4x4 matrix from the row form of evaluated transforms.
fn matrix_from_rows(value: &Value) -> Option<[[f64; 4]; 4]> {
    let rows = value.as_array()?;
    if rows.len() != 4 {
        return None;
    }
    let mut matrix = [[0.0f64; 4]; 4];
    for (r, row) in rows.iter().enumerate() {
        let cols = row.as_array()?;
        if cols.len() != 4 {
            return None;
        }
        for (c, value) in cols.iter().enumerate() {
            matrix[r][c] = value.as_f64()?;
        }
    }
    Some(matrix)
}

/// Euler angles of `q` in `order`, in the branch and winding nearest `prev`: of the two
/// equivalent Euler solutions, each wound to within half a turn of `prev`, the closer one.
/// Sampled rotations otherwise jump by a full turn or between the two solutions mid-curve
/// (bpy: Matrix.to_euler(order, previous)).
fn continuous_euler(q: [f64; 4], order: &str, prev: Option<[f64; 3]>) -> [f64; 3] {
    let first = mat3_to_euler(mat3_from_quat(q), order);
    let Some(prev) = prev else {
        return first;
    };
    // Order "ABC" has a second solution A + pi, pi - B, C + pi in the axis slots of A, B, C.
    let axis = |position: usize| match order.chars().nth(position) {
        Some('X') => 0,
        Some('Y') => 1,
        _ => 2,
    };
    let mut second = first;
    second[axis(0)] = first[axis(0)] + PI;
    second[axis(1)] = PI - first[axis(1)];
    second[axis(2)] = first[axis(2)] + PI;
    let wind = |mut euler: [f64; 3]| {
        for component in 0..3 {
            while euler[component] - prev[component] > PI {
                euler[component] -= TAU;
            }
            while euler[component] - prev[component] < -PI {
                euler[component] += TAU;
            }
        }
        euler
    };
    let (first, second) = (wind(first), wind(second));
    let distance = |e: [f64; 3]| (0..3).map(|i| (e[i] - prev[i]).abs()).sum::<f64>();
    if distance(second) < distance(first) {
        second
    } else {
        first
    }
}

/// Evaluated world matrices by object name, for one frame.
type FrameMatrices = BTreeMap<String, [[f64; 4]; 4]>;

/// Evaluated world matrices of `objects` at each frame, in frame order.
fn world_matrices(
    engine: &BlenderEngine,
    objects: &[String],
    frames: &[f64],
) -> Result<Vec<FrameMatrices>, CommandError> {
    let rows = crate::handlers::anim::evaluate_rows(engine, Some(objects), frames, false)?;
    let mut out = Vec::with_capacity(frames.len());
    for frame in rows
        .get("frames")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let mut matrices = BTreeMap::new();
        for row in frame
            .get("objects")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(name) = row.get("name").and_then(Value::as_str) else {
                continue;
            };
            let Some(matrix) = row.get("matrix_world").and_then(matrix_from_rows) else {
                continue;
            };
            matrices.insert(name.to_string(), matrix);
        }
        out.push(matrices);
    }
    if out.len() != frames.len() {
        return Err(CommandError::new(
            ErrorCode::InternalError,
            format!(
                "Evaluated {} of {} frames while baking to keyframes",
                out.len(),
                frames.len()
            ),
        ));
    }
    Ok(out)
}

/// Write the baked motion of `objects` as location and rotation keys on every sampled frame
/// and remove their rigid bodies, so the keys drive the objects afterwards (an ACTIVE body
/// keeps overriding them). Keys are LINEAR, one per sampled frame, in the object's rotation
/// mode and in parent space. The scene frame is left where it was.
fn write_keyframes(
    engine: &BlenderEngine,
    request: &BakeRequest<'_>,
    objects: &[String],
) -> Result<Value, CommandError> {
    let frames = request_frames(request);
    // A key is in parent space, so each parent's evaluated matrix is needed per frame too.
    let mut parents: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut evaluated: Vec<String> = objects.to_vec();
    for name in objects {
        let parent = rna_value(engine, &format!("objects[{}].parent", rna_key(name)))
            .as_str()
            .map(str::to_string);
        if let Some(parent) = &parent
            && !evaluated.iter().any(|e| e == parent)
        {
            evaluated.push(parent.clone());
        }
        parents.insert(name.clone(), parent);
    }
    let sampled = world_matrices(engine, &evaluated, &frames)?;

    let mut tracks: Vec<Value> = Vec::new();
    let mut keyed: Vec<Value> = Vec::new();
    for name in objects {
        let mode = rotation_mode(engine, name)?;
        let parent_inverse = match parents.get(name).and_then(Option::as_ref) {
            Some(_) => super::scene::object_parent_inverse(engine, name)?,
            None => identity4(),
        };
        let mut locations: Vec<Vec<Value>> = vec![Vec::new(); 3];
        let mut rotations: Vec<Vec<Value>> = vec![Vec::new(); 4];
        let mut previous_euler: Option<[f64; 3]> = None;
        let mut previous_quat: Option<[f64; 4]> = None;
        for (position, frame) in frames.iter().enumerate() {
            let world = sampled[position].get(name).copied().ok_or_else(|| {
                CommandError::new(
                    ErrorCode::InternalError,
                    format!("No evaluated transform for '{name}' at frame {frame}"),
                )
            })?;
            let basis = match parents.get(name).and_then(Option::as_ref) {
                None => world,
                Some(parent) => {
                    let parent_world = sampled[position].get(parent).copied().ok_or_else(|| {
                        CommandError::new(
                            ErrorCode::InternalError,
                            format!("No evaluated transform for parent '{parent}' of '{name}'"),
                        )
                    })?;
                    let inverse = invert4(mat4_mul(parent_world, parent_inverse)).ok_or_else(|| {
                        CommandError::new(
                            ErrorCode::InvalidState,
                            format!("Parent '{parent}' of '{name}' has a non-invertible world matrix at frame {frame}"),
                        )
                        .with_hint("Clear the parent's zero scale, then bake again.")
                    })?;
                    mat4_mul(inverse, world)
                }
            };
            let (location, quat, _) = decompose(basis);
            for (component, value) in location.iter().enumerate() {
                locations[component]
                    .push(json!({"frame": frame, "value": value, "interpolation": "LINEAR"}));
            }
            let rotation: Vec<f64> = match mode.as_str() {
                "QUATERNION" => {
                    // Keep the sign continuous: -q is the same rotation but reads as a flip.
                    let flip = previous_quat
                        .is_some_and(|p| (0..4).map(|i| p[i] * quat[i]).sum::<f64>() < 0.0);
                    let quat = if flip {
                        [-quat[0], -quat[1], -quat[2], -quat[3]]
                    } else {
                        quat
                    };
                    previous_quat = Some(quat);
                    quat.to_vec()
                }
                "AXIS_ANGLE" => axis_angle_from_quat(quat).to_vec(),
                order => {
                    let euler = continuous_euler(quat, order, previous_euler);
                    previous_euler = Some(euler);
                    euler.to_vec()
                }
            };
            for (component, value) in rotation.iter().enumerate() {
                rotations[component]
                    .push(json!({"frame": frame, "value": value, "interpolation": "LINEAR"}));
            }
        }
        let rotation_path = match mode.as_str() {
            "QUATERNION" => "rotation_quaternion",
            "AXIS_ANGLE" => "rotation_axis_angle",
            _ => "rotation_euler",
        };
        let mut channels = 0;
        for (component, keys) in locations.into_iter().enumerate() {
            tracks.push(
                json!({"object": name, "data_path": "location", "index": component, "keys": keys}),
            );
            channels += 1;
        }
        for (component, keys) in rotations.into_iter().enumerate() {
            if keys.is_empty() {
                continue;
            }
            tracks.push(json!({"object": name, "data_path": rotation_path, "index": component, "keys": keys}));
            channels += 1;
        }
        keyed.push(json!({
            "object": name,
            "rotation_mode": mode,
            "channels": channels,
            "keys": channels * frames.len(),
        }));
    }

    // The bodies must go before the keys can drive the objects; Blender's operator does the same.
    engine
        .op_call_json(
            "RIGIDBODY_OT_objects_remove",
            "{}",
            Some(
                &json!({"selected_objects": objects, "active_object": objects[0]}).to_string(),
            ),
        )
        .map_err(|error| {
            map_shim_err(error).with_hint("Rigid bodies could not be removed, so the keys would be overridden by the simulation; bake without to_keyframes to keep the cache instead.")
        })?;

    let raw = engine
        .anim_op_json(
            "keyframe",
            &json!({"tracks": tracks, "evaluate": true}).to_string(),
        )
        .map_err(map_shim_err)?;
    let result: Value = serde_json::from_str(&raw).map_err(|e| {
        CommandError::new(
            ErrorCode::InternalError,
            format!("Invalid keyframe JSON while baking to keyframes: {e}"),
        )
    })?;
    Ok(json!({
        "keys_inserted": result.get("keys_inserted").cloned().unwrap_or_else(|| json!(0)),
        "keyed": keyed,
        "keyed_frames": frames.len(),
    }))
}

fn round_ms(ms: f64) -> f64 {
    (ms * 1000.0).round() / 1000.0
}

// `ba_bake_op_json("clear", ...)` clears the caches in C.
fn bake_clear_via_blender(
    engine: &BlenderEngine,
    request: &ClearRequest<'_>,
) -> Result<Value, CommandError> {
    let mut payload = json!({"types": request.types, "objects": request.objects});
    if let Some(ids) = pt_types(request.types) {
        payload["pt_types"] = json!(ids);
    }
    let want_gn = request.types.contains(&"geometry_nodes");
    let want_fluid = request.types.contains(&"fluid");
    let raw = engine
        .bake_op_json("clear", &payload.to_string())
        .map_err(map_shim_err)?;
    let val: Value = serde_json::from_str(&raw).map_err(|e| {
        CommandError::new(
            ErrorCode::InternalError,
            format!("Invalid ba_bake_op_json output: {e}"),
        )
    })?;
    let mut cleared_count = val
        .get("cleared_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    // A cache this call was asked to free and could not is a failure, not a silent no-op: the
    // outer C clear already reports its own errors, and these inner operators' statuses say
    // whether the region they own was freed.
    let mut errors: Vec<String> = val
        .get("errors")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if want_fluid {
        for (object, path, fluid_type) in fluid_modifiers(engine, request.objects) {
            if fluid_type != "DOMAIN"
                || rna_value(
                    engine,
                    &format!("{path}.domain_settings.has_cache_baked_any"),
                ) != true
            {
                continue;
            }
            let active = json!({"active_object": object}).to_string();
            match engine.op_call_json("FLUID_OT_free_all", "{}", Some(&active)) {
                Ok(raw) => match op_failed_because(&raw) {
                    None => cleared_count += 1,
                    Some(reason) => {
                        errors.push(format!("{object}: FLUID cache was not freed: {reason}"))
                    }
                },
                Err(error) => {
                    errors.push(format!("{object}: FLUID cache was not freed: {error:?}"))
                }
            }
        }
    }
    if want_gn {
        let inspect: Value = engine
            .scene_inspect_json()
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(json!({}));
        if let Some(objs) = inspect.get("objects").and_then(Value::as_array) {
            for info in objs {
                let Some(name) = info.get("name").and_then(Value::as_str) else {
                    continue;
                };
                if !request.objects.is_empty() && !request.objects.iter().any(|o| o == name) {
                    continue;
                }
                if info
                    .get("modifiers_count")
                    .and_then(Value::as_u64)
                    .map(|count| count > 0)
                    .unwrap_or(false)
                    && engine
                        .node_tree_op_json(
                            "inspect",
                            &json!({"target_type": "geometry_nodes", "object": name}).to_string(),
                        )
                        .is_ok_and(|s| !s.contains("__ba_error__"))
                {
                    let active = json!({"active_object": name}).to_string();
                    match engine.op_call_json(
                        "OBJECT_OT_simulation_nodes_cache_delete",
                        "{}",
                        Some(&active),
                    ) {
                        Ok(raw) => match op_failed_because(&raw) {
                            None => cleared_count += 1,
                            Some(reason) => errors.push(format!(
                                "{name}: Geometry Nodes cache was not freed: {reason}"
                            )),
                        },
                        Err(error) => errors.push(format!(
                            "{name}: Geometry Nodes cache was not freed: {error:?}"
                        )),
                    }
                }
            }
        }
    }
    Ok(json!({
        "cleared_count": cleared_count,
        "remaining_baked_point_caches": 0,
        "error_count": errors.len(),
        "errors": errors,
        "caches": val.get("caches").cloned().unwrap_or_else(|| json!([])),
    }))
}

/// The `solver` parameter of a bake: MANTAFLOW (Blender's Mantaflow, the default) or GPU
/// (the pure-Rust ba-fluid-gpu solver). Any other value is a VALIDATION_ERROR.
fn fluid_solver(params: &Value) -> Result<String, CommandError> {
    match params.get("solver") {
        None | Some(Value::Null) => Ok("MANTAFLOW".to_string()),
        Some(Value::String(raw)) => {
            let solver = raw.trim().to_ascii_uppercase();
            match solver.as_str() {
                "MANTAFLOW" | "GPU" => Ok(solver),
                other => Err(invalid(
                    format!("Unknown fluid solver '{other}'"),
                    "Use solver: \"MANTAFLOW\" for Blender's Mantaflow, or \"GPU\" for the ba-fluid-gpu solver.",
                )
                .with_details(json!({"fix": {"param": "solver", "accepted": ["MANTAFLOW", "GPU"]}}))),
            }
        }
        Some(other) => Err(invalid(
            format!("'solver' must be a string, got {other}"),
            "Use solver: \"MANTAFLOW\" (default) or \"GPU\".",
        )),
    }
}

/// bake.physics - bake simulation caches for a frame range.
pub fn handle_physics(ctx: &mut CommandContext<'_>, params: &Value) -> Result<Value, CommandError> {
    let started = Instant::now();
    let (types, objects, frame_start, frame_end, frame_step) = bake_common(ctx, params)?;
    let to_keyframes = params
        .get("to_keyframes")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let request = BakeRequest {
        types: &types,
        objects: &objects,
        frame_start,
        frame_end,
        frame_step,
        overwrite: params
            .get("overwrite")
            .and_then(Value::as_bool)
            .unwrap_or(true),
    };
    if to_keyframes && types != ["rigidbody"] {
        return Err(invalid(
            "to_keyframes bakes rigid bodies only",
            "Pass kind: \"RIGIDBODY\" with to_keyframes, or drop to_keyframes to bake caches.",
        )
        .with_details(json!({"fix": {"param": "kind", "accepted": ["RIGIDBODY"]}})));
    }
    // solver picks the FLUID backend: MANTAFLOW (Blender's default) or GPU (ba-fluid-gpu).
    let solver = fluid_solver(params)?;
    if solver == "GPU" {
        // The GPU solver bakes liquid/smoke/fire only. AUTO (and `all`, or a mixed `types`
        // list) also selects cloth, rigidbody, particle and geometry-nodes caches, which the
        // GPU path would drop without a word — so a bake that asked for them is refused
        // instead of reporting a success that baked less than the request named.
        if types != ["fluid"] {
            return Err(invalid(
                format!(
                    "solver=GPU bakes fluid simulations only: this request selects {}",
                    if types.is_empty() {
                        "no simulation family".to_string()
                    } else {
                        types.join(", ")
                    }
                ),
                "Pass kind: \"FLUID\" with solver: \"GPU\", or drop solver to bake cloth, rigidbody, particle and geometry-nodes caches with Mantaflow.",
            )
            .with_details(json!({
                "fix": {"param": "kind", "accepted": ["FLUID"]},
                "selected": types,
            })));
        }
        let gpu_fluid = params
            .get("gpu_fluid")
            .cloned()
            .unwrap_or_else(|| json!({}));
        // overwrite: false keeps a complete cache: the GPU bake then reports the object
        // skipped (reason "already_baked") instead of rewriting its frames.
        return super::fluid_gpu::run_gpu_fluid_bake(
            ctx,
            &objects,
            frame_start,
            frame_end,
            &gpu_fluid,
            request.overwrite,
            &super::script::resolved_cache_dirs(params)?,
        );
    }
    let keyed_objects = if to_keyframes {
        let found = active_rigid_bodies(ctx.engine, &objects);
        if found.is_empty() {
            return Err(CommandError::new(
                ErrorCode::InvalidState,
                "to_keyframes found no ACTIVE rigid body to key",
            )
            .with_hint("Add the objects to the scene's rigid-body world with an ACTIVE body (a PASSIVE body keeps its own animation), or omit objects to key every ACTIVE body.")
            .with_details(json!({
                "requested_objects": objects,
                "rigidbody_world_objects": rigidbody_world_objects(ctx.engine),
            })));
        }
        found
    } else {
        Vec::new()
    };
    let mut result = bake_physics_via_blender(ctx.engine, &request)?;
    if to_keyframes {
        let keys = write_keyframes(ctx.engine, &request, &keyed_objects)?;
        if let (Some(obj), Some(keys)) = (result.as_object_mut(), keys.as_object()) {
            for (name, value) in keys {
                obj.insert(name.clone(), value.clone());
            }
        }
    }
    if let Some(obj) = result.as_object_mut() {
        obj.insert("types".to_string(), json!(types));
        obj.insert("requested_objects".to_string(), json!(objects));
        obj.insert(
            "elapsed_ms".to_string(),
            json!(round_ms(started.elapsed().as_secs_f64() * 1000.0)),
        );
    }
    Ok(result)
}

/// bake.clear - free baked simulation caches.
pub fn handle_clear(ctx: &mut CommandContext<'_>, params: &Value) -> Result<Value, CommandError> {
    let started = Instant::now();
    let types = resolve_types(params)?;
    let objects = if params.get("all").and_then(Value::as_bool) == Some(true) {
        Vec::new()
    } else {
        string_list(params, "objects")?
    };
    let request = ClearRequest {
        types: &types,
        objects: &objects,
    };
    let mut result = bake_clear_via_blender(ctx.engine, &request)?;
    if let Some(obj) = result.as_object_mut() {
        obj.insert("types".to_string(), json!(types));
        obj.insert("requested_objects".to_string(), json!(objects));
        obj.insert(
            "elapsed_ms".to_string(),
            json!((started.elapsed().as_secs_f64() * 1000.0 * 1000.0).round() / 1000.0),
        );
    }
    Ok(result)
}

pub fn register(reg: &mut HandlerRegistry) {
    reg.register("bake.physics", handle_physics);
    reg.register("bake.clear", handle_clear);
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORDERS: [&str; 6] = ["XYZ", "XZY", "YXZ", "YZX", "ZXY", "ZYX"];

    fn same_rotation(a: [f64; 4], b: [f64; 4]) -> bool {
        let dot: f64 = (0..4).map(|i| a[i] * b[i]).sum();
        (dot.abs() - 1.0).abs() < 1e-9
    }

    #[test]
    fn both_euler_solutions_are_the_same_rotation_in_every_order() {
        for order in ORDERS {
            for (x, y, z) in [(0.3, 0.7, -1.1), (-2.0, 0.2, 1.9), (1.4, -1.5, 0.6)] {
                let quat = euler_to_quat([x, y, z], order);
                // Next to a far-away previous key the second solution is the one picked.
                let far = continuous_euler(quat, order, Some([x + PI, PI - y, z + PI]));
                assert!(
                    same_rotation(euler_to_quat(far, order), quat),
                    "{order} {x} {y} {z} -> {far:?}"
                );
            }
        }
    }

    #[test]
    fn sampled_rotation_keys_stay_continuous_across_a_full_turn() {
        for order in ORDERS {
            let mut previous: Option<[f64; 3]> = None;
            for step in 0..60 {
                let angle = step as f64 * TAU / 30.0;
                let euler =
                    continuous_euler(euler_to_quat([angle, 0.4, 0.2], order), order, previous);
                if let Some(previous) = previous {
                    let jump = (0..3)
                        .map(|i| (euler[i] - previous[i]).abs())
                        .fold(0.0f64, f64::max);
                    assert!(
                        jump < PI,
                        "{order} step {step}: jump {jump} {previous:?} -> {euler:?}"
                    );
                }
                previous = Some(euler);
            }
        }
    }
}
