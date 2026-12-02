use crate::{
    config::RuntimeConfig,
    recording::PreviewChunk,
    store::{Meeting, Models, Segment, Store, TranscriptMode},
    Result,
};
use serde::Deserialize;
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

#[cfg(test)]
const ENGINES: [&str; 2] = ["ffmpeg", "whisper-cli"];
const REPEATED_FILLER_CONTEXT: f64 = 2.0;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum JobProgress {
    Preparing,
    ConvertingAudio,
    StartingEngine,
    Inference(u8),
    CheckingRepeats,
    Saving,
}

impl JobProgress {
    pub fn percent(self) -> Option<u8> {
        match self {
            Self::Inference(percent) => Some(percent),
            _ => None,
        }
    }
}

pub(crate) type Progress<'a> = &'a (dyn Fn(JobProgress) + Sync);

#[derive(Clone, Copy)]
pub(crate) struct JobControl<'a> {
    pub cancelled: &'a AtomicBool,
    pub progress: Option<Progress<'a>>,
}

impl JobControl<'_> {
    fn report(self, progress: JobProgress) {
        if let Some(report) = self.progress {
            report(progress);
        }
    }

    pub fn check(self) -> io::Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "작업이 취소되었습니다.",
            ));
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    cfg: &RuntimeConfig,
    store: &Store,
    meeting: &Meeting,
    models: &Models,
    language: &str,
    auto_separate: bool,
    mode: TranscriptMode,
    control: JobControl<'_>,
) -> Result<Option<Meeting>> {
    process(
        |name| cfg.engine(name),
        store,
        meeting,
        models,
        language,
        auto_separate,
        mode,
        control,
    )
}

#[allow(clippy::too_many_arguments)]
fn process(
    engine_path: impl Fn(&str) -> Option<PathBuf>,
    store: &Store,
    meeting: &Meeting,
    models: &Models,
    language: &str,
    auto_separate: bool,
    mode: TranscriptMode,
    control: JobControl<'_>,
) -> Result<Option<Meeting>> {
    if !store.begin_transcription(&meeting.id)? {
        return Ok(None);
    }
    control.check()?;
    if mode == TranscriptMode::Resume && !meeting.segments.is_empty() {
        return store.save_transcript(
            &meeting.id,
            &meeting.segments,
            meeting.duration,
            auto_separate,
        );
    }

    let work = tempfile::tempdir()?;
    let wav = work.path().join("audio.wav");
    normalize_audio(engine_path("ffmpeg"), &meeting.original, &wav, control)?;

    let executable = engine_path("whisper-cli");
    let mut audio = hound::WavReader::open(&wav)?;
    let rate = f64::from(audio.spec().sample_rate);
    let duration = f64::from(audio.duration()) / rate;
    let segments = transcribe_wav(
        executable.clone(),
        models,
        language,
        &wav,
        &work.path().join("transcript"),
        control,
    )?;
    let segments = retry_repeated_fillers(segments, duration, |start, end| {
        control.check()?;
        control.report(JobProgress::CheckingRepeats);
        let first = (start * rate).round() as u32;
        let last = (end * rate).round() as u32;
        let output = work.path().join(format!("repeat-{first}-{last}"));
        let clip = output.with_extension("wav");
        write_audio_range(&mut audio, &clip, first, last)?;
        transcribe_wav(
            executable.clone(),
            models,
            language,
            &clip,
            &output,
            JobControl {
                progress: None,
                ..control
            },
        )
    });
    control.check()?;
    control.report(JobProgress::Saving);
    store.write_transcript(&meeting.id, &segments, duration, auto_separate, mode)
}

fn write_audio_range(
    audio: &mut hound::WavReader<BufReader<File>>,
    path: &Path,
    first: u32,
    last: u32,
) -> Result<()> {
    audio.seek(first)?;
    let mut writer = hound::WavWriter::create(path, audio.spec())?;
    for sample in audio.samples::<i16>().take((last - first) as usize) {
        writer.write_sample(sample?)?;
    }
    writer.finalize()?;
    Ok(())
}

fn repeated_filler(text: &str) -> bool {
    let characters: Vec<_> = text
        .chars()
        .filter(|&character| {
            !character.is_whitespace()
                && !matches!(
                    character,
                    '~' | '～' | ',' | '.' | '…' | '!' | '?' | '-' | '—' | '·'
                )
        })
        .collect();
    for width in 1..=4 {
        let minimum = if width == 1 { 4 } else { 3 };
        if characters.len() < width * minimum || characters.len() % width != 0 {
            continue;
        }
        let unit = &characters[..width];
        if characters.chunks_exact(width).all(|chunk| chunk == unit) {
            return matches!(unit, ['음'] | ['어'] | ['오'] | ['으', '음']);
        }
    }
    false
}

fn retry_repeated_fillers(
    segments: Vec<Segment>,
    duration: f64,
    mut transcribe: impl FnMut(f64, f64) -> Result<Vec<Segment>>,
) -> Vec<Segment> {
    let mut result = Vec::with_capacity(segments.len());
    for segment in segments {
        if !repeated_filler(&segment.text) {
            result.push(segment);
            continue;
        }
        let start = (segment.start - REPEATED_FILLER_CONTEXT).max(0.0);
        let end = (segment.end + REPEATED_FILLER_CONTEXT).min(duration);
        match transcribe(start, end) {
            Ok(replacement) => result.extend(replacement.into_iter().filter_map(|mut part| {
                part.start += start;
                part.end += start;
                let midpoint = (part.start + part.end) / 2.0;
                if midpoint < segment.start
                    || midpoint >= segment.end
                    || repeated_filler(&part.text)
                {
                    return None;
                }
                // The surrounding audio provides context. Only replace the flagged interval.
                part.start = part.start.max(segment.start);
                part.end = part.end.min(segment.end);
                Some(part)
            })),
            Err(error) => {
                eprintln!("Could not re-transcribe a repeated filler: {error}");
                result.push(segment);
            }
        }
    }
    for (index, segment) in result.iter_mut().enumerate() {
        segment.id = index + 1;
    }
    result
}

pub fn transcribe_preview(
    engine_path: impl Fn(&str) -> Option<PathBuf>,
    models: &Models,
    language: &str,
    chunk: PreviewChunk,
    control: JobControl<'_>,
) -> Result<Vec<Segment>> {
    control.check()?;
    let rate = f64::from(chunk.sample_rate);
    let start = chunk.first_sample as f64 / rate;
    let end = (chunk.first_sample + chunk.samples.len() as u64) as f64 / rate;
    let work = tempfile::tempdir()?;
    let input = work.path().join("input.wav");
    let mut writer = hound::WavWriter::create(
        &input,
        hound::WavSpec {
            channels: 1,
            sample_rate: chunk.sample_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )?;
    let mut pcm = writer.get_i16_writer(chunk.samples.len() as u32);
    for sample in chunk.samples {
        pcm.write_sample(sample);
    }
    pcm.flush()?;
    writer.finalize()?;
    let wav = if chunk.sample_rate == 16000 {
        input
    } else {
        let wav = work.path().join("audio.wav");
        normalize_audio(
            engine_path("ffmpeg"),
            input.to_str().ok_or("오디오 경로를 읽을 수 없습니다.")?,
            &wav,
            control,
        )?;
        wav
    };
    let mut segments = transcribe_wav(
        engine_path("whisper-cli"),
        models,
        language,
        &wav,
        &work.path().join("transcript"),
        control,
    )?;
    for segment in &mut segments {
        segment.start += start;
        segment.end = (segment.end + start).min(end);
    }
    Ok(segments)
}

fn configure_prompt(whisper: &mut Command, glossary: Option<&str>) {
    if let Some(prompt) = glossary {
        // whisper.cpp ignores even a carried prompt when max-context is zero.
        whisper.args(["--prompt", prompt, "--carry-initial-prompt", "--max-context"]);
        whisper.arg((prompt.len() + 1).to_string());
    } else {
        whisper.args(["--max-context", "0"]);
    }
}

fn transcribe_wav(
    executable: Option<PathBuf>,
    models: &Models,
    language: &str,
    wav: &Path,
    output: &Path,
    control: JobControl<'_>,
) -> Result<Vec<Segment>> {
    let audio = hound::WavReader::open(wav)?;
    let duration = f64::from(audio.duration()) / f64::from(audio.spec().sample_rate);
    drop(audio);

    let mut whisper = command(executable, "whisper-cli")?;
    whisper
        .arg("-m")
        .arg(&models.whisper)
        .arg("-f")
        .arg(wav)
        .args(["-l", language, "-oj", "-of"])
        .arg(output);
    configure_prompt(&mut whisper, models.glossary_prompt.as_deref());
    if control.progress.is_some() {
        whisper.arg("--print-progress");
    }
    run_inference(&mut whisper, "음성 전사", &["--no-gpu"], control)?;
    read_transcript(&output.with_extension("json"), duration)
}

pub(crate) fn normalize_audio(
    path: Option<PathBuf>,
    original: &str,
    wav: &Path,
    control: JobControl<'_>,
) -> Result<()> {
    let mut ffmpeg = command(path, "ffmpeg")?;
    control.report(JobProgress::ConvertingAudio);
    ffmpeg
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
        .args([
            "-map",
            "0:a:0",
            "-vn",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-c:a",
            "pcm_s16le",
        ])
        .arg(wav);
    run_inference(
        &mut ffmpeg,
        "오디오 변환",
        &[],
        JobControl {
            progress: None,
            ..control
        },
    )?;
    Ok(())
}

pub(crate) fn command(path: Option<PathBuf>, name: &str) -> Result<Command> {
    let path = path.ok_or_else(|| format!("{name} 실행 파일을 찾을 수 없습니다."))?;
    let mut command = Command::new(path);
    command.stdin(Stdio::null());
    Ok(command)
}

pub(crate) fn run_inference(
    command: &mut Command,
    stage: &str,
    cpu_args: &[&str],
    control: JobControl<'_>,
) -> Result<Vec<u8>> {
    let launch = |command: &mut Command| -> Result<Output> {
        control.check()?;
        control.report(JobProgress::StartingEngine);
        let result = streaming_output(command, control);
        control.check()?;
        Ok(result.map_err(|error| format!("{stage} 실행 오류 ({error})"))?)
    };
    let mut result = launch(command)?;
    if !result.status.success() && !cpu_args.is_empty() {
        let logs = String::from_utf8_lossy(&result.stderr);
        if logs.lines().any(|line| {
            let line = line.to_ascii_lowercase();
            (line.contains("metal") || line.contains("mtl"))
                && (line.contains("failed")
                    || line.contains("error")
                    || line.contains("out of memory"))
        }) {
            result = launch(command.args(cpu_args))?;
        }
    }
    if !result.status.success() {
        let details = String::from_utf8_lossy(&result.stderr);
        let last_line = details
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or_default();
        let detail: String = last_line.chars().take(240).collect();
        return Err(format!("{stage} 실패 ({}). {detail}", result.status).into());
    }
    Ok(result.stdout)
}

fn streaming_output(command: &mut Command, control: JobControl<'_>) -> io::Result<Output> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    thread::scope(|scope| {
        let stdout = scope.spawn(move || {
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes)?;
            Ok::<_, io::Error>(bytes)
        });
        let stderr = scope.spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut logs = Vec::new();
            let mut line = Vec::new();
            while reader.read_until(b'\n', &mut line)? > 0 {
                if let Some((progress, percent)) = control.progress.and_then(|progress| {
                    progress_percent(&String::from_utf8_lossy(&line))
                        .map(|percent| (progress, percent))
                }) {
                    progress(JobProgress::Inference(percent));
                } else {
                    logs.extend_from_slice(&line);
                }
                line.clear();
            }
            Ok::<_, std::io::Error>(logs)
        });
        let status = loop {
            if control.check().is_err() {
                let _ = child.kill();
                break child.wait();
            }
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => thread::sleep(Duration::from_millis(25)),
                Err(error) => {
                    let _ = child.kill();
                    child.wait()?;
                    break Err(error);
                }
            }
        }?;
        Ok(Output {
            status,
            stdout: stdout.join().expect("stdout reader")?,
            stderr: stderr.join().expect("stderr reader")?,
        })
    })
}

fn progress_percent(line: &str) -> Option<u8> {
    let value = line
        .trim()
        .strip_prefix("progress ")
        .or_else(|| {
            line.trim()
                .strip_prefix("whisper_print_progress_callback: progress =")
        })?
        .strip_suffix('%')?
        .trim()
        .parse::<f64>()
        .ok()?;
    (0.0..=100.0).contains(&value).then_some(value as u8)
}

#[derive(Deserialize)]
struct WhisperOutput {
    transcription: Vec<WhisperSegment>,
}

#[derive(Deserialize)]
struct WhisperSegment {
    offsets: WhisperOffsets,
    text: String,
}

#[derive(Deserialize)]
struct WhisperOffsets {
    from: u64,
    to: u64,
}

fn read_transcript(path: &Path, duration: f64) -> Result<Vec<Segment>> {
    let output: WhisperOutput = serde_json::from_reader(BufReader::new(File::open(path)?))?;
    let segments = output
        .transcription
        .into_iter()
        .filter_map(|part| {
            let text = part.text.trim().to_owned();
            let start = (part.offsets.from as f64 / 1000.0).min(duration);
            let end = (part.offsets.to as f64 / 1000.0).min(duration);
            (!text.is_empty() && end > start).then_some((start, end, text))
        })
        .enumerate()
        .map(|(index, (start, end, text))| Segment {
            id: index + 1,
            start,
            end,
            text,
        })
        .collect();
    Ok(segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whisper_enables_prompt_context_only_for_a_configured_glossary() {
        let mut plain = Command::new("whisper-cli");
        configure_prompt(&mut plain, None);
        assert_eq!(plain.get_args().collect::<Vec<_>>(), ["--max-context", "0"]);

        let mut with_terms = Command::new("whisper-cli");
        let prompt = "누리팀, API";
        configure_prompt(&mut with_terms, Some(prompt));
        assert_eq!(
            with_terms.get_args().collect::<Vec<_>>(),
            ["--prompt", prompt, "--carry-initial-prompt", "--max-context", &(prompt.len() + 1).to_string()],
        );
    }


    #[test]
    fn only_repeated_fillers_are_retried() {
        for text in [
            "음~ 음~ 음~ 음~",
            "음~음~음~음~음~음~",
            "어어어어",
            "- 오오오오오...",
            "으음 으음 으음",
        ] {
            assert!(repeated_filler(text), "{text}");
        }
        for text in [
            "음~ 음~",
            "어어어",
            "이히이히이히",
            "네~네~네~네~",
            "음음음음 다음 주에 확인할게요",
            "확인해볼게요~ 그러면 이거 논의해봅시다~",
        ] {
            assert!(!repeated_filler(text), "{text}");
        }
    }

    #[test]
    fn keeps_only_the_flagged_interval_from_the_retry() {
        let segment = |start, end, text: &str| Segment {
            id: 9,
            start,
            end,
            text: text.into(),
        };
        let result = retry_repeated_fillers(
            vec![
                segment(2.0, 3.0, "앞 문장"),
                segment(4.0, 6.0, "음음음음"),
                segment(7.0, 8.0, "네"),
                segment(9.0, 10.0, "오오오오"),
                segment(11.0, 12.0, "어어어어"),
                segment(13.0, 14.0, "음음음음"),
            ],
            15.0,
            |start, end| match (start, end) {
                (2.0, 8.0) => Ok(vec![
                    segment(0.0, 1.0, "앞 문장"),
                    segment(1.9, 3.0, "다시 확인"),
                    segment(5.0, 6.0, "네"),
                ]),
                (7.0, 12.0) => Ok(vec![segment(2.0, 3.0, "오오오오")]),
                (9.0, 14.0) => Ok(Vec::new()),
                (11.0, 15.0) => Err("engine unavailable".into()),
                _ => panic!("unexpected retry range: {start}–{end}"),
            },
        );
        assert_eq!(
            result
                .iter()
                .map(|s| (s.id, s.start, s.end, s.text.as_str()))
                .collect::<Vec<_>>(),
            [
                (1, 2.0, 3.0, "앞 문장"),
                (2, 4.0, 5.0, "다시 확인"),
                (3, 7.0, 8.0, "네"),
                (4, 13.0, 14.0, "음음음음"),
            ]
        );
    }

    #[test]
    fn reads_progress_for_both_engines() {
        assert_eq!(
            progress_percent("whisper_print_progress_callback: progress =  25%\n"),
            Some(25)
        );
        assert_eq!(progress_percent("progress 92.84%\n"), Some(92));
        assert_eq!(progress_percent("progress 100.00%"), Some(100));
        assert_eq!(progress_percent("progress 101%"), None);
        assert_eq!(progress_percent("model loaded"), None);
    }

    #[cfg(unix)]
    #[test]
    fn streams_progress_without_consuming_engine_stdout() -> Result<()> {
        let mut child = Command::new("sh");
        child.args(["-c", "printf 'result'; printf 'progress 92.84%%\\n' >&2"]);
        let percent = std::sync::atomic::AtomicU8::new(0);
        let stdout = run_inference(
            &mut child,
            "test",
            &[],
            JobControl {
                cancelled: &AtomicBool::new(false),
                progress: Some(&|value| {
                    if let Some(value) = value.percent() {
                        percent.store(value, Ordering::Relaxed);
                    }
                }),
            },
        )?;
        assert_eq!(stdout, b"result");
        assert_eq!(percent.into_inner(), 92);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn cancels_a_running_engine_without_retrying_on_cpu() -> Result<()> {
        let cancelled = AtomicBool::new(false);
        let mut child = Command::new("sh");
        child.args([
            "-c",
            "printf 'Metal error\nprogress 25%%\n' >&2; exec sleep 30",
        ]);
        let start = std::time::Instant::now();
        let result = run_inference(
            &mut child,
            "test",
            &["--no-gpu"],
            JobControl {
                cancelled: &cancelled,
                progress: Some(&|percent| {
                    if percent == JobProgress::Inference(25) {
                        cancelled.store(true, Ordering::Release);
                    }
                }),
            },
        );
        let error = result.expect_err("cancelled engine must fail");
        assert_eq!(
            error.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::Interrupted
        );
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(!child.get_args().any(|arg| arg == "--no-gpu"));
        Ok(())
    }

    #[test]
    fn explicit_retranscription_reads_the_source_even_with_saved_text() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let store = Store::new(scratch.path().join("state"))?;
        let source = scratch.path().join("source.wav");
        std::fs::write(&source, b"audio")?;
        let id = store.import_audio(&source, "queued")?.id;
        let prior = Segment {
            id: 1,
            start: 0.0,
            end: 1.0,
            text: "기존".into(),
        };
        store.save_transcript(&id, &[prior], 1.0, false)?;
        let meeting = store.queue_retranscription(&id)?;
        let models = Models {
            whisper: "unused".into(),
            glossary_prompt: None,
        };
        let result = process(
            |_| None,
            &store,
            &meeting,
            &models,
            "ko",
            false,
            TranscriptMode::Replace,
            JobControl {
                cancelled: &AtomicBool::new(false),
                progress: None,
            },
        );
        assert!(result.is_err()); // decoding needs FFmpeg, unlike cached recovery
        assert_eq!(store.list()?[0].segments[0].text, "기존");
        Ok(())
    }

    #[test]
    #[ignore = "requires FFmpeg, Whisper Turbo and a Korean audio fixture"]
    fn processes_audio_offline() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let store = Store::new(scratch.path().join("app-data"))?;
        let pack = PathBuf::from(std::env::var("MEETING_TEST_MODEL_PACK")?);
        let audio = PathBuf::from(std::env::var("MEETING_TEST_AUDIO")?);
        let engines = PathBuf::from(std::env::var("MEETING_ENGINE_DIR")?);
        let whisper_path = if pack.is_file() {
            pack
        } else {
            pack.join(crate::store::WHISPER)
        };
        let models = Models {
            whisper: whisper_path,
            glossary_prompt: None,
        };
        let wav = scratch.path().join("preview-source.wav");
        let cancelled = AtomicBool::new(false);
        let control = JobControl {
            cancelled: &cancelled,
            progress: None,
        };
        normalize_audio(
            Some(engines.join("ffmpeg")),
            audio.to_str().unwrap(),
            &wav,
            control,
        )?;
        let samples = hound::WavReader::open(wav)?
            .samples::<i16>()
            .take(5 * 16000)
            .collect::<hound::Result<Vec<_>>>()?;
        let preview = transcribe_preview(
            |name| Some(engines.join(name)),
            &models,
            "ko",
            PreviewChunk {
                samples,
                sample_rate: 16000,
                first_sample: 5 * 16000,
            },
            control,
        )?;
        assert!(!preview.is_empty());
        assert!(preview
            .iter()
            .all(|segment| segment.start >= 5.0 && segment.end <= 10.0));
        let meeting = store.import_audio(&audio, "queued")?;
        process(
            |name| ENGINES.contains(&name).then(|| engines.join(name)),
            &store,
            &meeting,
            &models,
            "ko",
            false,
            TranscriptMode::Resume,
            control,
        )?;
        let result = store.list()?.remove(0);
        assert_eq!(result.status, "ready");
        assert!(result.duration > 0.0);
        assert!(!result.segments.is_empty());
        println!(
            "Audio duration: {:.1}s; {} segments",
            result.duration,
            result.segments.len()
        );

        Ok(())
    }
}
