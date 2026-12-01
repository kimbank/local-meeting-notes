use crate::{store::Segment, Result};
use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    FromSample, Sample, SampleFormat, SizedSample,
};
use std::{
    fs,
    io::BufWriter,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const NO_SAMPLES: &str = "마이크 입력을 받지 못했습니다. macOS 개인정보 보호 및 보안에서 마이크 권한과 입력 장치를 확인해 주세요.";

const PREVIEW_MIN_SECONDS: usize = 5;
const PREVIEW_MAX_SECONDS: usize = 10;
const QUIET_FRAMES: usize = 12; // 240 ms at 20 ms per frame.
const QUIET_RMS: i64 = 220;

pub struct PreviewChunk {
    pub samples: Vec<i16>,
    pub sample_rate: u32,
    pub first_sample: u64,
}

struct PreviewBuffer {
    sender: SyncSender<PreviewChunk>,
    sample_rate: u32,
    pending: Vec<i16>,
    first_sample: u64,
    frame_energy: i64,
    quiet_frames: usize,
    has_voice: bool,
}

impl PreviewBuffer {
    fn new(sender: SyncSender<PreviewChunk>, sample_rate: u32) -> Self {
        Self {
            sender,
            sample_rate,
            pending: Vec::with_capacity(sample_rate as usize * PREVIEW_MAX_SECONDS),
            first_sample: 0,
            frame_energy: 0,
            quiet_frames: 0,
            has_voice: false,
        }
    }

    fn push(&mut self, mut input: &[i16]) {
        let rate = self.sample_rate as usize;
        let frame = (rate / 50).max(1);
        let maximum = rate * PREVIEW_MAX_SECONDS;
        while !input.is_empty() {
            let frame_remaining = frame - self.pending.len() % frame;
            let chunk_remaining = maximum - self.pending.len();
            let (next, rest) =
                input.split_at(frame_remaining.min(chunk_remaining).min(input.len()));
            self.frame_energy += next
                .iter()
                .map(|&sample| i64::from(sample).pow(2))
                .sum::<i64>();
            self.pending.extend_from_slice(next);
            input = rest;

            if next.len() == frame_remaining || self.pending.len() == maximum {
                let frame_len = frame - frame_remaining + next.len();
                let quiet = self.frame_energy < QUIET_RMS.pow(2) * frame_len as i64;
                self.quiet_frames = if quiet { self.quiet_frames + 1 } else { 0 };
                self.has_voice |= !quiet;
                self.frame_energy = 0;

                let pause = self.pending.len() >= rate * PREVIEW_MIN_SECONDS
                    && self.quiet_frames >= QUIET_FRAMES;
                if pause || self.pending.len() == maximum {
                    self.send_chunk(maximum);
                }
            }
        }
    }

    fn send_chunk(&mut self, capacity: usize) {
        let count = self.pending.len();
        if self.has_voice {
            let samples = std::mem::replace(&mut self.pending, Vec::with_capacity(capacity));
            // Backpressure only affects the preview. Every sample is written to WAV.
            let _ = self.sender.try_send(PreviewChunk {
                samples,
                sample_rate: self.sample_rate,
                first_sample: self.first_sample,
            });
        } else {
            self.pending.clear();
        }
        self.first_sample += count as u64;
        self.quiet_frames = 0;
        self.has_voice = false;
    }
}

pub struct PreviewPart {
    pub start: f64,
    pub end: f64,
    pub segments: Vec<Segment>,
}

#[derive(Default)]
pub struct PreviewTranscript {
    pub model: Option<PathBuf>,
    pub language: Option<String>,
    pub parts: Vec<PreviewPart>,
}

pub type Preview = Arc<Mutex<PreviewTranscript>>;

enum State {
    Capturing {
        id: String,
        stop: Arc<AtomicBool>,
        preview: Preview,
        preview_worker: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
        worker: JoinHandle<Result<f64>>,
        started: Instant,
    },
    Saved {
        id: String,
        duration: f64,
        preview: Preview,
    },
}

#[derive(Default)]
pub struct Recorder {
    state: Option<State>,
}

impl Recorder {
    pub fn status(&self) -> (&'static str, u64) {
        match &self.state {
            Some(State::Capturing { started, .. }) => ("recording", started.elapsed().as_secs()),
            Some(State::Saved { duration, .. }) => ("saved", *duration as u64),
            None => ("idle", 0),
        }
    }

    pub fn active_id(&self) -> Option<&str> {
        match &self.state {
            Some(State::Capturing { id, .. } | State::Saved { id, .. }) => Some(id),
            None => None,
        }
    }

    pub fn preview(&self) -> Vec<Segment> {
        match &self.state {
            Some(State::Capturing { preview, .. }) => preview
                .lock()
                .map(|preview| {
                    preview
                        .parts
                        .iter()
                        .flat_map(|part| &part.segments)
                        .cloned()
                        .enumerate()
                        .map(|(index, mut segment)| {
                            segment.id = index + 1;
                            segment
                        })
                        .collect()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    pub fn start(
        &mut self,
        id: String,
        path: PathBuf,
        preview_sender: Option<SyncSender<PreviewChunk>>,
    ) -> Result<(Arc<AtomicBool>, Preview)> {
        if self.state.is_some() {
            return Err("진행 중인 녹음을 먼저 저장해 주세요.".into());
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let (ready, ready_result) = mpsc::sync_channel(0);
        let worker = thread::spawn(move || capture(&path, stopped, ready, preview_sender));
        if ready_result.recv().is_err() {
            return Err(worker
                .join()
                .map_err(|_| "녹음을 시작할 수 없습니다.")?
                .err()
                .unwrap_or_else(|| "녹음을 시작할 수 없습니다.".into()));
        }
        let preview = Preview::default();
        self.state = Some(State::Capturing {
            id,
            stop: Arc::clone(&stop),
            preview: Arc::clone(&preview),
            preview_worker: None,
            worker,
            started: Instant::now(),
        });
        Ok((stop, preview))
    }

    pub fn set_preview_worker(&mut self, cancelled: Arc<AtomicBool>, worker: JoinHandle<()>) {
        if let Some(State::Capturing { preview_worker, .. }) = &mut self.state {
            *preview_worker = Some((cancelled, worker));
        }
    }

    pub fn cancel(&mut self) {
        if let Some(State::Capturing {
            stop,
            worker,
            preview_worker,
            ..
        }) = self.state.take()
        {
            stop.store(true, Ordering::Release);
            if let Some((cancelled, _)) = &preview_worker {
                cancelled.store(true, Ordering::Release);
            }
            let _ = worker.join();
            if let Some((_, worker)) = preview_worker {
                let _ = worker.join();
            }
        }
    }

    pub fn finish<T>(&mut self, save: impl FnOnce(&str, f64) -> Result<T>) -> Result<(T, Preview)> {
        let (id, duration, preview) = match self.state.take() {
            Some(State::Capturing {
                id,
                stop,
                worker,
                preview,
                preview_worker,
                ..
            }) => {
                stop.store(true, Ordering::Release);
                let captured = worker.join();
                if let Some((_, worker)) = preview_worker {
                    let _ = worker.join();
                }
                let duration = captured.map_err(|_| "녹음 작업이 중단되었습니다.")??;
                (id, duration, preview)
            }
            Some(State::Saved {
                id,
                duration,
                preview,
            }) => (id, duration, preview),
            None => return Err("진행 중인 녹음이 없습니다.".into()),
        };
        match save(&id, duration) {
            Ok(result) => Ok((result, preview)),
            Err(error) => {
                self.state = Some(State::Saved {
                    id,
                    duration,
                    preview,
                });
                Err(error)
            }
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if let Some(State::Capturing { stop, .. }) = &self.state {
            stop.store(true, Ordering::Release);
        }
    }
}

enum Input {
    Samples(Vec<i16>),
    Error(String),
}

type Writer = hound::WavWriter<BufWriter<fs::File>>;

fn capture(
    path: &Path,
    stopped: Arc<AtomicBool>,
    ready: SyncSender<()>,
    preview_sender: Option<SyncSender<PreviewChunk>>,
) -> Result<f64> {
    let device = cpal::default_host()
        .default_input_device()
        .ok_or("사용할 수 있는 마이크가 없습니다.")?;
    let supported = device.default_input_config()?;
    let config = supported.config();
    let channels = usize::from(config.channels);
    if channels == 0 {
        return Err(NO_SAMPLES.into());
    }
    let sample_rate = config.sample_rate.0;
    let mut writer = hound::WavWriter::create(
        path,
        hound::WavSpec {
            channels: 1,
            sample_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )?;
    let (sender, receiver) = mpsc::sync_channel(48);
    let missed = Arc::new(AtomicBool::new(false));
    let stream = match supported.sample_format() {
        SampleFormat::F32 => {
            input_stream::<f32>(&device, &config, channels, sender, Arc::clone(&missed))
        }
        SampleFormat::F64 => {
            input_stream::<f64>(&device, &config, channels, sender, Arc::clone(&missed))
        }
        SampleFormat::I16 => {
            input_stream::<i16>(&device, &config, channels, sender, Arc::clone(&missed))
        }
        SampleFormat::I32 => {
            input_stream::<i32>(&device, &config, channels, sender, Arc::clone(&missed))
        }
        SampleFormat::U16 => {
            input_stream::<u16>(&device, &config, channels, sender, Arc::clone(&missed))
        }
        _ => return Err("이 마이크의 오디오 형식을 지원하지 않습니다.".into()),
    }?;
    stream.play()?;
    ready.send(())?;
    let mut preview = preview_sender.map(|sender| PreviewBuffer::new(sender, sample_rate));
    let mut last_flush = Instant::now();
    let mut samples_written = 0;
    let mut fault = None;
    while !stopped.load(Ordering::Acquire) {
        match receiver.recv_timeout(Duration::from_millis(40)) {
            Ok(input) => match write_input(&mut writer, input, preview.as_mut()) {
                Ok(count) => {
                    samples_written += count;
                    if last_flush.elapsed() >= Duration::from_secs(1) {
                        if let Err(error) = writer.flush() {
                            fault = Some(error.into());
                            break;
                        }
                        last_flush = Instant::now();
                    }
                }
                Err(error) => {
                    fault = Some(error);
                    break;
                }
            },
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    drop(stream);
    for input in receiver.try_iter() {
        match write_input(&mut writer, input, None) {
            Ok(count) => samples_written += count,
            Err(error) => {
                fault.get_or_insert(error);
            }
        }
    }
    if let Err(error) = writer.finalize() {
        fault.get_or_insert(error.into());
    }
    if missed.load(Ordering::Acquire) {
        fault.get_or_insert_with(|| "녹음 데이터 일부를 놓쳤습니다.".into());
    }
    if let Some(error) = fault {
        return Err(error);
    }
    if samples_written == 0 {
        return Err(NO_SAMPLES.into());
    }
    Ok(samples_written as f64 / f64::from(sample_rate))
}

fn write_input(
    writer: &mut Writer,
    input: Input,
    preview: Option<&mut PreviewBuffer>,
) -> Result<usize> {
    match input {
        Input::Samples(samples) => {
            let length = samples.len();
            let mut samples_writer = writer.get_i16_writer(length as u32);
            for &sample in &samples {
                samples_writer.write_sample(sample);
            }
            samples_writer.flush()?;
            if let Some(preview) = preview {
                preview.push(&samples);
            }
            Ok(length)
        }
        Input::Error(error) => Err(format!("마이크 입력이 중단되었습니다. {error}").into()),
    }
}

fn input_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    channels: usize,
    sender: SyncSender<Input>,
    missed: Arc<AtomicBool>,
) -> std::result::Result<cpal::Stream, cpal::BuildStreamError>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let fault_sender = sender.clone();
    let input_missed = Arc::clone(&missed);
    device.build_input_stream(
        config,
        move |data: &[T], _| {
            let samples = mono(data, channels);
            if let Err(mpsc::TrySendError::Full(_)) = sender.try_send(Input::Samples(samples)) {
                input_missed.store(true, Ordering::Release);
            }
        },
        move |error| {
            if let Err(mpsc::TrySendError::Full(_)) =
                fault_sender.try_send(Input::Error(error.to_string()))
            {
                missed.store(true, Ordering::Release);
            }
        },
        None,
    )
}

fn mono<T: Sample>(input: &[T], channels: usize) -> Vec<i16>
where
    f32: FromSample<T>,
{
    input
        .chunks_exact(channels)
        .map(|frame| {
            let mixed = frame
                .iter()
                .map(|sample| sample.to_sample::<f32>())
                .sum::<f32>()
                / channels as f32;
            (mixed.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopped_recording_can_retry_library_save() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = crate::store::Store::new(workspace.path().to_path_buf())?;
        let meeting = store.create_recording("검증 녹음")?;
        assert_eq!(store.list()?[0].status, "recording");
        let id = meeting.id.clone();
        let path = meeting.original;
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            while !worker_stop.load(Ordering::Acquire) {
                thread::yield_now();
            }
            let mut wav = hound::WavWriter::create(
                &path,
                hound::WavSpec {
                    channels: 1,
                    sample_rate: 48000,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )?;
            write_input(&mut wav, Input::Samples(vec![1200, -900]), None)?;
            wav.finalize()?;
            Ok(2.0 / 48000.0)
        });
        let mut recorder = Recorder {
            state: Some(State::Capturing {
                id: id.clone(),
                preview: Preview::default(),
                preview_worker: None,
                stop,
                worker,
                started: Instant::now(),
            }),
        };
        assert!(recorder
            .finish::<()>(|_, _| Err("temporary storage failure".into()))
            .is_err());
        assert_eq!(recorder.status().0, "saved");
        let (meeting, _) =
            recorder.finish(|id, duration| store.finish_recording(id, duration, "queued"))?;
        assert_eq!(meeting.id, id);
        assert_eq!(store.list()?.len(), 1);
        assert_eq!(recorder.status().0, "idle");
        assert_eq!(meeting.title, "검증 녹음");
        assert_eq!(hound::WavReader::open(&meeting.original)?.duration(), 2);
        Ok(())
    }

    #[test]
    fn joins_capture_and_preview_before_deleting_a_recording() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = crate::store::Store::new(workspace.path().to_path_buf())?;
        let meeting = store.create_recording("검증 녹음")?;
        let path = PathBuf::from(&meeting.original);
        let capture_path = path.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let capture_stop = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            while !capture_stop.load(Ordering::Acquire) {
                thread::yield_now();
            }
            fs::write(capture_path, "last audio write")?;
            Ok(1.0)
        });
        let mut recorder = Recorder {
            state: Some(State::Capturing {
                id: meeting.id.clone(),
                stop,
                preview: Preview::default(),
                preview_worker: None,
                worker,
                started: Instant::now(),
            }),
        };
        let preview_cancelled = Arc::new(AtomicBool::new(false));
        let preview_stop = Arc::clone(&preview_cancelled);
        let (stopped, preview_finished) = mpsc::channel();
        recorder.set_preview_worker(
            preview_cancelled,
            thread::spawn(move || {
                while !preview_stop.load(Ordering::Acquire) {
                    thread::yield_now();
                }
                stopped.send(()).unwrap();
            }),
        );
        assert!(store.delete_meeting(&meeting.id, false).is_err());
        recorder.cancel();
        preview_finished.try_recv()?;
        assert_eq!(fs::read_to_string(&path)?, "last audio write");
        assert!(recorder.active_id().is_none());
        store.delete_meeting(&meeting.id, true)?;
        assert!(!path.exists());
        assert!(store.list()?.is_empty());
        Ok(())
    }

    #[test]
    fn preview_prefers_pauses_but_bounds_continuous_speech() -> Result<()> {
        let (sender, receiver) = mpsc::sync_channel(2);
        let mut preview = PreviewBuffer::new(sender, 1000);
        preview.push(&[1000; 5200]);
        assert!(receiver.try_recv().is_err());
        // Audio callbacks may split a 20 ms analysis frame.
        preview.push(&[0; 13]);
        preview.push(&[0; 227]);
        let first = receiver.try_recv()?;
        assert_eq!(first.first_sample, 0);
        assert_eq!(first.samples.len(), 5440);
        preview.push(&[1000; 10000]);
        let second = receiver.try_recv()?;
        assert_eq!(second.first_sample, 5440);
        assert_eq!(second.samples.len(), 10000);
        Ok(())
    }

    #[test]
    fn preview_offsets_survive_silence_and_backpressure() -> Result<()> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let mut preview = PreviewBuffer::new(sender, 1000);
        preview.push(&[0; 5000]);
        preview.push(&[1000; 20000]);
        let first = receiver.try_recv()?;
        assert_eq!(first.first_sample, 5000);
        assert_eq!(first.samples.len(), 10000);
        preview.push(&[1000; 10000]);
        assert_eq!(receiver.try_recv()?.first_sample, 25000);
        Ok(())
    }

    #[test]
    fn mixes_microphone_frames_and_writes_pcm() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("test.wav");
        let mut writer = hound::WavWriter::create(
            &path,
            hound::WavSpec {
                channels: 1,
                sample_rate: 48000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )?;
        assert_eq!(
            write_input(
                &mut writer,
                Input::Samples(mono(&[1.0f32, 1.0, 1.0, -1.0], 2)),
                None
            )?,
            2
        );
        writer.finalize()?;
        let mut reader = hound::WavReader::open(path)?;
        assert_eq!(
            reader.samples::<i16>().collect::<hound::Result<Vec<_>>>()?,
            [32767, 0]
        );
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub fn authorize_microphone() -> Result<()> {
    use objc2::runtime::Bool;
    use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};

    // AVMediaTypeAudio is the AVFoundation constant accepted by both selectors.
    let media = unsafe { AVMediaTypeAudio }.ok_or("macOS 마이크 권한을 확인할 수 없습니다.")?;
    let status = unsafe { AVCaptureDevice::authorizationStatusForMediaType(media) };
    if status == AVAuthorizationStatus::Authorized {
        return Ok(());
    }
    if status == AVAuthorizationStatus::NotDetermined {
        let (sender, receiver) = mpsc::channel();
        let completion = block2::RcBlock::new(move |granted: Bool| {
            let _ = sender.send(granted.as_bool());
        });
        // The completion is retained by AVFoundation and updates only the channel.
        unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(media, &completion) };
        if receiver
            .recv_timeout(Duration::from_secs(120))
            .map_err(|_| "마이크 권한 요청에 응답해 주세요.")?
        {
            return Ok(());
        }
    }
    Err("마이크 접근이 허용되지 않았습니다. 시스템 설정 → 개인정보 보호 및 보안 → 마이크에서 현재 터미널 앱을 허용해 주세요.".into())
}

#[cfg(not(target_os = "macos"))]
pub fn authorize_microphone() -> Result<()> {
    Ok(())
}
