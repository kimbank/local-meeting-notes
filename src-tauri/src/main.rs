#[cfg(target_os = "macos")]
mod clipboard;
mod diarization;
#[cfg(target_os = "macos")]
mod dock_icon;
mod pipeline;
mod processing_queue;
mod recording;
mod store;

use pipeline::JobControl;
use processing_queue::ProcessingQueue;
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Condvar, Mutex,
    },
};
use store::{Meeting, Models, SpeakerModels, Store};
use tauri::{AppHandle, Emitter, Manager};

const INTERRUPTED: &str = "앱이 종료되어 처리가 중단되었습니다. 다시 시도할 수 있습니다.";
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Workspace {
    store: Store,
    whisper: Mutex<()>,
    processing: Mutex<Processing>,
    processing_stopped: Condvar,
    processing_progress: Mutex<[Option<ProcessingProgress>; 2]>,
    recorder: Mutex<recording::Recorder>,
}

#[derive(Default)]
struct Processing {
    queues: [ProcessingQueue<ProcessingJob>; 2],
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
    Transcript(Meeting, Models, recording::Preview),
    Speakers(Meeting, SpeakerModels),
}

#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum ProcessingStage {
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

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ProcessingProgress {
    meeting_id: String,
    stage: ProcessingStage,
    percent: u8,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Overview {
    meetings: Vec<Meeting>,
    models_ready: bool,
    missing_engines: Vec<String>,
    speaker_models_ready: bool,
    speaker_engine_ready: bool,
    recording_status: &'static str,
    recording_elapsed: u64,
    processing_progress: Vec<ProcessingProgress>,
}

#[tauri::command]
async fn overview(app: AppHandle) -> std::result::Result<Overview, String> {
    background(move || {
        let state = app.state::<Workspace>();
        let (recording_status, recording_elapsed, meetings) = {
            let recorder = state.recorder.lock().map_err(|_| INTERRUPTED)?;
            let (status, elapsed) = recorder.status();
            let mut meetings = state.store.list()?;
            if let Some(meeting) = meetings
                .iter_mut()
                .find(|entry| Some(entry.id.as_str()) == recorder.active_id())
            {
                meeting.duration = elapsed as f64;
                meeting.segments = recorder.preview();
            }
            (status, elapsed, meetings)
        };
        Ok(Overview {
            meetings,
            models_ready: state.store.models()?.is_some(),
            missing_engines: pipeline::missing_engines(&app),
            speaker_models_ready: state.store.speaker_models()?.is_some(),
            speaker_engine_ready: pipeline::engine(&app, diarization::ENGINE).is_some(),
            recording_status,
            recording_elapsed,
            processing_progress: state
                .processing_progress
                .lock()
                .ok()
                .map(|progress| progress.iter().flatten().cloned().collect())
                .unwrap_or_default(),
        })
    })
    .await
}

#[tauri::command]
async fn install_model_pack(app: AppHandle, path: PathBuf) -> std::result::Result<(), String> {
    background(move || app.state::<Workspace>().store.install_models(&path)).await
}

#[tauri::command]
async fn import_audio(app: AppHandle, path: PathBuf) -> std::result::Result<Meeting, String> {
    background(move || add_audio(&app, &path)).await
}

#[tauri::command]
async fn delete_meeting(app: AppHandle, id: String) -> std::result::Result<(), String> {
    background(move || {
        let state = app.state::<Workspace>();
        let mut recorder = state.recorder.lock().map_err(|_| INTERRUPTED)?;
        let mut processing = state.processing.lock().expect("processing");
        processing.begin_deletion(&id)?;
        drop(processing);

        let had_recording = recorder.active_id() == Some(id.as_str());
        if had_recording {
            recorder.cancel();
            set_recording_priority(&app, false);
        }
        drop(recorder);

        let processing = state.processing.lock().expect("processing");
        let processing = state
            .processing_stopped
            .wait_while(processing, |processing| {
                processing.active_for(&id).next().is_some()
            })
            .expect("processing");
        drop(processing);
        let result = state.store.delete_meeting(&id, had_recording);
        if had_recording {
            if let Err(error) = &result {
                let _ = state.store.fail(&id, &error.to_string());
            }
        }
        state
            .processing
            .lock()
            .expect("processing")
            .deleting
            .remove(&id);
        let _ = app.emit("processing-state-changed", ());
        result
    })
    .await
}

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
    };
    processing.queues[0].enqueue(ProcessingJob::Transcript(
        target.clone(),
        models(),
        Default::default(),
    ));
    processing.queues[0].enqueue(ProcessingJob::Transcript(
        other.clone(),
        models(),
        Default::default(),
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
    assert!(!std::path::Path::new(&target.original).exists());
    assert!(std::path::Path::new(&other.original).exists());
    assert_eq!(
        processing.queues[0].next_job().unwrap().meeting_id(),
        other.id
    );
    assert!(processing.queues[0].next_job().is_none());
    Ok(())
}

fn add_audio(app: &AppHandle, path: &std::path::Path) -> Result<Meeting> {
    let state = app.state::<Workspace>();
    let models = state
        .store
        .models()?
        .filter(|_| pipeline::missing_engines(app).is_empty());
    let status = if models.is_some() {
        "queued"
    } else {
        "waiting"
    };
    let meeting = state.store.import_audio(path, status)?;
    if let Some(models) = models {
        process(app.clone(), meeting.clone(), models, Default::default());
    }
    Ok(meeting)
}

#[tauri::command]
async fn start_recording(app: AppHandle, title: String) -> std::result::Result<Meeting, String> {
    background(move || {
        recording::authorize_microphone()?;
        let state = app.state::<Workspace>();
        let models = state
            .store
            .models()?
            .filter(|_| pipeline::missing_engines(&app).is_empty());
        let channel = models.map(|models| {
            let (sender, receiver) = mpsc::sync_channel(2);
            (models, sender, receiver)
        });
        let mut recorder = state.recorder.lock().map_err(|_| INTERRUPTED)?;
        if recorder.active_id().is_some() {
            return Err("진행 중인 녹음을 먼저 저장해 주세요.".into());
        }
        let meeting = state.store.create_recording(&title)?;
        set_recording_priority(&app, true);
        let started = recorder.start(
            meeting.id.clone(),
            PathBuf::from(&meeting.original),
            channel.as_ref().map(|(_, sender, _)| sender.clone()),
        );
        let (stop, preview) = match started {
            Ok(capture) => capture,
            Err(error) => {
                set_recording_priority(&app, false);
                if let Err(cleanup) = state.store.discard_unstarted_recording(&meeting) {
                    eprintln!("Could not remove unstarted recording: {cleanup}");
                }
                return Err(error);
            }
        };
        if let Some((models, sender, receiver)) = channel {
            drop(sender);
            let app = app.clone();
            let cancelled = Arc::new(AtomicBool::new(false));
            let preview_cancelled = Arc::clone(&cancelled);
            let worker = std::thread::spawn(move || {
                let state = app.state::<Workspace>();
                for chunk in receiver {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(_guard) = state.whisper.try_lock() else {
                        continue;
                    };
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    match pipeline::transcribe_preview(
                        |name| pipeline::engine(&app, name),
                        &models,
                        chunk,
                        JobControl {
                            cancelled: &preview_cancelled,
                            progress: None,
                        },
                    ) {
                        Ok(part) => {
                            if let Ok(mut transcript) = preview.lock() {
                                transcript.model = Some(models.whisper.clone());
                                transcript.parts.push(part);
                            }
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
        Ok(meeting)
    })
    .await
}

#[tauri::command]
async fn stop_recording(app: AppHandle) -> std::result::Result<Meeting, String> {
    background(move || {
        let state = app.state::<Workspace>();
        let models = state
            .store
            .models()?
            .filter(|_| pipeline::missing_engines(&app).is_empty());
        let status = if models.is_some() {
            "queued"
        } else {
            "waiting"
        };
        let mut recorder = state.recorder.lock().map_err(|_| INTERRUPTED)?;
        let id = recorder
            .active_id()
            .ok_or("진행 중인 녹음이 없습니다.")?
            .to_owned();
        let result =
            recorder.finish(|id, duration| state.store.finish_recording(id, duration, status));
        if let Err(error) = &result {
            if recorder.active_id().is_none() {
                if let Err(write_error) = state.store.fail(&id, &error.to_string()) {
                    eprintln!("Could not store recording failure: {write_error}");
                }
            }
        }
        if let Ok((meeting, preview)) = &result {
            if let Some(models) = models {
                process(app.clone(), meeting.clone(), models, preview.clone());
            }
        }
        set_recording_priority(&app, false);
        drop(recorder);
        result.map(|(meeting, _)| meeting)
    })
    .await
}

#[tauri::command]
async fn install_speaker_pack(app: AppHandle, path: PathBuf) -> std::result::Result<(), String> {
    background(move || app.state::<Workspace>().store.install_speaker_models(&path)).await
}

#[tauri::command]
async fn start_speaker_analysis(app: AppHandle, id: String) -> std::result::Result<(), String> {
    background(move || {
        let state = app.state::<Workspace>();
        let models = state
            .store
            .speaker_models()?
            .ok_or("먼저 참여자 모델 팩을 설치해 주세요.")?;
        if pipeline::engine(&app, diarization::ENGINE).is_none()
            || pipeline::engine(&app, "ffmpeg").is_none()
        {
            return Err("참여자 분리 실행 엔진을 준비해 주세요.".into());
        }
        if let Some(meeting) = state.store.queue_speakers(&id, None)? {
            process_speakers(app.clone(), meeting, models);
        }
        Ok(())
    })
    .await
}

#[tauri::command]
async fn rename_speakers(
    app: AppHandle,
    id: String,
    names: BTreeMap<u32, String>,
) -> std::result::Result<(), String> {
    background(move || app.state::<Workspace>().store.rename_speakers(&id, names)).await
}

#[tauri::command]
async fn edit_transcript(
    app: AppHandle,
    id: String,
    blocks: Vec<Vec<store::TranscriptEdit>>,
    title: Option<store::TitleEdit>,
) -> std::result::Result<(), String> {
    background(move || {
        app.state::<Workspace>()
            .store
            .edit_transcript(&id, blocks, title)
    })
    .await
}

#[tauri::command]
async fn assign_speaker(
    app: AppHandle,
    id: String,
    change: store::SpeakerChange,
) -> std::result::Result<(), String> {
    background(move || app.state::<Workspace>().store.assign_speaker(&id, change)).await
}

#[tauri::command]
async fn save_meeting_note(
    app: AppHandle,
    id: String,
    note: String,
) -> std::result::Result<(), String> {
    background(move || app.state::<Workspace>().store.save_note(&id, &note)).await
}

#[tauri::command]
async fn start_processing(app: AppHandle, id: String) -> std::result::Result<(), String> {
    background(move || {
        let state = app.state::<Workspace>();
        let models = state
            .store
            .models()?
            .ok_or("먼저 로컬 모델 팩을 설치해 주세요.")?;
        if !pipeline::missing_engines(&app).is_empty() {
            return Err("실행 엔진을 준비해 주세요.".into());
        }
        if let Some(meeting) = state.store.queue(&id)? {
            process(app.clone(), meeting, models, Default::default());
        }
        Ok(())
    })
    .await
}

#[tauri::command]
fn copy_audio(app: AppHandle, id: String) -> std::result::Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let path = app
            .state::<Workspace>()
            .store
            .copyable_audio(&id)
            .map_err(|error| error.to_string())?;
        clipboard::copy_file(&path).map_err(|error| error.to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, id);
        Err("녹음 파일 복사는 macOS에서 지원합니다.".into())
    }
}

#[tauri::command]
fn copy_text(text: String) -> std::result::Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        clipboard::copy_text(&text).map_err(|error| error.to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = text;
        Err("전사문 복사는 macOS에서 지원합니다.".into())
    }
}

async fn background<T: Send + 'static>(
    action: impl FnOnce() -> Result<T> + Send + 'static,
) -> std::result::Result<T, String> {
    tauri::async_runtime::spawn_blocking(action)
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

fn process(app: AppHandle, meeting: Meeting, models: Models, preview: recording::Preview) {
    enqueue_job(&app, ProcessingJob::Transcript(meeting, models, preview));
}

fn process_speakers(app: AppHandle, meeting: Meeting, models: SpeakerModels) {
    enqueue_job(&app, ProcessingJob::Speakers(meeting, models));
}

fn enqueue_job(app: &AppHandle, job: ProcessingJob) {
    let state = app.state::<Workspace>();
    let stage = job.stage();
    let should_start = {
        let mut processing = state.processing.lock().expect("processing");
        if processing.deleting.contains(job.meeting_id()) {
            return;
        }
        processing.queues[stage as usize].enqueue(job)
    };
    if should_start {
        run_processing_queue(app.clone(), stage);
    }
    let _ = app.emit("processing-state-changed", ());
}

fn set_recording_priority(app: &AppHandle, recording: bool) {
    let state = app.state::<Workspace>();
    let should_start = state.processing.lock().expect("processing").queues
        [ProcessingStage::Transcript as usize]
        .set_paused(recording);
    if should_start {
        run_processing_queue(app.clone(), ProcessingStage::Transcript);
    }
}

fn run_processing_queue(app: AppHandle, stage: ProcessingStage) {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Workspace>();
        let lane = stage as usize;
        loop {
            let (job, cancelled) = {
                let mut processing = state.processing.lock().expect("processing");
                let Some(job) = processing.queues[lane].next_job() else {
                    break;
                };
                let cancelled = Arc::new(AtomicBool::new(false));
                processing.active[lane] =
                    Some((job.meeting_id().to_owned(), Arc::clone(&cancelled)));
                (job, cancelled)
            };
            if let Ok(mut progress) = state.processing_progress.lock() {
                progress[lane] = Some(ProcessingProgress {
                    meeting_id: job.meeting_id().to_owned(),
                    stage,
                    percent: 0,
                });
            }
            let report = |percent| {
                if let Ok(mut progress) = state.processing_progress.lock() {
                    if let Some(progress) = progress[lane].as_mut() {
                        progress.percent = percent;
                    }
                }
            };
            let control = JobControl {
                cancelled: &cancelled,
                progress: Some(&report),
            };
            match job {
                ProcessingJob::Transcript(meeting, models, preview) => {
                    run_transcript_job(&app, &state, meeting, models, preview, control);
                }
                ProcessingJob::Speakers(meeting, models) => {
                    let result =
                        diarization::run(&app, &state.store, &meeting, &models, None, control);
                    if let Err(error) = result {
                        if let Err(write_error) =
                            state.store.fail_speakers(&meeting.id, &error.to_string())
                        {
                            eprintln!("Could not store speaker failure: {write_error}");
                        }
                    }
                }
            }
            if let Ok(mut progress) = state.processing_progress.lock() {
                progress[lane] = None;
            }
            state.processing.lock().expect("processing").active[lane] = None;
            state.processing_stopped.notify_all();
            let _ = app.emit("processing-state-changed", ());
        }
    });
}

fn run_transcript_job(
    app: &AppHandle,
    state: &Workspace,
    meeting: Meeting,
    models: Models,
    preview: recording::Preview,
    control: JobControl<'_>,
) {
    let speaker_models = if pipeline::engine(app, diarization::ENGINE).is_some() {
        match state.store.speaker_models() {
            Ok(models) => models,
            Err(error) => {
                eprintln!("Could not load speaker models: {error}");
                None
            }
        }
    } else {
        None
    };
    let result = match state.whisper.lock() {
        Ok(_guard) => pipeline::run(
            app,
            &state.store,
            &meeting,
            &models,
            speaker_models.is_some(),
            preview
                .lock()
                .map(|mut transcript| std::mem::take(&mut *transcript))
                .unwrap_or_default(),
            control,
        ),
        Err(_) => Err(INTERRUPTED.into()),
    };
    match result {
        Ok(queued) => {
            if let (Some(meeting), Some(models)) = (queued, speaker_models) {
                enqueue_job(app, ProcessingJob::Speakers(meeting, models));
            }
        }
        Err(error) => {
            if let Err(write_error) = state.store.fail(&meeting.id, &error.to_string()) {
                eprintln!("Could not store meeting failure: {write_error}");
            }
        }
    }
}

#[tauri::command]
fn set_dock_icon(app: AppHandle, color: Option<String>) -> std::result::Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        dock_icon::set(&app, color.as_deref())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, color);
        Ok(())
    }
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let root = app.path().app_data_dir()?;
            fs::create_dir_all(&root)?;
            let mut store =
                Store::new(root).map_err(|error| std::io::Error::other(error.to_string()))?;
            if let Ok(resources) = app.path().resource_dir() {
                store = store.with_bundled_models(resources.join("offline-models"));
            }
            app.manage(Workspace {
                store,
                whisper: Mutex::new(()),
                processing: Mutex::new(Processing::default()),
                processing_stopped: Condvar::new(),
                processing_progress: Mutex::new(Default::default()),
                recorder: Mutex::new(recording::Recorder::default()),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            overview,
            set_dock_icon,
            install_model_pack,
            import_audio,
            delete_meeting,
            copy_audio,
            copy_text,
            start_processing,
            start_recording,
            stop_recording,
            install_speaker_pack,
            start_speaker_analysis,
            rename_speakers,
            edit_transcript,
            save_meeting_note,
            assign_speaker
        ])
        .run(tauri::generate_context!())
        .expect("could not start Sotes");
}
