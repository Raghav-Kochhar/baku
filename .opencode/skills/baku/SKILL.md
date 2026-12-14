---
name: baku
description: Drive Blender 5.3 through Baku (the `ba` CLI) - open a .blend once in a named session, edit it with bpy-style JavaScript in one script per round, save, render stills and contact sheets, cut PNG sequences with WAV into MP4, and judge the images. Use for any scene build, edit, animation, render or asset work done through ba.
---

# Baku

Baku keeps one warm Blender 5.3 per named session. Script it in Psychoscript (bpy-style JavaScript: `D` is `bpy.data`, `C` is `bpy.context`, no Python). Call commands in the same program with `await ba.<group>.<command>({...})`. Commands act on the live scene; the saved `.blend` is only what `session.open` reads and `session.save` writes.

**Pooled MCP:** start with `session_open({session:"film7-shot04",path})` or `session_reset({})` before your first script. Both replace a named scene or return a new id if unnamed. Reuse the returned id in `script_run({session,code})` and `job_wait({session,job_id})`. Reconnect with `session_list({})`, never by reopening. Use one `request_key` per open/reset and reuse it for retries within 24 hours. An unused anonymous foreground reset expires after 10 minutes.

## The loop

1. **Search and reuse first.** Run `ba extension list --query "<task>"` (MCP: `ba_describe {topic:"extensions",query:"<task>"}`), then use matching operations via `ba.extensions.use`. Check asset libraries, real Blender Cloth (`bake.physics` with `kind:"CLOTH"`) and `ba fluid presets` (JS: `ba.fluid.presets()`). Never hand-code complex anatomy, footwear, tailored garments or fluids with JS vertex math.
2. **Open once, read once.** Unless already open, use `ba.session.open({path})` or `ba.session.reset({width,height,fps})` for an empty scene. Inspect with `ba.scene.inspect({})`, then work live. **Before Cycles**, aim for a <1 s check on the key objects: `ba.camera.project({objects,exact:true,occlusion:true})` for cropping and visibility, `ba.scene.overlaps({objects,exact:true})` for intersections. Check a `render.frame` with `preset:"wireframe"` or `"workbench"`; fix problems first.
3. **Keep the script as source.** Keep edits in Psychoscript ES modules, one `script.run` per round. Use `snapshot.save` before risky changes and `snapshot.restore` to roll back. Save reusable hero assets separately from each shot’s `.blend`; rerender only changed shots or frame ranges. Keep milestone files, not a numbered `.blend` per experiment.
4. **Review four angles in one sheet.** Set up four cameras named Hero, Macro Close-Up, Side Silhouette and Ground Contact. With no camera-bound timeline markers, `await ba.render.contact_sheet({path:"/abs/qa.png",cols:2,preset:"workbench"})` tiles all cameras at the current frame (`label_position:"above"` by default). Inspect the image. Fix clipping, seams, silhouette and floating feet before a full sequence.
5. **Render, conform, shut down.** Submit top-level `render.sequence --background`, then `job.wait` once. After success use `ba edit conform` for PNG shots, holds and WAV trim/fade/pad. Save edits and run `ba --session <name> session.shutdown` (MCP: `session_shutdown`) to free GPU memory.

A round from Code Mode (in a plain shell, run the same heredoc):

```js
// @input: js <<'END'
await ba.session.open({path: '/abs/shot.blend'});   // first round only
const hero = D.objects.get('Hero');
hero.location = [1, 0, 0];
await ba.session.save({path: '/abs/shot.blend'});
const still = await ba.render.frame({path: '/abs/r1.png', preset: 'workbench'});
return {luma: still.stats.mean_luma};

END
const run = await tools.shell({
  workdir: "/abs",
  command: "ba --session shot script --timeout_ms 600000 --root /abs - <<'EOF'\n" + inputs.js + "\nEOF",
});
if (run.exitCode !== 0) throw new Error(run.output);
const out = JSON.parse(run.output);
for (const p of out.previews ?? []) await tools.read({path: p});
const {result, result_file, truncated, warnings, problems} = out;
return {result, result_file, truncated, warnings, problems};
```

- **Stop on the first failure.** A failed `ba` call exits non-zero (scripts roll back by default): check `exitCode` before the next step, as the template does, and start a Bash script of `ba` calls with `set -eo pipefail`. Never render or read frames after a failed build.
- `EOF` stands alone on its line, and an empty line comes before `END`. The shell's `workdir` must already exist; on another machine, prefix `workdir` and the preview paths with its name.
- `ba script` is the CLI form of the `script.run` command (`ba describe script.run`). Its flags follow `script`: `--timeout_ms`, `--root` (absolute work directory for `fs`), `--module_paths`, `--params '{"n": 3}'` (the program reads `params.n`).
- Operators take their keyword arguments as one object: `bpy.ops.mesh.primitive_uv_sphere_add({radius: 1, location: [0, 0, 1]})`, not `f(k=v)`. `references/js.md` lists the other differences from bpy.
- Return names, counts and paths. Past 32 KiB of JSON, `result` is `null`: read `result_file` in session scratch (`result_bytes` is its size) before shutdown. If `truncated` is true, logs hit `max_output_bytes` (default 4 MiB); a result over `max_result_mb` (default 64 MiB) fails the run. Return less.
- Check `warnings` and `problems` for writes that did not hold, scene issues and what a reopen loses.
- Through the `baku` MCP server (`ba mcp`) send the program as `code` to `script_run`; renders arrive attached. For long calls send `_meta.progressToken` and reset the client timeout on progress.

## Sessions

- On the CLI use `ba --session <name>`; legacy MCP selects at launch (`--session`, then `BAKU_SESSION`, then `default`); `ba_session_use({})` shows the selection, `ba_session_use({name})` switches (started on first use). A name is one live scene in one runtime root (`~/.baku`, `BAKU_RUNTIME_DIR` or `--runtime-dir`), and `session_list` sees only that root. Names are addresses, not credentials: use a unique prefix in a shared root and close only sessions you created.
- In a sandbox, where `~/.baku` is read-only or so deep a session's socket path is too long, run with `BAKU_RUNTIME_DIR=/tmp/baku` (any short folder you can write).
- Check `session.info` → `gpu.enabled`, `gpu.reason` and, after initialization, `gpu.renderer` (it may be software). On Linux `gpu: auto` needs a device it can open. If Vulkan fails to start, the session falls back to CPU (Cycles only; EEVEE and Workbench need a working GPU backend).
- Pass absolute paths: `//` is relative to the open .blend and `~` is home; an MCP server starts in its working directory.
- A session runs one command at a time. Do parallel work in a second session with another name.
- `session.open`, `session.reset` and `snapshot.restore` replace the live scene and its filepath: get `C.scene` and `D.*` again after them (old references throw "stale").
- After a Baku update, or when a result says `daemon_stale` or a call is refused naming two protocol versions: `session.save`, then `session.shutdown`, and restart the `baku` MCP server if you use one. Open the saved file in a new session to use the new build.
- `ba daemon list` lists the running sessions (MCP: `session_list`); check that a session stopped with it, not with `pgrep`.

## Scripts

- **Budget:** `--timeout_ms` (default 600000, ten minutes) counts the run's own time, its renders included and GPU queue time left out. A run past it stops with `TIMEOUT` and is rolled back, so give a long build its budget up front.
- **Save last:** put `session.save` after the round's edits (renders may follow it). A run that fails after its save leaves a file holding edits the session no longer has.
- **Rollback:** by default a failed script undoes scene edits, `fs.write` and `image.save`. Check `error.details.rolled_back` and `details.files`. `details.scene` describes the restored scene only after an open, reset or snapshot restore, or when the run started empty. Copies saved during the run (`details.saved`), renders and exports persist. Posted copies, previews and log entries also persist across snapshot restores.
- **Probe without changing:** a read-only program leaves the scene and the file untouched, so return what you measured; never throw to probe. For a temporary change: `ba.snapshot.save({name})`, then `ba.snapshot.restore({name})`.
- **Helpers:** keep reusable functions in an ES module in the work directory. Run with `--root DIR --module_paths DIR`, write the module once with `fs.write('h.js', src)`, and from then on `import { f } from './h.js'` (a rewritten file is read again). A module imports what it uses: `import bpy from 'bpy'`, `import { Vector } from 'mathutils'`. For several directories, use `--module_paths "A:B"`.
- **fs** has `read`, `write`, `list`, `exists` and `stat`, and reads and writes text only under `--root` (and reads the module paths). To append: `fs.write(p, (fs.exists(p) ? fs.read(p) : '') + row)`.
- **Memory defaults:** `--max_objects` 2M live JS objects, `--max_strings` 4M live strings, `--max_array_length` 64M elements per array (a 4K RGBA image's pixels) (typed too; exceeding it throws `RangeError`). Raise the limit you hit separately from `--max_heap_mb` (1024 MiB).
- **Dense meshes:** use `await bulk.mesh_upload({object: ob.name, positions, face_vertices, face_sizes})` (`Float32Array` XYZ, two `Int32Array`s). Optional: `material_indices` (`Int32Array`, one slot per face), `uvs` (`Float32Array`, UV per corner) and `colors` (`Float32Array`, linear RGBA; `color_domain:"CORNER"` in `face_vertices` order or `"POINT"` per vertex).
- **Animated fluids:** use `ba fluid solve` or `ba.fluid.solve({scenario:"wall_splat_rivulets",frames:24,sequence_dir:"splat"})` instead of a Rust/JSON harness. The JS call keys a collection for `render.sequence`. Native caches include liquid (`.bfluid`), thin film and shallow water (`.ba_mseq`); use `vdb_dir` for gas volume export (`.vdb`). Play a binary mesh cache from `ba fluid solve --out-dir` with `ba.fluid.import_sequence({sequence_dir})`, or seek with `ba.fluid.load_sequence_frame({sequence_dir,layer:"liquid",frame:8,object:"Splash"})`. See `ba_describe {topic:"physics"}`.

## Renders

- Engines are `C.scene.render.engine = 'BLENDER_EEVEE'` (samples: `C.scene.eevee.taa_render_samples`) or `'CYCLES'` (`C.scene.cycles.samples`).
- **Cycles follows the scene.** A fresh scene says `CPU`. For GPU renders set `C.scene.cycles.device = 'GPU'` and save, or pass `device: 'GPU'` to `render.frame`, `render.contact_sheet` (preset `scene`) or `render.sequence` for one call. Check `device` on the frame or sequence result; `warnings` flag CPU use when a Cycles GPU is available.
- `ba.render.frame({path})` uses the scene's settings, including resolution percentage; `percentage: 50` overrides it (half width and height). With a `reference` image, read `reference.guide` for alignment, lighting, fine detail and local errors. Use `attach:'none'` on numeric trials, `'small'` for just the new view or `'full'` for a comparison.
- **Optional milestone copy and preview:** `script_run({session,root:"//",code:"D.objects.get('Hero').location=[1,0,0]",post:{save:"//approved.blend",preview:{reference:"//target.png"}}})`. `//` is beside the open file. Choose a fresh path; existing outputs are refused. A fresh copy and sibling PNG are saved; only the new view is attached by default. Optional `post.log:{path:"takes.jsonl",entry:{round:1,rationale:"shift right"}}` adds both paths on success. Check `post.error` before retrying: edits and completed files stand.
- **Use `render.contact_sheet` for grids, never host Python/PIL.** `ba.render.contact_sheet({path, frames: [1, 24, 48]})` puts many frames in one image (`tile_width` sets the tile size); `{path, images: ['/abs/a.png', '/abs/b.png']}` tiles files you already have, and `{path, images: '/abs/frames/frame_*.png', frames: [1, 48, 96]}` picks frames from a rendered sequence. Its `cells` is the path of a JSON file whose `cells` array has `mean_luma`, `blank` and, for numbered tiles, `frame`. Tiles render at tile size, so judge size-dependent effects (bloom, glare) on a full still.
- **Verified reuse:** set the same absolute `BAKU_FRAME_STORE` before starting both the daemon and editor. Eligible unchanged `render.sequence` frames can hit across runs; still renders do not. Keep `frames.json` for verified `take.add` (`kind:"sequence"`).
- A frame range renders from the shell, outside any script budget, for as long as it takes:
  `ba --session shot render.sequence --out_dir /abs/frames --frame_start 1 --frame_end 120 --encode_mp4 clip.mp4`
  Frames are written as `frame_0001.png`, ... `--percentage`, `--samples`, `--width` and `--height` override the scene for this call; the MP4 takes the scene's frame rate unless `--fps` says otherwise. `encode_mp4` takes an absolute path or one relative to `out_dir`; `--audio /abs/mix.wav` pads with silence or cuts to the exact video duration. Keep width and height even. Frame files already there are overwritten. Read `frames_rendered`, `steady_frame_ms`, `video_path` and `resolution` (`[width, height, percentage]`) from stdout JSON. The compact result keeps `blank_frames` and `warnings` when present. `--detail` adds `frames[]` with flat `mean_luma`, `clipped_pct` and `is_blank`.
- GPU renders, `ba fluid solve|bench`, `ba.fluid.solve` and GPU fluid bakes share machine-wide admission (`gpu_wait_ms`). Use `ba gpu status` to see holders and waiters. Use `ba gpu run -- PROGRAM ARGS...` for external workloads. Run Baku directly; never wrap a render or solve in another lock. To stop a render, use `job.cancel` or `session.shutdown`, never kill the client.
- To work meanwhile, add `--background`, work in another session, then call `ba --session shot job.wait --job_id <id>` once. Without `--timeout_ms` it waits until the job ends. Check `state`; on success read `result`. Never poll processes or PNGs; wait for success before assembly. Jobs are top-level only, outside `script.run`.
- The first render can spend seconds to minutes compiling shaders. Judge speed by `steady_frame_ms`, not by total time divided by frames.

## Finish a cut

Use **`ba edit` instead of raw ffmpeg** for PNG sequences, shot assembly, holds and WAV trim/fade/mux. Put matching PNGs and a 48 kHz WAV under `reel/` (paths below are relative to that project). One command builds and verifies H.264/AAC, default 1080p24:

```sh
ba edit conform --project reel --args '{"clips":[{"images":"frames/*.png","hold_frames":12},{"still":"card.png","duration":24}],"audio":{"path":"track.wav","trim_start":0,"trim_end":18.12,"fade_out_ms":25,"pad_to_video":true}}'
```

`images` also takes a directory or ordered paths (repeats OK). Trim times are seconds. `ba edit help conform` shows ranges, twos and `hold_until_audio_end`. For retakes rerun with `--rev N`; `ba edit build --project reel` rebuilds pinned inputs, reusing unchanged segments. Run `ba edit verify --project reel` and `ba edit sheet --project reel` for QA. Movies need the Linux x64 bundle or matching `BAKU_EDIT_LIB_DIR`.

## Multi-agent productions

Only when several agents build one production; a single agent needs none of this. It needs config `tasks` (on by default). Every write names your role, any name, with `--as <role>`; one store per runtime root (`~/.baku/tasks/`) is shared by every agent. `ba task --help` prints every flag; over MCP the tools are `task` (`op: add|set|note`), `put`, `wait` and `status`.

- `ba task add "<title>" --as <role> --origin-file note.txt [--to <role>] [--parent tN] [--needs tN ...]` files the user's words verbatim (`--origin TEXT` for a short one). No command changes an origin; every card shows it and its parents'.
- `ba task set tN --as <role> [--state open|doing|blocked|review|done|cancelled] [--to <role>] [--needs tN ...]` changes a task; `ba task note tN --as <role> "<text>"` wakes only its assignee.
- `ba put <name> <path> --as <role> [--from <name> ...] [--task tN]` publishes a file or folder as the next version of `<name>`, built from the latest versions of `--from`. Ordinary puts go STALE once one of those has a newer version.
- To reuse a reproducible file, select the live producer with `--session NAME` (pooled MCP: `producer: NAME`), use a new path and add `--recipe <spec>` before running the producer. List every input file in `--from` and include the engine, device and settings in the spec. A hit restores and publishes the verified file. On `hit:false`, build the file and repeat the put with `--record <key>` from that reply. Keep the producer scene and inputs fixed from probe through record. The key checks the live scene, referenced files, build, configuration and device too. Between recipe puts, byte-identical inputs stop staleness propagating. Omit the recipe for folders, undeclared dependencies or files over 512 MiB.
- `ba wait --as <role> [--job <session>:<job_id>]` is the only way to wait for another agent: it blocks, spending no turns, until work is assigned to you, someone notes your task, its needs are done, the named job ends, or a task you created is done, blocked or in review. Never poll or sleep.
- `ba status` is the shared state: open tasks, latest artifacts (STALE marked), running jobs, GPU slots and queue. Answer status questions from it.

## Camera

- `ba.camera.project({objects, occlusion: true})` measures without rendering; pass `exact: true` for the mesh's own outline (without it, bounding-box corners are projected, a looser box). Each row of `objects` has `in_frame`, `pixels: [x0, y0, x1, y1]` (from the top left), `frame_coverage`, `cropped` (the frame edges it crosses) and `occlusion` (`unoccluded_fraction`, `occluders`).
- `ba.camera.fit({objects, fill: 0.6, apply: true})` centres and frames the subjects (aim first); without `apply` it only reports. Name the subjects, not the floor or table they stand on, or the large object sets the framing. To match a target image's camera, see `references/scene.md`.
- Aim a camera: `cam.rotation_euler = Vector(target).sub(cam.location).to_track_quat('-Z', 'Y').to_euler()`.

## Traps

| You see | Do |
|---|---|
| A keyed shutter is ignored | `C.scene.frame_set(N)` before `await ba.render.frame({path})`; `render.sequence` uses the last evaluated shutter for the range |
| A per-frame shader value makes some EEVEE frames take 30-60 s | Read it through an Attribute node from a keyed scene property (`references/animation.md`) |
| `warnings`: "an F-curve animates it" | The key wins at the next frame change: `keyframe_insert` the value, or change the key |
| A keyed custom property moves in whole steps | It was made an INT: create it non-integer first (`C.scene['k'] = 0.5`), then set and key it |
| A write is refused | Read the message: unlink a linked socket, remove the driver, use a finite value in range or pick a writable property |
| An error has `details.fix` | Apply it; retry only when `retryable` is true |
| A local import fails | Check `--module_paths`; `ba script FILE` also searches beside the file |
| Glass or water renders black in EEVEE | Turn on `material.use_raytrace_refraction` and `C.scene.eevee.use_raytracing` |
| EEVEE sun and sky go black | An absorbing world volume turns suns off: put haze in a mesh volume |
| `matrix_world` is out of date | `C.view_layer.update()` after writing location, rotation or scale |

## Look up, don't guess

`ba describe <command>` with the command's full name (`ba describe script.run`, `ba describe render.sequence`) prints its parameters (`--full` adds the result schema), `ba search <words>` finds a command, `ba --session <name> schema.describe <RNA type>` uses a live session to list a Blender type's properties and sockets (`Scene`, `SceneEEVEE`, `CompositorNodeGlare`; scripts have no `bl_rna`), and `ba guide` is the full reference. Over MCP, `ba_describe {topic}` reads a guide section, e.g. `{"topic":"bpy to JS"}`. On the CLI, array and object parameters take JSON (`--frames '[1, 24]'`). An enum property takes its identifier string (`'1'`, `'BLENDER_EEVEE'`), even where `schema.describe` prints a number. `ba.scene.validate({})` lists the scene's health problems (drivers, missing images or materials) before a final save. Load a reference file when the task needs it:

- `references/js.md`: JavaScript for bpy users (collections, mathutils, operators, ID properties) and Blender 5.3 changes (sockets, the compositor, drivers).
- `references/animation.md`: actions, slots and keys, bulk keyframes, per-frame shader values, hiding over time.
- `references/scene.md`: appending and linking from library files, asset catalogs, matching a target image's camera.
