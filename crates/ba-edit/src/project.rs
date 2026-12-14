//! One portable, revision-checked project, including the bin, registered
//! scenes, shared shots, named arrangements, looks and sound settings.
use crate::{blob::content_id, mix::Stem, time::Beat, *};
use anyhow::{Context, Result, bail, ensure};
use ba_frames::json;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    path::{Component, Path, PathBuf},
};

pub const PROJECT_SCHEMA: &str = "baku.project/1";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
pub enum Op {
    #[serde(rename = "scene.set")]
    Scene {
        id: String,
        path: String,
        scene: String,
        camera: String,
        available: [i32; 2],
        #[serde(default)]
        settings: RenderSettings,
        #[serde(default)]
        dependencies: Vec<String>,
    },
    #[serde(rename = "media.set")]
    Media {
        id: String,
        kind: MediaKind,
        path: String,
    },
    #[serde(rename = "timeline.add")]
    TimelineAdd {
        id: String,
        copy_from: Option<String>,
    },
    #[serde(rename = "timeline.select")]
    Select { id: String },
    #[serde(rename = "timeline.remove")]
    RemoveTimeline { id: String },
    #[serde(rename = "take.add")]
    Add {
        shot: String,
        take: String,
        media: Take,
    },
    #[serde(rename = "take.pick")]
    Pick { shot: String, take: String },
    #[serde(rename = "clip.set")]
    Clip { clip: Clip },
    #[serde(rename = "clip.remove")]
    Remove { clip: String },
    #[serde(rename = "slip")]
    Slip { clip: String, delta: i32 },
    #[serde(rename = "roll")]
    Roll { right: String, delta: i32 },
    #[serde(rename = "beatcut")]
    BeatCut { right: String, beat: String },
    #[serde(rename = "beat.set")]
    Beats { beats: Vec<Beat> },
    #[serde(rename = "beat_grid")]
    Grid {
        start: i64,
        bpm: [u32; 2],
        beats_per_bar: u32,
        count: u32,
    },
    #[serde(rename = "chapter.set")]
    Chapters { chapters: Vec<Chapter> },
    #[serde(rename = "stem.set")]
    Stem { stem: Stem },
    #[serde(rename = "stem.remove")]
    RemoveStem { stem: String },
    #[serde(rename = "audio.set")]
    Gain { stem: String, gain_ratio: [u32; 2] },
    #[serde(rename = "grade.set")]
    Grade { grade: Grade },
    #[serde(rename = "mastering.set")]
    Mastering { mastering: Mastering },
    #[serde(rename = "note.add")]
    Note {
        id: String,
        record_frame: u32,
        text: String,
    },
    #[serde(rename = "profiles.set")]
    Profiles { profiles: Vec<Profile> },
}

pub(crate) fn change(t: &mut Timeline, op: Op) -> Result<()> {
    match op {
        Op::Grade { grade } => t.grade = grade,
        Op::Mastering { mastering } => t.mastering = mastering,
        Op::Grid {
            start,
            bpm,
            beats_per_bar,
            count,
        } => t.beats = time::beat_grid(start, bpm, beats_per_bar, count)?,
        Op::Clip { clip } => {
            t.clips.retain(|c| c.id != clip.id);
            t.clips.push(clip);
            t.clips.sort_by_key(|c| c.at[0]);
        }
        Op::Remove { clip } => {
            let i = position(t, &clip)?;
            t.clips.remove(i);
        }
        Op::Slip { clip, delta } => {
            let i = position(t, &clip)?;
            let c = &mut t.clips[i];
            c.source_in = c.source_in.checked_add(delta).context("slip overflow")?;
            for k in &mut c.ramp {
                k[1] = k[1].checked_add(delta).context("slip overflow")?;
            }
        }
        Op::Roll { right, delta } => {
            let i = position(t, &right)?;
            roll(t, i, delta)?;
        }
        Op::BeatCut { right, beat } => {
            let i = position(t, &right)?;
            let b = t
                .beats
                .iter()
                .find(|b| b.id == beat)
                .context("unknown beat")?;
            let frame = t.rate.nearest_frame(b.sample)?;
            let delta = frame
                .checked_sub(i64::from(t.clips[i].at[0]))
                .context("beat out of range")?;
            roll(t, i, delta.try_into()?)?;
            t.clips[i].beat = Some(beat);
        }
        Op::Beats { beats } => t.beats = beats,
        Op::Chapters { chapters } => t.chapters = chapters,
        Op::Stem { stem } => {
            t.stems.retain(|s| s.id != stem.id);
            t.stems.push(stem);
            t.stems.sort_by(|a, b| a.id.cmp(&b.id));
        }
        Op::RemoveStem { stem } => {
            let i = t
                .stems
                .iter()
                .position(|s| s.id == stem)
                .context("unknown stem")?;
            t.stems.remove(i);
        }
        Op::Gain { stem, gain_ratio } => {
            t.stems
                .iter_mut()
                .find(|s| s.id == stem)
                .context("unknown stem")?
                .gain_ratio = gain_ratio
        }
        Op::Profiles { profiles } => t.profiles = profiles,
        _ => bail!("not a timeline operation"),
    }
    Ok(())
}

fn position(t: &Timeline, id: &str) -> Result<usize> {
    t.clips
        .iter()
        .position(|c| c.id == id)
        .with_context(|| format!("unknown clip {id}"))
}

fn roll(t: &mut Timeline, i: usize, delta: i32) -> Result<()> {
    ensure!(
        i > 0 && t.clips[i].ramp.is_empty() && t.clips[i - 1].ramp.is_empty(),
        "roll needs two adjacent unretimed clips"
    );
    let cut = t.clips[i].at[0]
        .checked_add_signed(delta)
        .context("roll overflow")?;
    t.clips[i - 1].at[1] = cut;
    t.clips[i].at[0] = cut;
    t.clips[i].source_in = t.clips[i]
        .source_in
        .checked_add(delta)
        .context("roll overflow")?;
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Revision {
    pub revision: u64,
    pub root: String,
    pub op_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Delta {
    #[serde(flatten)]
    pub committed: Revision,
    pub previous: Option<String>,
    pub action: String,
    pub target: Option<u64>,
    pub ops: Vec<Op>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Summary {
    pub schema: String,
    pub revision: u64,
    pub root: String,
    pub catalog: Catalog,
    pub undo: Option<u64>,
    pub redo: Option<u64>,
    pub snapshots: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapshotDiff {
    pub from: u64,
    pub to: u64,
    pub active: [String; 2],
    pub scenes: Vec<String>,
    pub media: Vec<String>,
    pub shots: Vec<String>,
    pub timelines: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    before: Option<String>,
    request: String,
    head: Summary,
    delta: Delta,
}

#[derive(Serialize)]
enum Action {
    Apply(Vec<Op>),
    Conform(Catalog),
    Undo,
    Redo,
    Save(String),
    Restore(String),
}

#[derive(Clone, Debug)]
pub struct Project {
    pub(crate) root: PathBuf,
    pub(crate) state: PathBuf,
    pub(crate) store: ba_frames::Store,
}

pub(crate) fn load<T: DeserializeOwned>(file: &Path) -> Result<T> {
    Ok(serde_json::from_reader(std::io::BufReader::new(
        File::open(file).with_context(|| format!("cannot open {}", file.display()))?,
    ))?)
}

impl Project {
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let path = dir.as_ref();
        let root = if path.file_name().is_some_and(|s| s == "project.json") && !path.is_dir() {
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
                .canonicalize()?
        } else {
            path.canonicalize()?
        };
        ensure!(root.is_dir(), "expected project directory");
        let state = root.join(".baku-edit");
        let store = ba_frames::Store::from_env()
            .unwrap_or_else(|| ba_frames::Store::new(state.join("source")));
        let project = Self { root, state, store };
        project.check_layout()?;
        Ok(project)
    }
    pub fn with_store(mut self, store: ba_frames::Store) -> Self {
        self.store = store;
        self
    }
    pub fn directory(&self) -> &Path {
        &self.root
    }
    /// Persistent project state must move with the project. Unlike an import
    /// hint, a journal component cannot be an alias (even a dangling one).
    pub(crate) fn local(&self, path: PathBuf) -> Result<PathBuf> {
        let mut at = self.root.clone();
        for part in path.strip_prefix(&self.root)?.components() {
            let Component::Normal(component) = part else {
                bail!("invalid project component")
            };
            at.push(component);
            let metadata = match fs::symlink_metadata(&at) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                Err(e) => return Err(e.into()),
            };
            #[cfg(windows)]
            let linked = {
                use std::os::windows::fs::MetadataExt;
                // Also covers directory junctions.
                metadata.file_attributes() & 0x400 != 0
            };
            #[cfg(not(windows))]
            let linked = metadata.file_type().is_symlink();
            ensure!(!linked, "project state must be local: {}", at.display());
        }
        Ok(path)
    }
    fn check_layout(&self) -> Result<()> {
        for name in [
            ".baku-edit/lock",
            "masters",
            "media",
            "project.json",
            "history/prepared.json",
            "history/revisions",
            "history/operations",
            "history/timelines",
            "history/shots",
            "history/scenes",
            "history/media",
            "history/reels",
        ] {
            self.local(self.root.join(name))?;
        }
        Ok(())
    }
    pub(crate) fn media(&self, hint: &str) -> Result<PathBuf> {
        ensure!(
            !hint.is_empty()
                && !hint.contains(['\\', ':'])
                && Path::new(hint)
                    .components()
                    .all(|c| matches!(c, Component::Normal(_))),
            "expected project-relative media path"
        );
        let file = self
            .root
            .join(hint)
            .canonicalize()
            .with_context(|| format!("missing media {hint}"))?;
        ensure!(file.starts_with(&self.root), "media outside project");
        Ok(file)
    }

    fn document(&self) -> PathBuf {
        self.root.join("project.json")
    }
    fn revision_file(&self, r: u64) -> Result<PathBuf> {
        self.local(self.root.join(format!("history/revisions/{r}.json")))
    }
    fn replay(&self, id: &str) -> Result<PathBuf> {
        self.local(
            self.root
                .join("history/operations")
                .join(blake3::hash(id.as_bytes()).to_hex().as_str()),
        )
    }
    fn pending(&self) -> PathBuf {
        self.root.join("history/prepared.json")
    }

    fn record(&self, revision: u64) -> Result<Record> {
        let record: Record = load(&self.revision_file(revision)?)?;
        ensure!(
            record.head.revision == revision
                && record.head.schema == PROJECT_SCHEMA
                && record.delta.committed.revision == revision
                && record.delta.committed.root == record.head.root
                && record.head.root == content_id(&record.head.catalog)?,
            "damaged history record {revision}"
        );
        Ok(record)
    }

    fn finish(&self, d: &Record) -> Result<()> {
        let rev = &d.delta.committed;
        let file = self.revision_file(rev.revision)?;
        let parent = file.parent().unwrap();
        fs::create_dir_all(parent)?;
        // Linking the synced prepare is an atomic no-replace install. If a
        // crash interrupted finish, tolerate only this exact same record.
        if let Err(e) = fs::hard_link(self.pending(), &file) {
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(e.into());
            }
            ensure!(
                fs::read(&file)? == fs::read(self.pending())?,
                "committed revision collision"
            );
        }
        ba_frames::sync_dir(parent)?;
        if rev.revision > 0 {
            let replay = self.replay(&rev.op_id)?;
            if replay.try_exists()? {
                ensure!(
                    load::<u64>(&replay)? == rev.revision,
                    "operation index collision"
                );
            } else {
                json(&replay, &rev.revision)?;
            }
        }
        fs::remove_file(self.pending())?;
        ba_frames::sync_dir(&self.root.join("history"))
    }

    /// The single replacement of project.json is the commit point. A crash
    /// either leaves the old head or installs the exact prepared head.
    fn lease(&self) -> Result<File> {
        let lock = ba_frames::lock(&self.local(self.state.join("lock"))?)?;
        // A handle can outlive a relocation, or wait for another writer.
        // Recheck journal paths with the lease held, before recovery.
        self.check_layout()?;
        if self.pending().try_exists()? {
            let record: Record = load(&self.pending())?;
            let head = if self.document().try_exists()? {
                Some(load::<Summary>(&self.document())?)
            } else {
                None
            };
            if head.as_ref() == Some(&record.head) {
                self.finish(&record)?;
            } else if head.as_ref().map(content_id).transpose()? == record.before {
                fs::remove_file(self.pending())?;
            } else {
                bail!("project changed during interrupted commit");
            }
        }
        Ok(lock)
    }

    fn read_locked(&self) -> Result<Summary> {
        let mut head: Summary = load(&self.document())?;
        ensure!(
            head == self.record(head.revision)?.head,
            "project modified outside revision authority"
        );
        // A copied older, *valid* head is still not the tip. Follow only
        // contiguous, hash-checked predecessor links. A deliberate branch
        // is an undo/restore at the tip and receives a new revision.
        let saved = head.revision;
        while let Some(next) = head.revision.checked_add(1)
            && self.revision_file(next)?.try_exists()?
        {
            let step = self.record(next)?;
            ensure!(
                step.before == Some(content_id(&head)?)
                    && step.delta.previous.as_ref() == Some(&head.root),
                "disconnected project history at {next}"
            );
            head = step.head;
        }
        if saved != head.revision {
            json(&self.document(), &head)?;
        }
        Ok(head)
    }
    pub fn summary(&self) -> Result<Summary> {
        let _lease = self.lease()?;
        self.read_locked()
    }
    pub fn catalog(&self) -> Result<Catalog> {
        Ok(self.summary()?.catalog)
    }
    pub fn snapshot(&self) -> Result<Timeline> {
        let h = self.summary()?;
        self.resolve(&h.catalog, &h.catalog.active, h.revision)
    }
    pub fn timeline(&self, id: &str) -> Result<Timeline> {
        let h = self.summary()?;
        self.resolve(&h.catalog, id, h.revision)
    }
    pub fn at_revision(&self, revision: u64) -> Result<Summary> {
        let _lease = self.lease()?;
        ensure!(revision <= self.read_locked()?.revision, "future revision");
        Ok(self.record(revision)?.head)
    }

    pub fn init(&self, t: Timeline) -> Result<Revision> {
        self.initialize(t, "init")
    }

    /// A conform owns a complete cut. Never replace a hand-edited catalog.
    /// Re-reading identical files leaves history alone; a changed cut is an
    /// explicit revision-checked, undoable replacement.
    pub(crate) fn conform(&self, t: Timeline, expected: Option<u64>) -> Result<u64> {
        if !self.document().try_exists()? {
            ensure!(expected.is_none(), "new conform takes no revision");
            return Ok(self.initialize(t, "conform")?.revision);
        }
        let head = self.summary()?;
        ensure!(
            expected.is_none_or(|rev| rev == head.revision),
            "REV_CONFLICT: current {}",
            head.revision
        );
        let catalog = self.initial(t)?;
        if catalog == head.catalog {
            return Ok(head.revision);
        }
        ensure!(
            self.record(head.revision)?.delta.action == "conform",
            "use apply for edited projects or conform into a new project"
        );
        ensure!(
            expected.is_some(),
            "changed conform: pass --rev {} to replace the cut",
            head.revision
        );
        let id = format!("conform:{}:{}", head.revision, content_id(&catalog)?);
        Ok(self
            .transact(head.revision, &id, Action::Conform(catalog))?
            .revision)
    }

    fn initialize(&self, t: Timeline, action: &str) -> Result<Revision> {
        let _lease = self.lease()?;
        ensure!(
            !self.document().try_exists()? && !self.revision_file(0)?.try_exists()?,
            "project already initialized"
        );
        ensure!(t.revision == 0, "new project revision must be 0");
        let catalog = self.initial(t)?;
        let head = Summary {
            schema: PROJECT_SCHEMA.into(),
            revision: 0,
            root: content_id(&catalog)?,
            catalog,
            undo: None,
            redo: None,
            snapshots: BTreeMap::new(),
        };
        let committed = Revision {
            revision: 0,
            root: head.root.clone(),
            op_id: String::new(),
        };
        self.commit(Record {
            head,
            before: None,
            request: String::new(),
            delta: Delta {
                committed,
                previous: None,
                action: action.into(),
                target: None,
                ops: vec![],
            },
        })
    }

    fn commit(&self, record: Record) -> Result<Revision> {
        ensure!(
            !self.revision_file(record.head.revision)?.try_exists()?,
            "revision already committed"
        );
        json(&self.pending(), &record)?;
        json(&self.document(), &record.head)?;
        self.finish(&record)?;
        Ok(record.delta.committed)
    }

    pub fn apply(&self, expected_revision: u64, op_id: &str, ops: Vec<Op>) -> Result<Revision> {
        ensure!(!ops.is_empty(), "empty batch");
        self.transact(expected_revision, op_id, Action::Apply(ops))
    }
    pub fn undo(&self, expected_revision: u64, op_id: &str) -> Result<Revision> {
        self.transact(expected_revision, op_id, Action::Undo)
    }
    pub fn redo(&self, expected_revision: u64, op_id: &str) -> Result<Revision> {
        self.transact(expected_revision, op_id, Action::Redo)
    }
    pub fn snapshot_save(
        &self,
        expected_revision: u64,
        op_id: &str,
        name: &str,
    ) -> Result<Revision> {
        self.transact(expected_revision, op_id, Action::Save(name.into()))
    }
    pub fn snapshot_restore(
        &self,
        expected_revision: u64,
        op_id: &str,
        name: &str,
    ) -> Result<Revision> {
        self.transact(expected_revision, op_id, Action::Restore(name.into()))
    }

    fn replayed(&self, id: &str, request: &str, tip: u64) -> Result<Option<Revision>> {
        let replay = self.replay(id)?;
        if !replay.try_exists()? {
            return Ok(None);
        }
        let revision = load(&replay)?;
        ensure!(revision <= tip, "operation beyond committed history");
        let old = self.record(revision)?;
        ensure!(
            old.delta.committed.op_id == id && old.request == request,
            "idempotency key reused with different request"
        );
        Ok(Some(old.delta.committed))
    }

    /// Each history entry links two persistent stacks. Undo/redo are new
    /// revisions, not a mutable cursor. A bookmark doesn't consume a Cmd+Z
    /// or discard redo. Restoring one is a normal, undoable branch edit.
    fn transact(&self, expected: u64, id: &str, action: Action) -> Result<Revision> {
        catalog::valid_id(id)?;
        let request = content_id(&(expected, id, &action))?;
        let mut lease = self.lease()?;
        let base = self.read_locked()?;
        if let Some(receipt) = self.replayed(id, &request, base.revision)? {
            return Ok(receipt);
        }
        ensure!(
            base.revision == expected,
            "REV_CONFLICT: expected {expected}, current {}",
            base.revision
        );
        let mut head = base.clone();
        head.revision = expected.checked_add(1).context("revision overflow")?;
        let mut target = None;
        let mut ops = Vec::new();
        let name = match action {
            Action::Apply(mut batch) => {
                // Blob and page construction is immutable. Let other editors
                // read or commit during a large ingest, then check both
                // idempotency and the exact base again before publishing.
                drop(lease);
                head.catalog = self.edit(&base.catalog, head.revision, &mut batch)?;
                lease = self.lease()?;
                let now = self.read_locked()?;
                if let Some(receipt) = self.replayed(id, &request, now.revision)? {
                    return Ok(receipt);
                }
                ensure!(
                    base == now,
                    "REV_CONFLICT: expected {expected}, current {}",
                    now.revision
                );
                head.undo = Some(expected);
                head.redo = None;
                ops = batch;
                "apply"
            }
            Action::Conform(catalog) => {
                head.catalog = catalog;
                head.undo = Some(expected);
                head.redo = None;
                "conform"
            }
            Action::Undo => {
                let dest = self.record(base.undo.context("nothing to undo")?)?.head;
                target = Some(dest.revision);
                head.catalog = dest.catalog;
                head.undo = dest.undo;
                head.redo = Some(expected);
                "undo"
            }
            Action::Redo => {
                let dest = self.record(base.redo.context("nothing to redo")?)?.head;
                target = Some(dest.revision);
                head.catalog = dest.catalog;
                head.redo = dest.redo;
                head.undo = Some(expected);
                "redo"
            }
            Action::Save(label) => {
                catalog::valid_id(&label)?;
                ensure!(
                    head.snapshots.insert(label, expected).is_none(),
                    "snapshot already exists"
                );
                target = Some(expected);
                "snapshot.save"
            }
            Action::Restore(label) => {
                let saved = *base.snapshots.get(&label).context("unknown snapshot")?;
                target = Some(saved);
                head.catalog = self.record(saved)?.head.catalog;
                head.undo = Some(expected);
                head.redo = None;
                "snapshot.restore"
            }
        };
        head.root = content_id(&head.catalog)?;
        let delta = Delta {
            committed: Revision {
                revision: head.revision,
                root: head.root.clone(),
                op_id: id.to_owned(),
            },
            previous: Some(base.root.clone()),
            action: name.into(),
            target,
            ops,
        };
        let result = self.commit(Record {
            before: Some(content_id(&base)?),
            request,
            head,
            delta,
        });
        drop(lease);
        result
    }

    pub fn snapshot_diff(&self, name: &str, other: Option<&str>) -> Result<SnapshotDiff> {
        let current = self.summary()?;
        let lookup = |id: &str| -> Result<Summary> {
            Ok(self
                .record(*current.snapshots.get(id).context("unknown snapshot")?)?
                .head)
        };
        let a = lookup(name)?;
        let b = match other {
            Some(name) => lookup(name)?,
            None => current,
        };
        let (x, y) = (&a.catalog, &b.catalog);
        let changed = |a: &Pages, b: &Pages| -> BTreeSet<String> {
            a.keys()
                .chain(b.keys())
                .filter(|k| a.get(*k) != b.get(*k))
                .cloned()
                .collect()
        };
        let timelines = changed(&x.timelines, &y.timelines);
        let mut shots = changed(&x.shots, &y.shots);
        for name in &timelines {
            if let (Some(l), Some(r)) = (x.timelines.get(name), y.timelines.get(name)) {
                let before: Timeline = self.get_page("timelines", l)?;
                let after: Timeline = self.get_page("timelines", r)?;
                shots.extend(changed(&before.picks, &after.picks));
            }
        }
        Ok(SnapshotDiff {
            from: a.revision,
            to: b.revision,
            active: [x.active.clone(), y.active.clone()],
            scenes: changed(&x.scenes, &y.scenes).into_iter().collect(),
            media: changed(&x.media, &y.media).into_iter().collect(),
            shots: shots.into_iter().collect(),
            timelines: timelines.into_iter().collect(),
        })
    }

    pub(crate) fn promote(&self, t: &Timeline, f: impl FnOnce() -> Result<()>) -> Result<()> {
        let _lease = self.lease()?;
        let head = self.read_locked()?;
        ensure!(
            head.revision == t.revision,
            "REV_CONFLICT: superseded build"
        );
        f()
    }

    pub fn deltas(&self, after: u64, limit: usize) -> Result<Vec<Delta>> {
        let last = self.summary()?.revision;
        ensure!(
            after <= last && (1..=256).contains(&limit),
            "invalid delta cursor or limit"
        );
        (after..last)
            .take(limit)
            .map(|rev| Ok(self.record(rev + 1)?.delta))
            .collect()
    }
}
