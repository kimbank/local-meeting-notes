use crate::{Result, INTERRUPTED};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::{
    fs::{self, File},
    io::{BufReader, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const SELECT: &str =
    "SELECT id, title, created_at, original, duration, meetings.status, meetings.error, segments,
    speaker_runs.status, speaker_runs.error, speaker_runs.labels, meetings.note
    FROM meetings LEFT JOIN speaker_runs ON speaker_runs.meeting_id=meetings.id";
const WHISPER: &str = "ggml-large-v3-turbo-q5_0.bin";
const SEGMENTATION: &str = "segmentation.onnx";
const EMBEDDING: &str = "embedding.onnx";

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Meeting {
    pub id: String,
    pub title: String,
    pub note: String,
    pub created_at: u64,
    pub original: String,
    pub duration: f64,
    pub status: String,
    pub error: Option<String>,
    pub segments: Vec<Segment>,
    pub diarization: Diarization,
}

#[derive(Clone, Default, Serialize)]
pub struct Diarization {
    pub status: Option<String>,
    pub error: Option<String>,
    #[serde(rename = "needsReview")]
    pub needs_review: bool,
    pub labels: SpeakerLabels,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct SpeakerLabels {
    pub speakers: BTreeMap<u32, String>,
    pub assignments: BTreeMap<usize, u32>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub linked_segments: BTreeSet<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_speaker: Option<u32>,
    #[serde(default)]
    pub manually_edited: bool,
}

impl SpeakerLabels {
    pub(crate) fn assign_remaining_segments(&mut self, segments: &[Segment]) -> Result<()> {
        let mut preceding = None;
        for segment in segments {
            if let Some(&id) = self.assignments.get(&segment.id) {
                preceding = Some(id);
                continue;
            }
            let id = match preceding {
                Some(id) => id,
                None => {
                    let id = self
                        .speakers
                        .keys()
                        .next_back()
                        .copied()
                        .unwrap_or(0)
                        .checked_add(1)
                        .ok_or("새 참여자를 추가할 수 없습니다.")?;
                    self.speakers.insert(id, default_speaker_name(id));
                    self.fallback_speaker = Some(id);
                    preceding = Some(id);
                    id
                }
            };
            self.assignments.insert(segment.id, id);
            self.linked_segments.insert(segment.id);
        }
        Ok(())
    }

    fn needs_review(&self) -> bool {
        !self.manually_edited
            && self.speakers.len()
                - usize::from(
                    self.fallback_speaker
                        .is_some_and(|id| self.speakers.contains_key(&id)),
                )
                > crate::diarization::MAX_AUTO_SPEAKERS
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeakerScope {
    Turn,
    Following,
    All,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpeakerTarget {
    Existing { id: u32 },
    New { name: String },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerChange {
    first_segment: usize,
    last_segment: usize,
    source: Option<u32>,
    scope: SpeakerScope,
    target: SpeakerTarget,
}

pub struct SpeakerModels {
    pub segmentation: PathBuf,
    pub embedding: PathBuf,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Segment {
    pub id: usize,
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Deserialize)]
pub struct TranscriptEdit {
    id: usize,
    original: String,
    text: String,
}

#[derive(Deserialize)]
pub struct TitleEdit {
    original: String,
    text: String,
}

#[derive(Deserialize)]
struct Manifest {
    version: u32,
    sha256: std::collections::HashMap<String, String>,
}

pub struct Models {
    pub whisper: PathBuf,
}

pub struct Store {
    root: PathBuf,
    bundled_models: Option<PathBuf>,
}

impl Store {
    pub fn new(root: PathBuf) -> Result<Self> {
        fs::create_dir_all(root.join("meetings"))?;
        fs::create_dir_all(root.join("models"))?;
        let store = Self {
            root,
            bundled_models: None,
        };
        let mut db = store.connect()?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS meetings (
                id TEXT PRIMARY KEY, title TEXT NOT NULL, created_at INTEGER NOT NULL,
                original TEXT NOT NULL, duration REAL NOT NULL DEFAULT 0, status TEXT NOT NULL,
                error TEXT, segments TEXT NOT NULL DEFAULT '[]'
             );
             CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS pending_audio_deletes (id TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS speaker_runs (
                meeting_id TEXT PRIMARY KEY, status TEXT NOT NULL, error TEXT,
                labels TEXT NOT NULL DEFAULT '{\"speakers\":{},\"assignments\":{}}'
             );",
        )?;
        let schema = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let has_note: bool = schema.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('meetings') WHERE name='note')",
            [],
            |row| row.get(0),
        )?;
        if !has_note {
            schema.execute(
                "ALTER TABLE meetings ADD COLUMN note TEXT NOT NULL DEFAULT ''",
                [],
            )?;
        }
        schema.commit()?;
        // Earlier versions saved the transcript before generating a separate summary.
        db.execute(
            "UPDATE meetings SET status='ready', error=NULL WHERE status='summarizing' OR
             (status IN ('queued','transcribing') AND segments != '[]')",
            [],
        )?;
        db.execute(
            "UPDATE meetings SET status='failed', error=?1 WHERE status IN ('recording','queued','transcribing')",
            [INTERRUPTED],
        )?;
        db.execute("UPDATE speaker_runs SET status='failed', error=?1 WHERE status IN ('queued','running')", [INTERRUPTED])?;
        Self::migrate_participant_assignments(&mut db)?;
        let pending = {
            let mut query = db.prepare("SELECT id FROM pending_audio_deletes")?;
            let ids = query.query_map([], |row| row.get::<_, String>(0))?;
            ids.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for id in pending {
            if let Err(error) = store.remove_meeting_audio(&id) {
                eprintln!("Could not finish removing meeting audio: {error}");
            }
        }
        Ok(store)
    }

    fn migrate_participant_assignments(db: &mut Connection) -> Result<()> {
        const KEY: &str = "participant_assignments_v3";
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let already_migrated: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE key=?1)",
            [KEY],
            |row| row.get(0),
        )?;
        if !already_migrated {
            let meetings = {
                let mut query = tx.prepare(&format!(
                    "{SELECT} WHERE meetings.status='ready' AND
                     (speaker_runs.status IS NULL OR speaker_runs.status IN ('ready','failed'))"
                ))?;
                let rows = query.query_map([], read_meeting)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for mut meeting in meetings {
                let labels = &mut meeting.diarization.labels;
                if labels.needs_review() {
                    continue;
                }
                let count = labels.assignments.len();
                labels.assign_remaining_segments(&meeting.segments)?;
                if count != labels.assignments.len() {
                    tx.execute(
                        "INSERT INTO speaker_runs(meeting_id,status,labels) VALUES(?1,'ready',?2)
                         ON CONFLICT(meeting_id) DO UPDATE SET labels=excluded.labels",
                        params![meeting.id, serde_json::to_string(labels)?],
                    )?;
                }
            }
            tx.execute("INSERT INTO settings (key,value) VALUES (?1,'done')", [KEY])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn with_bundled_models(mut self, directory: PathBuf) -> Self {
        self.bundled_models = Some(directory);
        self
    }

    fn connect(&self) -> Result<Connection> {
        let db = Connection::open(self.root.join("meetings.sqlite"))?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(db)
    }

    pub fn list(&self) -> Result<Vec<Meeting>> {
        let db = self.connect()?;
        let mut query = db.prepare(&format!(
            "{SELECT} ORDER BY created_at DESC, meetings.rowid DESC"
        ))?;
        let meetings = query
            .query_map([], read_meeting)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(meetings)
    }

    pub fn copyable_audio(&self, id: &str) -> Result<String> {
        let original: Option<String> = self
            .connect()?
            .query_row(
                "SELECT original FROM meetings WHERE id=?1 AND status != 'recording'",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        original
            .filter(|path| Path::new(path).is_file())
            .ok_or_else(|| "복사할 녹음 파일을 찾을 수 없습니다.".into())
    }

    pub fn save_note(&self, id: &str, note: &str) -> Result<()> {
        let updated = self
            .connect()?
            .execute("UPDATE meetings SET note=?2 WHERE id=?1", params![id, note])?;
        if updated == 0 {
            return Err("메모를 저장할 회의를 찾을 수 없습니다.".into());
        }
        Ok(())
    }

    pub fn delete_meeting(&self, id: &str, stopped_local_recording: bool) -> Result<()> {
        Uuid::parse_str(id)?;
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let removed = tx.execute(
            "DELETE FROM meetings WHERE id=?1 AND status != 'transcribing'
             AND (status != 'recording' OR ?2)
             AND NOT EXISTS (
                SELECT 1 FROM speaker_runs WHERE meeting_id=?1 AND status='running'
             )",
            params![id, stopped_local_recording],
        )?;
        if removed == 0 {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM meetings WHERE id=?1)",
                [id],
                |row| row.get(0),
            )?;
            if exists {
                return Err("녹음이나 처리가 끝난 후 삭제해 주세요.".into());
            }
        } else {
            tx.execute("DELETE FROM speaker_runs WHERE meeting_id=?1", [id])?;
            tx.execute("INSERT INTO pending_audio_deletes(id) VALUES(?1)", [id])?;
        }
        let pending: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pending_audio_deletes WHERE id=?1)",
            [id],
            |row| row.get(0),
        )?;
        tx.commit()?;
        if pending {
            self.remove_meeting_audio(id).map_err(|error| {
                eprintln!("Could not remove meeting audio: {error}");
                "회의 기록은 삭제됐지만 음성 파일을 지우지 못했습니다. 앱을 다시 열면 삭제를 재시도합니다."
            })?;
        }
        Ok(())
    }

    fn remove_meeting_audio(&self, id: &str) -> Result<()> {
        Uuid::parse_str(id)?;
        match fs::remove_dir_all(self.root.join("meetings").join(id)) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
        self.connect()?
            .execute("DELETE FROM pending_audio_deletes WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn import_audio(&self, source: &Path, status: &str) -> Result<Meeting> {
        let extension = source
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !matches!(extension.as_str(), "m4a" | "mp3" | "wav") || !source.is_file() {
            return Err("m4a, mp3 또는 wav 녹음 파일을 선택해 주세요.".into());
        }
        let id = Uuid::new_v4().to_string();
        let title = source
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("녹음")
            .to_owned();
        let created_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        let parent = self.root.join("meetings");
        let staged = tempfile::tempdir_in(&parent)?;
        let file = format!("original.{extension}");
        fs::copy(source, staged.path().join(&file))?;
        let directory = parent.join(&id);
        let original = directory
            .join(file)
            .to_str()
            .ok_or("오디오 경로를 읽을 수 없습니다.")?
            .to_owned();
        fs::rename(staged.path(), &directory)?;
        let insert = self.connect().and_then(|db| {
            db.execute(
                "INSERT INTO meetings(id,title,created_at,original,status) VALUES(?1,?2,?3,?4,?5)",
                params![id, title, created_at, original, status],
            )?;
            Ok(())
        });
        if let Err(error) = insert {
            let _ = fs::remove_dir_all(directory);
            return Err(error);
        }
        Ok(Meeting {
            id,
            title,
            note: String::new(),
            created_at,
            original,
            duration: 0.0,
            status: status.to_owned(),
            error: None,
            segments: vec![],
            diarization: Diarization::default(),
        })
    }

    pub fn create_recording(&self, title: &str) -> Result<Meeting> {
        let title: String = title.trim().chars().take(70).collect();
        let id = Uuid::new_v4().to_string();
        let created_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        let directory = self.root.join("meetings").join(&id);
        let original = directory
            .join("original.wav")
            .into_os_string()
            .into_string()
            .map_err(|_| "오디오 경로를 읽을 수 없습니다.")?;
        fs::create_dir(&directory)?;
        let inserted = self.connect().and_then(|db| {
            db.execute("INSERT INTO meetings(id,title,created_at,original,status) VALUES (?1,?2,?3,?4,'recording')",
                params![id, if title.is_empty() { "새 녹음" } else { &title }, created_at, original])?;
            Ok(())
        });
        if let Err(error) = inserted {
            let _ = fs::remove_dir(&directory);
            return Err(error);
        }
        Ok(Meeting {
            id,
            title: if title.is_empty() {
                "새 녹음".to_owned()
            } else {
                title
            },
            note: String::new(),
            created_at,
            original,
            duration: 0.0,
            status: "recording".into(),
            error: None,
            segments: vec![],
            diarization: Diarization::default(),
        })
    }

    pub fn discard_unstarted_recording(&self, meeting: &Meeting) -> Result<()> {
        self.connect()?.execute(
            "DELETE FROM meetings WHERE id=?1 AND status='recording'",
            [&meeting.id],
        )?;
        let _ = fs::remove_file(&meeting.original);
        let _ = fs::remove_dir(self.root.join("meetings").join(&meeting.id));
        Ok(())
    }

    pub fn finish_recording(&self, id: &str, duration: f64, status: &str) -> Result<Meeting> {
        let mut db = self.connect()?;
        let tx = db.transaction()?;
        let updated = tx.execute(
            "UPDATE meetings SET duration=?2,status=?3 WHERE id=?1 AND status='recording'",
            params![id, duration, status],
        )?;
        if updated == 0 {
            return Err("저장할 녹음 항목을 찾을 수 없습니다.".into());
        }
        let meeting = tx.query_row(&format!("{SELECT} WHERE id=?1"), [id], read_meeting)?;
        tx.commit()?;
        Ok(meeting)
    }

    pub fn queue(&self, id: &str) -> Result<Option<Meeting>> {
        let mut db = self.connect()?;
        let tx = db.transaction()?;
        let updated = tx.execute(
            "UPDATE meetings SET status='queued',error=NULL WHERE id=?1 AND status IN ('waiting','failed')",
            [id],
        )?;
        let meeting = if updated == 0 {
            None
        } else {
            Some(tx.query_row(&format!("{SELECT} WHERE id=?1"), [id], read_meeting)?)
        };
        tx.commit()?;
        Ok(meeting)
    }

    pub fn begin_transcription(&self, id: &str) -> Result<bool> {
        let updated = self.connect()?.execute(
            "UPDATE meetings SET status='transcribing' WHERE id=?1 AND status='queued'",
            [id],
        )?;
        Ok(updated > 0)
    }

    pub fn save_transcript(
        &self,
        id: &str,
        segments: &[Segment],
        duration: f64,
        auto_separate: bool,
    ) -> Result<Option<Meeting>> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE meetings SET segments=?2,duration=?3,status='ready',error=NULL WHERE id=?1",
            params![id, serde_json::to_string(segments)?, duration],
        )?;
        let queued = updated > 0
            && auto_separate
            && !segments.is_empty()
            && tx.execute(
                "INSERT INTO speaker_runs(meeting_id,status) VALUES(?1,'queued')
                 ON CONFLICT(meeting_id) DO NOTHING",
                [id],
            )? != 0;
        if updated > 0 && !auto_separate && !segments.is_empty() {
            let mut labels = SpeakerLabels::default();
            labels.assign_remaining_segments(segments)?;
            tx.execute(
                "INSERT INTO speaker_runs(meeting_id,status,labels) VALUES(?1,'ready',?2)
                 ON CONFLICT(meeting_id) DO NOTHING",
                params![id, serde_json::to_string(&labels)?],
            )?;
        }
        let meeting = if queued {
            Some(tx.query_row(&format!("{SELECT} WHERE id=?1"), [id], read_meeting)?)
        } else {
            None
        };
        tx.commit()?;
        Ok(meeting)
    }

    pub fn edit_transcript(
        &self,
        id: &str,
        blocks: Vec<Vec<TranscriptEdit>>,
        title: Option<TitleEdit>,
    ) -> Result<()> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut meeting = tx.query_row(&format!("{SELECT} WHERE id=?1"), [id], read_meeting)?;
        if meeting.status != "ready" {
            return Err("전사가 완료된 회의에서 수정할 수 있습니다.".into());
        }
        if let Some(title) = title {
            let text = title.text.trim();
            if text.is_empty() || text.contains(['\r', '\n']) {
                return Err("회의 제목을 한 줄로 입력해 주세요.".into());
            }
            if meeting.title != title.original && meeting.title != text {
                return Err(
                    "회의 제목이 이미 변경되었습니다. 편집을 취소하고 다시 열어 주세요.".into(),
                );
            }
            meeting.title = text.to_owned();
        }
        let mut segments: HashMap<_, _> = meeting
            .segments
            .iter_mut()
            .map(|segment| (segment.id, segment))
            .collect();
        let mut seen = HashSet::new();
        for block in blocks {
            if !block.iter().any(|edit| !edit.text.trim().is_empty()) {
                return Err("구간 전체를 비울 수 없습니다.".into());
            }
            for edit in block {
                if !seen.insert(edit.id) {
                    return Err("중복된 전사 구간은 저장할 수 없습니다.".into());
                }
                let text = edit.text.trim();
                let segment = segments
                    .get_mut(&edit.id)
                    .ok_or("수정할 전사 구간을 찾을 수 없습니다.")?;
                if segment.text != edit.original && segment.text != text {
                    return Err(
                        "전사문이 이미 변경되었습니다. 편집을 취소하고 다시 열어 주세요.".into(),
                    );
                }
                // Keep the source row even when a block edit removes its words.
                segment.text = text.to_owned();
            }
        }
        tx.execute(
            "UPDATE meetings SET segments=?2,title=?3 WHERE id=?1",
            params![id, serde_json::to_string(&meeting.segments)?, meeting.title],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn fail(&self, id: &str, reason: &str) -> Result<()> {
        self.connect()?.execute(
            "UPDATE meetings SET status='failed',error=?2 WHERE id=?1",
            params![id, reason],
        )?;
        Ok(())
    }

    pub fn models(&self) -> Result<Option<Models>> {
        Ok(self
            .active_pack("model_pack", "model-pack", [WHISPER])?
            .map(|[whisper]| Models { whisper }))
    }

    pub fn speaker_models(&self) -> Result<Option<SpeakerModels>> {
        Ok(self
            .active_pack(
                "speaker_pack",
                "speaker-model-pack",
                [SEGMENTATION, EMBEDDING],
            )?
            .map(|[segmentation, embedding]| SpeakerModels {
                segmentation,
                embedding,
            }))
    }

    fn active_pack<const N: usize>(
        &self,
        key: &str,
        bundled_folder: &str,
        names: [&str; N],
    ) -> Result<Option<[PathBuf; N]>> {
        let active: Option<String> = self
            .connect()?
            .query_row("SELECT value FROM settings WHERE key=?1", [key], |row| {
                row.get(0)
            })
            .optional()?;
        let files = |pack: PathBuf| {
            let paths = names.map(|name| pack.join(name));
            paths
                .iter()
                .all(|path| {
                    path.metadata()
                        .is_ok_and(|entry| entry.is_file() && entry.len() > 0)
                })
                .then_some(paths)
        };
        Ok(active
            .and_then(|id| files(self.root.join("models").join(id)))
            .or_else(|| files(self.bundled_models.as_ref()?.join(bundled_folder))))
    }

    pub fn install_models(&self, source: &Path) -> Result<()> {
        self.install_pack(source, "model_pack", [WHISPER])
    }

    pub fn install_speaker_models(&self, source: &Path) -> Result<()> {
        self.install_pack(source, "speaker_pack", [SEGMENTATION, EMBEDDING])
    }

    fn install_pack<const N: usize>(
        &self,
        source: &Path,
        key: &str,
        names: [&str; N],
    ) -> Result<()> {
        let manifest: Manifest = serde_json::from_reader(BufReader::new(
            File::open(source.join("manifest.json"))
                .map_err(|_| "manifest.json이 있는 모델 팩 폴더를 선택해 주세요.")?,
        ))
        .map_err(|_| "모델 팩 manifest 형식을 읽을 수 없습니다.")?;
        if manifest.version != 1 {
            return Err("지원하지 않는 모델 팩 버전입니다.".into());
        }
        let packages = self.root.join("models");
        let staged = tempfile::tempdir_in(&packages)?;
        for name in names {
            let expected = manifest
                .sha256
                .get(name)
                .ok_or_else(|| format!("{name} 체크섬이 없습니다."))?;
            let mut input = File::open(source.join(name))
                .map_err(|_| format!("모델 팩에 {name} 파일이 없습니다."))?;
            let mut output = File::create(staged.path().join(name))?;
            let mut checksum = Sha256::new();
            let mut buffer = vec![0; 256 * 1024];
            loop {
                let read = input.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                checksum.update(&buffer[..read]);
                output.write_all(&buffer[..read])?;
            }
            if input.metadata()?.len() == 0
                || !expected.eq_ignore_ascii_case(&format!("{:x}", checksum.finalize()))
            {
                return Err(format!("{name}의 SHA-256 체크섬이 일치하지 않습니다.").into());
            }
            output.sync_all()?;
        }
        let id = Uuid::new_v4().to_string();
        let directory = packages.join(&id);
        fs::rename(staged.path(), &directory)?;
        let update = self.connect().and_then(|db| {
            db.execute(
                "INSERT INTO settings(key,value) VALUES(?1,?2)
                ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![key, id],
            )?;
            Ok(())
        });
        if let Err(error) = update {
            let _ = fs::remove_dir_all(directory);
            return Err(error);
        }
        Ok(())
    }

    pub fn queue_speakers(&self, id: &str) -> Result<Option<Meeting>> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let meeting = tx
            .query_row(&format!("{SELECT} WHERE id=?1"), [id], read_meeting)
            .optional()?;
        let Some(meeting) = meeting else {
            return Ok(None);
        };
        if meeting.segments.is_empty()
            || !matches!(meeting.status.as_str(), "ready" | "failed")
            || matches!(
                meeting.diarization.status.as_deref(),
                Some("queued" | "running")
            )
        {
            return Ok(None);
        }
        tx.execute(
            "INSERT INTO speaker_runs(meeting_id,status) VALUES(?1,'queued')
             ON CONFLICT(meeting_id) DO UPDATE SET status='queued',error=NULL",
            [id],
        )?;
        tx.commit()?;
        Ok(Some(meeting))
    }

    pub fn begin_speaker_analysis(&self, id: &str) -> Result<bool> {
        let updated = self.connect()?.execute(
            "UPDATE speaker_runs SET status='running',error=NULL WHERE meeting_id=?1 AND status='queued'",
            [id],
        )?;
        Ok(updated > 0)
    }

    pub fn fail_speakers(&self, id: &str, reason: &str) -> Result<()> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut meeting = tx.query_row(&format!("{SELECT} WHERE id=?1"), [id], read_meeting)?;
        let labels = &mut meeting.diarization.labels;
        if !labels.needs_review() {
            labels.assign_remaining_segments(&meeting.segments)?;
        }
        tx.execute(
            "UPDATE speaker_runs SET status='failed',error=?2,labels=?3 WHERE meeting_id=?1",
            params![id, reason, serde_json::to_string(labels)?],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn save_speakers(&self, id: &str, labels: &SpeakerLabels) -> Result<()> {
        self.connect()?.execute(
            "UPDATE speaker_runs SET status='ready',error=NULL,labels=?2 WHERE meeting_id=?1",
            params![id, serde_json::to_string(labels)?],
        )?;
        Ok(())
    }

    pub fn rename_speakers(&self, id: &str, names: BTreeMap<u32, String>) -> Result<()> {
        self.edit_speakers(id, |meeting| {
            let speakers = &mut meeting.diarization.labels.speakers;
            for (speaker, name) in names {
                let name = name.trim();
                if name.is_empty() || name.chars().count() > 50 {
                    return Err("참여자 이름을 1자에서 50자 사이로 입력해 주세요.".into());
                }
                let label = speakers
                    .get_mut(&speaker)
                    .ok_or("해당 참여자를 찾을 수 없습니다.")?;
                *label = name.to_owned();
            }
            Ok(())
        })
    }

    pub fn assign_speaker(&self, id: &str, change: SpeakerChange) -> Result<()> {
        self.edit_speakers(id, |meeting| {
            let first = meeting
                .segments
                .iter()
                .position(|segment| segment.id == change.first_segment)
                .ok_or("수정할 전사 구간을 찾을 수 없습니다.")?;
            let last = meeting
                .segments
                .iter()
                .position(|segment| segment.id == change.last_segment)
                .ok_or("수정할 전사 구간을 찾을 수 없습니다.")?;
            let labels = &mut meeting.diarization.labels;
            let turn = meeting
                .segments
                .get(first..=last)
                .filter(|turn| !turn.is_empty())
                .ok_or("수정할 전사 구간이 올바르지 않습니다.")?;
            if turn
                .iter()
                .any(|segment| labels.assignments.get(&segment.id).copied() != change.source)
            {
                return Err("이 구간의 참여자가 바뀌었습니다. 다시 선택해 주세요.".into());
            }
            let target = match change.target {
                SpeakerTarget::Existing { id } => {
                    if !labels.speakers.contains_key(&id) {
                        return Err("해당 참여자를 찾을 수 없습니다.".into());
                    }
                    id
                }
                SpeakerTarget::New { name } => {
                    let name = name.trim();
                    if name.is_empty() || name.chars().count() > 50 {
                        return Err("참여자 이름을 1자에서 50자 사이로 입력해 주세요.".into());
                    }
                    let id = if let Some((&id, _)) =
                        labels.speakers.iter().find(|(_, old)| old.as_str() == name)
                    {
                        id
                    } else {
                        let id = labels
                            .speakers
                            .keys()
                            .next_back()
                            .copied()
                            .unwrap_or(0)
                            .checked_add(1)
                            .ok_or("새 참여자를 추가할 수 없습니다.")?;
                        labels.speakers.insert(id, name.to_owned());
                        id
                    };
                    id
                }
            };
            let candidates = match change.scope {
                SpeakerScope::Turn => turn,
                SpeakerScope::Following => &meeting.segments[first..],
                SpeakerScope::All => &meeting.segments,
            };
            for segment in candidates {
                if labels.assignments.get(&segment.id).copied() == change.source {
                    if Some(target) != change.source {
                        labels.linked_segments.remove(&segment.id);
                    }
                    labels.assignments.insert(segment.id, target);
                }
            }
            labels.manually_edited = true;
            Ok(())
        })
    }

    fn edit_speakers(&self, id: &str, edit: impl FnOnce(&mut Meeting) -> Result<()>) -> Result<()> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut meeting = tx.query_row(&format!("{SELECT} WHERE id=?1"), [id], read_meeting)?;
        if meeting.segments.is_empty()
            || !matches!(meeting.status.as_str(), "ready" | "failed")
            || matches!(
                meeting.diarization.status.as_deref(),
                Some("queued" | "running")
            )
        {
            return Err("전사와 진행 중인 참여자 분리가 끝난 뒤 수정할 수 있습니다.".into());
        }
        edit(&mut meeting)?;
        tx.execute(
            "INSERT INTO speaker_runs(meeting_id,status,labels) VALUES(?1,'ready',?2)
             ON CONFLICT(meeting_id) DO UPDATE SET labels=excluded.labels",
            params![id, serde_json::to_string(&meeting.diarization.labels)?],
        )?;
        tx.commit()?;
        Ok(())
    }
}

pub fn default_speaker_name(id: u32) -> String {
    format!("참여자 {id}")
}

fn read_meeting(row: &Row<'_>) -> rusqlite::Result<Meeting> {
    fn json<T: serde::de::DeserializeOwned>(row: &Row<'_>, column: usize) -> rusqlite::Result<T> {
        serde_json::from_str(&row.get::<_, String>(column)?).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                column,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })
    }
    let mut labels: SpeakerLabels = if row.get::<_, Option<String>>(10)?.is_some() {
        json(row, 10)?
    } else {
        SpeakerLabels::default()
    };
    // Match old generated names by both their prefix and stored participant ID.
    for (id, name) in &mut labels.speakers {
        if *name == format!("화자 {id}") {
            *name = default_speaker_name(*id);
        }
    }
    Ok(Meeting {
        note: row.get(11)?,
        id: row.get(0)?,
        title: row.get(1)?,
        created_at: row.get(2)?,
        original: row.get(3)?,
        duration: row.get(4)?,
        status: row.get(5)?,
        error: row.get(6)?,
        segments: json(row, 7)?,
        diarization: Diarization {
            status: row.get(8)?,
            error: row
                .get::<_, Option<String>>(9)?
                .map(|error| error.replace("화자", "참여자")),
            needs_review: labels.needs_review(),
            labels,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_plain_text_notes_for_existing_meetings() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let root = scratch.path().join("app-data");
        let store = Store::new(root.clone())?;
        let meeting = store.create_recording("회의")?;
        let other = store.create_recording("다른 회의")?;
        store
            .connect()?
            .execute("ALTER TABLE meetings DROP COLUMN note", [])?;

        let store = Store::new(root.clone())?;
        assert!(store.list()?.iter().all(|entry| entry.note.is_empty()));
        let note = "첫 줄\n\n  다음 줄 *그대로* ";
        store.save_note(&meeting.id, note)?;

        let store = Store::new(root)?;
        let meetings = store.list()?;
        assert_eq!(
            meetings
                .iter()
                .find(|entry| entry.id == meeting.id)
                .unwrap()
                .note,
            note
        );
        assert_eq!(
            meetings
                .iter()
                .find(|entry| entry.id == other.id)
                .unwrap()
                .note,
            ""
        );
        store.save_note(&meeting.id, "")?;
        assert!(store.list()?.iter().all(|entry| entry.note.is_empty()));
        assert!(store.save_note("missing", note).is_err());
        Ok(())
    }

    #[test]
    fn publishes_transcript_and_auto_separation_queue_together() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let store = Store::new(scratch.path().join("app-data"))?;
        let source = scratch.path().join("test.wav");
        fs::write(&source, "test audio")?;
        let meeting = store.import_audio(&source, "queued")?;
        let segment = Segment {
            id: 1,
            start: 0.0,
            end: 1.0,
            text: "회의 내용".into(),
        };
        let queued = store
            .save_transcript(&meeting.id, std::slice::from_ref(&segment), 1.0, true)?
            .expect("automatic speaker job");
        assert_eq!(queued.status, "ready");
        assert_eq!(queued.segments[0].text, "회의 내용");
        assert_eq!(
            store.list()?[0].diarization.status.as_deref(),
            Some("queued")
        );
        assert!(store
            .save_transcript(&meeting.id, &[segment], 1.0, true)?
            .is_none());
        assert!(store.queue_speakers(&meeting.id)?.is_none());
        Ok(())
    }

    #[test]
    fn deletes_managed_audio_and_metadata_without_deleting_import_source() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let store = Store::new(scratch.path().join("app-data"))?;
        let source = scratch.path().join("test.wav");
        fs::write(&source, "test audio")?;
        let meeting = store.import_audio(&source, "queued")?;
        assert!(store.begin_transcription(&meeting.id)?);
        assert!(store.delete_meeting(&meeting.id, false).is_err());
        assert!(Path::new(&meeting.original).exists());
        store.save_transcript(&meeting.id, &[], 1.0, false)?;
        store.connect()?.execute(
            "INSERT INTO speaker_runs(meeting_id,status) VALUES(?1,'queued')",
            [&meeting.id],
        )?;
        assert!(store.begin_speaker_analysis(&meeting.id)?);
        assert!(store.delete_meeting(&meeting.id, false).is_err());
        store.save_speakers(&meeting.id, &SpeakerLabels::default())?;
        store.delete_meeting(&meeting.id, false)?;
        store.delete_meeting(&meeting.id, false)?;
        assert!(store.list()?.is_empty());
        assert!(!Path::new(&meeting.original).exists());
        assert!(source.exists());
        assert_eq!(
            store
                .connect()?
                .query_row("SELECT COUNT(*) FROM speaker_runs", [], |row| row
                    .get::<_, u32>(0))?,
            0
        );
        assert!(store.queue_speakers(&meeting.id)?.is_none());
        Ok(())
    }

    #[test]
    fn deleted_queued_meetings_cannot_start_processing() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let store = Store::new(scratch.path().join("app-data"))?;
        let source = scratch.path().join("test.wav");
        fs::write(&source, "test audio")?;

        let awaiting_transcript = store.import_audio(&source, "queued")?;
        store.delete_meeting(&awaiting_transcript.id, false)?;
        assert!(!store.begin_transcription(&awaiting_transcript.id)?);
        assert!(!Path::new(&awaiting_transcript.original).exists());

        let awaiting_speakers = store.import_audio(&source, "queued")?;
        let segments = [Segment {
            id: 1,
            start: 0.0,
            end: 1.0,
            text: "회의 내용".into(),
        }];
        assert!(store
            .save_transcript(&awaiting_speakers.id, &segments, 1.0, true)?
            .is_some());
        store.delete_meeting(&awaiting_speakers.id, false)?;
        assert!(!store.begin_speaker_analysis(&awaiting_speakers.id)?);
        assert!(!Path::new(&awaiting_speakers.original).exists());

        assert!(store.list()?.is_empty());
        assert!(source.exists());
        Ok(())
    }

    #[test]
    fn finishes_pending_audio_deletions_after_reopening() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let root = scratch.path().join("app-data");
        let store = Store::new(root.clone())?;
        let source = scratch.path().join("test.wav");
        fs::write(&source, "test audio")?;
        let meeting = store.import_audio(&source, "waiting")?;
        let mut db = store.connect()?;
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO pending_audio_deletes(id) VALUES(?1)",
            [&meeting.id],
        )?;
        tx.execute("DELETE FROM meetings WHERE id=?1", [&meeting.id])?;
        tx.commit()?;
        assert!(Path::new(&meeting.original).exists());
        let reopened = Store::new(root)?;
        assert!(!Path::new(&meeting.original).exists());
        assert_eq!(
            reopened.connect()?.query_row(
                "SELECT COUNT(*) FROM pending_audio_deletes",
                [],
                |row| row.get::<_, u32>(0)
            )?,
            0
        );
        Ok(())
    }

    #[test]
    fn edits_meeting_title_and_transcript_atomically() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let store = Store::new(scratch.path().join("app-data"))?;
        let audio = scratch.path().join("meeting.wav");
        fs::write(&audio, "original audio")?;
        let meeting = store.import_audio(&audio, "queued")?;
        let segments = [
            Segment {
                id: 1,
                start: 0.0,
                end: 1.0,
                text: "첫 문장".into(),
            },
            Segment {
                id: 2,
                start: 2.0,
                end: 3.0,
                text: "둘째 문장".into(),
            },
        ];
        store.save_transcript(&meeting.id, &segments, 3.0, false)?;
        assert!(store.queue_speakers(&meeting.id)?.is_some());
        store.save_speakers(
            &meeting.id,
            &SpeakerLabels {
                speakers: BTreeMap::from([(1, "진행자".into())]),
                assignments: BTreeMap::from([(1, 1), (2, 1)]),
                ..SpeakerLabels::default()
            },
        )?;
        let first_edit = || TranscriptEdit {
            id: 1,
            original: "첫 문장".into(),
            text: "수정한 문장".into(),
        };
        let rename = || TitleEdit {
            original: meeting.title.clone(),
            text: "  주간 회의  ".into(),
        };
        assert!(store
            .edit_transcript(
                &meeting.id,
                vec![
                    vec![first_edit()],
                    vec![TranscriptEdit {
                        id: 2,
                        original: "둘째 문장".into(),
                        text: " ".into(),
                    }]
                ],
                Some(rename()),
            )
            .is_err());
        assert_eq!(store.list()?[0].title, meeting.title);
        assert_eq!(store.list()?[0].segments[0].text, "첫 문장");
        assert!(store
            .edit_transcript(
                &meeting.id,
                vec![vec![first_edit()]],
                Some(TitleEdit {
                    original: meeting.title.clone(),
                    text: " ".into(),
                })
            )
            .is_err());
        assert_eq!(store.list()?[0].segments[0].text, "첫 문장");
        store.edit_transcript(&meeting.id, Vec::new(), Some(rename()))?;
        assert_eq!(store.list()?[0].title, "주간 회의");
        assert_eq!(store.list()?[0].segments[0].text, "첫 문장");
        store.edit_transcript(&meeting.id, vec![vec![first_edit()]], Some(rename()))?;
        assert!(store
            .edit_transcript(
                &meeting.id,
                Vec::new(),
                Some(TitleEdit {
                    original: meeting.title.clone(),
                    text: "이전 제목에서 수정".into(),
                })
            )
            .is_err());
        assert!(store
            .edit_transcript(
                &meeting.id,
                vec![vec![TranscriptEdit {
                    id: 1,
                    original: "첫 문장".into(),
                    text: "다른 수정".into(),
                }]],
                None,
            )
            .is_err());
        let saved = store.list()?.remove(0);
        assert_eq!(saved.title, "주간 회의");
        assert_eq!(saved.segments[0].text, "수정한 문장");
        assert_eq!(saved.segments[0].id, 1);
        assert_eq!((saved.segments[0].start, saved.segments[0].end), (0.0, 1.0));
        assert_eq!(saved.segments[1].text, "둘째 문장");
        assert_eq!(
            saved.diarization.labels.assignments,
            BTreeMap::from([(1, 1), (2, 1)])
        );
        store.edit_transcript(
            &meeting.id,
            vec![vec![
                TranscriptEdit {
                    id: 1,
                    original: "수정한 문장".into(),
                    text: "".into(),
                },
                TranscriptEdit {
                    id: 2,
                    original: "둘째 문장".into(),
                    text: "둘째 문장만 남김".into(),
                },
            ]],
            None,
        )?;
        let shortened = store.list()?.remove(0);
        assert_eq!(shortened.segments[0].text, "");
        assert_eq!(shortened.segments[1].text, "둘째 문장만 남김");
        for (before, after) in saved.segments.iter().zip(&shortened.segments) {
            assert_eq!(
                (before.id, before.start, before.end),
                (after.id, after.start, after.end)
            );
        }
        assert_eq!(
            shortened.diarization.labels.assignments,
            saved.diarization.labels.assignments
        );
        assert_eq!(fs::read_to_string(&saved.original)?, "original audio");
        Ok(())
    }

    #[test]
    fn preserves_legacy_columns_while_restoring_transcripts_and_retrying_speakers() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let root = scratch.path().join("app-data");
        let store = Store::new(root.clone())?;
        let db = store.connect()?;
        let retired_columns: u32 = db.query_row(
            "SELECT
                (SELECT COUNT(*) FROM pragma_table_info('meetings') WHERE name='summary') +
                (SELECT COUNT(*) FROM pragma_table_info('speaker_runs') WHERE name='expected')",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(retired_columns, 0);
        db.execute_batch(
            "ALTER TABLE meetings ADD COLUMN summary TEXT NOT NULL DEFAULT '[]';
             ALTER TABLE speaker_runs ADD COLUMN expected INTEGER;",
        )?;
        let audio = scratch.path().join("meeting.wav");
        fs::write(&audio, "fixture")?;
        let meeting = store.import_audio(&audio, "queued")?;
        store.save_transcript(
            &meeting.id,
            &[Segment {
                id: 1,
                start: 0.0,
                end: 1.0,
                text: "저장된 발언".into(),
            }],
            1.0,
            false,
        )?;
        store.connect()?.execute(
            "UPDATE meetings SET status='summarizing',summary='[1]' WHERE id=?1",
            [&meeting.id],
        )?;
        db.execute(
            "UPDATE speaker_runs SET status='ready',expected=2 WHERE meeting_id=?1",
            [&meeting.id],
        )?;

        let reopened = Store::new(root)?;
        let result = reopened.list()?.remove(0);
        assert_eq!(result.status, "ready");
        assert_eq!(result.segments[0].text, "저장된 발언");
        let legacy: String = reopened.connect()?.query_row(
            "SELECT summary FROM meetings WHERE id=?1",
            [&meeting.id],
            |row| row.get(0),
        )?;
        assert_eq!(legacy, "[1]");
        assert!(reopened.queue_speakers(&meeting.id)?.is_some());
        let legacy_count: u16 = reopened.connect()?.query_row(
            "SELECT expected FROM speaker_runs WHERE meeting_id=?1",
            [&meeting.id],
            |row| row.get(0),
        )?;
        assert_eq!(legacy_count, 2);
        Ok(())
    }

    #[test]
    fn exports_review_status_using_the_automatic_participant_limit() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let store = Store::new(scratch.path().join("app-data"))?;
        let audio = scratch.path().join("meeting.wav");
        fs::write(&audio, "fixture")?;
        let meeting = store.import_audio(&audio, "queued")?;
        let db = store.connect()?;
        for (count, needs_review) in [(17_u32, false), (100, false), (101, true)] {
            let labels = SpeakerLabels {
                speakers: (1..=count)
                    .map(|id| (id, default_speaker_name(id)))
                    .collect(),
                ..Default::default()
            };
            db.execute(
                "INSERT INTO speaker_runs(meeting_id,status,labels) VALUES(?1,'ready',?2)
                 ON CONFLICT(meeting_id) DO UPDATE SET labels=excluded.labels",
                params![meeting.id, serde_json::to_string(&labels)?],
            )?;
            let result = store.list()?.remove(0);
            let serialized = serde_json::to_value(&result.diarization)?;
            assert_eq!(serialized["needsReview"], needs_review);
        }
        Ok(())
    }

    #[test]
    fn renames_speakers_without_changing_existing_assignments() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let store = Store::new(scratch.path().join("app-data"))?;
        let audio = scratch.path().join("meeting.wav");
        fs::write(&audio, "fixture")?;
        let meeting = store.import_audio(&audio, "queued")?;
        let segment = Segment {
            id: 1,
            start: 0.0,
            end: 1.0,
            text: "한국어 테스트".into(),
        };
        store.save_transcript(&meeting.id, &[segment], 1.0, false)?;
        assert!(store.queue_speakers(&meeting.id)?.is_some());
        assert!(store.queue_speakers(&meeting.id)?.is_none());
        store.save_speakers(
            &meeting.id,
            &SpeakerLabels {
                speakers: BTreeMap::from([(1, "화자 1".into()), (2, "화자 담당".into())]),
                assignments: BTreeMap::from([(1, 1)]),
                ..SpeakerLabels::default()
            },
        )?;
        let legacy_labels = store.list()?.remove(0).diarization.labels;
        assert_eq!(
            legacy_labels.speakers.get(&1).map(String::as_str),
            Some("참여자 1")
        );
        assert_eq!(
            legacy_labels.speakers.get(&2).map(String::as_str),
            Some("화자 담당")
        );
        assert_eq!(legacy_labels.assignments.get(&1), Some(&1));
        store.rename_speakers(
            &meeting.id,
            BTreeMap::from([(1, "진행자".into()), (2, "민지".into())]),
        )?;
        assert!(store
            .rename_speakers(
                &meeting.id,
                BTreeMap::from([(1, "반영되면 안 됨".into()), (3, "없는 참여자".into())])
            )
            .is_err());
        let labels = store.list()?.remove(0).diarization.labels;
        assert_eq!(labels.speakers.get(&1).map(String::as_str), Some("진행자"));
        assert_eq!(labels.speakers.get(&2).map(String::as_str), Some("민지"));
        assert_eq!(labels.assignments.get(&1), Some(&1));
        Ok(())
    }

    #[test]
    fn fills_all_remaining_segments_once_and_keeps_manual_edits() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let root = scratch.path().join("app-data");
        let store = Store::new(root.clone())?;
        let audio = scratch.path().join("meeting.wav");
        fs::write(&audio, "fixture")?;
        let meeting = store.import_audio(&audio, "queued")?;
        let segments = [
            (0.0, 7.6, "공유할 사항 있으신가요?"),
            (7.6, 11.02, "생각보다 너무 빨리 끝났는데"),
            (11.02, 17.0, "다른 참여자의 발언"),
            (17.0, 19.12, "되게 뭔가 많은 것 같은데..."),
            (19.12, 20.0, "이어서 설명합니다"),
            (20.0, 21.0, "음..."),
            (21.0, 27.0, "길이가 긴 미지정 발언입니다"),
            (27.0, 29.0, "다음 참여자의 발언"),
            (31.0, 32.0, "긴 공백 뒤"),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (start, end, text))| Segment {
            id: index + 1,
            start,
            end,
            text: text.into(),
        })
        .collect::<Vec<_>>();
        store.save_transcript(&meeting.id, &segments, 32.0, false)?;
        store.queue_speakers(&meeting.id)?;
        let original = SpeakerLabels {
            speakers: BTreeMap::from([(1, "진행자".into()), (2, "참여자 2".into())]),
            assignments: BTreeMap::from([(3, 2), (5, 2), (8, 1)]),
            ..SpeakerLabels::default()
        };

        let mut fresh = original.clone();
        fresh.assign_remaining_segments(&segments)?;
        let expected = BTreeMap::from([
            (1, 3),
            (2, 3),
            (3, 2),
            (4, 2),
            (5, 2),
            (6, 2),
            (7, 2),
            (8, 1),
            (9, 1),
        ]);
        assert_eq!(fresh.assignments, expected);
        assert_eq!(fresh.fallback_speaker, Some(3));
        assert_eq!(fresh.linked_segments, BTreeSet::from([1, 2, 4, 6, 7, 9]));

        let mut previous_version = original;
        previous_version.assignments.insert(4, 2);
        previous_version.linked_segments.insert(4);
        store.save_speakers(&meeting.id, &previous_version)?;
        store.connect()?.execute_batch(
            "DELETE FROM settings WHERE key='participant_assignments_v3';
             INSERT INTO settings (key,value) VALUES ('short_continuation_assignments_v2','done');",
        )?;
        let migrated = Store::new(root.clone())?;
        let saved = migrated.list()?.remove(0);
        assert_eq!(saved.diarization.labels.assignments, expected);
        assert_eq!(
            saved
                .diarization
                .labels
                .speakers
                .get(&3)
                .map(String::as_str),
            Some("참여자 3")
        );
        assert_eq!(
            saved.diarization.labels.linked_segments,
            fresh.linked_segments
        );
        assert_eq!(saved.segments[1].start, 7.6);

        migrated.assign_speaker(
            &meeting.id,
            SpeakerChange {
                first_segment: 2,
                last_segment: 2,
                source: Some(3),
                scope: SpeakerScope::Turn,
                target: SpeakerTarget::Existing { id: 2 },
            },
        )?;
        let reopened = Store::new(root)?;
        let labels = reopened.list()?.remove(0).diarization.labels;
        assert_eq!(labels.assignments.get(&1), Some(&3));
        assert_eq!(labels.assignments.get(&2), Some(&2));
        assert!(!labels.linked_segments.contains(&2));
        Ok(())
    }

    #[test]
    fn assigns_only_matching_segments_in_the_requested_scope() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let store = Store::new(scratch.path().join("app-data"))?;
        let audio = scratch.path().join("meeting.wav");
        fs::write(&audio, "fixture")?;
        let meeting = store.import_audio(&audio, "queued")?;
        let segments: Vec<_> = (1..=5)
            .map(|id| Segment {
                id,
                start: id as f64 - 1.0,
                end: id as f64,
                text: format!("발언 {id}"),
            })
            .collect();
        store.save_transcript(&meeting.id, &segments, 5.0, false)?;

        let fallback = store.list()?.remove(0).diarization.labels;
        assert_eq!(fallback.fallback_speaker, Some(1));
        assert_eq!(
            fallback.assignments,
            BTreeMap::from([(1, 1), (2, 1), (3, 1), (4, 1), (5, 1)])
        );
        store.rename_speakers(&meeting.id, BTreeMap::from([(1, "진행자".into())]))?;

        let change = |first_segment, last_segment, source, scope, target| {
            store.assign_speaker(
                &meeting.id,
                SpeakerChange {
                    first_segment,
                    last_segment,
                    source,
                    scope,
                    target,
                },
            )
        };
        change(
            2,
            3,
            Some(1),
            SpeakerScope::Turn,
            SpeakerTarget::New {
                name: "민지".into(),
            },
        )?;
        change(
            5,
            5,
            Some(1),
            SpeakerScope::Turn,
            SpeakerTarget::Existing { id: 2 },
        )?;
        change(
            3,
            3,
            Some(2),
            SpeakerScope::Following,
            SpeakerTarget::Existing { id: 1 },
        )?;
        assert!(change(
            2,
            3,
            Some(2),
            SpeakerScope::All,
            SpeakerTarget::Existing { id: 1 }
        )
        .is_err());
        change(
            4,
            4,
            Some(1),
            SpeakerScope::All,
            SpeakerTarget::New {
                name: " 민지 ".into(),
            },
        )?;

        let updated = store.list()?.remove(0);
        assert_eq!(
            updated.diarization.labels.assignments,
            BTreeMap::from([(1, 2), (2, 2), (3, 2), (4, 2), (5, 2)])
        );
        assert_eq!(updated.diarization.labels.speakers.len(), 2);
        assert!(updated.diarization.labels.manually_edited);
        assert_eq!(
            updated
                .segments
                .iter()
                .map(|part| part.id)
                .collect::<Vec<_>>(),
            [1, 2, 3, 4, 5]
        );
        Ok(())
    }

    #[test]
    fn invalid_model_checksum_leaves_pack_uninstalled() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let store = Store::new(scratch.path().join("app-data"))?;
        let source = scratch.path().join("bad-pack");
        fs::create_dir(&source)?;
        fs::write(source.join(WHISPER), "malformed model")?;
        fs::write(
            source.join("manifest.json"),
            serde_json::json!({
                "version": 1,
                "sha256": { (WHISPER): "0000000000000000000000000000000000000000000000000000000000000000" }
            }).to_string(),
        )?;
        let error = store.install_models(&source).unwrap_err();
        assert!(error.to_string().contains("체크섬이 일치하지 않습니다"));
        assert!(store.models()?.is_none());
        assert_eq!(fs::read_dir(store.root.join("models"))?.count(), 0);
        Ok(())
    }

    #[test]
    fn uses_bundled_models_without_copying_them_and_prefers_installed_packs() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let resources = scratch.path().join("offline-models");
        let models = resources.join("model-pack");
        let speakers = resources.join("speaker-model-pack");
        fs::create_dir_all(&models)?;
        fs::create_dir(&speakers)?;
        let store = Store::new(scratch.path().join("app-data"))?.with_bundled_models(resources);

        assert!(store.models()?.is_none());
        fs::write(models.join(WHISPER), b"whisper")?;
        fs::write(speakers.join(SEGMENTATION), b"segmentation")?;
        fs::write(speakers.join(EMBEDDING), b"embedding")?;
        assert_eq!(store.models()?.unwrap().whisper, models.join(WHISPER));
        assert_eq!(
            store.speaker_models()?.unwrap().embedding,
            speakers.join(EMBEDDING)
        );
        assert_eq!(fs::read_dir(store.root.join("models"))?.count(), 0);

        let installed = store.root.join("models").join("custom");
        fs::create_dir(&installed)?;
        fs::write(installed.join(WHISPER), b"custom-whisper")?;
        store
            .connect()?
            .execute("INSERT INTO settings VALUES ('model_pack', 'custom')", [])?;
        assert_eq!(store.models()?.unwrap().whisper, installed.join(WHISPER));
        Ok(())
    }
}
