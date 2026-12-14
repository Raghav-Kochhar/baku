//! Compact results: what reaches the model by default. A command with a compact form declares
//! `detail` (ba_spec::detail_param, whose text says what it leaves out); without `detail: true`
//! dispatch passes its result through `compact`, which drops what carries no information there:
//! unset values (null, false, empty lists and maps), values equal to their documented default,
//! echoes of the request and listings a dedicated read command gives. Inside script.run calls
//! default to `detail: true`, since their results go to the program, not to the model.

use serde_json::{Map, Value, json};

/// Maximum rows a compact scene.inspect lists when no limit is given.
pub const COMPACT_ROWS: usize = 100;

/// The compact form of `cmd`'s result (unchanged for commands without one).
pub fn compact(cmd: &str, params: &Value, out: &mut Value) {
    let Some(obj) = out.as_object_mut() else {
        return;
    };
    match cmd {
        "scene.inspect" => scene_inspect(obj, params),
        "render.contact_sheet" => contact_sheet(obj, params),
        "render.sequence" => sequence(obj, params),
        _ => {}
    }
}

// MCP presents compact JSON as text. Count encoded bytes (including escapes), leaving
// room for the omission counts, tree punctuation and the recovery call.
const SCENE_BYTES: usize = 10 * 1024;
const SECTION_CAP: usize = 48;

fn bytes(value: &impl serde::Serialize) -> usize {
    serde_json::to_vec(value).expect("JSON value").len()
}

/// Share one budget across all variable-length sections. Take one entry per section
/// per pass so a crowd of lights cannot displace the scene's rigs, materials or shots.
/// Collections are still breadth-first here, so a prefix keeps the ancestors intact.
pub(crate) fn bound_overview(obj: &mut Map<String, Value>) {
    let mut groups = Vec::new();
    let mut names_omitted = 0;
    for key in [
        "cameras",
        "lights",
        "materials",
        "collections",
        "armatures",
        "actions",
        "anchors",
        "markers",
        "shots",
        "parents",
        "custom_props",
        "libraries",
        "objects_unlinked",
        "collections_unlinked",
    ] {
        let Some(Value::Array(mut items)) = obj.remove(key) else {
            continue;
        };
        let total = items.len();
        if key == "cameras" {
            if let Some(active) = obj.get("camera")
                && let Some(i) = items.iter().position(|cam| cam["name"] == *active)
            {
                items[..=i].rotate_right(1);
            }
        } else if key == "materials" && total > SECTION_CAP {
            items.sort_by_key(|mat| std::cmp::Reverse(mat["slots"].as_u64()));
        } else if key == "collections" {
            names_omitted = items
                .iter()
                .filter_map(|node| node["objects"].as_u64())
                .sum::<u64>();
        }
        items.truncate(SECTION_CAP);
        groups.push((key, total, items.into_iter(), Vec::new()));
    }
    let mut remaining = SCENE_BYTES.saturating_sub(bytes(obj));
    for _ in 0..SECTION_CAP {
        for (key, _, items, kept) in &mut groups {
            let Some(mut item) = items.next() else {
                continue;
            };
            if *key == "collections"
                && let Some(by_type) = item["names"].as_object_mut()
            {
                // Even a single node can have hundreds of long, escaped names. Give
                // every type a share rather than dropping the entire root and its children.
                for list in by_type.values_mut().filter_map(Value::as_array_mut) {
                    list.truncate(24);
                }
                if bytes(by_type) > 3072 {
                    let share = 3072 / by_type.len().max(1);
                    for list in by_type.values_mut().filter_map(Value::as_array_mut) {
                        list.truncate(fitting_prefix(list, share));
                    }
                }
            }
            let cost = bytes(&item) + 1;
            if cost > remaining {
                // Never splice a property value, a bone list or a subtree into partial JSON.
                if *key == "collections" {
                    *items = Vec::new().into_iter();
                }
                continue;
            }
            remaining -= cost;
            if *key == "collections"
                && let Some(by_type) = item["names"].as_object()
            {
                for list in by_type.values().filter_map(Value::as_array) {
                    names_omitted = names_omitted.saturating_sub(list.len() as u64);
                }
            }
            kept.push(item);
        }
    }
    for (key, total, _, kept) in groups {
        if kept.len() < total {
            obj.insert(format!("{key}_omitted"), json!(total - kept.len()));
        }
        if !kept.is_empty() {
            obj.insert(key.into(), Value::Array(kept));
        }
    }
    if names_omitted > 0 {
        obj.insert("names_omitted".into(), json!(names_omitted));
    }
}

fn scene_inspect(obj: &mut Map<String, Value>, params: &Value) {
    if !obj.contains_key("objects") {
        let mut omitted = vec!["each object's own row".to_string()];
        for (key, count) in obj.iter() {
            if let Some(section) = key.strip_suffix("_omitted") {
                if obj
                    .get(section)
                    .and_then(Value::as_array)
                    .is_some_and(|v| v.len() == SECTION_CAP)
                {
                    omitted.push(format!("{count} {section} past the first {SECTION_CAP}"));
                } else {
                    omitted.push(format!("{count} {section}"));
                }
            }
        }
        omitted.push("use scene.object_inspect with name for one, scene.inspect with name_prefix or type_filter for a group".into());
        more(
            obj,
            &omitted.join("; "),
            "scene.inspect",
            with_detail(params),
        );
        return;
    }
    let lists: Vec<&str> = ["collection", "material"]
        .into_iter()
        .zip(["collections", "materials"])
        .filter(|(_, key)| obj.remove(*key).is_some_and(|v| !is_unset(&v)))
        .map(|(what, _)| what)
        .collect();
    drop_unset(obj, &["camera", "world"]);
    let mut left_out = Vec::new();
    if !lists.is_empty() {
        left_out.push(format!("the {} list", lists.join(" and the ")));
    }
    if let Some(Value::Array(mut rows)) = obj.remove("objects") {
        let selected = rows.len();
        let budget = SCENE_BYTES.saturating_sub(bytes(obj));
        let max_rows = if params.get("limit").is_some() {
            selected
        } else {
            selected.min(COMPACT_ROWS)
        };
        let candidates = &mut rows[..max_rows];
        for row in candidates.iter_mut().filter_map(Value::as_object_mut) {
            drop_unset(
                row,
                &[
                    "parent",
                    "hide_render",
                    "hide_viewport",
                    "modifiers",
                    "constraints",
                    "materials",
                    "custom_props",
                ],
            );
            drop_default(row, "modifiers_count", &json!(0));
            drop_default(row, "drivers_count", &json!(0));
            transform_defaults(row);
        }
        let mut keep = fitting_prefix(candidates, budget);
        if keep < candidates.len() {
            // A focused call that fits keeps its lists and properties intact.
            let mut remaining = budget;
            let mut shortened = false;
            keep = 0;
            for row in candidates {
                let changed = shorten_row(row);
                let Some(rest) = remaining.checked_sub(bytes(row) + 1) else {
                    break;
                };
                remaining = rest;
                shortened |= changed;
                keep += 1;
            }
            if shortened {
                left_out.push(
                    "long row lists/properties (counts shown); narrow with name_prefix".into(),
                );
            }
        }
        if let Some(first_missing) = rows.get(keep) {
            let omitted = selected - keep;
            obj.insert("objects_omitted".into(), json!(omitted));
            left_out.push(format!(
                "{omitted} object rows starting at {}; use scene.object_inspect with name",
                first_missing["name"]
            ));
            rows.truncate(keep);
        }
        obj.insert("objects".into(), Value::Array(rows));
    }
    if !left_out.is_empty() {
        // A caller can send an arbitrarily long type_filter list or prefix. Don't put
        // that back into the history; a full read still recovers every requested field.
        let recovery = if bytes(params) <= 1024 {
            with_detail(params)
        } else {
            left_out.push("filters too long to echo; recovery covers all objects".into());
            json!({"detail": true, "name_prefix": "", "include_bounds": params["include_bounds"] == true})
        };
        more(obj, &left_out.join("; "), "scene.inspect", recovery);
    }
}

fn fitting_prefix(rows: &[Value], budget: usize) -> usize {
    let mut used = 0;
    rows.iter()
        .take_while(|row| {
            used += bytes(*row) + 1;
            used <= budget
        })
        .count()
}

/// Prefer more named transforms and evaluated bounds over verbose attachments.
fn shorten_row(row: &mut Value) -> bool {
    let Some(row) = row.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    for key in ["custom_props", "modifiers", "constraints"] {
        if let Some(value) = row.get(key).filter(|v| bytes(*v) > 256) {
            let count = match value {
                Value::Object(props) => props.len(),
                Value::Array(items) => items.len(),
                _ => continue,
            };
            row.remove(key);
            row.insert(format!("{key}_count"), json!(count));
            changed = true;
        }
    }
    if let Some(Value::Array(slots)) = row.get_mut("materials")
        && slots.len() > 4
    {
        let extra = slots.len() - 4;
        slots.truncate(4);
        row.insert("materials_omitted".into(), json!(extra));
        changed = true;
    }
    changed
}

/// Say what a compact result left out and the exact call that returns it.
fn more(obj: &mut Map<String, Value>, omitted: &str, command: &str, params: Value) {
    obj.insert(
        "more".into(),
        json!({"omitted": omitted, "command": command, "params": params}),
    );
}

/// The request's own params with detail: true.
fn with_detail(params: &Value) -> Value {
    let mut full = params.clone();
    if let Some(map) = full.as_object_mut() {
        map.insert("detail".into(), json!(true));
    }
    full
}

fn transform_defaults(obj: &mut Map<String, Value>) {
    for key in ["location", "rotation_euler", "rotation_degrees"] {
        drop_default(obj, key, &json!([0, 0, 0]));
    }
    drop_default(obj, "scale", &json!([1, 1, 1]));
}

fn contact_sheet(obj: &mut Map<String, Value>, params: &Value) {
    const KEEP: [&str; 14] = [
        "device_fallback_reason",
        "path",
        "preview",
        "cells",
        "source",
        "width",
        "height",
        "cols",
        "rows",
        "frames",
        "elapsed_ms",
        "gpu_wait_ms",
        "kernel_compile_ms",
        "warnings",
    ];
    let before = obj.len();
    // What the shot tile cache saved: tiles rendered and reused.
    let cache = obj
        .get("cache")
        .map(|c| json!({"tiles_rendered": c["tiles_rendered"], "tiles_reused": c["tiles_reused"]}));
    obj.retain(|key, _| KEEP.contains(&key.as_str()));
    if let Some(cache) = cache {
        obj.insert("cache".into(), cache);
    }
    drop_unset(obj, &["warnings"]);
    if obj
        .get("gpu_wait_ms")
        .and_then(Value::as_f64)
        .is_some_and(|ms| ms < 1.0)
    {
        obj.remove("gpu_wait_ms");
    }
    if obj.len() < before {
        more(
            obj,
            "render timings, tile layout, sheet statistics, the shot report and the rest of the cache report (labels and per-cell luminance are in cells)",
            "render.contact_sheet",
            with_detail(params),
        );
    }
}

/// render.sequence: no per-frame row (a range of them says the same thing as its count and
/// its directory, and grows with the range) and no per-chunk timing; the frames ba found
/// blank stay, because they are the ones worth looking at.
fn sequence(obj: &mut Map<String, Value>, params: &Value) {
    let before = obj.len();
    let blank: Vec<Value> = obj
        .get("frames")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter(|row| row["is_blank"] == json!(true))
                .map(|row| row["frame"].clone())
                .collect()
        })
        .unwrap_or_default();
    obj.remove("frames");
    obj.remove("chunks");
    if !blank.is_empty() {
        obj.insert("blank_frames".into(), json!(blank));
    }
    drop_unset(obj, &["warnings", "video_path"]);
    if obj
        .get("gpu_wait_ms")
        .and_then(Value::as_f64)
        .is_some_and(|ms| ms < 1.0)
    {
        obj.remove("gpu_wait_ms");
    }
    if obj.len() < before {
        more(
            obj,
            "the per-frame rows (frame, path, luminance) and the per-chunk timings",
            "render.sequence",
            with_detail(params),
        );
    }
}

/// Each control without default UI metadata (step 1, subtype NONE, precision 3, soft limits
/// equal to the hard ones, a value equal to the default); no empty lists or echoed object.
pub fn wants_detail(params: &Value) -> bool {
    params.get("detail").and_then(Value::as_bool) == Some(true)
}

/// Remove each of `keys` whose value is null, false, an empty array or an empty object.
pub fn drop_unset(obj: &mut Map<String, Value>, keys: &[&str]) {
    for key in keys {
        if obj.get(*key).is_some_and(is_unset) {
            obj.remove(*key);
        }
    }
}

/// Remove `key` when its value equals `default` (numbers compared by value).
pub fn drop_default(obj: &mut Map<String, Value>, key: &str, default: &Value) {
    if obj.get(key).is_some_and(|value| same(value, default)) {
        obj.remove(key);
    }
}

fn is_unset(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
        _ => false,
    }
}

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same(x, y))
        }
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_partial_collection_count_cannot_wrap_the_omission_count() {
        let mut overview = json!({"collections":[{"objects":1,"names":{"MESH":["a","b"]}}]});
        bound_overview(overview.as_object_mut().unwrap());
        assert!(overview.get("names_omitted").is_none());
        assert_eq!(
            overview["collections"][0]["names"]["MESH"],
            json!(["a", "b"])
        );
    }

    #[test]
    fn drops_unset_values_and_defaults_only() {
        let mut obj = json!({"a": null, "b": false, "c": [], "d": {}, "e": 0, "f": "", "g": [0.0, 0.0], "h": [1, 0]})
            .as_object()
            .cloned()
            .unwrap();
        drop_unset(&mut obj, &["a", "b", "c", "d", "e", "f"]);
        drop_default(&mut obj, "g", &json!([0, 0]));
        drop_default(&mut obj, "h", &json!([0, 0]));
        assert_eq!(Value::Object(obj), json!({"e": 0, "f": "", "h": [1, 0]}));
        assert!(wants_detail(&json!({"detail": true})));
        assert!(!wants_detail(&json!({})));
    }
}
