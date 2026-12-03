use crate::{
    clipboard,
    config::{RuntimeConfig, SaveOutcome},
    diarization,
    pipeline::{self, JobControl, JobProgress},
    recording,
    store::{
        AccentColor, Meeting, Models, SpeakerChange, SpeakerModels, Store, TitleEdit,
        TranscriptEdit, TranscriptMode, DEFAULT_SUMMARY_PROMPT,
    },
    Result, INTERRUPTED,
};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Condvar, Mutex,
    },
    thread,
    time::Instant,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelSlot {
    Whisper,
    Segmentation,
    Embedding,
}

impl ModelSlot {
    pub fn label(self) -> &'static str {
        match self {
            Self::Whisper => "Whisper 모델 (.bin)",
            Self::Segmentation => "화자 분할 모델 (segmentation .onnx)",
            Self::Embedding => "화자 임베딩 모델 (embedding .onnx)",
        }
    }

    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Whisper => &["bin"],
            Self::Segmentation | Self::Embedding => &["onnx"],
        }
    }
}

pub struct Workspace {
    pub config: Arc<Mutex<RuntimeConfig>>,
    pub store: Store,
    whisper: Mutex<()>,
    processing: Mutex<Processing>,
    processing_stopped: Condvar,
    processing_progress: Mutex<[Option<ProcessingProgress>; 2]>,
    recorder: Mutex<recording::Recorder>,
    revision: AtomicU64,
}

#[derive(Default)]
struct Processing {
    queues: [crate::processing_queue::ProcessingQueue<ProcessingJob>; 2],
    active: [Option<(String, Arc<AtomicBool>)>; 2],
    deleting: HashSet<String>,
}

impl Processing {
    fn active_for<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a AtomicBool> + 'a {
        self.active
            .iter()
            .flatten()
            .filter_map(move |(meeting, cancelled)| (meeting == id).then_some(cancelled.as_ref()))
    }

    fn begin_deletion(&mut self, id: &str) -> Result<()> {
        if !self.deleting.insert(id.to_owned()) {
            return Err("이미 삭제 중인 녹음입니다.".into());
        }
        for queue in &mut self.queues {
            queue.retain(|job| job.meeting_id() != id);
        }
        for cancelled in self.active_for(id) {
            cancelled.store(true, Ordering::Release);
        }
        Ok(())
    }
}

enum ProcessingJob {
    Transcript(Meeting, Models, String, TranscriptMode),
    Speakers(Meeting, SpeakerModels),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobGlossary {
    Configured,
    Omit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessingStage {
    Transcript,
    Speakers,
}

impl ProcessingJob {
    fn meeting_id(&self) -> &str {
        match self {
            Self::Transcript(meeting, ..) | Self::Speakers(meeting, ..) => &meeting.id,
        }
    }

    fn stage(&self) -> ProcessingStage {
        match self {
            Self::Transcript(..) => ProcessingStage::Transcript,
            Self::Speakers(..) => ProcessingStage::Speakers,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProcessingProgress {
    pub meeting_id: String,
    pub stage: ProcessingStage,
    pub phase: JobProgress,
    pub started: Instant,
}

#[derive(Clone, Debug)]
pub struct Overview {
    pub meetings: Vec<Meeting>,
    pub models_ready: bool,
    pub whisper_model_path: Option<PathBuf>,
    pub speaker_model_paths: Option<(PathBuf, PathBuf)>,
    pub missing_engines: Vec<String>,
    pub speaker_models_ready: bool,
    pub speaker_engine_ready: bool,
    pub recording_status: &'static str,
    pub recording_elapsed: u64,
    pub processing_progress: Vec<ProcessingProgress>,
    pub accent: AccentColor,
    pub language: String,
    pub summary_prompt: String,
    pub config_path: PathBuf,
}

impl Workspace {
    pub fn open(config: RuntimeConfig) -> Result<Arc<Self>> {
        let data_dir = config.data_dir()?;
        fs::create_dir_all(&data_dir)?;
        let store = Store::new(data_dir)?;
        Ok(Arc::new(Self {
            config: Arc::new(Mutex::new(config)),
            store,
            whisper: Mutex::new(()),
            processing: Mutex::new(Processing::default()),
            processing_stopped: Condvar::new(),
            processing_progress: Mutex::new(Default::default()),
            recorder: Mutex::new(recording::Recorder::default()),
            revision: AtomicU64::new(1),
        }))
    }

    pub fn config_snapshot(&self) -> RuntimeConfig {
        self.config.lock().expect("config").clone()
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn bump_revision(&self) {
        self.revision.fetch_add(1, Ordering::Release);
    }

    pub fn overview(&self) -> Result<Overview> {
        let cfg = self.config_snapshot();
        let (recording_status, recording_elapsed, meetings) = {
            let recorder = self.recorder.lock().map_err(|_| INTERRUPTED)?;
            let (status, elapsed) = recorder.status();
            let mut meetings = self.store.list()?;
            if let Some(meeting) = meetings
                .iter_mut()
                .find(|entry| Some(entry.id.as_str()) == recorder.active_id())
            {
                meeting.duration = elapsed as f64;
                meeting.segments = recorder.preview();
            }
            (status, elapsed, meetings)
        };
        let whisper_model_path = cfg.whisper_model().map(|m| m.whisper);
        let speaker_model_paths = cfg.speaker_models().map(|s| (s.segmentation, s.embedding));
        Ok(Overview {
            meetings,
            models_ready: whisper_model_path.is_some(),
            whisper_model_path,
            speaker_models_ready: speaker_model_paths.is_some(),
            speaker_model_paths,
            missing_engines: cfg.missing_engines(),
            speaker_engine_ready: cfg.engine(diarization::ENGINE).is_some(),
            recording_status,
            recording_elapsed,
            processing_progress: self
                .processing_progress
                .lock()
                .ok()
                .map(|progress| progress.iter().flatten().cloned().collect())
                .unwrap_or_default(),
            accent: cfg.accent(),
            language: cfg.language().to_owned(),
            summary_prompt: cfg.summary_prompt().to_owned(),
            config_path: cfg.config_path.clone(),
        })
    }

    pub fn set_accent(&self, accent: AccentColor) -> Result<SaveOutcome> {
        let outcome = {
            let mut cfg = self.config.lock().map_err(|_| INTERRUPTED)?;
            cfg.file_config.accent = accent;
            cfg.save()?
        };
        self.bump_revision();
        Ok(outcome)
    }

    pub fn set_language(&self, language: &str) -> Result<SaveOutcome> {
        let trimmed = language.trim();
        if trimmed.is_empty() {
            return Err("언어 코드를 입력해 주세요.".into());
        }
        let outcome = {
            let mut cfg = self.config.lock().map_err(|_| INTERRUPTED)?;
            cfg.file_config.language = trimmed.to_owned();
            cfg.cli_language = None;
            cfg.save()?
        };
        self.bump_revision();
        Ok(outcome)
    }

    pub fn set_glossary(&self, terms: Vec<String>) -> Result<SaveOutcome> {
        let mut cfg = self.config.lock().map_err(|_| INTERRUPTED)?;
        let mut next = cfg.clone();
        next.file_config.set_glossary(terms)?;
        let outcome = next.save()?;
        *cfg = next;
        self.bump_revision();
        Ok(outcome)
    }

    pub fn set_summary_prompt(&self, prompt: &str) -> Result<SaveOutcome> {
        let trimmed = prompt.trim();
        let outcome = {
            let mut cfg = self.config.lock().map_err(|_| INTERRUPTED)?;
            cfg.file_config.summary_prompt =
                (!trimmed.is_empty() && trimmed != DEFAULT_SUMMARY_PROMPT)
                    .then(|| trimmed.to_owned());
            cfg.save()?
        };
        self.bump_revision();
        Ok(outcome)
    }

    pub fn set_model_path(&self, slot: ModelSlot, path: Option<PathBuf>) -> Result<SaveOutcome> {
        let serialized = match path {
            Some(p) => {
                let meta = fs::metadata(&p)
                    .map_err(|err| format!("모델 파일을 읽을 수 없습니다 ({}): {err}", p.display()))?;
                if !meta.is_file() || meta.len() == 0 {
                    return Err(format!("유효한 모델 파일이 아닙니다: {}", p.display()).into());
                }
                Some(p.to_string_lossy().into_owned())
            }
            None => None,
        };
        let outcome = {
            let mut cfg = self.config.lock().map_err(|_| INTERRUPTED)?;
            match slot {
                ModelSlot::Whisper => cfg.file_config.models.whisper = serialized,
                ModelSlot::Segmentation => cfg.file_config.models.segmentation = serialized,
                ModelSlot::Embedding => cfg.file_config.models.embedding = serialized,
            }
            cfg.save()?
        };
        self.bump_revision();
        Ok(outcome)
    }

    pub fn import_audio(self: &Arc<Self>, path: &Path) -> Result<Meeting> {
        let cfg = self.config_snapshot();
        let models = cfg
            .whisper_model()
            .filter(|_| cfg.missing_engines().is_empty());
        let language = cfg.language().to_owned();
        let status = if models.is_some() {
            "queued"
        } else {
            "waiting"
        };
        let meeting = self.store.import_audio(path, status)?;
        if let Some(models) = models {
            self.enqueue_job(ProcessingJob::Transcript(
                meeting.clone(),
                models,
                language,
                TranscriptMode::Resume,
            ));
        }
        self.bump_revision();
        Ok(meeting)
    }

    pub fn delete_meeting(self: &Arc<Self>, id: &str) -> Result<()> {
        let mut recorder = self.recorder.lock().map_err(|_| INTERRUPTED)?;
        let mut processing = self.processing.lock().expect("processing");
        processing.begin_deletion(id)?;
        drop(processing);

        let had_recording = recorder.active_id() == Some(id);
        if had_recording {
            recorder.cancel();
            self.set_recording_priority(false);
        }
        drop(recorder);

        let processing = self.processing.lock().expect("processing");
        let processing = self
            .processing_stopped
            .wait_while(processing, |processing| {
                processing.active_for(id).next().is_some()
            })
            .expect("processing");
        drop(processing);
        let result = self.store.delete_meeting(id, had_recording);
        if had_recording {
            if let Err(error) = &result {
                let _ = self.store.fail(id, &error.to_string());
            }
        }
        self.processing
            .lock()
            .expect("processing")
            .deleting
            .remove(id);
        self.bump_revision();
        result
    }

    pub fn start_recording(self: &Arc<Self>, title: &str) -> Result<Meeting> {
        recording::authorize_microphone()?;
        let cfg = self.config_snapshot();
        let models = cfg
            .whisper_model()
            .filter(|_| cfg.missing_engines().is_empty());
        let language = cfg.language().to_owned();
        let channel = models.map(|models| {
            let (sender, receiver) = mpsc::sync_channel(2);
            (models, sender, receiver)
        });
        let mut recorder = self.recorder.lock().map_err(|_| INTERRUPTED)?;
        if recorder.active_id().is_some() {
            return Err("진행 중인 녹음을 먼저 저장해 주세요.".into());
        }
        let meeting = self.store.create_recording(title)?;
        self.set_recording_priority(true);
        let started = recorder.start(
            meeting.id.clone(),
            PathBuf::from(&meeting.original),
            channel.as_ref().map(|(_, sender, _)| sender.clone()),
        );
        let (stop, preview) = match started {
            Ok(capture) => capture,
            Err(error) => {
                self.set_recording_priority(false);
                if let Err(cleanup) = self.store.discard_unstarted_recording(&meeting) {
                    eprintln!("Could not remove unstarted recording: {cleanup}");
                }
                return Err(error);
            }
        };
        if let Some((models, sender, receiver)) = channel {
            drop(sender);
            let workspace = Arc::clone(self);
            let cancelled = Arc::new(AtomicBool::new(false));
            let preview_cancelled = Arc::clone(&cancelled);
            let worker = thread::spawn(move || {
                for chunk in receiver {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(_guard) = workspace.whisper.try_lock() else {
                        continue;
                    };
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let cfg = workspace.config_snapshot();
                    match pipeline::transcribe_preview(
                        |name| cfg.engine(name),
                        &models,
                        &language,
                        chunk,
                        JobControl {
                            cancelled: &preview_cancelled,
                            progress: None,
                        },
                    ) {
                        Ok(part) => {
                            if let Ok(mut transcript) = preview.lock() {
                                transcript.extend(part);
                            }
                            workspace.bump_revision();
                        }
                        Err(error) if !preview_cancelled.load(Ordering::Acquire) => {
                            eprintln!("Could not transcribe recording preview: {error}");
                        }
                        Err(_) => break,
                    }
                }
            });
            recorder.set_preview_worker(cancelled, worker);
        }
        self.bump_revision();
        Ok(meeting)
    }

    pub fn stop_recording(self: &Arc<Self>) -> Result<Meeting> {
        let mut recorder = self.recorder.lock().map_err(|_| INTERRUPTED)?;
        let id = recorder
            .active_id()
            .ok_or("진행 중인 녹음이 없습니다.")?
            .to_owned();
        let result = recorder.finish(|id, duration| self.store.finish_recording(id, duration));
        if let Err(error) = &result {
            if recorder.active_id().is_none() {
                if let Err(write_error) = self.store.fail(&id, &error.to_string()) {
                    eprintln!("Could not store recording failure: {write_error}");
                }
            }
        }
        self.set_recording_priority(false);
        drop(recorder);
        self.bump_revision();
        result
    }

    pub fn cancel_active_recording(self: &Arc<Self>) -> Result<()> {
        let mut recorder = self.recorder.lock().map_err(|_| INTERRUPTED)?;
        let Some(id) = recorder.active_id().map(str::to_owned) else {
            return Ok(());
        };
        recorder.cancel();
        self.set_recording_priority(false);
        drop(recorder);
        let _ = self.store.delete_meeting(&id, true);
        self.bump_revision();
        Ok(())
    }

    pub fn start_processing(self: &Arc<Self>, id: &str) -> Result<()> {
        self.queue_transcript(id, TranscriptMode::Resume, JobGlossary::Configured)
    }

    pub fn retranscribe(self: &Arc<Self>, id: &str, glossary: JobGlossary) -> Result<()> {
        self.queue_transcript(id, TranscriptMode::Replace, glossary)
    }

    fn queue_transcript(
        self: &Arc<Self>,
        id: &str,
        mode: TranscriptMode,
        glossary: JobGlossary,
    ) -> Result<()> {
        let cfg = self.config_snapshot();
        let mut models = cfg
            .whisper_model()
            .ok_or("먼저 Whisper 모델 경로를 지정하거나 sotes setup --models를 실행해 주세요.")?;
        if glossary == JobGlossary::Omit {
            models.glossary_prompt = None;
        }
        if !cfg.missing_engines().is_empty() {
            return Err("ffmpeg 및 whisper-cli 실행 엔진을 준비해 주세요.".into());
        }
        let language = cfg.language().to_owned();
        let meeting = match mode {
            TranscriptMode::Resume => self.store.queue(id)?,
            TranscriptMode::Replace => Some(self.store.queue_retranscription(id)?),
        };
        if let Some(meeting) = meeting {
            self.enqueue_job(ProcessingJob::Transcript(meeting, models, language, mode));
        }
        self.bump_revision();
        Ok(())
    }

    pub fn start_speaker_analysis(self: &Arc<Self>, id: &str) -> Result<()> {
        let cfg = self.config_snapshot();
        let models = cfg.speaker_models().ok_or(
            "먼저 화자 분리 모델(segmentation/embedding) 경로를 지정하거나 sotes setup --speakers를 실행해 주세요.",
        )?;
        if cfg.engine(diarization::ENGINE).is_none() || cfg.engine("ffmpeg").is_none() {
            return Err("참여자 분리 실행 엔진(sherpa-onnx, ffmpeg)을 준비해 주세요.".into());
        }
        if let Some(meeting) = self.store.queue_speakers(id)? {
            self.enqueue_job(ProcessingJob::Speakers(meeting, models));
        }
        self.bump_revision();
        Ok(())
    }

    pub fn rename_speakers(&self, id: &str, names: BTreeMap<u32, String>) -> Result<()> {
        self.store.rename_speakers(id, names)?;
        self.bump_revision();
        Ok(())
    }

    pub fn edit_transcript(
        &self,
        id: &str,
        blocks: Vec<Vec<TranscriptEdit>>,
        title: Option<TitleEdit>,
    ) -> Result<()> {
        self.store.edit_transcript(id, blocks, title)?;
        self.bump_revision();
        Ok(())
    }

    pub fn assign_speaker(&self, id: &str, change: SpeakerChange) -> Result<()> {
        self.store.assign_speaker(id, change)?;
        self.bump_revision();
        Ok(())
    }

    pub fn save_meeting_note(&self, id: &str, note: &str) -> Result<()> {
        self.store.save_note(id, note)?;
        self.bump_revision();
        Ok(())
    }

    pub fn copy_audio(&self, id: &str) -> Result<()> {
        let path = self.store.copyable_audio(id)?;
        clipboard::copy_file(&path)
    }

    pub fn copy_text(&self, text: &str) -> Result<()> {
        clipboard::copy_text(text)
    }

    pub fn shutdown(&self) {
        if let Ok(mut recorder) = self.recorder.lock() {
            if let Some(id) = recorder.active_id().map(str::to_owned) {
                recorder.cancel();
                let _ = self.store.fail(&id, INTERRUPTED);
            }
        }
        let mut processing = self.processing.lock().expect("processing");
        for queue in &mut processing.queues {
            queue.retain(|_| false);
        }
        for (_, cancelled) in processing.active.iter().flatten() {
            cancelled.store(true, Ordering::Release);
        }
        let _guard = self
            .processing_stopped
            .wait_while(processing, |processing| {
                processing.active.iter().any(Option::is_some)
            })
            .expect("processing");
    }

    fn enqueue_job(self: &Arc<Self>, job: ProcessingJob) {
        let stage = job.stage();
        let should_start = {
            let mut processing = self.processing.lock().expect("processing");
            if processing.deleting.contains(job.meeting_id()) {
                return;
            }
            processing.queues[stage as usize].enqueue(job)
        };
        if should_start {
            self.run_processing_queue(stage);
        }
        self.bump_revision();
    }

    fn set_recording_priority(self: &Arc<Self>, recording: bool) {
        let should_start = self.processing.lock().expect("processing").queues
            [ProcessingStage::Transcript as usize]
            .set_paused(recording);
        if should_start {
            self.run_processing_queue(ProcessingStage::Transcript);
        }
    }

    fn run_processing_queue(self: &Arc<Self>, stage: ProcessingStage) {
        let workspace = Arc::clone(self);
        thread::spawn(move || {
            let lane = stage as usize;
            loop {
                let (job, cancelled) = {
                    let mut processing = workspace.processing.lock().expect("processing");
                    let Some(job) = processing.queues[lane].next_job() else {
                        break;
                    };
                    let cancelled = Arc::new(AtomicBool::new(false));
                    processing.active[lane] =
                        Some((job.meeting_id().to_owned(), Arc::clone(&cancelled)));
                    (job, cancelled)
                };
                if let Ok(mut progress) = workspace.processing_progress.lock() {
                    progress[lane] = Some(ProcessingProgress {
                        meeting_id: job.meeting_id().to_owned(),
                        stage,
                        phase: JobProgress::Preparing,
                        started: Instant::now(),
                    });
                }
                workspace.bump_revision();
                let report = |phase| {
                    let mut changed = false;
                    if let Ok(mut progress) = workspace.processing_progress.lock() {
                        if let Some(progress) = progress[lane].as_mut() {
                            if progress.phase != phase {
                                progress.phase = phase;
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        workspace.bump_revision();
                    }
                };
                let control = JobControl {
                    cancelled: &cancelled,
                    progress: Some(&report),
                };
                match job {
                    ProcessingJob::Transcript(meeting, models, language, mode) => {
                        workspace.run_transcript_job(meeting, models, &language, mode, control);
                    }
                    ProcessingJob::Speakers(meeting, models) => {
                        let cfg = workspace.config_snapshot();
                        let result =
                            diarization::run(&cfg, &workspace.store, &meeting, &models, control);
                        if let Err(error) = result {
                            if let Err(write_error) =
                                workspace.store.fail_speakers(&meeting.id, &error.to_string())
                            {
                                eprintln!("Could not store speaker failure: {write_error}");
                            }
                        }
                    }
                }
                if let Ok(mut progress) = workspace.processing_progress.lock() {
                    progress[lane] = None;
                }
                workspace.processing.lock().expect("processing").active[lane] = None;
                workspace.processing_stopped.notify_all();
                workspace.bump_revision();
            }
        });
    }

    fn run_transcript_job(
        self: &Arc<Self>,
        meeting: Meeting,
        models: Models,
        language: &str,
        mode: TranscriptMode,
        control: JobControl<'_>,
    ) {
        let cfg = self.config_snapshot();
        let speaker_models = if cfg.engine(diarization::ENGINE).is_some() {
            cfg.speaker_models()
        } else {
            None
        };
        let result = match self.whisper.lock() {
            Ok(_guard) => pipeline::run(
                &cfg,
                &self.store,
                &meeting,
                &models,
                language,
                speaker_models.is_some(),
                mode,
                control,
            ),
            Err(_) => Err(INTERRUPTED.into()),
        };
        match result {
            Ok(queued) => {
                if let (Some(meeting), Some(models)) = (queued, speaker_models) {
                    self.enqueue_job(ProcessingJob::Speakers(meeting, models));
                }
            }
            Err(error) => {
                if let Err(write_error) = self.store.fail(&meeting.id, &error.to_string()) {
                    eprintln!("Could not store meeting failure: {write_error}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleting_one_meeting_only_cancels_its_active_and_queued_work() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let store = Store::new(scratch.path().join("app-data"))?;
        let source = scratch.path().join("test.wav");
        fs::write(&source, "test audio")?;
        let target = store.import_audio(&source, "queued")?;
        let other = store.import_audio(&source, "queued")?;
        let target_cancelled = Arc::new(AtomicBool::new(false));
        let other_cancelled = Arc::new(AtomicBool::new(false));
        let mut processing = Processing::default();
        processing.active = [
            Some((target.id.clone(), Arc::clone(&target_cancelled))),
            Some((other.id.clone(), Arc::clone(&other_cancelled))),
        ];
        let models = || Models {
            whisper: PathBuf::new(),
            glossary_prompt: None,
        };
        processing.queues[0].enqueue(ProcessingJob::Transcript(
            target.clone(),
            models(),
            "ko".into(),
            TranscriptMode::Resume,
        ));
        processing.queues[0].enqueue(ProcessingJob::Transcript(
            other.clone(),
            models(),
            "ko".into(),
            TranscriptMode::Resume,
        ));
        assert!(store.begin_transcription(&target.id)?);
        processing.begin_deletion(&target.id)?;
        assert!(processing.begin_deletion(&target.id).is_err());
        assert!(target_cancelled.load(Ordering::Acquire));
        assert!(!other_cancelled.load(Ordering::Acquire));
        assert!(processing.active_for(&target.id).next().is_some());
        assert!(store.delete_meeting(&target.id, false).is_err());
        store.fail(&target.id, "cancelled")?;
        processing.active[0] = None;
        assert!(processing.active_for(&target.id).next().is_none());
        store.delete_meeting(&target.id, false)?;
        assert!(!Path::new(&target.original).exists());
        assert!(Path::new(&other.original).exists());
        assert_eq!(
            processing.queues[0].next_job().unwrap().meeting_id(),
            other.id
        );
        assert!(processing.queues[0].next_job().is_none());
        Ok(())
    }

    #[test]
    fn omitting_the_glossary_changes_only_the_selected_retranscription_job() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let mut cfg = RuntimeConfig::for_test(scratch.path().join("data"));
        let model = scratch.path().join("model.bin");
        fs::write(&model, "model")?;
        cfg.file_config.models.whisper = Some(model.display().to_string());
        // The queue stays paused; no subprocess should start.
        let engine = std::env::current_exe()?.display().to_string();
        cfg.file_config.engines.ffmpeg = Some(engine.clone());
        cfg.file_config.engines.whisper = Some(engine);
        let config_path = cfg.config_path.clone();
        let workspace = Workspace::open(cfg)?;
        workspace.set_glossary(vec!["나래팀".into()])?;
        let saved_config = fs::read(&config_path)?;
        workspace.set_recording_priority(true);

        let source = scratch.path().join("recording.wav");
        fs::write(&source, "audio")?;
        for mode in [JobGlossary::Omit, JobGlossary::Configured] {
            let meeting = workspace.store.import_audio(&source, "ready")?;
            workspace.retranscribe(&meeting.id, mode)?;
        }
        let mut processing = workspace.processing.lock().unwrap();
        let queue = &mut processing.queues[ProcessingStage::Transcript as usize];
        assert!(queue.set_paused(false));
        for expected in [None, Some("나래팀")] {
            let Some(ProcessingJob::Transcript(_, models, _, TranscriptMode::Replace)) =
                queue.next_job()
            else {
                panic!("expected queued retranscription")
            };
            assert_eq!(models.glossary_prompt.as_deref(), expected);
        }
        assert_eq!(workspace.config_snapshot().file_config.glossary, ["나래팀"]);
        assert_eq!(fs::read(config_path)?, saved_config);
        Ok(())
    }

    #[test]
    fn persists_language_and_direct_model_paths_to_config_toml() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let cfg = RuntimeConfig::for_test(scratch.path().join("data"));
        let config_path = cfg.config_path.clone();
        let workspace = Workspace::open(cfg)?;

        let ext_whisper = scratch.path().join("external-whisper.bin");
        fs::write(&ext_whisper, b"ggml")?;

        workspace.set_language("en")?;
        workspace.set_model_path(ModelSlot::Whisper, Some(ext_whisper.clone()))?;

        let overview = workspace.overview()?;
        assert_eq!(overview.language, "en");
        assert!(overview.models_ready);
        assert_eq!(overview.whisper_model_path.as_deref(), Some(ext_whisper.as_path()));

        let reloaded = RuntimeConfig::load(Some(config_path), Some(scratch.path().join("data")), None)?;
        assert_eq!(reloaded.language(), "en");
        assert_eq!(reloaded.whisper_model().unwrap().whisper, ext_whisper);
        Ok(())
    }
}
