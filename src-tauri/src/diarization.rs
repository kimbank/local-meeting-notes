use crate::{
    pipeline::{command, engine, normalize_audio, run_inference, JobControl},
    store::{default_speaker_name, Meeting, Segment, SpeakerLabels, SpeakerModels, Store},
    Result,
};
use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsString,
    path::{Path, PathBuf},
    thread,
};
use tauri::AppHandle;

pub const ENGINE: &str = "sherpa-onnx-offline-speaker-diarization";
const MAX_MODEL_THREADS: usize = 4;
const AUTO_CLUSTER_THRESHOLD: f32 = 1.00;
pub(crate) const MAX_AUTO_SPEAKERS: usize = 100;
// Whisper and Sherpa report fractional timestamps. Allow rounding at the bounds.
const MAX_BRIDGED_DURATION: f64 = 1.001;
const MAX_BRIDGED_GAP: f64 = 0.600001;

struct Turn {
    start: f64,
    end: f64,
    speaker: u32,
}

pub fn run(
    app: &AppHandle,
    store: &Store,
    meeting: &Meeting,
    models: &SpeakerModels,
    expected: Option<u16>,
    control: JobControl<'_>,
) -> Result<()> {
    if !store.begin_speaker_analysis(&meeting.id)? {
        return Ok(());
    }
    let work = tempfile::tempdir()?;
    let wav = work.path().join("audio.wav");
    normalize_audio(engine(app, "ffmpeg"), &meeting.original, &wav, control)?;
    let turns = analyze(engine(app, ENGINE), &wav, models, expected, control)?;
    let mut labels = map_labels(&turns, &meeting.segments);
    labels.assign_remaining_segments(&meeting.segments)?;
    control.check()?;
    store.save_speakers(&meeting.id, &labels)
}

fn analyze(
    executable: Option<PathBuf>,
    wav: &Path,
    models: &SpeakerModels,
    expected: Option<u16>,
    control: JobControl<'_>,
) -> Result<Vec<Turn>> {
    let mut sherpa = command(executable, ENGINE)?;
    let mut segmentation = OsString::from("--segmentation.pyannote-model=");
    segmentation.push(&models.segmentation);
    let mut embedding = OsString::from("--embedding.model=");
    embedding.push(&models.embedding);
    let threads = thread::available_parallelism()
        .map_or(2, |parallelism| parallelism.get().min(MAX_MODEL_THREADS));
    sherpa
        .arg(segmentation)
        .arg(embedding)
        .arg(format!("--segmentation.num-threads={threads}"))
        .arg(format!("--embedding.num-threads={threads}"))
        .arg(format!(
            "--clustering.num-clusters={}",
            expected.map(i32::from).unwrap_or(-1)
        ))
        .arg(format!(
            "--clustering.cluster-threshold={AUTO_CLUSTER_THRESHOLD}"
        ))
        .arg(wav);
    let bytes = run_inference(&mut sherpa, "참여자 분리", &[], control)?;
    let turns = parse_output(std::str::from_utf8(&bytes)?)?;
    if expected.is_none() {
        validate_automatic_count(&turns)?;
    }
    Ok(turns)
}

fn validate_automatic_count(turns: &[Turn]) -> Result<()> {
    let count = turns
        .iter()
        .map(|turn| turn.speaker)
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    if count > MAX_AUTO_SPEAKERS {
        return Err(format!(
            "자동 감지에서 참여자를 {count}명으로 분류했습니다. 참여 인원을 지정해 다시 분리해 주세요."
        )
        .into());
    }
    Ok(())
}

fn parse_output(output: &str) -> Result<Vec<Turn>> {
    let mut started = false;
    let mut turns = Vec::new();
    for line in output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if line == "Started" {
            started = true;
            continue;
        }
        if !started {
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let [start, "--", end, speaker] = words.as_slice() else {
            return Err("참여자 분리 결과 형식을 읽을 수 없습니다.".into());
        };
        let start: f64 = start.parse()?;
        let end: f64 = end.parse()?;
        let speaker: u32 = speaker
            .strip_prefix("speaker_")
            .ok_or("참여자 번호를 읽을 수 없습니다.")?
            .parse()?;
        if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start {
            return Err("참여자 분리 결과에 잘못된 시간 구간이 있습니다.".into());
        }
        turns.push(Turn {
            start,
            end,
            speaker,
        });
    }
    if !started {
        return Err("참여자 분리 엔진이 결과를 반환하지 않았습니다.".into());
    }
    Ok(turns)
}

fn map_labels(turns: &[Turn], segments: &[Segment]) -> SpeakerLabels {
    let mut ids = BTreeMap::new();
    let mut speakers = BTreeMap::new();
    let mut assignments = BTreeMap::new();
    let mut partial_matches = Vec::new();
    for segment in segments {
        let mut matched = HashMap::<u32, f64>::new();
        for turn in turns {
            let overlap = segment.end.min(turn.end) - segment.start.max(turn.start);
            if overlap > 0.0 {
                *matched.entry(turn.speaker).or_default() += overlap;
            }
        }
        let mut ranked: Vec<_> = matched.into_iter().collect();
        ranked.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        if let Some(&(speaker, overlap)) = ranked.first() {
            let duration = segment.end - segment.start;
            let unambiguous = ranked.get(1).is_none_or(|&(_, next)| next < overlap * 0.75);
            if unambiguous && overlap >= duration * 0.35 {
                let id = *ids.entry(speaker).or_insert_with(|| {
                    let id = speakers.len() as u32 + 1;
                    speakers.insert(id, default_speaker_name(id));
                    id
                });
                assignments.insert(segment.id, id);
            } else if ranked.len() == 1 && overlap >= 0.2 && overlap >= duration * 0.2 {
                partial_matches.push((segment.id, speaker));
            }
        }
    }
    let bridged = segments
        .windows(3)
        .filter_map(|window| {
            let [previous, segment, next] = window else {
                return None;
            };
            let speaker = assignments.get(&previous.id)?;
            if assignments.contains_key(&segment.id)
                || assignments.get(&next.id) != Some(speaker)
                || !(0.0 < segment.end - segment.start
                    && segment.end - segment.start <= MAX_BRIDGED_DURATION)
                || (segment.start - previous.end).max(next.start - segment.end) > MAX_BRIDGED_GAP
                || turns.iter().any(|turn| {
                    ids.get(&turn.speaker) != Some(speaker)
                        && segment.start.max(turn.start) < segment.end.min(turn.end)
                })
            {
                return None;
            }
            Some((segment.id, *speaker))
        })
        .collect::<Vec<_>>();
    assignments.extend(bridged);
    for (segment, speaker) in partial_matches {
        if let Some(&id) = ids.get(&speaker) {
            assignments.entry(segment).or_insert(id);
        }
    }
    SpeakerLabels {
        speakers,
        assignments,
        ..SpeakerLabels::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_an_even_speaker_overlap_unassigned() -> Result<()> {
        let turns = parse_output(
            "configuration\nStarted\n0.000 -- 2.500 speaker_05\n2.500 -- 5.000 speaker_03\n6.000 -- 7.000 speaker_09\n",
        )?;
        let part = |id, start, end| Segment {
            id,
            start,
            end,
            text: "테스트".into(),
        };
        let labels = map_labels(
            &turns,
            &[part(1, 0.0, 1.5), part(2, 2.0, 3.0), part(3, 3.0, 5.0)],
        );
        assert_eq!(labels.assignments, BTreeMap::from([(1, 1), (3, 2)]));
        assert_eq!(labels.speakers.len(), 2);
        Ok(())
    }

    #[test]
    fn fills_only_short_gaps_between_direct_assignments_of_the_same_speaker() -> Result<()> {
        let turns = parse_output(
            "Started\n0.0 -- 1.0 speaker_05\n2.0 -- 3.0 speaker_05\n3.45 -- 3.55 speaker_07\n4.0 -- 5.0 speaker_05\n6.1 -- 7.1 speaker_05\n8.9 -- 9.9 speaker_05\n10.9 -- 11.9 speaker_03\n12.3 -- 13.3 speaker_03\n",
        )?;
        let segments: Vec<_> = [
            (0.0, 1.0),
            (1.0, 2.0),
            (2.0, 3.0),
            (3.0, 4.0),
            (4.0, 5.0),
            (5.0, 6.1),
            (6.1, 7.1),
            (7.75, 8.3),
            (8.9, 9.9),
            (9.9, 10.9),
            (10.9, 11.9),
            (11.9, 12.1),
            (12.1, 12.3),
            (12.3, 13.3),
        ]
        .into_iter()
        .enumerate()
        .map(|(id, (start, end))| Segment {
            id,
            start,
            end,
            text: String::new(),
        })
        .collect();
        let labels = map_labels(&turns, &segments);
        assert_eq!(
            labels.assignments,
            BTreeMap::from([
                (0, 1),
                (1, 1),
                (2, 1),
                (4, 1),
                (6, 1),
                (8, 1),
                (10, 2),
                (13, 2)
            ])
        );
        Ok(())
    }

    #[test]
    fn assigns_partial_overlaps_only_to_a_single_known_speaker() -> Result<()> {
        let turns = parse_output(
            "Started\n0.0 -- 1.0 speaker_05\n2.0 -- 2.25 speaker_05\n4.0 -- 4.125 speaker_05\n6.0 -- 6.25 speaker_05\n6.25 -- 6.375 speaker_08\n8.0 -- 8.25 speaker_08\n12.0 -- 12.25 speaker_05\n",
        )?;
        let segments: Vec<_> = [
            (0.0, 1.0),
            (2.0, 3.0),
            (4.0, 4.5),
            (6.0, 7.0),
            (8.0, 9.0),
            (10.0, 11.0),
            (12.0, 14.0),
        ]
        .into_iter()
        .enumerate()
        .map(|(id, (start, end))| Segment {
            id,
            start,
            end,
            text: String::new(),
        })
        .collect();

        let labels = map_labels(&turns, &segments);
        assert_eq!(labels.assignments, BTreeMap::from([(0, 1), (1, 1)]));
        assert_eq!(labels.speakers.len(), 1);
        Ok(())
    }

    #[test]
    fn rejects_over_split_automatic_output() {
        let turns: Vec<_> = (0..101)
            .map(|speaker| Turn {
                start: f64::from(speaker),
                end: f64::from(speaker) + 1.0,
                speaker,
            })
            .collect();
        assert!(validate_automatic_count(&turns[..100]).is_ok());
        assert!(validate_automatic_count(&turns).is_err());
    }

    #[test]
    #[ignore = "requires Sherpa, an installed speaker model pack and a two-speaker WAV fixture"]
    fn separates_real_audio_in_auto_and_manual_modes() -> Result<()> {
        let folder = PathBuf::from(std::env::var("MEETING_TEST_SPEAKER_PACK")?);
        let executable = PathBuf::from(std::env::var("MEETING_ENGINE_DIR")?).join(ENGINE);
        let audio = PathBuf::from(std::env::var("MEETING_TEST_TWO_SPEAKERS")?);
        let models = SpeakerModels {
            segmentation: folder.join("segmentation.onnx"),
            embedding: folder.join("embedding.onnx"),
        };
        for expected in [None, Some(2)] {
            let cancelled = std::sync::atomic::AtomicBool::new(false);
            let control = JobControl {
                cancelled: &cancelled,
                progress: Some(&|_| {}),
            };
            let turns = analyze(Some(executable.clone()), &audio, &models, expected, control)?;
            let count = turns
                .iter()
                .map(|item| item.speaker)
                .collect::<std::collections::HashSet<_>>()
                .len();
            println!(
                "Speaker mode {expected:?}: {count} speakers, {} turns",
                turns.len()
            );
            assert_eq!(count, 2);
        }
        Ok(())
    }
}
