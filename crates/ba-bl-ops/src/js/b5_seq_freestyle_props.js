/*
 * Batch 5: the 16 headless-useful operators of startup/bl_operators/{sequencer, freestyle,
 * assets, clip, wm}.py, ported one-to-one onto the RNA runtime. Comments name the stock
 * function or method each block follows.
 *
 * Two headless differences are deliberate and documented where they show:
 *   - context members a background session has no window for (selected_strips, active_strip,
 *     sequencer_scene, markers) are read from the scene's own data, the state those context
 *     members name;
 *   - bpy operators whose execute depends on invoke() having run first (wm.properties_edit,
 *     wm.batch_rename) work directly: the name being edited is the property_name given and the
 *     item list is chosen from data_source/data_type at call time, which is what invoke would
 *     have set up.
 */

/* --- shared helpers ------------------------------------------------------------------ */

/* Python round(): halves to even, not JS Math.round's halves up. */
function __bl5_round(value) {
  const floor = Math.floor(value);
  const diff = value - floor;
  if (diff > 0.5) {
    return floor + 1;
  }
  if (diff < 0.5) {
    return floor;
  }
  return floor % 2 === 0 ? floor : floor + 1;
}

/* hasattr(strip, name) for the properties a strip type may or may not declare. */
function __bl5_has(value, name) {
  try {
    return value[name] !== undefined;
  } catch (error) {
    return false;
  }
}

function __bl5_sequencer(C) {
  const scene = C.scene;
  return scene ? scene.sequence_editor : null;
}

/* Context.selected_strips, from the scene's strips: a background session has no sequencer
   space to list them in. */
function __bl5_selected_strips(C) {
  const editor = __bl5_sequencer(C);
  if (!editor) {
    return [];
  }
  const out = [];
  for (const strip of editor.strips) {
    if (strip.select) {
      out.push(strip);
    }
  }
  return out;
}

/* Context.active_strip is the editor's own active_strip. */
function __bl5_active_strip(C) {
  const editor = __bl5_sequencer(C);
  return editor ? editor.active_strip : null;
}

/* bpy_extras.anim_utils.action_get_channelbag_for_slot: the channelbag of the action's layer
   for the animation data's slot. */
function __bl5_channelbag(animation_data) {
  const action = animation_data ? animation_data.action : null;
  const slot = animation_data ? animation_data.action_slot : null;
  if (!action || !slot) {
    return null;
  }
  for (const layer of action.layers) {
    for (const strip of layer.strips) {
      const channelbag = strip.channelbag(slot);
      if (channelbag) {
        return channelbag;
      }
    }
  }
  return null;
}

/* _animated_properties_get(strip). */
function __bl5_animated_properties(strip) {
  const out = [];
  if (__bl5_has(strip, "volume")) {
    out.push("volume");
  }
  if (__bl5_has(strip, "blend_alpha") && strip.type !== "SOUND") {
    out.push("blend_alpha");
  }
  return out;
}

/* sys.float_info.max. */
const __BL5_FLOAT_MAX = 1.7976931348623157e308;

/* An operator that reports ERROR: bpy.ops raises RuntimeError with the report's message. */
function __bl5_report_error(message) {
  throw new Error(message);
}

/* Python's str() for the values a custom property holds, with the property's own type deciding
   how a whole number reads (1 vs 1.0, True vs 1). */
function __bl5_py_number(value) {
  if (typeof value === "boolean") {
    return value ? "True" : "False";
  }
  if (Number.isInteger(value)) {
    return String(value);
  }
  return String(value);
}

function __bl5_py_float(value) {
  if (Number.isInteger(value)) {
    return value.toFixed(1);
  }
  return String(value);
}

function __bl5_py_repr_list(values, prop_type) {
  const parts = values.map(function (value) {
    if (prop_type === "FLOAT" || prop_type === "FLOAT_ARRAY") {
      return __bl5_py_float(Number(value));
    }
    if (prop_type === "BOOL" || prop_type === "BOOL_ARRAY") {
      return value ? "True" : "False";
    }
    if (prop_type === "STRING") {
      return "'" + String(value) + "'";
    }
    return __bl5_py_number(Number(value));
  });
  return "[" + parts.join(", ") + "]";
}

/* bpy.utils.escape_identifier, for the custom-property path a key names. */
function __bl5_escape_identifier(name) {
  return String(name).replace(/\\/g, "\\\\").replace(/"/g, "\\\"");
}

/* eval("context.<data_path>"): attribute lookups from the context, nothing else. */
function __bl5_path_item(C, data_path) {
  if (typeof data_path !== "string" || data_path.length === 0) {
    throw new Error("wm property operators need a data_path");
  }
  let item = C;
  for (const part of data_path.split(".")) {
    if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(part)) {
      throw new Error("unsupported data_path '" + data_path + "'");
    }
    item = item[part];
    if (item === null || item === undefined) {
      throw new Error("data_path '" + data_path + "' does not resolve to a data-block");
    }
  }
  return item;
}

function __bl5_override_check(item) {
  const id = item.id_data;
  return !!(id && id.override_library && id.override_library.reference);
}

/* A float custom property: bpy stores a double, while a JS number cannot say int from float,
   so the ID property is created with the exact type through the host's typed setter (the same
   one the glTF importer uses for extras). No half-value round trip, so no moment at which the
   property holds 0.5 more than it should. */
function __bl5_set_float(item, name, value) {
  __rna.idpropSetTyped(item.__h, String(name), "double", JSON.stringify(Number(value)));
}

function __bl5_set_float_array(item, name, values) {
  const numbers = values.map(function (value) { return Number(value); });
  __rna.idpropSetTyped(item.__h, String(name), "double_array", JSON.stringify(numbers));
}

/* --- Python literals, without eval(): the values wm.properties_edit_value and
 * wm.properties_edit accept in eval_string are literals, and only literals. --- */

function __bl5_literal_error(text, at) {
  return new Error("unsupported Python value at " + at + ": " + JSON.stringify(text));
}

function __bl5_parse_literal(text) {
  let at = 0;

  function skip() {
    while (at < text.length && /\s/.test(text[at])) {
      at++;
    }
  }

  function parse_string(quote) {
    at++;
    let out = "";
    while (at < text.length && text[at] !== quote) {
      let ch = text[at++];
      if (ch === "\\") {
        const next = text[at++];
        if (next === "n") {
          out += "\n";
        } else if (next === "t") {
          out += "\t";
        } else if (next === "r") {
          out += "\r";
        } else if (next === "b") {
          out += "\b";
        } else if (next === "f") {
          out += "\f";
        } else if (next === "v") {
          out += "\v";
        } else if (next === "0") {
          out += "\0";
        } else if (next === "x") {
          out += String.fromCharCode(parseInt(text.substr(at, 2), 16));
          at += 2;
        } else if (next === "u") {
          out += String.fromCharCode(parseInt(text.substr(at, 4), 16));
          at += 4;
        } else if (next === "\n") {
          /* a line continuation */
        } else if (next === "\\" || next === "'" || next === "\"") {
          out += next;
        } else {
          out += "\\" + next;
        }
      } else {
        out += ch;
      }
    }
    if (at >= text.length) {
      throw __bl5_literal_error(text, at);
    }
    at++;
    return { kind: "str", value: out };
  }

  function parse_number() {
    const start = at;
    if (text[at] === "+" || text[at] === "-") {
      at++;
    }
    let digits = false;
    while (at < text.length && /[0-9]/.test(text[at])) {
      at++;
      digits = true;
    }
    let is_float = false;
    if (text[at] === ".") {
      is_float = true;
      at++;
      while (at < text.length && /[0-9]/.test(text[at])) {
        at++;
        digits = true;
      }
    }
    if (!digits) {
      throw __bl5_literal_error(text, start);
    }
    if (text[at] === "e" || text[at] === "E") {
      is_float = true;
      at++;
      if (text[at] === "+" || text[at] === "-") {
        at++;
      }
      while (at < text.length && /[0-9]/.test(text[at])) {
        at++;
      }
    }
    const number = Number(text.slice(start, at));
    return { kind: is_float ? "float" : "int", value: number };
  }

  function parse_list(closing) {
    at++;
    const items = [];
    skip();
    while (at < text.length && text[at] !== closing) {
      items.push(parse_value());
      skip();
      if (text[at] === ",") {
        at++;
        skip();
      } else if (text[at] !== closing) {
        throw __bl5_literal_error(text, at);
      }
    }
    if (text[at] !== closing) {
      throw __bl5_literal_error(text, at);
    }
    at++;
    return { kind: closing === ")" ? "tuple" : "list", items: items };
  }

  function parse_dict() {
    at++;
    const items = [];
    skip();
    while (at < text.length && text[at] !== "}") {
      const key = parse_value();
      skip();
      if (text[at] !== ":") {
        throw __bl5_literal_error(text, at);
      }
      at++;
      items.push([key, parse_value()]);
      skip();
      if (text[at] === ",") {
        at++;
        skip();
      } else if (text[at] !== "}") {
        throw __bl5_literal_error(text, at);
      }
    }
    if (text[at] !== "}") {
      throw __bl5_literal_error(text, at);
    }
    at++;
    return { kind: "dict", items: items };
  }

  function parse_value() {
    skip();
    const ch = text[at];
    if (ch === "'" || ch === "\"") {
      return parse_string(ch);
    }
    if (ch === "[") {
      return parse_list("]");
    }
    if (ch === "(") {
      return parse_list(")");
    }
    if (ch === "{") {
      return parse_dict();
    }
    if (text.startsWith("None", at)) {
      at += 4;
      return { kind: "none", value: null };
    }
    if (text.startsWith("True", at)) {
      at += 4;
      return { kind: "bool", value: true };
    }
    if (text.startsWith("False", at)) {
      at += 5;
      return { kind: "bool", value: false };
    }
    if (/[0-9+\-.]/.test(ch)) {
      return parse_number();
    }
    throw __bl5_literal_error(text, at);
  }

  const parsed = parse_value();
  skip();
  if (at !== text.length) {
    throw __bl5_literal_error(text, at);
  }
  return parsed;
}

/* The JS value a parsed literal names, without its Python type. */
function __bl5_literal_value(node) {
  if (node.kind === "list" || node.kind === "tuple") {
    return node.items.map(__bl5_literal_value);
  }
  if (node.kind === "dict") {
    const out = {};
    for (const [key, value] of node.items) {
      out[String(__bl5_literal_value(key))] = __bl5_literal_value(value);
    }
    return out;
  }
  return node.value;
}

/* Assign a parsed literal with the type its source names: a float (or a list holding one) must
   stay a double, as bpy's own assignment would make it. */
function __bl5_assign_literal(item, name, node) {
  if (node.kind === "float") {
    __bl5_set_float(item, name, node.value);
    return;
  }
  if (node.kind === "list" || node.kind === "tuple") {
    const has_float = node.items.some(function (child) {
      return child.kind === "float" || (child.kind === "list" && child.items.some(function (grandchild) {
        return grandchild.kind === "float";
      }));
    });
    const value = __bl5_literal_value(node);
    if (has_float && Array.isArray(value)) {
      __bl5_set_float_array(item, name, value);
      return;
    }
    item[name] = value;
    return;
  }
  item[name] = __bl5_literal_value(node);
}

/* --- sequencer.crossfade_sounds (sequencer.py: SequencerCrossfadeSounds) -------------- */

__bl_register("sequencer.crossfade_sounds", {
  poll: function (C) {
    const editor = __bl5_sequencer(C);
    if (!editor) {
      return false;
    }
    const strip = __bl5_active_strip(C);
    return !!(strip && strip.type === "SOUND");
  },
  exec: function (C) {
    const editor = __bl5_sequencer(C);
    let strip1 = null;
    let strip2 = null;
    for (const strip of editor.strips) {
      if (strip.select && strip.type === "SOUND") {
        if (strip1 === null) {
          strip1 = strip;
        } else if (strip2 === null) {
          strip2 = strip;
        } else {
          strip2 = null;
          break;
        }
      }
    }
    if (strip2 === null) {
      __bl5_report_error("Select 2 sound strips");
    }
    if (strip1.left_handle > strip2.left_handle) {
      const swap = strip1;
      strip1 = strip2;
      strip2 = swap;
    }
    if (strip1.right_handle > strip2.left_handle) {
      strip1.keyframe_insert("volume", { frame: strip2.left_handle });
      strip1.volume = 0;
      strip1.keyframe_insert("volume", { frame: strip1.right_handle });
      strip2.keyframe_insert("volume", { frame: strip1.right_handle });
      strip2.volume = 0;
      strip2.keyframe_insert("volume", { frame: strip2.left_handle });
      return ["FINISHED"];
    }
    __bl5_report_error("The selected strips don't overlap");
  },
});

/* --- sequencer.split_multicam (sequencer.py: SequencerSplitMulticam) ------------------ */

__bl_register("sequencer.split_multicam", {
  poll: function (C) {
    const editor = __bl5_sequencer(C);
    if (!editor) {
      return false;
    }
    const strip = __bl5_active_strip(C);
    return !!(strip && strip.type === "MULTICAM");
  },
  exec: function (C, D, p) {
    const scene = C.scene;
    const camera = p.camera;
    const strip = __bl5_active_strip(C);
    if (strip.multicam_source === camera || camera >= strip.channel) {
      return ["FINISHED"];
    }
    const cfra = scene.frame_current;
    const right_strip = strip.split(cfra, "SOFT");
    if (right_strip) {
      strip.select = false;
      right_strip.select = true;
      __bl5_sequencer(C).active_strip = right_strip;
    }
    const active = __bl5_active_strip(C);
    if (active) {
      active.multicam_source = camera;
    }
    return ["FINISHED"];
  },
});

/* --- sequencer.deinterlace_selected_movies (sequencer.py) ----------------------------- */

__bl_register("sequencer.deinterlace_selected_movies", {
  poll: function (C) {
    return !!__bl5_sequencer(C);
  },
  exec: function (C) {
    const editor = __bl5_sequencer(C);
    for (const strip of editor.strips) {
      if (strip.select && strip.type === "MOVIE") {
        strip.use_deinterlace = true;
      }
    }
    return ["FINISHED"];
  },
});

/* --- sequencer.fades_clear (sequencer.py: SequencerFadesClear) ------------------------ */

__bl_register("sequencer.fades_clear", {
  poll: function (C) {
    return !!__bl5_sequencer(C);
  },
  exec: function (C) {
    const scene = C.scene;
    const animation_data = scene.animation_data;
    if (!animation_data) {
      return ["CANCELLED"];
    }
    const channelbag = __bl5_channelbag(animation_data);
    if (!channelbag) {
      return ["CANCELLED"];
    }
    const fcurves = channelbag.fcurves;
    const fcurve_map = new Map();
    for (const curve of fcurves) {
      if (curve.data_path.indexOf("sequence_editor.strips") === 0) {
        fcurve_map.set(curve.data_path, curve);
      }
    }
    const strips = __bl5_selected_strips(C);
    if (strips.length === 0) {
      __bl5_report_error("No strips selected");
    }
    for (const strip of strips) {
      for (const animated_property of __bl5_animated_properties(strip)) {
        const data_path = strip.path_from_id() + "." + animated_property;
        const curve = fcurve_map.get(data_path);
        if (curve) {
          fcurves.remove(curve);
        }
        strip[animated_property] = 1.0;
      }
      strip.invalidate_cache("COMPOSITE");
    }
    return ["FINISHED"];
  },
});

/* --- sequencer.fades_add (sequencer.py: SequencerFadesAdd and Fade) ------------------- */

/* calculate_duration_frames(scene, duration_seconds). */
function __bl5_duration_frames(scene, duration_seconds) {
  const render = scene.render;
  return __bl5_round(duration_seconds * render.fps / render.fps_base);
}

/* Fade.calculate_max_value: the strip's own value when the curve is empty, else the next
   keyframe after the fade. */
function __bl5_fade_max_value(strip, fade_fcurve, ty, animated_property, duration) {
  let max_value = 0.0;
  const points = fade_fcurve.keyframe_points;
  if (points.length === 0) {
    const value = strip[animated_property];
    max_value = value === undefined || value === null ? 1.0 : value;
  } else if (ty === "IN") {
    const fade_end = strip.left_handle + duration;
    for (const keyframe of points) {
      if (keyframe.co[0] >= fade_end) {
        max_value = keyframe.co[1];
        break;
      }
    }
  } else {
    const fade_start = strip.right_handle - duration;
    for (let i = points.length - 1; i >= 0; i--) {
      const keyframe = points[i];
      if (keyframe.co[0] <= fade_start) {
        max_value = keyframe.co[1];
        break;
      }
    }
  }
  return max_value > 0.0 ? max_value : 1.0;
}

/* Fade.__init__: the two points a fade writes. */
function __bl5_fade_points(strip, fade_fcurve, ty, animated_property, duration) {
  const max_value = __bl5_fade_max_value(strip, fade_fcurve, ty, animated_property, duration);
  if (ty === "IN") {
    return {
      start: [strip.left_handle, 0.0],
      end: [strip.left_handle + duration, max_value],
    };
  }
  return {
    start: [strip.right_handle - duration, max_value],
    end: [strip.right_handle, 0.0],
  };
}

__bl_register("sequencer.fades_add", {
  poll: function (C) {
    return !!__bl5_sequencer(C);
  },
  exec: function (C, D, p) {
    const scene = C.scene;
    if (!scene.animation_data) {
      scene.animation_data_create();
    }
    if (!scene.animation_data.action) {
      const action = D.actions.new(scene.name + "Action");
      scene.animation_data.action = action;
    }

    let strips = __bl5_selected_strips(C);
    if (strips.length === 0) {
      __bl5_report_error("No strips selected");
    }

    if (p.type === "CURSOR_TO" || p.type === "CURSOR_FROM") {
      strips = strips.filter(function (strip) {
        return strip.left_handle < scene.frame_current && scene.frame_current < strip.right_handle;
      });
      if (strips.length === 0) {
        __bl5_report_error("Current frame not within strip framerange");
      }
    }

    /* The shortest strip bounds every fade, and IN_OUT fades need half of it each side. */
    let max_duration = Infinity;
    for (const strip of strips) {
      max_duration = Math.min(max_duration, strip.duration);
    }
    if (p.type === "IN_OUT") {
      max_duration = Math.floor(max_duration / 2.0);
    }

    for (const strip of strips) {
      let duration;
      if (p.type === "CURSOR_TO") {
        duration = Math.abs(scene.frame_current - strip.left_handle);
      } else if (p.type === "CURSOR_FROM") {
        duration = Math.abs(strip.right_handle - scene.frame_current);
      } else {
        duration = __bl5_duration_frames(scene, p.duration_seconds);
      }
      duration = Math.max(1, duration);
      duration = Math.min(duration, max_duration);
      const minimum_duration = p.type === "IN_OUT" ? duration * 2 : duration;
      if (!(strip.duration >= minimum_duration)) {
        continue;
      }

      for (const animated_property of __bl5_animated_properties(strip)) {
        const action = scene.animation_data.action;
        const searched_data_path = strip.path_from_id(animated_property);
        const fade_fcurve = action.fcurve_ensure_for_datablock(scene, searched_data_path);

        const fades = [];
        if (p.type === "IN" || p.type === "IN_OUT" || p.type === "CURSOR_TO") {
          fades.push(__bl5_fade_points(strip, fade_fcurve, "IN", animated_property, duration));
        }
        if (p.type === "OUT" || p.type === "IN_OUT" || p.type === "CURSOR_FROM") {
          fades.push(__bl5_fade_points(strip, fade_fcurve, "OUT", animated_property, duration));
        }

        /* fade_animation_clear: drop the keys in each fade's (start, end] range. */
        const keyframe_points = fade_fcurve.keyframe_points;
        const remove = [];
        for (let i = 0; i < keyframe_points.length; i++) {
          const keyframe = keyframe_points[i];
          for (const fade of fades) {
            if (fade.start[0] < keyframe.co[0] && keyframe.co[0] <= fade.end[0]) {
              remove.push(i);
              break;
            }
          }
        }
        for (let i = remove.length - 1; i >= 0; i--) {
          keyframe_points.remove(keyframe_points[remove[i]], true);
        }
        fade_fcurve.update();

        /* fade_animation_create: the fade's own two keys, in fast mode. */
        for (const fade of fades) {
          for (const point of [fade.start, fade.end]) {
            keyframe_points.insert(point[0], point[1], ["FAST"]);
          }
        }
        fade_fcurve.update();
        if (keyframe_points.length > 0) {
          const last = keyframe_points[keyframe_points.length - 1];
          last.co = last.co;
        }
      }
      strip.invalidate_cache("COMPOSITE");
    }
    return ["FINISHED"];
  },
});

/* --- scene.freestyle_fill_range_by_selection (freestyle.py) -------------------------- */

/* The distance bounds of the mesh's selected vertices, or of whole selected mesh objects,
   from the reference object or camera. */
function __bl5_freestyle_bounds(C, modifier, ref) {
  const scene = C.scene;
  let matrix_to_camera = null;
  let target_location = null;
  if (modifier.type === "DISTANCE_FROM_CAMERA") {
    matrix_to_camera = ref.matrix_world.inverted();
  } else {
    target_location = ref.location;
  }
  let min_dist = __BL5_FLOAT_MAX;
  let max_dist = -min_dist;
  const measure = function (ob, vert) {
    let distance;
    if (matrix_to_camera !== null) {
      distance = matrix_to_camera.matmul(ob.matrix_world).matmul(vert.co).length;
    } else {
      distance = ob.matrix_world.matmul(vert.co).sub(target_location).length;
    }
    min_dist = Math.min(distance, min_dist);
    max_dist = Math.max(distance, max_dist);
  };

  const ob = C.active_object;
  if (ob && ob.type === "MESH" && ob.mode === "EDIT" && ob.name !== ref.name) {
    __bl_bpy_().ops.object.mode_set({ mode: "OBJECT" });
    const selected_verts = [];
    for (const vert of ob.data.vertices) {
      if (vert.select) {
        selected_verts.push(vert);
      }
    }
    __bl_bpy_().ops.object.mode_set({ mode: "EDIT" });
    for (const vert of selected_verts) {
      measure(ob, vert);
    }
    modifier.range_min = min_dist;
    modifier.range_max = max_dist;
    return true;
  }

  const selection = [];
  for (const other of scene.objects) {
    if (other.select_get() && other.type === "MESH" && other.name !== ref.name) {
      selection.push(other);
    }
  }
  if (selection.length > 0) {
    for (const other of selection) {
      for (const vert of other.data.vertices) {
        measure(other, vert);
      }
    }
    modifier.range_min = min_dist;
    modifier.range_max = max_dist;
  }
  return true;
}

__bl_register("scene.freestyle_fill_range_by_selection", {
  poll: function (C) {
    const view_layer = C.view_layer;
    return !!(view_layer && view_layer.freestyle_settings.linesets.active);
  },
  exec: function (C, D, p) {
    const scene = C.scene;
    const lineset = C.view_layer.freestyle_settings.linesets.active;
    const linestyle = lineset.linestyle;
    let modifier;
    if (p.type === "COLOR") {
      modifier = linestyle.color_modifiers[p.name];
    } else if (p.type === "ALPHA") {
      modifier = linestyle.alpha_modifiers[p.name];
    } else {
      modifier = linestyle.thickness_modifiers[p.name];
    }
    if (!modifier) {
      throw new Error("no " + p.type.toLowerCase() + " modifier named '" + p.name + "'");
    }

    let ref;
    if (modifier.type === "DISTANCE_FROM_CAMERA") {
      ref = scene.camera;
      if (!ref) {
        __bl5_report_error("No active camera in the scene");
      }
    } else if (modifier.type === "DISTANCE_FROM_OBJECT") {
      if (!modifier.target) {
        __bl5_report_error("Target object not specified");
      }
      ref = modifier.target;
    } else {
      __bl5_report_error("Unexpected modifier type: " + modifier.type);
    }

    __bl5_freestyle_bounds(C, modifier, ref);
    return ["FINISHED"];
  },
});

/* --- scene.freestyle_add_{edge,face}_marks_to_keying_set (freestyle.py) -------------- */

/* The active keying set, created on first use as the stock operators do. */
function __bl5_freestyle_keying_set(scene, idname, name) {
  let keying_set = scene.keying_sets.active;
  if (!keying_set) {
    keying_set = scene.keying_sets.new(idname, name);
    keying_set.bl_description = "";
  }
  return keying_set;
}

__bl_register("scene.freestyle_add_edge_marks_to_keying_set", {
  poll: function (C) {
    const ob = C.active_object;
    return !!(ob && ob.type === "MESH");
  },
  exec: function (C) {
    const scene = C.scene;
    const keying_set = __bl5_freestyle_keying_set(
      scene,
      "FreestyleEdgeMarkKeyingSet",
      "Freestyle Edge Mark Keying Set"
    );
    const ob = C.active_object;
    const ob_mode = ob.mode;
    const mesh = ob.data;
    __bl_bpy_().ops.object.mode_set({ mode: "OBJECT", toggle: false });
    for (let i = 0; i < mesh.edges.length; i++) {
      const edge = mesh.edges[i];
      if (!edge.hide && edge.select) {
        keying_set.paths.add(mesh, "attributes[\"freestyle_edge\"].data[" + i + "].value", 0);
      }
    }
    __bl_bpy_().ops.object.mode_set({ mode: ob_mode, toggle: false });
    return ["FINISHED"];
  },
});

__bl_register("scene.freestyle_add_face_marks_to_keying_set", {
  poll: function (C) {
    const ob = C.active_object;
    return !!(ob && ob.type === "MESH");
  },
  exec: function (C) {
    const scene = C.scene;
    const keying_set = __bl5_freestyle_keying_set(
      scene,
      "FreestyleFaceMarkKeyingSet",
      "Freestyle Face Mark Keying Set"
    );
    const ob = C.active_object;
    const ob_mode = ob.mode;
    const mesh = ob.data;
    __bl_bpy_().ops.object.mode_set({ mode: "OBJECT", toggle: false });
    for (let i = 0; i < mesh.polygons.length; i++) {
      const polygon = mesh.polygons[i];
      if (!polygon.hide && polygon.select) {
        keying_set.paths.add(mesh, "attributes[\"freestyle_face\"].data[" + i + "].value", 0);
      }
    }
    __bl_bpy_().ops.object.mode_set({ mode: ob_mode, toggle: false });
    return ["FINISHED"];
  },
});

/* --- asset.tag_add / asset.tag_remove (assets.py: AssetBrowserMetadataOperator) ------ */

/* bpy_extras.asset_utils.SpaceAssetInfo.is_asset_browser_poll + the operator mixin's poll. */
function __bl5_asset_poll(C) {
  const space = C.space_data;
  if (!space || space.type !== "FILE_BROWSER" || space.browse_mode !== "ASSETS") {
    return false;
  }
  const asset = C.asset;
  if (!asset) {
    return false;
  }
  if (!asset.local_id) {
    return false;
  }
  return true;
}

__bl_register("asset.tag_add", {
  poll: function (C) {
    return __bl5_asset_poll(C);
  },
  exec: function (C) {
    const active_asset = C.asset;
    active_asset.metadata.tags.new("Tag");
    return ["FINISHED"];
  },
});

__bl_register("asset.tag_remove", {
  poll: function (C) {
    if (!__bl5_asset_poll(C)) {
      return false;
    }
    const metadata = C.asset.metadata;
    return metadata.active_tag >= 0 && metadata.active_tag < metadata.tags.length;
  },
  exec: function (C) {
    const active_asset = C.asset;
    const metadata = active_asset.metadata;
    const tag = metadata.tags[metadata.active_tag];
    metadata.tags.remove(tag);
    metadata.active_tag = metadata.active_tag - 1;
    return ["FINISHED"];
  },
});

/* --- clip.constraint_to_fcurve (clip.py: CLIP_OT_constraint_to_fcurve) ---------------- */

function __bl5_bake_constraint(scene, ob) {
  const fail = (message) => ({ status: "CANCELLED", error: message });
  let con = null;
  let clip = null;
  let sfra = null;
  let efra = null;
  const frame_current = scene.frame_current;
  const matrices = [];

  for (const constraint of ob.constraints) {
    if (
      constraint.type === "CAMERA_SOLVER" ||
      constraint.type === "FOLLOW_TRACK" ||
      constraint.type === "OBJECT_SOLVER"
    ) {
      con = constraint;
    }
  }
  if (!con) {
    return fail("Motion Tracking constraint to be converted not found");
  }

  if (con.use_active_clip) {
    clip = scene.active_clip;
  } else {
    clip = con.clip;
  }
  if (!clip) {
    return fail("Movie clip to use tracking data from isn't set");
  }

  if (con.type === "FOLLOW_TRACK" && con.use_3d_position) {
    const matrix = ob.matrix_world.copy();
    ob.constraints.remove(con);
    ob.matrix_world = matrix;
    return { status: "FINISHED", error: null };
  }

  let tracks;
  if (con.type === "CAMERA_SOLVER") {
    tracks = clip.tracking.tracks;
  } else if (con.object) {
    const name = con.object.name !== undefined && con.object.name !== null
      ? con.object.name
      : con.object;
    const tracking_object = clip.tracking.objects.get(name);
    if (!tracking_object) {
      return fail("Motion Tracking object not found");
    }
    tracks = tracking_object.tracks;
  } else {
    tracks = clip.tracking.tracks;
  }

  for (const track of tracks) {
    if (track.markers.length === 0) {
      return { status: "CANCELLED", error: null };
    }
    const first = track.markers[0].frame;
    const last = track.markers[track.markers.length - 1].frame;
    sfra = sfra === null ? first : Math.min(sfra, first);
    efra = efra === null ? last : Math.max(efra, last);
  }
  if (sfra === null || efra === null) {
    return { status: "CANCELLED", error: null };
  }

  for (let frame = sfra; frame <= efra; frame++) {
    scene.frame_set(frame);
    matrices.push(ob.matrix_world.copy());
  }

  ob.animation_data_create();
  let index = 0;
  for (let frame = sfra; frame <= efra; frame++) {
    scene.frame_set(frame);
    ob.matrix_world = matrices[index];
    ob.keyframe_insert("location");
    if (ob.rotation_mode === "QUATERNION") {
      ob.keyframe_insert("rotation_quaternion");
    } else {
      ob.keyframe_insert("rotation_euler");
    }
    index++;
  }

  ob.constraints.remove(con);
  scene.frame_set(frame_current);
  return { status: "FINISHED", error: null };
};

__bl_register("clip.constraint_to_fcurve", {
  poll: function () {
    return true;
  },
  exec: function (C) {
    const scene = C.scene;
    let error = null;
    for (const ob of scene.objects) {
      if (ob.select_get()) {
        const result = __bl5_bake_constraint(scene, ob);
        if (result.error !== null && error === null) {
          error = result.error;
        }
      }
    }
    /* bpy.ops raises after execute when an object reported an error, having baked the rest. */
    if (error !== null) {
      __bl5_report_error(error);
    }
    return ["FINISHED"];
  },
});

/* --- wm.properties_add (wm.py: WM_OT_properties_add and rna_idprop_ui_create) -------- */

/* rna_prop_ui.rna_idprop_ui_create(item, prop, default=1.0): the float custom property the
   Add Property operator creates, with the range 0..1 UI it starts with. */
function __bl5_idprop_ui_create_float(item, name, value) {
  __bl5_set_float(item, name, value);
  item.id_properties_ui(name).update({
    min: 0.0,
    max: 1.0,
    soft_min: 0.0,
    soft_max: 1.0,
    step: 0.1,
    precision: 3,
    default: value,
  });
}

__bl_register("wm.properties_add", {
  poll: function () {
    return true;
  },
  exec: function (C, D, p) {
    const item = __bl5_path_item(C, p.data_path);
    if (__bl5_override_check(item)) {
      __bl5_report_error("Cannot add properties to override data");
    }
    const names = new Set();
    for (const entry of item.items()) {
      names.add(entry[0]);
    }
    if (item.__names !== undefined) {
      for (const name of item.__names) {
        names.add(name);
      }
    }
    let prop = "prop";
    let prop_new = prop;
    let i = 1;
    while (names.has(prop_new)) {
      prop_new = prop + String(i);
      i++;
    }
    __bl5_idprop_ui_create_float(item, prop_new, 1.0);
    return ["FINISHED"];
  },
});

/* --- wm.properties_remove (wm.py: WM_OT_properties_remove) --------------------------- */

__bl_register("wm.properties_remove", {
  poll: function () {
    return true;
  },
  exec: function (C, D, p) {
    const item = __bl5_path_item(C, p.data_path);
    if (__bl5_override_check(item)) {
      __bl5_report_error("Cannot remove properties from override data");
    }
    delete item[p.property_name];
    return ["FINISHED"];
  },
});

/* --- wm.properties_edit / wm.properties_edit_value (wm.py) --------------------------- */

/* get_property_type: the type an existing custom property holds, over IDProperty's runtime
   type (the UI data tells int from float, which a JS number cannot). */
function __bl5_prop_type(item, name) {
  const value = item[name];
  const ui = item.id_properties_ui(name).as_dict();
  const is_array = Array.isArray(value) && value.length > 0;
  if (ui.id_type !== undefined) {
    return is_array ? "PYTHON" : "DATA_BLOCK";
  }
  if (ui.precision !== undefined) {
    return is_array ? "FLOAT_ARRAY" : "FLOAT";
  }
  if (ui.max !== undefined) {
    if (is_array && typeof value[0] === "boolean") {
      return "BOOL_ARRAY";
    }
    return is_array ? "INT_ARRAY" : "INT";
  }
  if (typeof value === "boolean") {
    return is_array ? "BOOL_ARRAY" : "BOOL";
  }
  if (typeof value === "string") {
    return "STRING";
  }
  if (is_array) {
    return "PYTHON";
  }
  if (value === null || value === undefined) {
    return "DATA_BLOCK";
  }
  return "PYTHON";
}

/* get_property_id_type: the id_type a DATA_BLOCK property names, "" for the others. */
function __bl5_prop_id_type(item, name) {
  const ui = item.id_properties_ui(name).as_dict();
  return ui.id_type === undefined ? "" : ui.id_type;
}

function __bl5_zero(kind) {
  if (kind === "INT") {
    return 0;
  }
  if (kind === "FLOAT") {
    return 0.0;
  }
  return false;
}

function __bl5_is_struct(value) {
  return value !== null && typeof value === "object" && !Array.isArray(value) && value.__h !== undefined;
}

/* _convert_new_value_single. */
function __bl5_convert_single(old_value, kind) {
  if (
    old_value === null ||
    old_value === undefined ||
    typeof old_value === "string" ||
    __bl5_is_struct(old_value)
  ) {
    return __bl5_zero(kind);
  }
  let value = old_value;
  if (Array.isArray(old_value)) {
    value = old_value.length > 0 ? old_value[0] : __bl5_zero(kind);
  }
  if (kind === "INT") {
    return typeof value === "boolean" ? (value ? 1 : 0) : Math.trunc(Number(value));
  }
  if (kind === "FLOAT") {
    return typeof value === "boolean" ? (value ? 1.0 : 0.0) : Number(value);
  }
  return !!value;
}

/* _convert_new_value_array. */
function __bl5_convert_array(old_value, kind, length) {
  const out = [];
  const zero = __bl5_zero(kind);
  const convertible = !(
    old_value === null ||
    old_value === undefined ||
    typeof old_value === "string" ||
    __bl5_is_struct(old_value)
  );
  if (convertible && Array.isArray(old_value)) {
    for (let i = 0; i < length; i++) {
      out.push(i < old_value.length ? __bl5_convert_single(old_value[i], kind) : zero);
    }
    return out;
  }
  if (convertible) {
    const value = __bl5_convert_single(old_value, kind);
    for (let i = 0; i < length; i++) {
      out.push(value);
    }
    return out;
  }
  for (let i = 0; i < length; i++) {
    out.push(zero);
  }
  return out;
}

/* convert_custom_property_to_string. */
function __bl5_property_to_string(item, name, prop_type) {
  const value = item[name];
  if (Array.isArray(value)) {
    return __bl5_py_repr_list(value, prop_type);
  }
  if (value === null || value === undefined) {
    return "None";
  }
  if (typeof value === "boolean") {
    return value ? "True" : "False";
  }
  if (typeof value === "string") {
    return value;
  }
  if (prop_type === "FLOAT") {
    return __bl5_py_float(Number(value));
  }
  return __bl5_py_number(Number(value));
}

/* _get_converted_value. */
function __bl5_converted_value(item, name_old, prop_type_new, id_type_old, id_type_new, array_length) {
  const old_value = item[name_old];
  if (prop_type_new === "INT") {
    return __bl5_convert_single(old_value, "INT");
  }
  if (prop_type_new === "FLOAT") {
    return __bl5_convert_single(old_value, "FLOAT");
  }
  if (prop_type_new === "BOOL") {
    return __bl5_convert_single(old_value, "BOOL");
  }
  if (prop_type_new === "INT_ARRAY") {
    return __bl5_convert_array(old_value, "INT", array_length);
  }
  if (prop_type_new === "FLOAT_ARRAY") {
    return __bl5_convert_array(old_value, "FLOAT", array_length);
  }
  if (prop_type_new === "BOOL_ARRAY") {
    return __bl5_convert_array(old_value, "BOOL", array_length);
  }
  if (prop_type_new === "STRING") {
    return __bl5_property_to_string(item, name_old, __bl5_prop_type(item, name_old));
  }
  if (prop_type_new === "DATA_BLOCK") {
    if (id_type_old !== id_type_new) {
      return null;
    }
    return __bl5_is_struct(old_value) ? old_value : null;
  }
  return "";
}

/* _create_ui_data_for_new_prop. */
function __bl5_create_ui_data(item, name, prop_type_new, p) {
  const length = p.array_length;
  if (prop_type_new === "INT" || prop_type_new === "INT_ARRAY") {
    item.id_properties_ui(name).update({
      min: p.min_int,
      max: p.max_int,
      soft_min: p.use_soft_limits ? p.soft_min_int : p.min_int,
      soft_max: p.use_soft_limits ? p.soft_max_int : p.max_int,
      step: p.step_int,
      default: prop_type_new === "INT" ? p.default_int[0] : p.default_int.slice(0, length),
      description: p.description,
    });
  } else if (prop_type_new === "BOOL" || prop_type_new === "BOOL_ARRAY") {
    item.id_properties_ui(name).update({
      default: prop_type_new === "BOOL" ? p.default_bool[0] : p.default_bool.slice(0, length),
      description: p.description,
    });
  } else if (prop_type_new === "FLOAT" || prop_type_new === "FLOAT_ARRAY") {
    item.id_properties_ui(name).update({
      min: p.min_float,
      max: p.max_float,
      soft_min: p.use_soft_limits ? p.soft_min_float : p.min_float,
      soft_max: p.use_soft_limits ? p.soft_max_float : p.max_float,
      step: p.step_float,
      precision: p.precision,
      default: prop_type_new === "FLOAT" ? p.default_float[0] : p.default_float.slice(0, length),
      description: p.description,
      subtype: p.subtype,
    });
  } else if (prop_type_new === "STRING") {
    item.id_properties_ui(name).update({
      default: p.default_string,
      description: p.description,
    });
  } else if (prop_type_new === "DATA_BLOCK") {
    item.id_properties_ui(name).update({
      description: p.description,
      id_type: p.id_type,
    });
  }
  const escaped_name = __bl5_escape_identifier(name);
  item.property_overridable_library_set("[\"" + escaped_name + "\"]", p.is_overridable_library);
}

/* The subtype enums stock's RNA items callback returns per property_type. */
const __BL5_SUBTYPES_FLOAT = ["NONE", "PIXEL", "PERCENTAGE", "FACTOR", "ANGLE", "TIME_ABSOLUTE", "DISTANCE", "POWER", "TEMPERATURE"];
const __BL5_SUBTYPES_VECTOR = ["NONE", "COLOR", "COLOR_GAMMA", "TRANSLATION", "DIRECTION", "VELOCITY", "ACCELERATION", "EULER", "QUATERNION", "AXISANGLE", "XYZ"];

__bl_register("wm.properties_edit", {
  poll: function () {
    return true;
  },
  exec: function (C, D, p) {
    /* invoke() sets the old name from the clicked property; a headless call edits the named
       property in place, so property_name is both the old and the new name. */
    const name_old = p.property_name;
    const name = p.property_name;
    const item = __bl5_path_item(C, p.data_path);
    if (__bl5_override_check(item)) {
      __bl5_report_error("Cannot edit properties from override data");
    }

    const prop_type_old = __bl5_prop_type(item, name_old);
    const prop_type_new = p.property_type;
    const id_type_old = __bl5_prop_id_type(item, name_old);
    const id_type_new = p.id_type;

    if (prop_type_new === "FLOAT" || prop_type_new === "FLOAT_ARRAY") {
      const allowed = __BL5_SUBTYPES_FLOAT.concat(__BL5_SUBTYPES_VECTOR);
      if (allowed.indexOf(p.subtype) < 0) {
        throw new TypeError("bpy.ops.wm.properties_edit(): '" + p.subtype + "' is not an enum item of 'subtype'");
      }
    } else if (p.subtype !== "NONE") {
      throw new TypeError("bpy.ops.wm.properties_edit(): '" + p.subtype + "' is not an enum item of 'subtype'");
    }

    if (prop_type_new === "PYTHON") {
      let parsed;
      try {
        parsed = __bl5_parse_literal(p.eval_string);
      } catch (error) {
        return ["CANCELLED"];
      }
      try {
        __bl5_assign_literal(item, name, parsed);
      } catch (error) {
        return ["CANCELLED"];
      }
      if (name_old !== name) {
        delete item[name_old];
      }
    } else {
      const new_value = __bl5_converted_value(
        item,
        name_old,
        prop_type_new,
        id_type_old,
        id_type_new,
        p.array_length
      );
      delete item[name_old];
      if (prop_type_new === "FLOAT") {
        __bl5_set_float(item, name, new_value);
      } else if (prop_type_new === "FLOAT_ARRAY") {
        __bl5_set_float_array(item, name, new_value);
      } else {
        item[name] = new_value;
      }
      __bl5_create_ui_data(item, name, prop_type_new, p);
    }

    if (name_old !== name) {
      const animation_data = item.animation_data;
      if (animation_data) {
        animation_data.fix_paths_rename_all("", name_old, name);
      }
    }
    return ["FINISHED"];
  },
});

__bl_register("wm.properties_edit_value", {
  poll: function () {
    return true;
  },
  exec: function (C, D, p) {
    if (!p.eval_string) {
      return ["FINISHED"];
    }
    const item = __bl5_path_item(C, p.data_path);
    let parsed;
    try {
      parsed = __bl5_parse_literal(p.eval_string);
    } catch (error) {
      return ["CANCELLED"];
    }
    __bl5_assign_literal(item, p.property_name, parsed);
    return ["FINISHED"];
  },
});

/* --- wm.batch_rename (wm.py: WM_OT_batch_rename and BatchRenameAction) --------------- */

const __BL5_PUNCTUATION = "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~";

function __bl5_rename_editable(item) {
  const id = item.id_data;
  if (!id) {
    return false;
  }
  return !!(id.is_editable && !id.override_library);
}

function __bl5_unique(list) {
  const seen = new Set();
  const out = [];
  for (const item of list) {
    const key = item !== null && typeof item === "object" && item.__h !== undefined ? item.__h : item;
    if (seen.has(key)) {
      continue;
    }
    seen.add(key);
    out.push(item);
  }
  return out;
}

function __bl5_selected_editable_objects(C) {
  let declared;
  try {
    declared = C.selected_editable_objects;
  } catch (error) {
    declared = undefined;
  }
  if (declared) {
    return Array.from(declared);
  }
  const out = [];
  const view_layer = C.view_layer;
  if (view_layer) {
    for (const ob of view_layer.objects) {
      if (ob.select_get() && ob.is_editable) {
        out.push(ob);
      }
    }
  }
  return out;
}

function __bl5_selected_objects(C) {
  let declared;
  try {
    declared = C.selected_objects;
  } catch (error) {
    declared = undefined;
  }
  if (declared) {
    return Array.from(declared);
  }
  const out = [];
  const view_layer = C.view_layer;
  if (view_layer) {
    for (const ob of view_layer.objects) {
      if (ob.select_get()) {
        out.push(ob);
      }
    }
  }
  return out;
}

/* context.objects_in_mode_unique_data: the objects whose data is being edited in the current
   mode, each data-block once (the active object plus the selected ones in that mode). */
function __bl5_objects_in_mode(C) {
  const mode = C.mode;
  /* Object.mode reports EDIT for EDIT_ARMATURE / EDIT_MESH; C.mode distinguishes them. */
  const object_mode = mode === "EDIT_ARMATURE" || mode === "EDIT_MESH" ? "EDIT" : mode;
  const out = [];
  const seen = new Set();
  const consider = function (ob) {
    if (!ob || ob.type !== "ARMATURE" || ob.mode !== object_mode) {
      return;
    }
    const key = ob.data && ob.data.__h !== undefined ? ob.data.__h : ob.name;
    if (seen.has(key)) {
      return;
    }
    seen.add(key);
    out.push(ob);
  };
  consider(C.object);
  for (const ob of __bl5_selected_objects(C)) {
    consider(ob);
  }
  return out;
}

/* context.selected_pose_bones (screen_context.cc, BKE_pose_bones_from_selected_objects): the
   selected pose bone of every armature in pose mode, the active one and the selected ones alike,
   not only the active object's. */
function __bl5_selected_pose_bones(C) {
  const out = [];
  for (const ob of __bl5_objects_in_mode(C)) {
    if (!ob.pose) {
      continue;
    }
    for (const bone of ob.pose.bones) {
      if (bone.select) {
        out.push(bone);
      }
    }
  }
  return out;
}

/* context.selected_editable_bones: the selected edit bone of every armature in edit mode, so a
   multi-armature edit renames the same bones stock does. */
function __bl5_selected_edit_bones(C) {
  const out = [];
  for (const ob of __bl5_objects_in_mode(C)) {
    if (!ob.data) {
      continue;
    }
    for (const bone of ob.data.edit_bones) {
      if (bone.select) {
        out.push(bone);
      }
    }
  }
  return out;
}

/* _data_from_context: the items a data_type renames and the attribute they all share. */
function __bl5_rename_data(C, data_type, only_selected) {
  const mode = C.mode;
  const scene = C.scene;
  const space = C.space_data;
  const space_type = space === null || space === undefined ? null : space.type;
  let data = null;

  /* A headless session has no space to ask; an explicit SEQUENCE_STRIP names the scene's
     strips, which is the list a sequencer space would give. */
  if (data_type === "SEQUENCE_STRIP") {
    const editor = __bl5_sequencer(C);
    if (editor) {
      data = only_selected ? __bl5_selected_strips(C) : Array.from(editor.strips_all);
    }
  } else if (space_type === "NODE_EDITOR") {
    /* No node editor exists in a headless session. */
  } else if (space_type === "OUTLINER") {
    /* No outliner exists in a headless session. */
  } else if (mode === "POSE" || (mode === "WEIGHT_PAINT" && C.pose_object)) {
    if (data_type === "BONE") {
      /* wm.py:3015-3021: the Bone of each selected pose bone, or every pose bone of every
         object being edited. Renaming a Bone renames its pose bone with it. */
      const bones = [];
      if (only_selected) {
        for (const pose_bone of __bl5_selected_pose_bones(C)) {
          bones.push(pose_bone.bone);
        }
      } else {
        for (const ob of __bl5_objects_in_mode(C)) {
          for (const pose_bone of ob.pose.bones) {
            bones.push(pose_bone.bone);
          }
        }
      }
      data = __bl5_unique(bones);
    }
  } else if (mode === "EDIT_ARMATURE") {
    if (data_type === "BONE") {
      /* wm.py:3029-3038: the selected edit bones, or every edit bone of every armature being
         edited. */
      const bones = [];
      if (only_selected) {
        for (const bone of __bl5_selected_edit_bones(C)) {
          bones.push(bone);
        }
      } else {
        for (const ob of __bl5_objects_in_mode(C)) {
          if (!ob.data) {
            continue;
          }
          for (const bone of ob.data.edit_bones) {
            bones.push(bone);
          }
        }
      }
      data = __bl5_unique(bones);
    }
  }

  const object_data = {
    MESH: "meshes",
    CURVE: "curves",
    META: "metaballs",
    VOLUME: "volumes",
    GREASEPENCIL: "grease_pencils",
    ARMATURE: "armatures",
    LATTICE: "lattices",
    LIGHT: "lights",
    LIGHT_PROBE: "lightprobes",
    CAMERA: "cameras",
    SPEAKER: "speakers",
  };

  if (data === null) {
    if (data_type === "OBJECT") {
      data = only_selected
        ? __bl5_selected_editable_objects(C)
        : Array.from(D.objects).filter(__bl5_rename_editable);
    } else if (data_type === "COLLECTION") {
      data = only_selected
        ? __bl5_unique(
            __bl5_selected_objects(C)
              .filter(function (ob) {
                return ob.instance_type === "COLLECTION" && ob.instance_collection !== null && ob.instance_collection !== undefined;
              })
              .map(function (ob) { return ob.instance_collection; })
              .filter(__bl5_rename_editable)
          )
        : Array.from(D.collections).filter(__bl5_rename_editable);
    } else if (data_type === "MATERIAL") {
      data = only_selected
        ? __bl5_unique(
            __bl5_selected_objects(C).reduce(function (out, ob) {
              for (const slot of ob.material_slots) {
                if (slot.material) {
                  out.push(slot.material);
                }
              }
              return out;
            }, []).filter(__bl5_rename_editable)
          )
        : Array.from(D.materials).filter(__bl5_rename_editable);
    } else if (data_type === "ACTION_CLIP") {
      data = only_selected
        ? __bl5_unique(
            __bl5_selected_objects(C)
              .filter(function (ob) {
                return ob.animation_data !== null && ob.animation_data !== undefined && ob.animation_data.action !== null && ob.animation_data.action !== undefined;
              })
              .map(function (ob) { return ob.animation_data.action; })
              .filter(__bl5_rename_editable)
          )
        : Array.from(D.actions).filter(__bl5_rename_editable);
    } else if (data_type === "SCENE") {
      data = Array.from(D.scenes).filter(__bl5_rename_editable);
    } else if (data_type === "MARKER") {
      data = [];
      for (const marker of scene.timeline_markers) {
        if (!only_selected || marker.select) {
          data.push(marker);
        }
      }
    } else if (data_type === "BRUSH") {
      data = Array.from(D.brushes).filter(__bl5_rename_editable);
    } else if (object_data[data_type] !== undefined) {
      const collection = D[object_data[data_type]];
      data = only_selected
        ? __bl5_unique(
            __bl5_selected_objects(C)
              .filter(function (ob) { return ob.type === data_type && ob.data !== null && ob.data !== undefined; })
              .map(function (ob) { return ob.data; })
              .filter(__bl5_rename_editable)
          )
        : Array.from(collection).filter(__bl5_rename_editable);
    }
  }

  if (data === null) {
    return null;
  }
  return [data.filter(__bl5_rename_editable), "name"];
}

/* Python's title(): a cased letter after a non-cased character is upper-case, after a cased
   one lower-case. */
function __bl5_title(text) {
  let out = "";
  let previous_cased = false;
  for (const ch of String(text)) {
    const lower = ch.toLowerCase();
    const upper = ch.toUpperCase();
    if (lower === upper) {
      out += ch;
      previous_cased = false;
    } else {
      out += previous_cased ? lower : upper;
      previous_cased = true;
    }
  }
  return out;
}

/* re.escape, enough to make a literal find string a pattern. */
function __bl5_regex_escape(text) {
  let out = "";
  for (const ch of String(text)) {
    out += ch.replace(/[.*+?^$(){}|\[\]\\]/g, "\\$&");
  }
  return out;
}

/* A Python replacement string as a JS one: \1 to $1, \g<name> to $<name>, a literal $ to $$. */
function __bl5_replacement_to_js(text) {
  const source = String(text);
  let out = "";
  for (let i = 0; i < source.length; i++) {
    const ch = source[i];
    if (ch === "\\" && i + 1 < source.length) {
      const next = source[i + 1];
      if (/[0-9]/.test(next)) {
        let digits = "";
        while (i + 1 < source.length && /[0-9]/.test(source[i + 1])) {
          digits += source[i + 1];
          i++;
        }
        out += "$" + digits;
      } else if (next === "g" && source[i + 2] === "<") {
        let end = i + 3;
        let name = "";
        while (end < source.length && source[end] !== ">") {
          name += source[end];
          end++;
        }
        out += /^[0-9]+$/.test(name) ? "$" + name : "$<" + name + ">";
        i = end;
      } else if (next === "\\") {
        out += "\\";
        i++;
      } else {
        out += next;
        i++;
      }
    } else if (ch === "$") {
      out += "$$";
    } else {
      out += ch;
    }
  }
  return out;
}

/* BatchRenameAction's fields, with the defaults its enum properties declare. */
function __bl5_rename_action(action) {
  const strip_chars = action.strip_chars === undefined ? [] : action.strip_chars;
  const strip_part = action.strip_part === undefined ? [] : action.strip_part;
  return {
    type: action.type === undefined ? "REPLACE" : action.type,
    set_name: action.set_name === undefined ? "" : action.set_name,
    set_method: action.set_method === undefined ? "SUFFIX" : action.set_method,
    strip_chars: typeof strip_chars === "string" ? [strip_chars] : strip_chars,
    strip_part: typeof strip_part === "string" ? [strip_part] : strip_part,
    replace_src: action.replace_src === undefined ? "" : action.replace_src,
    replace_dst: action.replace_dst === undefined ? "" : action.replace_dst,
    replace_match_case: !!action.replace_match_case,
    use_replace_regex_src: !!action.use_replace_regex_src,
    use_replace_regex_dst: !!action.use_replace_regex_dst,
    case_method: action.case_method === undefined ? "UPPER" : action.case_method,
  };
}

function __bl5_strip(text, chars, start) {
  const set = new Set(String(chars).split(""));
  let from = 0;
  let to = text.length;
  if (start) {
    while (from < to && set.has(text[from])) {
      from++;
    }
  } else {
    while (to > from && set.has(text[to - 1])) {
      to--;
    }
  }
  return text.slice(from, to);
}

/* _apply_actions. */
function __bl5_apply_actions(actions, name) {
  for (const raw of actions) {
    const action = __bl5_rename_action(raw);
    const ty = action.type;
    if (ty === "SET") {
      const text = action.set_name;
      if (action.set_method === "NEW") {
        name = text;
      } else if (action.set_method === "PREFIX") {
        name = text + name;
      } else {
        name = name + text;
      }
    } else if (ty === "STRIP") {
      let chars = "";
      if (action.strip_chars.indexOf("SPACE") >= 0) {
        chars += " ";
      }
      if (action.strip_chars.indexOf("DIGIT") >= 0) {
        chars += "0123456789";
      }
      if (action.strip_chars.indexOf("PUNCT") >= 0) {
        chars += __BL5_PUNCTUATION;
      }
      const part = action.strip_part;
      if (part.indexOf("START") >= 0) {
        name = __bl5_strip(name, chars, true);
      }
      if (part.indexOf("END") >= 0) {
        name = __bl5_strip(name, chars, false);
      }
    } else if (ty === "REPLACE") {
      let pattern;
      let replacement;
      if (action.use_replace_regex_src) {
        pattern = action.replace_src;
        replacement = action.use_replace_regex_dst
          ? __bl5_replacement_to_js(action.replace_dst)
          : action.replace_dst;
      } else {
        pattern = __bl5_regex_escape(action.replace_src);
        replacement = action.replace_dst;
      }
      const flags = action.replace_match_case ? "g" : "gi";
      const regex = new RegExp(pattern, flags);
      name = action.use_replace_regex_dst
        ? name.replace(regex, replacement)
        : name.replace(regex, function () { return replacement; });
    } else if (ty === "CASE") {
      if (action.case_method === "UPPER") {
        name = name.toUpperCase();
      } else if (action.case_method === "LOWER") {
        name = name.toLowerCase();
      } else {
        name = __bl5_title(name);
      }
    }
  }
  return name;
}

__bl_register("wm.batch_rename", {
  poll: function () {
    return true;
  },
  exec: function (C, D, p) {
    const only_selected = p.data_source === "SELECT";
    const data = __bl5_rename_data(C, p.data_type, only_selected);
    if (data === null) {
      return ["CANCELLED"];
    }
    const items = data[0];
    const attr = data[1];
    const actions = Array.isArray(p.actions) ? p.actions : [];
    for (const action of actions) {
      if (action.use_replace_regex_src) {
        try {
          new RegExp(action.replace_src === undefined ? "" : action.replace_src);
        } catch (error) {
          __bl5_report_error("Invalid regular expression (find): " + String(error && error.message || error));
        }
      }
    }
    for (const item of items) {
      const name_src = item[attr];
      const name_dst = __bl5_apply_actions(actions, name_src);
      if (name_src !== name_dst) {
        item[attr] = name_dst;
      }
    }
    return ["FINISHED"];
  },
});
