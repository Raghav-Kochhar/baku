//! Compact serde adapter for local clients. The typed API is the authority;
//! no argument may change the bound project or execute an arbitrary recipe.
use crate::{Op, Project, Range, Timeline, time::Rate};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, from_value, json, to_value};
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    action: String,
    rev: Option<u64>,
    id: Option<String>,
    #[serde(default = "empty")]
    args: Value,
}
fn empty() -> Value {
    json!({})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Init {
    rate: Option<Rate>,
    canvas: Option<[u32; 2]>,
    timeline: Option<Timeline>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct View {
    sequence: Option<String>,
    shot: Option<String>,
    range: Option<Range>,
    cursor: Option<String>,
    limit: Option<usize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BuildArgs {
    conform: crate::conform::Conform,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    ops: Vec<Op>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Changes {
    after: u64,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    step: Option<u32>,
    media: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Named {
    name: String,
    other: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inspect {
    scene: Option<String>,
    media: Option<String>,
}

pub const ACTIONS: &[&str] = &[
    "help",
    "init",
    "summary",
    "project.open",
    "project.summary",
    "edit.get",
    "media.index",
    "get",
    "apply",
    "undo",
    "redo",
    "snapshot.save",
    "snapshot.restore",
    "snapshot.diff",
    "deltas",
    "build",
    "verify",
    "sheet",
    "index",
];

fn help() -> Value {
    json!({
        "schema":crate::PROJECT_SCHEMA,
        "help":"args: {op} gives one operation example; all paths are relative to project.json",
        "actions":{"init":"args: rate [p,q], canvas [w,h] or timeline",
            "summary":"project catalog; args?: scene or media ID for provenance",
            "get":"args?: sequence, range [start,end), cursor, shot, limit",
            "apply":"rev, id, args: {ops:[...]} (atomic; replay by id)",
            "undo / redo":"rev, id → new project revision",
            "snapshot.save / snapshot.restore":"rev, id, args: {name}",
            "snapshot.diff":"args: name, other? (default current)",
            "deltas":"args: after (revision), limit?",
            "build":"rev? → verified masters/current.json; optional args.conform for PNGs + WAV (help conform)",
            "verify":"rev? → published movie, AAC and beat checks",
            "sheet":"rev? → 16-frame contact sheet, cut ±2 and beat strips",
            "index":"args?: media ID for bin asset or step for master → peaks, keyframes and atlas"},
        "ops":["media.set","scene.set","timeline.add","timeline.select","timeline.remove","take.add","take.pick","clip.set","clip.remove","slip","roll","beatcut","beat_grid","beat.set","chapter.set","stem.set","stem.remove","audio.set","grade.set","mastering.set","profiles.set","note.add"],
        "example":{"action":"apply","rev":0,"id":"slate","args":{"ops":[
            {"op":"take.add","shot":"open","take":"a","media":{"available":[0,24],"source":{"kind":"card","title":"BAKU","ink":[255,255,255],"background":[8,9,10],"blink":[14,18]}}},
            {"op":"clip.set","clip":{"id":"c1","shot":"open","at":[0,24]}}
        ]}}
    })
}

fn operation(op: &str) -> Result<Value> {
    if op == "conform" {
        return Ok(json!({
            "example":{"clips":[{"images":"frames/*.png","range":[1,121],"frames_per_image":2,"hold_frames":4},{"still":"card.png","duration":24}],
                "audio":{"path":"track.wav","trim_start":0.5,"trim_end":11,"fade_out_ms":25,"pad_to_video":true}},
            "clips":"Project-relative PNG directory, filename glob (* ?), file or ordered path array (duplicates OK). Numeric last digits then name; range [first,end) requires every number once. hold_frames adds frames to a sequence; for still it is total duration. duration sets total frames. Top-level hold_until_audio_end extends the last frame through the trimmed WAV.",
            "audio":"48 kHz WAV; [trim_start,trim_end) in seconds, linear fade before silence. Crops to picture; pad_to_video defaults true, false rejects a short WAV.",
            "build":"ba edit conform --project reel --args @cut.json (defaults 1920x1080, 24/1). Same as build with args.conform. For changed inputs pass --rev N. build alone reuses pinned inputs."
        }));
    }
    let mut example = match op {
        "media.set" => json!({"id":"voice","kind":"dialogue","path":"inputs/voice.wav"}),
        "scene.set" => {
            json!({"id":"stage","path":"shots/stage.blend","scene":"Scene","camera":"Camera","available":[1,97],"settings":{"canvas":[1920,1080],"samples":64},"dependencies":[]})
        }
        "timeline.add" => json!({"id":"phone-cut","copy_from":"main"}),
        "timeline.select" | "timeline.remove" => json!({"id":"phone-cut"}),
        "take.add" => {
            json!({"shot":"intro","take":"v2","media":{"scene":"stage","available":[1,97],"source":{"kind":"sequence","directory":"renders/v2"}}})
        }
        "take.pick" => json!({"shot":"intro","take":"v2"}),
        "clip.set" => {
            json!({"clip":{"id":"c1","shot":"intro","at":[0,48],"source_in":12,"ramp":[[0,12],[16,20],[32,36],[48,60]]}})
        }
        "clip.remove" => json!({"clip":"c1"}),
        "slip" => json!({"clip":"c1","delta":2}),
        "roll" => json!({"right":"c2","delta":-2}),
        "beatcut" => json!({"right":"c2","beat":"b2.1"}),
        "beat_grid" => json!({"start":0,"bpm":[120,1],"beats_per_bar":4,"count":8}),
        "beat.set" => json!({"beats":[{"id":"b1.1","sample":60043}]}),
        "chapter.set" => json!({"chapters":[{"id":"start","at":[0,48],"contract_frames":48}]}),
        "stem.set" => {
            json!({"stem":{"id":"line","media":"voice","role":"dialogue","at":48000,"source_in":14400,"samples":24000,"fade_out":2400}})
        }
        "stem.remove" => json!({"stem":"line"}),
        "audio.set" => json!({"stem":"line","gain_ratio":[6,5]}),
        "grade.set" => json!({"grade":{"exposure_milli_ev":500}}),
        "mastering.set" => json!({"mastering":{"gain_ratio":[1,1],"ceiling_mdbtp":-1000}}),
        "profiles.set" => json!({"profiles":["sdr","hdr10","phone","web"]}),
        "note.add" => json!({"id":"note-1","record_frame":12,"text":"Check this cut."}),
        _ => bail!("unknown edit operation {op}"),
    };
    example["op"] = json!(op);
    Ok(json!({"example":example}))
}

pub fn request(project: &Path, input: Value) -> Result<Value> {
    let Request {
        action,
        rev,
        id,
        args,
    } = from_value(input)?;
    ensure!(args.is_object(), "args must be an object");
    ensure!(
        id.is_none()
            || matches!(
                action.as_str(),
                "apply" | "undo" | "redo" | "snapshot.save" | "snapshot.restore"
            ),
        "id only applies to project writes"
    );
    if action == "help" {
        ensure!(rev.is_none(), "help takes no revision");
        if args != empty() {
            ensure!(
                args.as_object().is_some_and(|a| a.len() == 1),
                "help takes an operation"
            );
            return operation(args["op"].as_str().context("expected op")?);
        }
        return Ok(help());
    }
    let p = Project::open(project)?;
    match action.as_str() {
        "summary" | "project.open" | "project.summary" => {
            let Inspect { scene, media } = from_value(args)?;
            ensure!(rev.is_none(), "summary reads the current revision");
            match (scene, media) {
                (Some(id), None) => Ok(to_value(p.scene(&id)?)?),
                (None, Some(id)) => Ok(to_value(p.asset(&id)?)?),
                (None, None) => Ok(to_value(p.summary()?)?),
                _ => bail!("choose scene or media"),
            }
        }
        "undo" | "redo" => {
            ensure!(args == empty(), "{action} requires only rev and id");
            let r = rev.context("expected rev")?;
            let id = id.context("expected id")?;
            Ok(to_value(if action == "undo" {
                p.undo(r, &id)?
            } else {
                p.redo(r, &id)?
            })?)
        }
        "snapshot.save" | "snapshot.restore" | "snapshot.diff" => {
            let Named { name, other } = from_value(args)?;
            if action == "snapshot.diff" {
                ensure!(rev.is_none(), "diff takes names only");
                return Ok(to_value(p.snapshot_diff(&name, other.as_deref())?)?);
            }
            ensure!(other.is_none(), "other only applies to diff");
            let r = rev.context("expected rev")?;
            let id = id.context("expected id")?;
            Ok(to_value(if action == "snapshot.save" {
                p.snapshot_save(r, &id, &name)?
            } else {
                p.snapshot_restore(r, &id, &name)?
            })?)
        }
        "init" => {
            ensure!(rev.is_none(), "init takes no revision");
            let Init {
                rate,
                canvas,
                timeline,
            } = from_value(args)?;
            ensure!(
                timeline.is_none() || (rate.is_none() && canvas.is_none()),
                "specify timeline or rate/canvas"
            );
            let t = timeline.unwrap_or_else(|| Timeline {
                rate: rate.unwrap_or_default(),
                canvas: canvas.unwrap_or([1920, 1080]),
                ..Default::default()
            });
            Ok(to_value(p.init(t)?)?)
        }
        "get" | "edit.get" => {
            let View {
                sequence,
                range,
                shot,
                cursor,
                limit,
            } = from_value(args)?;
            let t = match sequence {
                Some(id) => p.timeline(&id)?,
                None => p.snapshot()?,
            };
            ensure!(
                rev.is_none_or(|r| t.revision == r),
                "REV_CONFLICT: current {}",
                t.revision
            );
            let mut n = limit.unwrap_or(8);
            loop {
                let window = t.window(range, shot.as_deref(), cursor.as_deref(), n)?;
                if n <= 1 || serde_json::to_vec(&window)?.len() <= 2048 {
                    return Ok(to_value(window)?);
                }
                n /= 2;
            }
        }
        "apply" => {
            let batch: Batch = from_value(args)?;
            Ok(to_value(p.apply(
                rev.context("apply requires rev")?,
                &id.context("apply requires id")?,
                batch.ops,
            )?)?)
        }
        "deltas" => {
            ensure!(rev.is_none(), "use after for deltas");
            let changes: Changes = from_value(args)?;
            Ok(json!({"changes":p.deltas(changes.after,changes.limit.unwrap_or(4))?}))
        }
        "build" | "verify" => {
            let b = if action == "build" {
                let rev = if args == empty() {
                    rev
                } else {
                    let BuildArgs { conform } = from_value(args)?;
                    Some(p.conform(conform.timeline(&p)?, rev)?)
                };
                p.build(rev)?
            } else {
                ensure!(args == empty(), "verify takes only an optional revision");
                p.verify(rev)?
            };
            let dir = p.directory().join("masters").join(&b.generation);
            let movies:Vec<_>=b.movies.iter().map(|m|json!({
                "file":m.file,"frames":m.qa.decoded_frames,"samples":m.qa.timing.audio_samples,
                "encoded_frames":m.segments.iter().filter(|s|s.encoded).map(|s|s.at[1]-s.at[0]).sum::<u32>(),
                "copied_gops":m.segments.iter().filter(|s|!s.encoded).count(),
                "lufs":m.qa.decoded_sound.lufs,"dbtp":m.qa.decoded_sound.true_peak_dbtp,
                "lag_samples":m.qa.alignment.iter().find_map(|a|a.lag_samples),
                "black_frames":m.qa.black_frames.len(),
            })).collect();
            Ok(
                json!({"revision":b.revision,"root":b.root,"timeline":b.timeline,"directory":dir,"proof":dir.join("proof.json"),"movies":movies,
                "beats":b.beats.len(),"cuts":b.cuts.len(),"aac_encoded":b.aac_encoded,
                "duck_db":b.sound.max_duck_db,"remixed_blocks":b.remixed.len(),
                "source_hits":b.sources.values().map(|s|s.hit_verified).sum::<usize>(),
                "source_fills":b.sources.values().map(|s|s.rendered).sum::<usize>()}),
            )
        }
        "sheet" => {
            ensure!(args == empty(), "sheet takes only an optional revision");
            let result = p.sheet(rev)?;
            Ok(
                json!({"revision":result.revision,"contact":result.directory.join(&result.sheets.contact.file),
                "seam_strips":result.sheets.seams.len(),"beat_pages":result.sheets.beats.len(),
                "evidence":result.directory.join("sheets.json")}),
            )
        }
        "index" | "media.index" => {
            let index: Index = from_value(args)?;
            if let Some(id) = index.media {
                ensure!(
                    index.step.is_none() && rev.is_none(),
                    "bin index takes a media ID"
                );
                let media = p.asset_index(&id)?;
                return Ok(
                    json!({"media":id,"revision":media.revision,"blake3":media.hash,"index":format!("{}/index.json",media.directory),
                    "samples":media.duration_samples,"keyframes":media.keyframes.len(),"levels":media.peak_levels.len(),"pages":media.thumbnail_pages.len()}),
                );
            }
            let media = p.media_index(rev, index.step.unwrap_or(12))?;
            Ok(
                json!({"revision":media.revision,"index":media.directory.join("index.json"),"keyframes":media.timing.keyframes.len(),"pages":media.thumbnail_pages.len(),"levels":media.peak_levels.len()}),
            )
        }
        _ => bail!("unknown edit action {action}"),
    }
}
