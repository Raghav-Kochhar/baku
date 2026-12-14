Baku (ba): reference

Model
  One warm Blender 5.4 per session. Every command has the
  same params, results and errors as CLI `ba render.frame --frame 12`, MCP tool render_frame
  (dots become _) and, inside script.run, `await ba.render.frame({frame: 12})`.
  Open a .blend once. Edit the live scene with
  bpy-identical JavaScript in script.run (D = bpy.data, C = bpy.context; no Python), save,
  render, look at the images. Never reopen a source .blend twice.
  A round is one script.run. For a milestone copy and preview, use post:
  {root:"//",code:"D.objects.get('Hero').location=[1,0,0]",
   post:{save:"//take01.blend",preview:{reference:"//target.png"},
         log:{path:"takes.jsonl",entry:{round:1,rationale:"shift right"}}}}
  // is the open .blend's directory. save writes a fresh copy without switching files.
  Choose a fresh path; existing outputs are refused. Use snapshots for routine rollback.
  preview uses render.frame; with save, it defaults to a sibling PNG at scene settings and
  attaches the current view up to 512 px. Use attach:"full" for render | reference | difference.
  Optional log appends a JSON object with the output paths under root after all steps succeed.
  New files need a filesystem with hard links. By default a throw undoes scene edits,
  fs.write and image.save. Posted copies, renders and log entries persist across restores.
  Check post.error: the edit and completed files stand; retry only missing work.
  Inspect post.preview.reference.guide. Offsets move the render toward the reference; match
  pose first. ev_approx is display-based, positive to brighten. A large detail8 on the render
  (first of two numbers) can mean noise or texture. Inspect samples before retuning lights.
  If a round helper needs a measurement before commit, use `await ba.render.frame` inline
  with attach:"none" for numeric trials. Look at the selected view, not every trial.
  Reusable helpers live in ESM .js modules under module_paths, applied to the open scene; no
  builder scripts that rebuild a scene. A helper the next programs need again (a projection, image
  loading): pass root and module_paths both as the work directory (fs writes only under
  root), fs.write('h.js', src) once, then import { f } from './h.js' instead of re-sending it; a
  rewritten file is read anew. A module imports what it uses (import bpy from 'bpy';
  import { Vector } from 'mathutils'; import data from './look.json' with { type: 'json' });
  programs also have D, C, bpy and the mathutils names as globals.
  An absolute script path may be outside root. Sibling imports do not grant fs access.
  script.run takes the program inline as code, path for an existing file, or text, the name of
  a Text datablock; session.open {run_scripts: true} runs a .blend's registered (use_module) ones.
  A program a file carries (text, or a run_scripts block) runs in a closed in-memory
  scene-editing profile: D and C on the open scene, bpy.ops on scene data, and exactly the
  animation, bulk, camera, collection, inspect, light, material, mesh, modifier, node, object,
  rig, scene and schema commands. Anything else is refused by name (PERMISSION_DENIED), and
  session.open {run_scripts: true} is also the opt-in that lets a file's Freestyle style modules
  run. Its body is Psychoscript JavaScript, so Python syntax in a text block fails to compile
  (no CPython).
  post.inspect reads the committed scene before save; post.checkpoint names a snapshot after preview.
  After an update: save, shut down, then open the saved file with the new build.

Sessions
  Names are shared within a runtime root. Use a unique name like film7-shot04.
  Editing needs no GPU slot. Idle scenes park or exit (default 10 minutes).
  Save first: temporary checkpoints expire. Close only your own sessions.

The loop
  1. Reuse first: ba extension list --query "<task>", asset libraries, Blender Cloth
     (bake.physics {kind:"CLOTH"}) and ba fluid presets. Never hand-build complex anatomy,
     footwear, tailored garments or fluids with JS vertex math.
  2. Open once: session.open {path} or session.reset {width,height,fps}. Old references go stale.
     Read once: scene.inspect (type_filter, name_prefix, limit, include_bounds) or
     scene.object_inspect {name}. Before Cycles, aim for a <1 s check on key objects:
     camera.project {objects,exact:true,occlusion:true} for coverage, cropping and occluders;
     scene.overlaps {objects,exact:true} for intersections; render.frame with preset:"wireframe"
     or "workbench". Fix defects first. camera.fit computes framing. For a reference, use
     camera.fit {points} then camera.fit {reference:target,render}; check the image, not just rms_px.
     Aim: cam.rotation_euler = Vector(point).sub(cam.location).to_track_quat('-Z', 'Y').to_euler()
  3. Keep Psychoscript ES modules as source. Use snapshot.save before risky edits, snapshot.diff
     and snapshot.restore {name} or {steps:-1}. Keep hero assets separate from per-shot .blends
     (session.save {path}) so retakes only need changed shots or frame ranges.
  4. Review Hero, Macro Close-Up, Side Silhouette and Ground Contact in one render.contact_sheet
     {path,cols:2,preset:"workbench"}. With four cameras and no camera-bound markers, it tiles
     all four at the current frame (label_position:"above" by default). Fix defects before rendering.
     For disk grids use {path,images:["target.png","round3.png"]} instead of PIL; inspect cells.json.
  5. Submit render.sequence {out_dir,frame_start,frame_end,background:true}, then job.wait {job_id}.
     After success use ba edit conform for PNG shots, holds and WAV trim/fade/pad. Save changes,
     then session.shutdown to free GPU memory.

Trusting edits
  A silent no-op fails at write time: RNA_LINKED (linked socket or data), RNA_DRIVEN, RNA_RANGE
  (clamped), RNA_VALUE (NaN, ±Inf), RNA_READ_ONLY, VALIDATION_ERROR (unknown param or override
  key). An unkeyed write to an animated property holds until the next frame change, as in bpy;
  the result's warnings name each one (keyframe_insert() keeps the value).
  Read on open, or when session.info's file {size, mtime} changed; after a successful edit look
  at images, don't re-read. A read-only run leaves the scene and the .blend untouched: return
  the data, never throw to probe.

Actions, slots, keys
  ob.animation_data_create(); ob.animation_data.action = D.actions.new('a');
  const fc = ob.animation_data.action.fcurve_ensure_for_datablock(ob, 'location', {index: 2});
  fc.keyframe_points.add(n); fc.keyframe_points.foreach_set('co', co); fc.update();
  (co: frame, value per key; update recalculates handles once, at the end)
  fcurve_ensure_for_datablock makes the action's slot and binds it. An action that already has
  slots binds none: set animation_data.action_slot = act.slots[0] (action_suitable_slots lists
  candidates); a slot's name is history, not a binding. 5.x actions have no act.fcurves:
  act.layers.get(0).strips.get(0).channelbag(act.slots.get(0)).fcurves.
  New keys are BEZIER (CONSTANT on booleans); written handles survive update only as FREE.
  Hide over time with hide_render or hide_viewport keys, not scale.
  Keys on C.scene.render.* reach a render only after C.scene.frame_set(N), as in stock:
  render.frame({frame}) alone and render.sequence use the value of the last evaluation.

Append from a library .blend
  D.libraries.load(LIB, {assets_only: true}) lists assets and .catalogs; with no 2nd arg it dumps
  every data-block; empty or flag-only selectors throw. Not bpy.ops.wm.append.
  const got = D.libraries.load(LIB, {collections: ['Hero']});
  C.scene.collection.children.link(got.collections[0]);   // nothing is instantiated for you
  {link: true, override: true} links and returns an editable override already in the scene;
  not_in_scene names what stayed in the file only.
  D.libraries.catalog(asset, 'cast/ada') sets a catalog; D.libraries.catalog(asset) reads it
  (null when unmarked).

Blender 5.4 itself
  prefer named sockets; 5.x names: Subsurface Weight, Specular IOR Level, Emission
  Color, Emission Strength (default 0). A polymorphic node repeats names: set
  mix.data_type = 'RGBA', then mix.inputs.get('A') / .get('B') / outputs.get('Result').
  ShaderNodeMix: use A/B/Result by name; ShaderNodeMath and ShaderNodeVectorMath repeat Value/Vector, so use inputs[0] / inputs[1].
  matrix_world is stale after location, rotation or scale writes until C.view_layer.update().
  EEVEE glass and water render black unless material.use_raytrace_refraction and
  C.scene.eevee.use_raytracing are both on.
  EEVEE bakes a keyed Value node or keyed unlinked input into the shader: a value that removes a
  node (Math Multiply/Divide by 0, Mix Shader factor 0 or 1, Switch) recompiles the shader.
  Drive per-frame values through an Attribute node (attribute_type 'VIEW_LAYER') reading a
  keyed FLOAT scene custom property (an INT one rounds the curve): create it non-integer, then
  key it: C.scene['pulse'] = 0.5; C.scene['pulse'] = 1; C.scene.keyframe_insert('["pulse"]').
  compositor Image Coordinates and Image Info give constant defaults unless their Image input
  is linked.
  drivers: expression ≤ 255 bytes, simple only; drivers.new is AVERAGE until
  driver.type = 'SCRIPTED'.
  ID props: JS 0.0 === 0 makes an IDP_INT; start a float control non-integer.
  Geometry Nodes inputs: mod.properties.inputs[sock.identifier].value; mod['Socket_2'] is gone.

bpy to JS (same spelling otherwise: coll['name'], coll[0], ob['prop'], bpy.ops.x.y(...))
  coll.get(name)    for keys that clash with collection methods (keys, get, find, new, length),
                    which win; a missing key is null. coll.items() gives [name, item]
  identity          same data, same JS object: ob === D.objects.get(ob.name); compare .name
                    across reloads
  temp_override     WM operator's 2nd arg: {active_object | object, selected_objects,
                    edit_object, particle_system}; for mode use bpy.ops.object.mode_set
  bl_ops override   a native bl_ops operator's 2nd arg is the same object and also takes the
                    screen pointers its poll reads: {id, asset, animated_id, nla_strip,
                    constraint, space_data, area}. A headless session has none of those itself,
                    so the operator that needs one (poselib.paste_asset needs an Asset Browser's
                    space_data and area) is given it here; schema.describe's poll_error names
                    the override it takes and marks it not headless_safe.
  no overloading    @ is matmul: m.matmul(n | v), q.matmul(r | v); * is mul, per component or
                    by a number: v.mul(u | s), q.mul(r | s); v.add(u), v.sub(u) take Vectors;
                    v.div(s), v.dot(u), v.cross(u); v * 2 throws, 'at ' + v is the repr
  len(v)            v.toArray().length (v.length is the magnitude, as bpy)
  mathutils         Vector([1,2,3]), Matrix(ob.matrix_world), Euler, Quaternion, Color, called
                    as functions. Vector also accepts new. matrix_world is a Matrix (m[r][c],
                    .translation, .decompose(), .inverted()); m[r][c] = x and .translation = v
                    write through to ob, as bpy;
                    assign a Matrix or 16 floats; rotation_euler.order = 'ZYX' sets rotation_mode
  f(k=v)            f({k: v})
  several outputs   a JS array: const [hit, loc, norm, idx, ob, mat] = C.scene.ray_cast(...)
  ob.typo = v       refused near a property name; ob['typo'] = v sets an ID property, as bpy
  ob.keys()         custom-property names (Object.keys(ob) is empty); delete ob['k'] or ob.pop('k')
  ob['k'] = 2.0     a new property is INT; an existing FLOAT stays FLOAT; null stores None
  ctrl['k'] = v     tags the owner for drivers
  foreach_get/_set  typed or plain arrays: vertices, UVs, shape keys, Image.pixels, keyframe_points
  bulk.mesh_read    {object:'Cube'} returns evaluated typed arrays; evaluated:false reads the base mesh
  bulk.*            typed arrays: mesh_upload, vertex_groups, vertex_group_weights;
                    mesh_upload takes Float32Array positions, Int32Array face_vertices and face_sizes.
                    Optional: Int32Array material_indices per face, Float32Array uvs per corner,
                    Float32Array linear RGBA colors (color_domain:"CORNER" or "POINT"). ba describe bulk.<name>
  bl_ops.warnings() the warnings a bl_ops JavaScript operator just reported (a mesh with no
                    UV map, a skipped file), read after the call, which bpy.ops has no report
                    list to reach. They also reach the run's result.warnings, as a
                    host-dispatched operator's (exporter, importer) do, so reading them is
                    optional: use it when the program must branch on one.

Errors, jobs, config
  An error is {code, message, fix_hint, retryable, params?, details?}; details.fix is the
  corrected call or the accepted values: apply it. Retry only if retryable. A script error is
  three lines: file:line:col, message, hint.
  background: true on any command but job.* returns a job_id (refused inside script.run);
  job.wait {job_id} blocks until done. Check success before assembly; never poll files/processes.
  A job holds its session: work in another named one.
  Without a GPU Cycles runs on the CPU and EEVEE/Workbench are refused (session.info says why);
  renders queue for a GPU slot, first come first served, with no deadline (session.ping and
  job.status show gpu_queue). Only cancelling ends a wait or a command: job.cancel, the client
  disconnecting, or session.shutdown; a script.run cancelled that way is rolled back, and
  details.saved lists the files it saved, which keep its edits. ba and MCP wait as long as
  the daemon works on a command; a script's one limit is timeout_ms (ba script --timeout_ms N,
  after the command), default config default_timeout_ms (config.set it for the session); time
  rendering frames, sheets and sequences or waiting for a GPU is not counted.
  config.set takes each key as a param ({log_level: 'debug'}): this session only; persist: true
  writes the config file, which every running daemon reads.
  ba gpu status shows shared render and fluid admission. Use ba gpu run -- PROGRAM ARGS...
  for external GPU work only; never wrap a Baku render or solve. Use session.shutdown when done.

extensions
  Search installed extensions first; use matching operations instead of loose scripts.
  Query: ba_describe {topic:"extensions", query:"<terms> [tag:x] [cap:x] [id:x]"}.
  Returns top 3 ready-to-use cards (<=512B/card, <=2 KiB reply) with inline usage,
  ext:<32hex> selector, import, entrypoint, minimal example and effects.
  Invoke immediately: script_run with params {module: hit.module, input} and the code
    const {module, input} = params; const {submit} = await import(module); return await submit(input)
  or: return await ba.extensions.use(params).
  Optional deep help (selected hit only): ba_describe {command: hit.module, full: true}.
  CLI: ba extension install <dir|archive>, list --query <q> --limit 3, verify, remove <id>.

edit
  Use ba edit instead of ffmpeg for PNG cuts, holds and WAV trim/fade/mux. In a new project:
  ba edit conform --project reel --args '{"clips":[{"images":"frames/*.png","hold_frames":12},{"still":"card.png","duration":24}],"audio":{"path":"track.wav","trim_start":0,"trim_end":18.12,"fade_out_ms":25,"pad_to_video":true}}'
  Project-relative paths, matching raster (default 1920x1080, 24/1), 48 kHz WAV, trims in seconds.
  images: directory/glob sorted by last number then name, or ordered paths (repeats OK).
  range:[1,121] requires 1..120 once each; frames_per_image:2 plays twos; hold_frames adds
  repeats of the last image. Top-level hold_until_audio_end extends picture to cover the WAV.
  conform builds and verifies; repeat with --rev N for changed inputs. See ba edit help conform.
  ba edit build --project reel reuses pinned inputs and unchanged GOPs; then verify and sheet.
  Movies need Linux x64 or a matching BAKU_EDIT_LIB_DIR. For verified render reuse, set the same
  absolute BAKU_FRAME_STORE before daemon and editor start. Keep frames.json for kind:"sequence".
  For a project cut, use take.add with source {kind:"png",images:["a.png","b.png"]} and
  available:[0,2] (one slot per image). Other takes are rendered
  sequences, .blend scenes or title/end cards (source kind "card"); clips cut, slip, roll and
  beat-cut; 48 kHz stereo stems mix with gain, fades and ducking; grade and mastering.
  build publishes verified masters (faststart MP4, H.264 or HEVC with 48 kHz AAC); verify
  rechecks the movie, audio and beats; sheet makes a 16-frame review sheet.
  ba edit init --project reel --rate 24/1 --size 1920x1080, then ba edit apply --project reel
  --rev N --id KEY --ops '[...]' (atomic, replayed by id), then ba edit build --project reel.
  ba edit help <op> prints one operation's example. MCP: ba mcp --edit DIR adds the edit tool.
  Its build action accepts args.conform with the same cut object.

farm
  ba worker pools other machines for render.sequence frames and missing contact-sheet tiles.
  On the render machine: ba worker join (prints its public id, then a hidden ticket prompt).
  At home: ba --session NAME worker host <worker-id>; paste the printed ticket into that
  prompt. The grant shares the session's whole scene. ba status shows the lanes (idle: ready);
  renders then use them with no extra parameters. ba worker revoke <id> removes access.
  Pack external assets; stills, previews and bakes stay local.

physics
  Start with ba fluid presets or ba.fluid.presets() instead of a custom harness.
  Fluid: bake.physics {kind:"FLUID", solver:"GPU", gpu_fluid:{...}} runs Baku's pure-Rust +
  standalone WGSL 3D MAC liquid + 2D thin-film/shallow-water + sparse gas/fire solver; omit solver for Mantaflow.
  Psychoscript: ba.fluid.solve(cfg), ba.fluid.presets(). CLI, no Blender: ba fluid solve|bench|presets.
  Turn-1 rule: ALWAYS start from a high-level scenario (scenario: "wall_splat_rivulets" | "lake_splash" |
  "swamp_plunge" | "blood_spray" | "fireball" | "smoke_plume") or 1 clean connected emitter strictly OUTSIDE
  all solid colliders — NEVER stack overlapping spheres or spawn inside a wall (fails closed with fix_hint).
  const take = ba.fluid.solve({scenario:"wall_splat_rivulets",frames:24,sequence_dir:"splat"});
  Now render the range with render.sequence. Multi-frame layered or sequence_dir solves create a
  keyed collection (output_object, default FluidGPU); save the .blend for self-contained playback.
  take.gpu_fluid.layers lists the sampled tracks. liquid: .bfluid mesh + velocity and whitewater;
  thin_film: closed rivulets with thickness (m) and wet_mask; shallow_water: waves with height (m)
  and foam crest mask. Both .ba_mseq grids rebuild smooth meshes. Gas: vdb_dir for .vdb volumes.
  ba fluid solve --scene lake_splash --out-dir /abs/lake → ba.fluid.import_sequence({sequence_dir:"/abs/lake"}).
  Seek one mesh: ba.fluid.load_sequence_frame({object:"Wave",sequence_dir:"/abs/lake",layer:"shallow_water",frame:8}).
  See bake.physics (full) for layers, preroll, stride, materials and playback. No JS mesh arrays needed.

CLI
```js
// @input: js <<'END'
await ba.session.open({path: '/path/to/shot.blend'});
D.objects.get('Hero').location = [1, 0, 0];
await ba.session.save({path: '/path/to/shot.blend'});
return await ba.render.frame({path: '/path/to/r1.png', preset: 'workbench'});

END
const run = await tools.shell({
  workdir: "linux:/path/to",
  command: "ba --session s1 script - <<'EOF'\n" + inputs.js + "\nEOF",
});
if (run.exitCode !== 0) throw new Error(run.output);
const out = JSON.parse(run.output);
for (const p of out.previews ?? []) {
  await tools.read({path: "linux:" + p});
}
return out;
```
  `script -` reads the program from stdin; out.previews holds the renders, model-sized. The
  heredoc's EOF stands alone on its line. Modules: ba --session s1 script - --module_paths ./helpers.
  Flags are snake_case as in the schema (--module_paths, --tile_width). After a ba update:
  session.save, then ba daemon restart --session <name>, and session.open the file again.
  Multi-agent productions only (config tasks, on by default; one agent needs none of it); every
  write says --as ROLE. ba task add "<title>" --as ROLE --origin-file FILE [--to ROLE] [--needs
  tN...] files the user's words verbatim, never changed; ba task set tN, ba task note tN "<text>"
  (wakes only the assignee); ba put NAME PATH --as ROLE [--from NAME...] versions an output,
  STALE once an input has a newer version; ba wait --as ROLE [--job SESSION:JOB_ID] is the only
  way to wait for another agent, never poll or sleep; ba status: open tasks, artifacts, jobs, GPU
  queue. ba task --help prints every flag.
  For reproducible files use ba --session NAME put with --from and --recipe SPEC to restore
  to a new path. Include engine, device and options in SPEC and every input file in --from.
  On hit:false build the file in that session, then repeat with --record KEY from that reply.
  Keep its scene and inputs fixed during production. The named session must already be running.
  Exit statuses: {exit_codes}
  ba mcp --no-output-schema drops result schemas from tools/list; keep them for
  code mode. Key signatures:
{signatures}
  Commands (34):
{commands}
  Config keys: {config_keys}

MCP primer
  Baku: one live scene/session. Open once; never reset or reopen to inspect.
  Start: scene_inspect {} (type_filter, name_prefix, limit); scene_object_inspect for one.
  In script_run: await ba.scene.inspect({}).
  MCP: typed JSON, underscored names. Code Mode: await tools.baku.<tool>(args).
  Results: structuredContent, text, images. isError: code then JSON; Code Mode throws the text.
  ba_describe {"command":"render.frame","full":true} for schemas/examples, {"errors":true} for codes.
  Topics: {"topic":"Actions, slots, keys"}, 'bpy to JS', 'Blender 5.4 itself'. RNA: schema_search, schema_describe.
  script_run: JavaScript (D=bpy.data, C=bpy.context), code or existing path.
  One round = one script_run: edit, await ba.session.save, await ba.render.frame;
  post runs both after commit, no separate render_frame. // = .blend directory:
  {root:"//",code:"D.objects.get('Hero').location=[1,0,0]",post:{save:"//take01.blend",preview:{reference:"//target.png"},log:{path:"takes.jsonl",entry:{round:1,rationale:"shift right"}}}}
  post.save: new name each round (take02…); existing paths are refused. Copy + sibling PNG at scene settings,
  current view attached. Optional log adds absolute blend and png on success.
  On post.error edits and outputs stand. Throws undo edits, fs.write and image.save by default.
  Compare post.preview.reference.guide (inline: result.reference.guide), stats.mean_luma,
  stats.clipped_pct and detail8 [render,target]. Check samples vs texture.
  Trials: await ba.render.frame({reference:params.target,attach:"none"}); attach:"full" shows the diff.
  Before Cycles, check geometry/motion with preset:"workbench" or render_contact_sheet; render_sequence for animation.
  Cuts/audio/MP4: ba edit; GPU pool: ba worker (topics edit, farm).
  Pose: camera_fit points. Refine a close view before edits:
  await ba.camera.fit({reference:target, render:lastPng, apply:true}); verify the render, not just rms_px.
  Reuse: root=dir, module_paths=[dir], fs.write('h.js',src) once, then import {f} from './h.js'.
  Errors: {code,fix_hint,retryable,details}. Check details.rolled_back; apply details.fix. Retry only if retryable.
  background:true is refused inside script_run; submit outside, job_wait with job_id.
  A job holds its session; work in another. No GPU? Cycles CPU. Save before session_shutdown. Close only yours.
  JS: v*2 throws; use v.mul(2), v.add(u), m.matmul(v). Vector([1,2,3]); Array.from(D.objects).
  Matrix, Euler, Quaternion and Color are functions, no new; m.row(i), m.col(i) are methods.
  f(k=v) becomes f({k:v}); temp_override is an operator's second argument. coll.get(name) for keys
  like keys/get/new; ob.typo=v is refused, ob['k']=v sets a custom property.
  C.view_layer.update() before reading matrix_world. Set root for fs.read, fs.write, fs.list,
  fs.exists, fs.stat (UTF-8 text; stat accepts binary). No writeFile or appendFile;
  append with fs.write(p,(fs.exists(p)?fs.read(p):'')+text).
  Pixels: const px=new Float32Array(im.pixels.length); im.pixels.foreach_get(px), not Array.from.
  Save with await ba.image.save({image:im.name,path}), not im.save().
  Binary glTF: .glb path, omit format. To append:
  const got=D.libraries.load(path,{objects:[name]}); C.scene.collection.objects.link(got.objects[0]);
  Turn 1: Search extensions first; reuse matches. ba_describe {topic:"extensions",query} → ba.extensions.use
