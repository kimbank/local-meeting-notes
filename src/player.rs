use crate::{config::RuntimeConfig, Result};
use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    Sample, SampleFormat, SizedSample,
};
use std::{
    collections::VecDeque,
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

#[derive(Clone, Debug, Default)]
pub struct PlayerSnapshot {
    pub meeting_id: Option<String>,
    pub playing: bool,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub error: Option<String>,
}

enum PlayerCommand {
    PlayAt {
        meeting_id: String,
        original_path: String,
        seconds: f64,
    },
    Toggle {
        meeting_id: String,
        original_path: String,
        fallback_duration: f64,
    },
    Pause,
    SeekRelative {
        delta_secs: f64,
    },
    StopIfMeeting {
        meeting_id: String,
    },
    Shutdown,
}

#[derive(Default)]
struct SharedState {
    meeting_id: Option<String>,
    playing: bool,
    position_secs: f64,
    duration_secs: f64,
    error: Option<String>,
}

struct RingBuffer {
    samples: VecDeque<f32>,
    playing: AtomicBool,
    played_output_frames: AtomicU64,
    seek_base_secs: Mutex<f64>,
    output_rate: AtomicU64,
}

impl RingBuffer {
    fn new() -> Self {
        Self {
            samples: VecDeque::with_capacity(48000 * 4),
            playing: AtomicBool::new(false),
            played_output_frames: AtomicU64::new(0),
            seek_base_secs: Mutex::new(0.0),
            output_rate: AtomicU64::new(48000),
        }
    }

    fn current_position_secs(&self) -> f64 {
        let base = *self.seek_base_secs.lock().unwrap();
        let rate = self.output_rate.load(Ordering::Acquire).max(1) as f64;
        let played = self.played_output_frames.load(Ordering::Acquire) as f64;
        base + played / rate
    }
}

struct CachedSource {
    meeting_id: String,
    original_path: String,
    wav_path: PathBuf,
    _temp: Option<tempfile::TempDir>,
    duration_secs: f64,
}

pub struct AudioPlayer {
    tx: Sender<PlayerCommand>,
    shared: Arc<Mutex<SharedState>>,
    revision: Arc<AtomicU64>,
    worker: Option<JoinHandle<()>>,
}

impl AudioPlayer {
    pub fn new(config: Arc<Mutex<RuntimeConfig>>) -> Self {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Mutex::new(SharedState::default()));
        let revision = Arc::new(AtomicU64::new(1));
        let worker_shared = Arc::clone(&shared);
        let worker_rev = Arc::clone(&revision);
        let worker = thread::spawn(move || {
            player_worker(config, rx, worker_shared, worker_rev);
        });
        Self {
            tx,
            shared,
            revision,
            worker: Some(worker),
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn snapshot(&self, meeting_id: Option<&str>) -> PlayerSnapshot {
        let guard = self.shared.lock().unwrap();
        if meeting_id.is_some() && guard.meeting_id.as_deref() != meeting_id {
            return PlayerSnapshot::default();
        }
        PlayerSnapshot {
            meeting_id: guard.meeting_id.clone(),
            playing: guard.playing,
            position_secs: guard.position_secs,
            duration_secs: guard.duration_secs,
            error: guard.error.clone(),
        }
    }

    pub fn play_at(&self, meeting_id: &str, original_path: &str, seconds: f64) {
        let _ = self.tx.send(PlayerCommand::PlayAt {
            meeting_id: meeting_id.to_owned(),
            original_path: original_path.to_owned(),
            seconds: seconds.max(0.0),
        });
    }

    pub fn toggle(&self, meeting_id: &str, original_path: &str, fallback_duration: f64) {
        let _ = self.tx.send(PlayerCommand::Toggle {
            meeting_id: meeting_id.to_owned(),
            original_path: original_path.to_owned(),
            fallback_duration,
        });
    }

    pub fn pause(&self) {
        let _ = self.tx.send(PlayerCommand::Pause);
    }

    pub fn seek_relative(&self, delta_secs: f64) {
        let _ = self.tx.send(PlayerCommand::SeekRelative { delta_secs });
    }

    pub fn stop_if_meeting(&self, meeting_id: &str) {
        let _ = self.tx.send(PlayerCommand::StopIfMeeting {
            meeting_id: meeting_id.to_owned(),
        });
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        let _ = self.tx.send(PlayerCommand::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct ActiveDecoder {
    reader: hound::WavReader<BufReader<File>>,
    channels: usize,
    wav_rate: u32,
    duration_secs: f64,
    total_frames: u64,
    next_frame: u64,
    out_rate: u32,
    out_channels: usize,
    resample_pos: f64,
    prev_frame: Vec<f32>,
    curr_frame: Vec<f32>,
    has_curr: bool,
    eof: bool,
}

impl ActiveDecoder {
    fn open(wav_path: &Path, start_secs: f64, out_rate: u32, out_channels: usize) -> Result<Self> {
        let mut reader = hound::WavReader::open(wav_path)?;
        let spec = reader.spec();
        let channels = usize::from(spec.channels).max(1);
        let wav_rate = spec.sample_rate.max(1);
        let total_frames = u64::from(reader.duration());
        let duration_secs = total_frames as f64 / f64::from(wav_rate);
        let clamped_secs = start_secs.clamp(0.0, duration_secs);
        let start_frame = ((clamped_secs * f64::from(wav_rate)).round() as u64).min(total_frames);
        if start_frame < total_frames {
            reader.seek(start_frame as u32)?;
        }
        let mut decoder = Self {
            reader,
            channels,
            wav_rate,
            duration_secs,
            total_frames,
            next_frame: start_frame,
            out_rate: out_rate.max(1),
            out_channels: out_channels.max(1),
            resample_pos: 0.0,
            prev_frame: vec![0.0; channels],
            curr_frame: vec![0.0; channels],
            has_curr: false,
            eof: start_frame >= total_frames,
        };
        if !decoder.eof {
            if let Some(first) = decoder.read_one_frame()? {
                decoder.prev_frame = first.clone();
                decoder.curr_frame = first;
                decoder.has_curr = true;
            } else {
                decoder.eof = true;
            }
        }
        Ok(decoder)
    }

    fn read_one_frame(&mut self) -> Result<Option<Vec<f32>>> {
        if self.next_frame >= self.total_frames {
            return Ok(None);
        }
        let spec = self.reader.spec();
        let mut frame = Vec::with_capacity(self.channels);
        match (spec.sample_format, spec.bits_per_sample) {
            (hound::SampleFormat::Int, 16) => {
                let mut iter = self.reader.samples::<i16>();
                for _ in 0..self.channels {
                    let Some(sample) = iter.next() else {
                        return Ok(None);
                    };
                    frame.push(f32::from(sample?) / f32::from(i16::MAX));
                }
            }
            (hound::SampleFormat::Int, 32) => {
                let mut iter = self.reader.samples::<i32>();
                for _ in 0..self.channels {
                    let Some(sample) = iter.next() else {
                        return Ok(None);
                    };
                    frame.push(sample? as f32 / i32::MAX as f32);
                }
            }
            (hound::SampleFormat::Float, 32) => {
                let mut iter = self.reader.samples::<f32>();
                for _ in 0..self.channels {
                    let Some(sample) = iter.next() else {
                        return Ok(None);
                    };
                    frame.push(sample?.clamp(-1.0, 1.0));
                }
            }
            _ => {
                return Err("지원하지 않는 WAV 샘플 형식입니다.".into());
            }
        }
        self.next_frame += 1;
        Ok(Some(frame))
    }

    fn fill_interleaved(&mut self, dest: &mut VecDeque<f32>, target_samples: usize) -> Result<()> {
        if self.eof || !self.has_curr {
            return Ok(());
        }
        let step = f64::from(self.wav_rate) / f64::from(self.out_rate);
        while dest.len() < target_samples {
            while self.resample_pos >= 1.0 {
                self.resample_pos -= 1.0;
                self.prev_frame = std::mem::take(&mut self.curr_frame);
                match self.read_one_frame()? {
                    Some(next) => {
                        self.curr_frame = next;
                    }
                    None => {
                        self.eof = true;
                        self.has_curr = false;
                        return Ok(());
                    }
                }
            }
            let frac = self.resample_pos as f32;
            for ch in 0..self.out_channels {
                let src_ch = if self.channels == 1 {
                    0
                } else {
                    ch.min(self.channels - 1)
                };
                let s0 = self.prev_frame[src_ch];
                let s1 = self.curr_frame[src_ch];
                dest.push_back(s0 + (s1 - s0) * frac);
            }
            self.resample_pos += step;
        }
        Ok(())
    }
}

struct OutputEngine {
    _stream: cpal::Stream,
    out_rate: u32,
    out_channels: usize,
    ring: Arc<Mutex<RingBuffer>>,
}

impl OutputEngine {
    fn open() -> Result<Self> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or("오디오 출력 장치를 찾을 수 없습니다.")?;
        let supported = device.default_output_config()?;
        let config = supported.config();
        let out_rate = config.sample_rate.0.max(1);
        let out_channels = usize::from(config.channels).max(1);
        let ring = Arc::new(Mutex::new(RingBuffer::new()));
        ring.lock().unwrap().output_rate.store(u64::from(out_rate), Ordering::Release);

        let stream = match supported.sample_format() {
            SampleFormat::F32 => build_out_stream::<f32>(&device, &config, out_channels, Arc::clone(&ring))?,
            SampleFormat::I16 => build_out_stream::<i16>(&device, &config, out_channels, Arc::clone(&ring))?,
            SampleFormat::U16 => build_out_stream::<u16>(&device, &config, out_channels, Arc::clone(&ring))?,
            _ => return Err("지원하지 않는 오디오 출력 형식입니다.".into()),
        };
        stream.play()?;
        Ok(Self {
            _stream: stream,
            out_rate,
            out_channels,
            ring,
        })
    }
}

fn build_out_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    channels: usize,
    ring: Arc<Mutex<RingBuffer>>,
) -> Result<cpal::Stream>
where
    T: SizedSample + Sample,
    T: cpal::FromSample<f32>,
{
    let stream = device.build_output_stream(
        config,
        move |data: &mut [T], _| {
            if let Ok(mut guard) = ring.try_lock() {
                if !guard.playing.load(Ordering::Acquire) {
                    for sample in data.iter_mut() {
                        *sample = T::from_sample(0.0);
                    }
                    return;
                }
                let mut frames_consumed = 0u64;
                for frame in data.chunks_exact_mut(channels) {
                    if guard.samples.len() >= channels {
                        for slot in frame.iter_mut() {
                            let val = guard.samples.pop_front().unwrap_or(0.0);
                            *slot = T::from_sample(val);
                        }
                        frames_consumed += 1;
                    } else {
                        for slot in frame.iter_mut() {
                            *slot = T::from_sample(0.0);
                        }
                    }
                }
                guard
                    .played_output_frames
                    .fetch_add(frames_consumed, Ordering::AcqRel);
            } else {
                for sample in data.iter_mut() {
                    *sample = T::from_sample(0.0);
                }
            }
        },
        |_err| {},
        None,
    )?;
    Ok(stream)
}

fn player_worker(
    config: Arc<Mutex<RuntimeConfig>>,
    rx: Receiver<PlayerCommand>,
    shared: Arc<Mutex<SharedState>>,
    revision: Arc<AtomicU64>,
) {
    let mut output: Option<OutputEngine> = None;
    let mut cache: Option<CachedSource> = None;
    let mut decoder: Option<ActiveDecoder> = None;

    loop {
        let timeout = if decoder.is_some()
            && output
                .as_ref()
                .is_some_and(|out| out.ring.lock().unwrap().playing.load(Ordering::Acquire))
        {
            Duration::from_millis(40)
        } else {
            Duration::from_millis(200)
        };

        let mut cmds = Vec::new();
        match rx.recv_timeout(timeout) {
            Ok(cmd) => {
                cmds.push(cmd);
                while let Ok(next) = rx.try_recv() {
                    cmds.push(next);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        let mut should_exit = false;
        for cmd in cmds {
            match cmd {
                PlayerCommand::Shutdown => {
                    should_exit = true;
                    break;
                }
                PlayerCommand::Pause => {
                    if let Some(out) = &output {
                        let pos = {
                            let ring = out.ring.lock().unwrap();
                            ring.playing.store(false, Ordering::Release);
                            ring.current_position_secs()
                        };
                        let mut guard = shared.lock().unwrap();
                        guard.playing = false;
                        guard.position_secs = pos.min(guard.duration_secs);
                        revision.fetch_add(1, Ordering::Release);
                    }
                }
                PlayerCommand::StopIfMeeting { meeting_id } => {
                    let matches = shared
                        .lock()
                        .unwrap()
                        .meeting_id
                        .as_deref()
                        == Some(meeting_id.as_str());
                    if matches {
                        if let Some(out) = &output {
                            let mut ring = out.ring.lock().unwrap();
                            ring.playing.store(false, Ordering::Release);
                            ring.samples.clear();
                            ring.played_output_frames.store(0, Ordering::Release);
                            *ring.seek_base_secs.lock().unwrap() = 0.0;
                        }
                        decoder = None;
                        if cache.as_ref().is_some_and(|c| c.meeting_id == meeting_id) {
                            cache = None;
                        }
                        *shared.lock().unwrap() = SharedState::default();
                        revision.fetch_add(1, Ordering::Release);
                    }
                }
                PlayerCommand::PlayAt {
                    meeting_id,
                    original_path,
                    seconds,
                } => {
                    if let Err(err) = start_playback(
                        &config,
                        &mut output,
                        &mut cache,
                        &mut decoder,
                        &shared,
                        &meeting_id,
                        &original_path,
                        seconds,
                    ) {
                        let mut guard = shared.lock().unwrap();
                        guard.meeting_id = Some(meeting_id);
                        guard.playing = false;
                        guard.error = Some(err.to_string());
                    }
                    revision.fetch_add(1, Ordering::Release);
                }
                PlayerCommand::Toggle {
                    meeting_id,
                    original_path,
                    fallback_duration,
                } => {
                    let (same_meeting, was_playing, pos, dur) = {
                        let guard = shared.lock().unwrap();
                        (
                            guard.meeting_id.as_deref() == Some(meeting_id.as_str()),
                            guard.playing,
                            guard.position_secs,
                            guard.duration_secs,
                        )
                    };
                    if same_meeting && was_playing {
                        if let Some(out) = &output {
                            let cur = {
                                let ring = out.ring.lock().unwrap();
                                ring.playing.store(false, Ordering::Release);
                                ring.current_position_secs()
                            };
                            let mut guard = shared.lock().unwrap();
                            guard.playing = false;
                            guard.position_secs = cur.min(guard.duration_secs);
                        }
                    } else {
                        let target = if same_meeting {
                            if dur > 0.0 && pos >= dur - 0.1 {
                                0.0
                            } else {
                                pos
                            }
                        } else {
                            let _ = fallback_duration;
                            0.0
                        };
                        if let Err(err) = start_playback(
                            &config,
                            &mut output,
                            &mut cache,
                            &mut decoder,
                            &shared,
                            &meeting_id,
                            &original_path,
                            target,
                        ) {
                            let mut guard = shared.lock().unwrap();
                            guard.meeting_id = Some(meeting_id);
                            guard.playing = false;
                            guard.error = Some(err.to_string());
                        }
                    }
                    revision.fetch_add(1, Ordering::Release);
                }
                PlayerCommand::SeekRelative { delta_secs } => {
                    let (meeting_id, original_path, cur_pos, dur, was_playing) = {
                        let guard = shared.lock().unwrap();
                        (
                            guard.meeting_id.clone(),
                            cache.as_ref().map(|c| c.original_path.clone()),
                            guard.position_secs,
                            guard.duration_secs,
                            guard.playing,
                        )
                    };
                    if let (Some(meeting_id), Some(original_path)) = (meeting_id, original_path) {
                        let target = (cur_pos + delta_secs).clamp(0.0, dur);
                        if was_playing {
                            if let Err(err) = start_playback(
                                &config,
                                &mut output,
                                &mut cache,
                                &mut decoder,
                                &shared,
                                &meeting_id,
                                &original_path,
                                target,
                            ) {
                                shared.lock().unwrap().error = Some(err.to_string());
                            }
                        } else if let (Some(out), Some(cached)) = (&output, &cache) {
                            match ActiveDecoder::open(
                                &cached.wav_path,
                                target,
                                out.out_rate,
                                out.out_channels,
                            ) {
                                Ok(new_dec) => {
                                    decoder = Some(new_dec);
                                    let mut ring = out.ring.lock().unwrap();
                                    ring.samples.clear();
                                    ring.played_output_frames.store(0, Ordering::Release);
                                    *ring.seek_base_secs.lock().unwrap() = target;
                                    shared.lock().unwrap().position_secs = target;
                                }
                                Err(err) => {
                                    shared.lock().unwrap().error = Some(err.to_string());
                                }
                            }
                        }
                        revision.fetch_add(1, Ordering::Release);
                    }
                }
            }
        }
        if should_exit {
            break;
        }

        if let (Some(out), Some(dec)) = (&output, &mut decoder) {
            let is_playing = out.ring.lock().unwrap().playing.load(Ordering::Acquire);
            if is_playing {
                let target_samples = out.out_rate as usize * out.out_channels;
                let cur_pos = {
                    let mut ring = out.ring.lock().unwrap();
                    if let Err(err) = dec.fill_interleaved(&mut ring.samples, target_samples) {
                        shared.lock().unwrap().error = Some(err.to_string());
                        ring.playing.store(false, Ordering::Release);
                    }
                    if dec.eof && ring.samples.is_empty() {
                        ring.playing.store(false, Ordering::Release);
                        dec.duration_secs
                    } else {
                        ring.current_position_secs().min(dec.duration_secs)
                    }
                };
                let finished = dec.eof && !out.ring.lock().unwrap().playing.load(Ordering::Acquire);
                let mut guard = shared.lock().unwrap();
                guard.position_secs = cur_pos;
                if finished {
                    guard.playing = false;
                }
                revision.fetch_add(1, Ordering::Release);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn start_playback(
    config: &Arc<Mutex<RuntimeConfig>>,
    output: &mut Option<OutputEngine>,
    cache: &mut Option<CachedSource>,
    decoder: &mut Option<ActiveDecoder>,
    shared: &Arc<Mutex<SharedState>>,
    meeting_id: &str,
    original_path: &str,
    seconds: f64,
) -> Result<()> {
    if output.is_none() {
        *output = Some(OutputEngine::open()?);
    }
    let out = output.as_ref().unwrap();

    let needs_prepare = cache
        .as_ref()
        .is_none_or(|c| c.meeting_id != meeting_id || c.original_path != original_path);
    if needs_prepare {
        let ffmpeg = config.lock().unwrap().engine("ffmpeg");
        *cache = Some(prepare_playback_source(ffmpeg, meeting_id, original_path)?);
    }
    let cached = cache.as_ref().unwrap();
    let clamped = seconds.clamp(0.0, cached.duration_secs);

    let mut new_dec =
        ActiveDecoder::open(&cached.wav_path, clamped, out.out_rate, out.out_channels)?;
    let target_samples = (out.out_rate as usize / 2) * out.out_channels;
    {
        let mut ring = out.ring.lock().unwrap();
        ring.playing.store(false, Ordering::Release);
        ring.samples.clear();
        new_dec.fill_interleaved(&mut ring.samples, target_samples)?;
        ring.played_output_frames.store(0, Ordering::Release);
        *ring.seek_base_secs.lock().unwrap() = clamped;
        ring.playing.store(true, Ordering::Release);
    }
    *decoder = Some(new_dec);
    let mut guard = shared.lock().unwrap();
    guard.meeting_id = Some(meeting_id.to_owned());
    guard.playing = true;
    guard.position_secs = clamped;
    guard.duration_secs = cached.duration_secs;
    guard.error = None;
    Ok(())
}

fn prepare_playback_source(
    ffmpeg_bin: Option<PathBuf>,
    meeting_id: &str,
    original_path: &str,
) -> Result<CachedSource> {
    let original = Path::new(original_path);
    if !original.is_file() {
        return Err("원본 오디오 파일을 찾을 수 없습니다.".into());
    }
    if original
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
    {
        if let Ok(reader) = hound::WavReader::open(original) {
            let spec = reader.spec();
            if matches!(
                (spec.sample_format, spec.bits_per_sample),
                (hound::SampleFormat::Int, 16)
                    | (hound::SampleFormat::Int, 32)
                    | (hound::SampleFormat::Float, 32)
            ) {
                let duration_secs =
                    f64::from(reader.duration()) / f64::from(spec.sample_rate.max(1));
                return Ok(CachedSource {
                    meeting_id: meeting_id.to_owned(),
                    original_path: original_path.to_owned(),
                    wav_path: original.to_path_buf(),
                    _temp: None,
                    duration_secs,
                });
            }
        }
    }

    let temp = tempfile::tempdir()?;
    let wav_path = temp.path().join("playback.wav");
    if let Some(ffmpeg) = ffmpeg_bin {
        let output = Command::new(ffmpeg)
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-protocol_whitelist",
                "file,pipe",
                "-i",
            ])
            .arg(original)
            .args(["-map", "0:a:0", "-vn", "-ac", "2", "-ar", "44100", "-c:a", "pcm_s16le", "-y"])
            .arg(&wav_path)
            .stdin(Stdio::null())
            .output()?;
        if !output.status.success() {
            let msg = String::from_utf8_lossy(&output.stderr);
            return Err(format!("오디오 디코딩 실패: {}", msg.trim()).into());
        }
    } else if cfg!(target_os = "macos") && Path::new("/usr/bin/afconvert").is_file() {
        let output = Command::new("/usr/bin/afconvert")
            .args(["-f", "WAVE", "-d", "LEI16"])
            .arg(original)
            .arg(&wav_path)
            .stdin(Stdio::null())
            .output()?;
        if !output.status.success() {
            let msg = String::from_utf8_lossy(&output.stderr);
            return Err(format!("afconvert 디코딩 실패: {}", msg.trim()).into());
        }
    } else {
        return Err("재생을 위해 ffmpeg 실행 파일이 필요합니다.".into());
    }

    let reader = hound::WavReader::open(&wav_path)?;
    let spec = reader.spec();
    let duration_secs = f64::from(reader.duration()) / f64::from(spec.sample_rate.max(1));
    Ok(CachedSource {
        meeting_id: meeting_id.to_owned(),
        original_path: original_path.to_owned(),
        wav_path,
        _temp: Some(temp),
        duration_secs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_and_decodes_pcm_wav_frames() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let wav = dir.path().join("tone.wav");
        let mut writer = hound::WavWriter::create(
            &wav,
            hound::WavSpec {
                channels: 1,
                sample_rate: 16000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )?;
        for i in 0..1600 {
            let sample = ((i as f32 / 20.0).sin() * 10000.0) as i16;
            writer.write_sample(sample)?;
        }
        writer.finalize()?;

        let mut decoder = ActiveDecoder::open(&wav, 0.02, 48000, 2)?;
        assert!((decoder.duration_secs - 0.1).abs() < 1e-4);
        let mut buf = VecDeque::new();
        decoder.fill_interleaved(&mut buf, 1024)?;
        assert!(buf.len() >= 1024);
        Ok(())
    }
}
