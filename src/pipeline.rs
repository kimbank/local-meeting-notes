use crate::{
    config::RuntimeConfig,
    recording::PreviewChunk,
    store::{Meeting, Models, Segment, Store, TranscriptMode},
    Result,
};
use serde::Deserialize;
use std::{
    collections::HashMap,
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
    RetryingWithoutGlossary(u8),
    CheckingRepeats,
    Saving,
}

impl JobProgress {
    pub fn percent(self) -> Option<u8> {
        match self {
            Self::Inference(percent) | Self::RetryingWithoutGlossary(percent) => Some(percent),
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
    let saved_loop = has_transcript_loop(&meeting.segments);
    if mode == TranscriptMode::Resume && !meeting.segments.is_empty() && !saved_loop {
        return store.save_transcript(
            &meeting.id,
            &meeting.segments,
            meeting.duration,
            auto_separate,
        );
    }
    // An older version could save a loop. A successful repair also needs fresh speaker labels.
    let mode = if saved_loop {
        TranscriptMode::Replace
    } else {
        mode
    };

    let work = tempfile::tempdir()?;
    let wav = work.path().join("audio.wav");
    normalize_audio(engine_path("ffmpeg"), &meeting.original, &wav, control)?;

    let executable = engine_path("whisper-cli");
    let mut audio = hound::WavReader::open(&wav)?;
    let rate = f64::from(audio.spec().sample_rate);
    let duration = f64::from(audio.duration()) / rate;
    let plain_models = Models {
        whisper: models.whisper.clone(),
        glossary_prompt: None,
    };
    let retry_progress = |progress: JobProgress| {
        control.report(JobProgress::RetryingWithoutGlossary(
            progress.percent().unwrap_or(0),
        ));
    };
    let decode = |without_glossary: bool| -> Result<_> {
        let (selected, prefix, job) = if without_glossary {
            control.check()?;
            retry_progress(JobProgress::StartingEngine);
            let progress: Option<Progress<'_>> = control.progress.map(|_| &retry_progress as _);
            (
                &plain_models,
                "without-glossary",
                JobControl {
                    progress,
                    ..control
                },
            )
        } else {
            (models, "transcript", control)
        };
        let segments = transcribe_wav(
            executable.clone(),
            selected,
            language,
            &wav,
            &work.path().join(prefix),
            job,
        )?;
        Ok((segments, selected))
    };
    let has_glossary = models.glossary_prompt.is_some();
    let mut without_glossary = saved_loop && has_glossary;
    let (mut segments, mut selected_models) = decode(without_glossary)?;
    let require_text = mode == TranscriptMode::Replace;
    if let Err(problem) = validate_transcript(&segments, require_text) {
        if without_glossary || !has_glossary {
            return Err(problem);
        }
        without_glossary = true;
        (segments, selected_models) = decode(true)?;
        validate_transcript(&segments, true)?;
    }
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
            selected_models,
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
    validate_transcript(&segments, require_text || without_glossary)?;
    control.report(JobProgress::Saving);
    store.write_transcript(&meeting.id, &segments, duration, auto_separate, mode)
}

fn validate_transcript(segments: &[Segment], require_text: bool) -> Result<()> {
    if require_text && segments.is_empty() {
        return Err("새 전사 결과가 비어 저장하지 않았습니다.".into());
    }
    if has_transcript_loop(segments) {
        return Err("전사 결과에 같은 문장이 장시간 반복되어 저장하지 않았습니다. 다른 Whisper 모델로 다시 시도해 주세요.".into());
    }
    Ok(())
}

fn has_transcript_loop(segments: &[Segment]) -> bool {
    const MIN_OCCURRENCES: usize = 20;
    const MIN_SPAN: f64 = 30.0;
    const MAX_PHRASES: usize = 3;
    if segments.len() < MIN_OCCURRENCES {
        return false;
    }

    // Use the same key across punctuation, spacing and case variations.
    let keys: Vec<String> = segments
        .iter()
        .map(|segment| {
            segment
                .text
                .chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect()
        })
        .collect();
    let mut totals = HashMap::new();
    let mut short_counts = HashMap::new();
    let mut last_seen = HashMap::new();
    let mut run_start = 0;
    for (index, (segment, key)) in segments.iter().zip(&keys).enumerate() {
        let key = key.as_str();
        // Short replies are common. Only flag one dominating almost the entire meeting for minutes.
        if key.chars().nth(3).is_none() {
            let (count, first_start) = short_counts.entry(key).or_insert((0, segment.start));
            *count += 1;
            if !key.is_empty()
                && *count >= 100
                && *count * 100 >= segments.len() * 95
                && segment.end - *first_start >= 180.0
            {
                return true;
            }
            last_seen.clear();
            run_start = index + 1;
            continue;
        }
        let (count, _, last_end) = totals.entry(key).or_insert((0, segment.start, segment.end));
        *count += 1;
        *last_end = segment.end;

        // Track the longest contiguous run containing at most three different phrases.
        if index > 0 && segment.start - segments[index - 1].end > 5.0 {
            last_seen.clear();
            run_start = index;
        }
        last_seen.insert(key, index);
        if last_seen.len() > MAX_PHRASES {
            let (&oldest, &last_index) = last_seen.iter().min_by_key(|(_, i)| *i).unwrap();
            last_seen.remove(oldest);
            run_start = last_index + 1;
        }
        if index + 1 - run_start >= MIN_OCCURRENCES
            && segment.end - segments[run_start].start >= MIN_SPAN
        {
            return true;
        }
    }

    // A recurring phrase can be interspersed with unrelated lines. Count only the
    // top three recurring phrases, so varied dialogue cannot accumulate into a match.
    let mut recurring: Vec<_> = totals.into_values().filter(|(n, _, _)| *n >= 4).collect();
    recurring.sort_unstable_by_key(|&(n, _, _)| std::cmp::Reverse(n));
    let (mut count, mut start, mut end) = (0, f64::INFINITY, 0.0_f64);
    for (n, first, last) in recurring.into_iter().take(MAX_PHRASES) {
        count += n;
        start = start.min(first);
        end = end.max(last);
    }
    count >= MIN_OCCURRENCES && count * 10 >= segments.len() * 9 && end - start >= MIN_SPAN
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
        whisper.args([
            "--prompt",
            prompt,
            "--carry-initial-prompt",
            "--max-context",
        ]);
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

    fn test_segment(index: usize, text: &str) -> Segment {
        Segment {
            id: index + 1,
            start: (index * 2) as f64,
            end: (index * 2 + 2) as f64,
            text: text.to_owned(),
        }
    }

    #[test]
    fn flags_sustained_repetition_across_most_of_the_transcript() {
        let mut repeated: Vec<_> = (0..100).map(|i| test_segment(i, "같은 문장")).collect();
        assert!(has_transcript_loop(&repeated));
        assert!(!has_transcript_loop(&repeated[..6]));
        for segment in &mut repeated[..10] {
            segment.text = format!("내용 {}", segment.id);
        }
        assert!(has_transcript_loop(&repeated));
        repeated[10].text = "다음 안건".into();
        assert!(has_transcript_loop(&repeated)); // a long uninterrupted tail still repeats
        for segment in repeated.iter_mut().step_by(2) {
            segment.text = format!("각기 다른 안건 {}", segment.id);
        }
        assert!(!has_transcript_loop(&repeated));
        let rapid: Vec<_> = (0..25)
            .map(|i| Segment {
                start: i as f64 / 2.0,
                end: (i + 1) as f64 / 2.0,
                ..test_segment(i, "네")
            })
            .collect();
        assert!(!has_transcript_loop(&rapid));
        assert!(validate_transcript(&[], false).is_ok());
        assert!(validate_transcript(&[], true).is_err());
    }

    #[test]
    fn recognizes_dominant_variants_scattered_across_a_meeting() {
        // Reproduce the counts from the incident with synthetic text; the most frequent
        // phrase alone accounts for just 89.16%. Gaps prevent local runs in this fixture.
        let scattered: Vec<_> = (0..3082)
            .map(|i| {
                let text = match (i * 37) % 3082 {
                    0..2748 => "다음 일정은?".into(),
                    2748..2881 => "다음 일정 말인가요?".into(),
                    2881..2927 => "안내 시간은?".into(),
                    2927..2957 => "잠시 기다릴까요?".into(),
                    other => format!("다른 안건 {other}"),
                };
                Segment {
                    start: (i * 10) as f64,
                    end: (i * 10 + 2) as f64,
                    ..test_segment(i, &text)
                }
            })
            .collect();
        assert!(has_transcript_loop(&scattered));
    }

    #[test]
    fn recognizes_a_local_loop_without_rejecting_short_replies_or_normal_dialogue() {
        let mut varied: Vec<_> = (0..180)
            .map(|i| test_segment(i, &format!("서로 다른 발화 {i}")))
            .collect();
        for (i, segment) in varied[60..100].iter_mut().enumerate() {
            segment.text = ["네", "맞아요", "예"][i % 3].into();
        }
        assert!(!has_transcript_loop(&varied));
        for (i, segment) in varied[60..100].iter_mut().enumerate() {
            segment.text = [
                "정확한 일정인가요?",
                "정확한 일정인가요.",
                "일정이 언제인가요?",
                "일정 정했나요?",
            ][i % 4]
                .into();
        }
        assert!(has_transcript_loop(&varied));
        for (i, segment) in varied.iter_mut().enumerate() {
            segment.text = format!("회의에서 되풀이하는 다른 표현 {}", i % 8);
        }
        assert!(!has_transcript_loop(&varied));
    }

    #[test]
    fn short_replies_only_fail_when_one_dominates_an_entire_meeting_for_minutes() {
        for text in ["네.", "Q?"] {
            let mut replies: Vec<_> = (0..120).map(|i| test_segment(i, text)).collect();
            assert!(has_transcript_loop(&replies));
            assert!(!has_transcript_loop(&replies[..80]));
            for segment in &mut replies[..7] {
                segment.text = "예".into();
            }
            assert!(!has_transcript_loop(&replies)); // ordinary confirmations below 95%
            for (i, segment) in replies.iter_mut().enumerate() {
                segment.text = text.into();
                segment.start = i as f64;
                segment.end = (i + 1) as f64;
            }
            assert!(!has_transcript_loop(&replies)); // a sequence shorter than three minutes
        }
    }

    #[cfg(unix)]
    #[test]
    fn retries_a_collapsed_decode_without_glossary_before_replacing_saved_text() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let scratch = tempfile::tempdir()?;
        let dir = scratch.path();
        let ffmpeg = dir.join("ffmpeg");
        let whisper = dir.join("whisper-cli");
        std::fs::write(
            &ffmpeg,
            r#"#!/bin/sh
while [ "$1" != "-i" ]; do shift; done
input=$2
for output do :; done
exec cp "$input" "$output"
"#,
        )?;
        std::fs::write(
            &whisper,
            r#"#!/bin/sh
dir=$(dirname "$0")
variant=plain
while [ "$#" -gt 0 ]; do
    case "$1" in
        --prompt) variant=prompted ;;
        --max-context) shift; context=$1 ;;
        -of) shift; output=$1 ;;
    esac
    shift
done
[ "$variant" = prompted ] || [ "$context" = 0 ] || exit 1
echo "$variant" >> "$dir/calls"
exec cp "$dir/$variant.json" "$output.json"
"#,
        )?;
        for executable in [&ffmpeg, &whisper] {
            std::fs::set_permissions(executable, std::fs::Permissions::from_mode(0o755))?;
        }
        let source = dir.join("original.wav");
        let mut wav = hound::WavWriter::create(
            &source,
            hound::WavSpec {
                channels: 1,
                bits_per_sample: 16,
                sample_rate: 16000,
                sample_format: hound::SampleFormat::Int,
            },
        )?;
        for _ in 0..(40 * 16000) {
            wav.write_sample(0_i16)?;
        }
        wav.finalize()?;
        let store = Store::new(dir.join("state"))?;
        let id = store.import_audio(&source, "queued")?.id;
        store.save_transcript(&id, &[test_segment(0, "수정한 기존 문장")], 40.0, false)?;
        let repeated: Vec<_> = (0..20).map(|i| test_segment(i, "같은 질문?")).collect();
        let encode = |segments: &[Segment]| {
            serde_json::json!({
                "transcription": segments.iter().map(|s| serde_json::json!({
                    "offsets": { "from": (1000.0 * s.start) as u64, "to": (1000.0 * s.end) as u64 },
                    "text": s.text,
                })).collect::<Vec<_>>(),
            })
            .to_string()
        };
        let loop_json = encode(&repeated);
        std::fs::write(dir.join("prompted.json"), &loop_json)?;
        let models = Models {
            whisper: "unused".into(),
            glossary_prompt: Some("우리팀".into()),
        };
        let saw_retry = AtomicBool::new(false);
        let run = |meeting: Meeting, mode| {
            process(
                |engine| Some(dir.join(engine)),
                &store,
                &meeting,
                &models,
                "ko",
                false,
                mode,
                JobControl {
                    cancelled: &AtomicBool::new(false),
                    progress: Some(&|phase| {
                        if matches!(phase, JobProgress::RetryingWithoutGlossary(_)) {
                            saw_retry.store(true, Ordering::Relaxed);
                        }
                    }),
                },
            )
        };
        for rejected in [&loop_json, &encode(&[])] {
            std::fs::write(dir.join("plain.json"), rejected)?;
            let err = run(store.queue_retranscription(&id)?, TranscriptMode::Replace).unwrap_err();
            store.fail(&id, &err.to_string())?;
            assert_eq!(store.list()?[0].segments[0].text, "수정한 기존 문장");
        }
        let healthy = [test_segment(0, "다시 인식한 문장")];
        std::fs::write(dir.join("plain.json"), encode(&healthy))?;
        run(store.queue_retranscription(&id)?, TranscriptMode::Replace)?;
        assert_eq!(store.list()?[0].segments, healthy);
        assert!(saw_retry.load(Ordering::Relaxed));

        // Recover a bad result already saved by an older version, including regular retry.
        store.save_transcript(&id, &repeated, 40.0, false)?;
        store.fail(&id, "중단")?;
        run(store.queue(&id)?.unwrap(), TranscriptMode::Resume)?;
        assert_eq!(store.list()?[0].segments, healthy);
        let calls = std::fs::read_to_string(dir.join("calls"))?;
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            ["prompted", "plain", "prompted", "plain", "prompted", "plain", "plain"]
        );
        Ok(())
    }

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
