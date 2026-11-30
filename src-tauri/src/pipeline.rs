use crate::{
    recording::{PreviewChunk, PreviewPart, PreviewTranscript},
    store::{Meeting, Models, Segment, Store},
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
use tauri::{AppHandle, Manager};

const ENGINES: [&str; 2] = ["ffmpeg", "whisper-cli"];
const FINAL_TRANSCRIPT_ARGS: &[&str] = &["--max-context", "0"];
const REPEATED_FILLER_CONTEXT: f64 = 2.0;
pub(crate) type Progress<'a> = &'a (dyn Fn(u8) + Sync);

#[derive(Clone, Copy)]
pub(crate) struct JobControl<'a> {
    pub cancelled: &'a AtomicBool,
    pub progress: Option<Progress<'a>>,
}

impl JobControl<'_> {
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

pub(crate) fn engine(app: &AppHandle, name: &str) -> Option<PathBuf> {
    let bundled = app
        .path()
        .resource_dir()
        .ok()
        .map(|dir| dir.join("runtime").join(name));
    let executable = app.path().executable_dir().ok().map(|dir| dir.join(name));
    let mut paths = bundled.into_iter().chain(executable);
    paths.find(|path| path.is_file()).or_else(|| {
        if !cfg!(debug_assertions) {
            return None;
        }
        let configured =
            std::env::var_os("MEETING_ENGINE_DIR").map(|dir| PathBuf::from(dir).join(name));
        let path = std::env::var_os("PATH");
        configured
            .into_iter()
            .chain(
                path.as_ref()
                    .into_iter()
                    .flat_map(std::env::split_paths)
                    .map(|dir| dir.join(name)),
            )
            .find(|path| path.is_file())
    })
}

pub fn missing_engines(app: &AppHandle) -> Vec<String> {
    ENGINES
        .into_iter()
        .filter(|name| engine(app, name).is_none())
        .map(str::to_owned)
        .collect()
}

pub fn run(
    app: &AppHandle,
    store: &Store,
    meeting: &Meeting,
    models: &Models,
    auto_separate: bool,
    preview: PreviewTranscript,
    control: JobControl<'_>,
) -> Result<Option<Meeting>> {
    process(
        |name| engine(app, name),
        store,
        meeting,
        models,
        auto_separate,
        preview,
        control,
    )
}

fn process(
    engine_path: impl Fn(&str) -> Option<PathBuf>,
    store: &Store,
    meeting: &Meeting,
    models: &Models,
    auto_separate: bool,
    preview: PreviewTranscript,
    control: JobControl<'_>,
) -> Result<Option<Meeting>> {
    if !store.begin_transcription(&meeting.id)? {
        return Ok(None);
    }
    control.check()?;
    if !meeting.segments.is_empty() {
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
    let reused = if preview.model.as_ref() == Some(&models.whisper) {
        merge_preview(preview.parts, duration, |start, end| {
            control.check()?;
            let first = (start * rate).round() as u32;
            let last = (end * rate).round() as u32;
            if first == last {
                return Ok(Vec::new());
            }
            let output = work.path().join(format!("gap-{first}"));
            let gap = output.with_extension("wav");
            write_audio_range(&mut audio, &gap, first, last)?;
            transcribe_wav(
                executable.clone(),
                models,
                &gap,
                &output,
                JobControl {
                    progress: Some(&|percent| {
                        if let Some(progress) = control.progress {
                            let covered = start + (end - start) * f64::from(percent) / 100.0;
                            progress((100.0 * covered / duration) as u8);
                        }
                    }),
                    ..control
                },
            )
        })
        .unwrap_or_else(|error| {
            eprintln!("Could not reuse recording preview: {error}");
            None
        })
    } else {
        None
    };
    control.check()?;
    let segments = match reused {
        Some(segments) => segments,
        None => transcribe_wav(
            executable.clone(),
            models,
            &wav,
            &work.path().join("transcript"),
            control,
        )?,
    };
    let segments = retry_repeated_fillers(segments, duration, |start, end| {
        control.check()?;
        let first = (start * rate).round() as u32;
        let last = (end * rate).round() as u32;
        let output = work.path().join(format!("repeat-{first}-{last}"));
        let clip = output.with_extension("wav");
        write_audio_range(&mut audio, &clip, first, last)?;
        transcribe_wav(
            executable.clone(),
            models,
            &clip,
            &output,
            JobControl {
                progress: None,
                ..control
            },
        )
    });
    control.check()?;
    store.save_transcript(&meeting.id, &segments, duration, auto_separate)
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

fn merge_preview(
    parts: Vec<PreviewPart>,
    duration: f64,
    mut transcribe_gap: impl FnMut(f64, f64) -> Result<Vec<Segment>>,
) -> Result<Option<Vec<Segment>>> {
    const BOUNDARY_SECONDS: f64 = 1.0;
    let mut segments = Vec::new();
    let mut gaps = Vec::new();
    let mut covered = 0.0;
    for part in parts.into_iter().filter(|part| !part.segments.is_empty()) {
        let end = part.end.min(duration);
        if !part.start.is_finite()
            || !part.end.is_finite()
            || part.start < covered
            || end <= part.start
        {
            return Ok(None);
        }
        if part.start > covered {
            gaps.push((covered, part.start));
        }
        covered = end;
        segments.extend(part.segments.into_iter().filter_map(|mut segment| {
            segment.end = segment.end.min(end);
            (segment.start >= part.start && segment.start < segment.end).then_some(segment)
        }));
    }
    if segments.is_empty() {
        return Ok(None);
    }
    if covered < duration {
        gaps.push((covered, duration));
    }

    // Re-decode context on each side and replace whole cached segments at the seam.
    let mut replacements: Vec<(f64, f64)> = Vec::new();
    for (start, end) in gaps {
        let mut start = (start - BOUNDARY_SECONDS).max(0.0);
        let mut end = (end + BOUNDARY_SECONDS).min(duration);
        for segment in segments.iter().rev() {
            if segment.start < start && start < segment.end {
                start = segment.start;
            }
        }
        for segment in &segments {
            if segment.start < end && end < segment.end {
                end = segment.end;
            }
        }
        match replacements.last_mut() {
            Some((_, last_end)) if start <= *last_end => *last_end = last_end.max(end),
            _ => replacements.push((start, end)),
        }
    }
    if replacements.as_slice() == [(0.0, duration)] {
        return Ok(None);
    }

    let mut recovered = Vec::new();
    for &(start, end) in &replacements {
        let replacement = transcribe_gap(start, end)?;
        if replacement.is_empty()
            && segments
                .iter()
                .any(|segment| segment.start < end && start < segment.end)
        {
            return Ok(None);
        }
        recovered.extend(replacement.into_iter().filter_map(|mut segment| {
            segment.start += start;
            segment.end = (segment.end + start).min(end);
            (segment.start < segment.end).then_some(segment)
        }));
    }
    segments.retain(|segment| {
        !replacements
            .iter()
            .any(|&(start, end)| segment.start < end && start < segment.end)
    });
    segments.extend(recovered);
    segments.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.end.total_cmp(&b.end)));
    for (index, segment) in segments.iter_mut().enumerate() {
        segment.id = index + 1;
    }
    Ok((!segments.is_empty()).then_some(segments))
}

pub fn transcribe_preview(
    engine_path: impl Fn(&str) -> Option<PathBuf>,
    models: &Models,
    chunk: PreviewChunk,
    control: JobControl<'_>,
) -> Result<PreviewPart> {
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
        &wav,
        &work.path().join("transcript"),
        control,
    )?;
    for segment in &mut segments {
        segment.start += start;
        segment.end = (segment.end + start).min(end);
    }
    Ok(PreviewPart {
        start,
        end,
        segments,
    })
}

fn transcribe_wav(
    executable: Option<PathBuf>,
    models: &Models,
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
        .args(["-l", "ko", "-oj", "-of"])
        .arg(output)
        .args(FINAL_TRANSCRIPT_ARGS);
    if control.progress.is_some() {
        whisper.arg("--print-progress");
    }
    run_inference(&mut whisper, "한국어 전사", &["--no-gpu"], control)?;
    read_transcript(&output.with_extension("json"), duration)
}

pub(crate) fn normalize_audio(
    path: Option<PathBuf>,
    original: &str,
    wav: &Path,
    control: JobControl<'_>,
) -> Result<()> {
    let mut ffmpeg = command(path, "ffmpeg")?;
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
        if let Some(progress) = control.progress {
            progress(0);
        }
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
                    progress(percent);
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
                    percent.store(value, Ordering::Relaxed);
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
                    if percent == 25 {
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
    fn reuses_completed_ranges_and_replaces_segments_at_gap_edges() -> Result<()> {
        let segment = |start, end, text: &str| Segment {
            id: 0,
            start,
            end,
            text: text.into(),
        };
        let parts = vec![
            PreviewPart {
                start: 0.0,
                end: 10.0,
                segments: vec![segment(2.0, 4.0, "앞부분"), segment(8.0, 10.0, "잘린 발언")],
            },
            PreviewPart {
                start: 10.0,
                end: 15.0,
                segments: Vec::new(),
            },
            PreviewPart {
                start: 15.0,
                end: 25.0,
                segments: vec![
                    segment(15.0, 17.0, "겹친 발언"),
                    segment(20.0, 22.0, "뒷부분"),
                ],
            },
        ];
        let mut gaps = Vec::new();
        let result = merge_preview(parts, 27.0, |start, end| {
            gaps.push((start, end));
            Ok(vec![segment(0.0, end - start, "보충 전사")])
        })?
        .expect("parts should be reused");
        assert_eq!(gaps, [(8.0, 17.0), (24.0, 27.0)]);
        assert_eq!(
            result
                .iter()
                .map(|part| (part.id, part.start, part.end, part.text.as_str()))
                .collect::<Vec<_>>(),
            [
                (1, 2.0, 4.0, "앞부분"),
                (2, 8.0, 17.0, "보충 전사"),
                (3, 20.0, 22.0, "뒷부분"),
                (4, 24.0, 27.0, "보충 전사"),
            ]
        );
        assert!(merge_preview(Vec::new(), 27.0, |_, _| unreachable!())?.is_none());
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
        store.install_models(&pack)?;
        let models = store.models()?.ok_or("model pack was not installed")?;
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
            PreviewChunk {
                samples,
                sample_rate: 16000,
                first_sample: 5 * 16000,
            },
            control,
        )?;
        assert!(!preview.segments.is_empty());
        assert!(preview
            .segments
            .iter()
            .all(|segment| segment.start >= 5.0 && segment.end <= 10.0));
        let meeting = store.import_audio(&audio, "queued")?;
        process(
            |name| ENGINES.contains(&name).then(|| engines.join(name)),
            &store,
            &meeting,
            &models,
            false,
            PreviewTranscript::default(),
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

        let meeting = store.import_audio(&audio, "queued")?;
        let cached = Segment {
            id: 99,
            start: 0.5,
            end: 1.0,
            text: "재사용 검증".into(),
        };
        process(
            |name| ENGINES.contains(&name).then(|| engines.join(name)),
            &store,
            &meeting,
            &models,
            false,
            PreviewTranscript {
                model: Some(models.whisper.clone()),
                parts: vec![PreviewPart {
                    start: 0.0,
                    end: 5.0,
                    segments: vec![cached],
                }],
            },
            control,
        )?;
        let result = store
            .list()?
            .into_iter()
            .find(|item| item.id == meeting.id)
            .unwrap();
        assert_eq!(result.status, "ready");
        assert_eq!(result.segments[0].text, "재사용 검증");
        assert_eq!(result.segments[0].id, 1);
        assert!(result
            .segments
            .iter()
            .skip(1)
            .any(|segment| segment.start >= 4.0));
        Ok(())
    }
}
