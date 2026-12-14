//! Lower a compact conform to ordinary pinned takes, retime knots and a stem.
//! No new playback, cache or codec path.
use crate::{
    Clip, PngImages, Project, Range, Shot, Source, Take, Timeline,
    mix::{Role, Stem},
    sound,
    time::{Rate, SAMPLE_RATE},
};
use anyhow::{Context, Result, ensure};
use ba_imaging::sequence::{frame_from_file_name, wildcard_match};
use serde::Deserialize;
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Conform {
    #[serde(default)]
    rate: Rate,
    canvas: Option<[u32; 2]>,
    clips: Vec<Placement>,
    audio: Option<Audio>,
    #[serde(default)]
    hold_until_audio_end: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Placement {
    images: Option<PngImages>,
    still: Option<String>,
    range: Option<Range>,
    frames_per_image: Option<u32>,
    hold_frames: Option<u32>,
    duration: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Audio {
    path: String,
    #[serde(default)]
    trim_start: f64,
    trim_end: Option<f64>,
    #[serde(default)]
    fade_out_ms: u32,
    pad_to_video: Option<bool>,
}

impl PngImages {
    pub(crate) fn paths(&self, project: &Project, range: Option<Range>) -> Result<Vec<String>> {
        let paths = match self {
            Self::List(list) => {
                ensure!(range.is_none(), "range requires a directory or glob");
                list.clone()
            }
            Self::Path(path) => {
                let (dir, pattern) = path.rsplit_once('/').unwrap_or(("", path));
                if pattern.contains(['*', '?']) {
                    ensure!(!path.starts_with('/'), "expected project-relative glob");
                    scan(project, dir, pattern, range)?
                } else if project.media(path)?.is_dir() {
                    scan(project, path, "*", range)?
                } else {
                    ensure!(range.is_none(), "range requires a directory or glob");
                    vec![path.clone()]
                }
            }
        };
        ensure!(
            (1..=1_000_000).contains(&paths.len()),
            "expected 1..=1000000 PNG files"
        );
        for path in &paths {
            ensure!(png(Path::new(path)), "expected PNG path: {path}");
        }
        Ok(paths)
    }
}

fn png(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
}

fn scan(project: &Project, dir: &str, pattern: &str, range: Option<Range>) -> Result<Vec<String>> {
    let root = if dir.is_empty() {
        project.directory().to_owned()
    } else {
        project.media(dir)?
    };
    let mut files = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if !png(&path) || entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry
            .file_name()
            .into_string()
            .ok()
            .context("non-UTF8 PNG name")?;
        if !wildcard_match(pattern, &name) {
            continue;
        }
        let frame = frame_from_file_name(&path).map(|n| n as u32);
        if let Some([a, b]) = range
            && !frame.is_some_and(|f| (a..b).contains(&f))
        {
            continue;
        }
        ensure!(files.len() < 1_000_000, "too many PNG files");
        files.push((
            frame,
            if dir.is_empty() {
                name
            } else {
                format!("{dir}/{name}")
            },
        ));
    }
    files.sort_unstable();
    if let Some([a, b]) = range {
        ensure!(
            a < b && files.iter().map(|f| f.0).eq((a..b).map(Some)),
            "expected exactly one PNG per frame in [{a},{b})"
        );
    }
    Ok(files.into_iter().map(|(_, path)| path).collect())
}

impl Audio {
    fn stem(&self, p: &Project) -> Result<Stem> {
        // Read the length from the same content that pin_stem must accept.
        let blob = p.ingest(&self.path)?;
        let total = sound::wave_length(&p.media(&blob.path)?)?;
        let sample = |seconds: f64| -> Result<u64> {
            ensure!(
                seconds.is_finite() && seconds >= 0.,
                "invalid trim time in seconds"
            );
            Ok((seconds * f64::from(SAMPLE_RATE)).round() as u64)
        };
        let start = sample(self.trim_start)?;
        let end = self.trim_end.map(sample).transpose()?.unwrap_or(total);
        ensure!(
            start < end && end <= total,
            "trim must select a nonempty interval within the WAV"
        );
        Ok(Stem {
            id: "track".into(),
            role: Role::Music,
            source: self.path.clone(),
            sha256: blob.sha256,
            source_in: start,
            samples: end - start,
            fade_out: self
                .fade_out_ms
                .checked_mul(SAMPLE_RATE / 1000)
                .context("fade overflow")?,
            ..Default::default()
        })
    }
}

impl Conform {
    pub(crate) fn timeline(self, project: &Project) -> Result<Timeline> {
        let mut cut = Timeline {
            rate: self.rate,
            canvas: self.canvas.unwrap_or([1920, 1080]),
            ..Default::default()
        };
        cut.validate()?;
        let count = self.clips.len();
        ensure!(count > 0, "expected at least one clip");
        let mut track = self.audio.as_ref().map(|a| a.stem(project)).transpose()?;
        let audio_end = if self.hold_until_audio_end {
            let samples = i64::try_from(
                track
                    .as_ref()
                    .context("hold_until_audio_end requires audio")?
                    .samples,
            )?;
            let f = cut.rate.nearest_frame(samples)?;
            u32::try_from(f + i64::from(cut.rate.sample(f)? < samples))?
        } else {
            0
        };
        for (i, clip) in self.clips.into_iter().enumerate() {
            let min_end = if i + 1 == count { audio_end } else { 0 };
            clip.append(project, &mut cut, min_end)
                .with_context(|| format!("clip {}", i + 1))?;
        }
        if let Some(ref mut s) = track {
            let video = u64::try_from(cut.samples()?)?;
            ensure!(
                s.samples >= video
                    || self
                        .audio
                        .as_ref()
                        .and_then(|a| a.pad_to_video)
                        .unwrap_or(true),
                "WAV shorter than picture; enable pad_to_video"
            );
            s.samples = s.samples.min(video);
            ensure!(
                u64::from(s.fade_out) <= s.samples,
                "fade exceeds audible interval"
            );
        }
        cut.stems = track.into_iter().collect();
        Ok(cut)
    }
}

impl Placement {
    fn append(self, project: &Project, cut: &mut Timeline, min_end: u32) -> Result<()> {
        let still = self.still.is_some();
        let images = match (self.images, self.still) {
            (Some(images), None) => images.paths(project, self.range)?,
            (None, Some(path)) if self.range.is_none() && self.frames_per_image.is_none() => {
                vec![path]
            }
            _ => anyhow::bail!("choose images (optional range and frames_per_image) or still"),
        };
        let n = u32::try_from(images.len())?;
        let each = self.frames_per_image.unwrap_or(1);
        ensure!(
            each > 0 && !(self.duration.is_some() && self.hold_frames.is_some()),
            "use positive frames_per_image and at most one of duration or hold_frames"
        );
        let natural = n.checked_mul(each).context("clip duration overflow")?;
        let duration = if still {
            self.duration.or(self.hold_frames).unwrap_or(1)
        } else if let Some(d) = self.duration {
            d
        } else {
            natural
                .checked_add(self.hold_frames.unwrap_or(0))
                .context("hold overflow")?
        };
        ensure!(duration >= natural, "duration too short; use range to trim");
        let start = cut.end();
        let end = start
            .checked_add(duration)
            .context("cut overflow")?
            .max(min_end);
        ensure!(end <= 1_000_000, "timeline exceeds build limits");
        let length = end - start;
        // The last source sample owns every remaining record frame. A flat
        // final segment works even for a single still or a hold on twos.
        let mut ramp = Vec::new();
        if each != 1 || length != natural {
            ramp.push([0, 0]);
            if n > 1 {
                ramp.push([((n - 1) * each) as i32, (n - 1) as i32]);
            }
            ramp.push([length as i32, (n - 1) as i32]);
        }
        let id = format!("clip{}", cut.clips.len() + 1);
        let take = Take {
            available: [0, n as i32],
            source: Source::Png {
                images: PngImages::List(images),
                range: None,
            },
            scene: None,
            scene_hash: None,
            events: vec![],
        };
        cut.shots.insert(
            id.clone(),
            Shot {
                pick: "a".into(),
                takes: BTreeMap::from([("a".into(), take)]),
            },
        );
        cut.clips.push(Clip {
            id: id.clone(),
            shot: id,
            at: [start, end],
            ramp,
            ..Default::default()
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};
    use serde_json::{from_value, json};

    #[test]
    fn directory_glob_and_strict_numbered_range() -> Result<()> {
        let d = tempfile::tempdir()?;
        let p = Project::open(d.path())?;
        fs::create_dir(d.path().join("shot"))?;
        for name in ["a10.png", "a2.png", "a3.png", "b3.png", "a4.jpg"] {
            fs::write(d.path().join("shot").join(name), [])?;
        }
        let paths = |s: &str, r| PngImages::Path(s.into()).paths(&p, r);
        assert_eq!(
            paths("shot", None)?,
            ["shot/a2.png", "shot/a3.png", "shot/b3.png", "shot/a10.png"]
        );
        assert_eq!(
            paths("shot/a?.png", Some([2, 4]))?,
            ["shot/a2.png", "shot/a3.png"]
        );
        for (pattern, range) in [
            ("shot", Some([2, 4])),
            ("shot/a*.png", Some([2, 5])),
            ("shot/b*.png", Some([3, 3])),
            ("shot/x*", None),
            ("../*.png", None),
            ("/*.png", None),
        ] {
            assert!(paths(pattern, range).is_err());
        }
        Ok(())
    }

    #[test]
    fn fractional_rate_holds_to_first_sample_boundary_covering_audio() -> Result<()> {
        let d = tempfile::tempdir()?;
        let p = Project::open(d.path())?;
        let mut wav = hound::WavWriter::create(
            d.path().join("track.wav"),
            hound::WavSpec {
                channels: 1,
                sample_rate: 48000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )?;
        for _ in 0..48049 {
            wav.write_sample(0i16)?;
        }
        wav.finalize()?;
        let mut args = json!({"rate":[30000,1001],"clips":[{"still":"card.png"}],
            "audio":{"path":"track.wav","fade_out_ms":25},"hold_until_audio_end":true});
        let compile = |a: &serde_json::Value| from_value::<Conform>(a.clone())?.timeline(&p);
        let cut = compile(&args)?;
        assert_eq!(cut.end(), 31);
        assert_eq!(cut.clips[0].source_at(30)?, 0);
        assert_eq!(cut.stems[0].samples, 48049);
        assert_eq!(cut.stems[0].fade_out, 1200);
        args["audio"]["trim_end"] = json!(1.001);
        assert_eq!(compile(&args)?.end(), 30);
        args["audio"]["trim_start"] = json!(1.001);
        assert!(compile(&args).is_err());
        args["audio"] = json!({"path":"track.wav","pad_to_video":false});
        assert!(compile(&args).is_err());
        args["audio"] = serde_json::Value::Null;
        assert!(compile(&args).is_err());
        Ok(())
    }

    #[test]
    fn ordered_take_seals_signed_source_events_and_pins_duplicates() -> Result<()> {
        let d = tempfile::tempdir()?;
        let p = Project::open(d.path())?;
        for (name, grey) in [("x.png", 120), ("y.png", 220)] {
            RgbImage::from_pixel(16, 16, Rgb([grey; 3])).save(d.path().join(name))?;
        }
        let mut doc = json!({"schema":"baku.edit/1","rate":[24,1],"canvas":[16,16],
            "shots":{"s":{"pick":"a","takes":{"a":{"available":[-2,1],
                "events":[{"id":"hit","kind":"impact","source_frame":-1}],
                "source":{"kind":"png","images":["y.png","x.png","y.png"]}}}}},
            "clips":[{"id":"c","shot":"s","at":[0,3],"source_in":-2}]});
        let images = &mut doc["shots"]["s"]["takes"]["a"]["source"]["images"];
        let valid = images.take();
        *images = json!(["x.png"]);
        assert!(p.init(from_value(doc.clone())?).is_err());
        doc["shots"]["s"]["takes"]["a"]["source"]["images"] = valid;
        p.init(from_value(doc)?)?;
        let t = p.snapshot()?;
        let take = t.selected("s")?;
        let frames = p.take_frames(take, [-2, 1])?;
        assert_eq!(frames[0].blob, frames[2].blob);
        assert_ne!(frames[0].blob, frames[1].blob);
        assert_eq!(t.resolve_events(None)?[0].sample, 2000);

        // The same numbered delivery must keep the legacy take identity.
        fs::create_dir(d.path().join("legacy"))?;
        for (f, name) in (-2..1).zip(["y.png", "x.png", "y.png"]) {
            fs::copy(
                d.path().join(name),
                d.path().join(format!("legacy/frame_{f:04}.png")),
            )?;
        }
        let mut legacy = take.clone();
        legacy.source = Source::Frames {
            directory: "legacy".into(),
            hashes: vec![],
        };
        p.seal_reel(t.canvas, &mut legacy)?;
        assert_eq!(legacy.digest()?, take.digest()?);
        fs::remove_file(d.path().join("y.png"))?;
        p.check_blob(&frames[0].blob)?;
        Ok(())
    }
}
