use crate::store::{Segment, TranscriptEdit};
use chrono::{Datelike, DateTime, Local};
use std::collections::{BTreeMap, BTreeSet};

const CONTINUATION_GAP: f64 = 1.4;
const STANDALONE_FILLERS: &[&str] = &[
    "아", "어", "음", "으", "엄", "흠", "오", "아아", "어어", "음음", "으음", "아음",
];

#[derive(Clone, Debug, PartialEq)]
pub struct DisplaySegment {
    pub id: usize,
    pub start: f64,
    pub end: f64,
    pub text: String,
    pub display_text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DisplayTurn {
    pub speaker: Option<u32>,
    pub continuation: bool,
    pub start_segment: Segment,
    pub end_segment: Segment,
    pub segments: Vec<DisplaySegment>,
}

impl DisplayTurn {
    pub fn joined_text(&self) -> String {
        join_transcript_text(&self.segments)
    }
}

pub fn clock(seconds: f64) -> String {
    let whole = if seconds.is_finite() && seconds > 0.0 {
        seconds.floor() as u64
    } else {
        0
    };
    let minutes = whole / 60;
    if minutes >= 60 {
        format!("{:02}:{:02}:{:02}", minutes / 60, minutes % 60, whole % 60)
    } else {
        format!("{:02}:{:02}", minutes, whole % 60)
    }
}

pub fn format_date_millis(created_at_ms: u64) -> String {
    let millis = i64::try_from(created_at_ms).unwrap_or(0);
    let Some(utc) = DateTime::from_timestamp_millis(millis) else {
        return String::from("-");
    };
    let local = utc.with_timezone(&Local);
    format!("{}년 {}월 {}일", local.year(), local.month(), local.day())
}

pub fn is_filler_only(text: &str) -> bool {
    let mut count = 0usize;
    for word in text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                ',' | '.' | '!' | '?' | '…' | '·' | '、' | '。' | '！' | '？' | '~'
            )
    }) {
        if word.is_empty() {
            continue;
        }
        count += 1;
        if !STANDALONE_FILLERS.contains(&word) {
            return false;
        }
    }
    count > 0
}

pub fn group_live_transcript(segments: &[Segment]) -> Vec<Vec<Segment>> {
    let mut paragraphs: Vec<Vec<Segment>> = Vec::new();
    let mut paragraph: Vec<Segment> = Vec::new();
    let mut length = 0usize;

    for segment in segments {
        if let Some(previous) = paragraph.last() {
            let elapsed = previous.end - paragraph[0].start;
            let sentence_ended = ends_sentence(&previous.text);
            let should_break = segment.start - previous.end >= 1.25
                || elapsed >= 20.0
                || length >= 170
                || (sentence_ended && (elapsed >= 8.0 || length >= 80));
            if should_break {
                paragraphs.push(std::mem::take(&mut paragraph));
                length = 0;
            }
        }
        length += segment.text.chars().count() + 1;
        paragraph.push(segment.clone());
    }
    if !paragraph.is_empty() {
        paragraphs.push(paragraph);
    }
    paragraphs
}

fn ends_sentence(text: &str) -> bool {
    let trimmed = text.trim_end().trim_end_matches(['"', '”', '’', ')']);
    let Some(last) = trimmed.chars().next_back() else {
        return false;
    };
    if matches!(last, '!' | '?' | '。' | '！' | '？') {
        return true;
    }
    if last == '.' {
        let mut chars = trimmed.chars();
        chars.next_back();
        return chars.next_back() != Some('.');
    }
    false
}

pub fn format_transcript_turn(texts: &[String]) -> Vec<String> {
    let combined = texts.join(" ");
    if count_ellipsis_runs(&combined) < 2 {
        return texts.to_vec();
    }
    let last_index = texts.len().saturating_sub(1);
    texts
        .iter()
        .enumerate()
        .map(|(index, text)| {
            let joined = replace_mid_ellipsis_with_space(text);
            if index == last_index {
                joined
            } else {
                strip_trailing_ellipsis(&joined)
            }
        })
        .collect()
}

fn count_ellipsis_runs(text: &str) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let mut count = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '…' {
            count += 1;
            while i < chars.len() && chars[i] == '…' {
                i += 1;
            }
        } else if chars[i] == '.' {
            let start = i;
            while i < chars.len() && chars[i] == '.' {
                i += 1;
            }
            if i - start >= 3 {
                count += 1;
            }
        } else {
            i += 1;
        }
    }
    count
}

fn is_hangul(c: char) -> bool {
    ('\u{AC00}'..='\u{D7A3}').contains(&c)
}

fn is_hangul_or_latin(c: char) -> bool {
    is_hangul(c) || c.is_ascii_alphabetic()
}

fn skip_spaces_tabs(chars: &[char], mut i: usize) -> usize {
    while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
        i += 1;
    }
    i
}

fn skip_ellipsis(chars: &[char], i: usize) -> Option<usize> {
    if i >= chars.len() {
        return None;
    }
    if chars[i] == '…' {
        let mut j = i;
        while j < chars.len() && chars[j] == '…' {
            j += 1;
        }
        return Some(j);
    }
    if chars[i] == '.' {
        let mut j = i;
        while j < chars.len() && chars[j] == '.' {
            j += 1;
        }
        if j - i >= 3 {
            return Some(j);
        }
    }
    None
}

fn replace_mid_ellipsis_with_space(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < chars.len() {
        out.push(chars[i]);
        if is_hangul(chars[i]) {
            let after_ws1 = skip_spaces_tabs(&chars, i + 1);
            if let Some(after_dots) = skip_ellipsis(&chars, after_ws1) {
                let after_ws2 = skip_spaces_tabs(&chars, after_dots);
                if after_ws2 < chars.len() && is_hangul_or_latin(chars[after_ws2]) {
                    out.push(' ');
                    i = after_ws2;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

fn strip_trailing_ellipsis(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut end = chars.len();
    while end > 0 && (chars[end - 1] == ' ' || chars[end - 1] == '\t') {
        end -= 1;
    }
    let mut matched_any = false;
    loop {
        let mut idx = end;
        if idx > 0 && chars[idx - 1] == '…' {
            while idx > 0 && chars[idx - 1] == '…' {
                idx -= 1;
            }
        } else {
            let dot_end = idx;
            while idx > 0 && chars[idx - 1] == '.' {
                idx -= 1;
            }
            if dot_end - idx < 3 {
                break;
            }
        }
        while idx > 0 && (chars[idx - 1] == ' ' || chars[idx - 1] == '\t') {
            idx -= 1;
        }
        end = idx;
        matched_any = true;
    }
    if matched_any && end > 0 && is_hangul_or_latin(chars[end - 1]) {
        chars[..end].iter().collect()
    } else {
        text.to_owned()
    }
}

pub fn join_transcript_text(segments: &[DisplaySegment]) -> String {
    let mut out = String::new();
    for (idx, segment) in segments.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        out.push_str(&segment.display_text);
    }
    out
}

pub fn group_transcript(
    segments: &[Segment],
    assignments: Option<&BTreeMap<usize, u32>>,
    omit_inferred_fillers: bool,
    linked_segments: &BTreeSet<usize>,
) -> Vec<DisplayTurn> {
    struct RawTurn {
        speaker: Option<u32>,
        segments: Vec<Segment>,
    }

    let mut raw_turns: Vec<RawTurn> = Vec::new();
    for segment in segments {
        let speaker = assignments.and_then(|map| map.get(&segment.id).copied());
        let append = raw_turns.last().is_some_and(|turn| {
            turn.segments.last().is_some_and(|previous| {
                turn.speaker == speaker
                    && linked_segments.contains(&segment.id)
                        == linked_segments.contains(&previous.id)
                    && segment.start - previous.end <= CONTINUATION_GAP
                    && segment.end - turn.segments[0].start <= 14.0
            })
        });
        if append {
            raw_turns.last_mut().unwrap().segments.push(segment.clone());
        } else {
            raw_turns.push(RawTurn {
                speaker,
                segments: vec![segment.clone()],
            });
        }
    }

    let mut turns: Vec<DisplayTurn> = Vec::new();
    for RawTurn { speaker, segments } in raw_turns {
        let content: Vec<Segment> = if omit_inferred_fillers {
            segments
                .into_iter()
                .filter(|segment| {
                    (speaker.is_some() && !linked_segments.contains(&segment.id))
                        || !is_filler_only(&segment.text)
                })
                .collect()
        } else {
            segments
        };
        let visible: Vec<Segment> = content
            .iter()
            .filter(|segment| !segment.text.trim().is_empty())
            .cloned()
            .collect();
        if visible.is_empty() {
            continue;
        }
        let raw_texts: Vec<String> = visible.iter().map(|s| s.text.clone()).collect();
        let formatted = format_transcript_turn(&raw_texts);
        let continuation =
            speaker.is_some() && turns.last().is_some_and(|prev| prev.speaker == speaker);
        let start_segment = content[0].clone();
        let end_segment = content[content.len() - 1].clone();
        let display_segments = visible
            .into_iter()
            .zip(formatted)
            .map(|(segment, display_text)| DisplaySegment {
                id: segment.id,
                start: segment.start,
                end: segment.end,
                text: segment.text,
                display_text,
            })
            .collect();
        turns.push(DisplayTurn {
            speaker,
            continuation,
            start_segment,
            end_segment,
            segments: display_segments,
        });
    }
    turns
}

pub fn align_transcript_edit(turn: &DisplayTurn, input: &str) -> Vec<TranscriptEdit> {
    let mut sources = Vec::with_capacity(turn.segments.len() + 1);
    if turn.start_segment.id != turn.segments[0].id {
        sources.push(DisplaySegment {
            id: turn.start_segment.id,
            start: turn.start_segment.start,
            end: turn.start_segment.end,
            text: turn.start_segment.text.clone(),
            display_text: String::new(),
        });
    }
    sources.extend(turn.segments.iter().cloned());

    let text = input.trim();
    let before: Vec<(&str, usize)> = sources
        .iter()
        .enumerate()
        .flat_map(|(source_idx, segment)| {
            segment
                .display_text
                .split_whitespace()
                .map(move |word| (word, source_idx))
        })
        .collect();
    let after = non_whitespace_spans(text);
    let mut pieces = vec![String::new(); sources.len()];

    if sources.len() == 1
        || before.len().saturating_mul(after.len()) > 250_000
        || before.is_empty()
        || after.is_empty()
    {
        pieces[0] = text.to_owned();
    } else {
        let stride = after.len() + 1;
        let mut matches = vec![0u32; (before.len() + 1) * stride];
        for i in (0..before.len()).rev() {
            for j in (0..after.len()).rev() {
                let idx = i * stride + j;
                matches[idx] = if before[i].0 == after[j].2 {
                    1 + matches[idx + stride + 1]
                } else {
                    matches[idx + stride].max(matches[idx + 1])
                };
            }
        }
        let mut i = 0usize;
        let mut j = 0usize;
        let mut anchors: Vec<(usize, usize)> = Vec::new();
        while i < before.len() && j < after.len() && matches[i * stride + j] > 0 {
            if before[i].0 == after[j].2 {
                anchors.push((i, j));
                i += 1;
                j += 1;
            } else if matches[(i + 1) * stride + j] >= matches[i * stride + j + 1] {
                i += 1;
            } else {
                j += 1;
            }
        }

        if anchors.is_empty() {
            pieces[0] = text.to_owned();
        } else {
            let mut cursor = 0usize;
            let mut source = 0usize;
            let mut end = 0usize;
            for (index, &(start, word_end, word)) in after.iter().enumerate() {
                while cursor + 1 < anchors.len() && anchors[cursor].1 < index {
                    cursor += 1;
                }
                let next = anchors[cursor];
                let previous = cursor.checked_sub(1).map(|idx| anchors[idx]);
                let mut target_word = next.0 as isize + index as isize - next.1 as isize;
                if let Some(prev) = previous {
                    if index < next.1 {
                        let fraction = (index - prev.1) as f64 / (next.1 - prev.1) as f64;
                        target_word =
                            (prev.0 as f64 + fraction * (next.0 as f64 - prev.0 as f64)).round()
                                as isize;
                    }
                }
                let clamped = target_word.clamp(0, before.len().saturating_sub(1) as isize) as usize;
                let target = before[clamped].1;
                let separator = &text[end..start];
                if index == 0 || separator == " " {
                    source = target;
                }
                if !pieces[source].is_empty() {
                    pieces[source].push_str(separator);
                }
                pieces[source].push_str(word);
                end = word_end;
            }
        }
    }

    sources
        .into_iter()
        .zip(pieces)
        .map(|(segment, text)| TranscriptEdit {
            id: segment.id,
            original: segment.text,
            text,
        })
        .collect()
}

fn non_whitespace_spans(text: &str) -> Vec<(usize, usize, &str)> {
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    for (byte_idx, ch) in text.char_indices() {
        if ch.is_whitespace() {
            if let Some(s) = start.take() {
                spans.push((s, byte_idx, &text[s..byte_idx]));
            }
        } else if start.is_none() {
            start = Some(byte_idx);
        }
    }
    if let Some(s) = start {
        spans.push((s, text.len(), &text[s..]));
    }
    spans
}

pub fn format_copy_transcript(turns: &[DisplayTurn], speakers: &BTreeMap<u32, String>) -> String {
    turns
        .iter()
        .map(|turn| {
            let name = turn
                .speaker
                .and_then(|id| speakers.get(&id))
                .map(String::as_str);
            let header = match name {
                Some(name) => format!("[{}] {name}", clock(turn.start_segment.start)),
                None => format!("[{}]", clock(turn.start_segment.start)),
            };
            format!("{header}\n{}", turn.joined_text())
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn format_summary_copy(prompt: &str, transcript: &str) -> String {
    format!("{prompt}\n\n--- 전사문 시작 ---\n{transcript}\n--- 전사문 끝 ---")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(id: usize, start: f64, end: f64, text: &str) -> Segment {
        Segment {
            id,
            start,
            end,
            text: text.into(),
        }
    }

    #[test]
    fn formats_clock_strings() {
        assert_eq!(clock(0.0), "00:00");
        assert_eq!(clock(65.9), "01:05");
        assert_eq!(clock(3661.0), "01:01:01");
    }

    #[test]
    fn identifies_standalone_fillers_and_cleans_ellipses() {
        assert!(is_filler_only("음... 어~"));
        assert!(!is_filler_only("음 다음 안건이요"));
        let formatted = format_transcript_turn(&[
            "이거... 확인해볼게요...".into(),
            "네 알겠습니다… 다음으로 가죠".into(),
        ]);
        assert_eq!(formatted[0], "이거 확인해볼게요");
        assert_eq!(formatted[1], "네 알겠습니다 다음으로 가죠");
    }

    #[test]
    fn groups_turns_and_marks_continuations() {
        let segments = vec![
            seg(1, 0.0, 1.0, "음..."),
            seg(2, 1.2, 3.0, "첫 번째 발언입니다."),
            seg(3, 6.0, 8.0, "같은 화자의 다음 문단입니다."),
            seg(4, 8.5, 10.0, "다른 화자입니다."),
        ];
        let assignments = BTreeMap::from([(1, 1), (2, 1), (3, 1), (4, 2)]);
        let linked = BTreeSet::from([1]);
        let turns = group_transcript(&segments, Some(&assignments), true, &linked);
        assert_eq!(turns.len(), 3);
        assert!(!turns[0].continuation);
        assert_eq!(turns[0].joined_text(), "첫 번째 발언입니다.");
        assert!(turns[1].continuation);
        assert!(!turns[2].continuation);
    }

    #[test]
    fn aligns_transcript_edits_across_segments_by_lcs_anchors() {
        let turn = DisplayTurn {
            speaker: Some(1),
            continuation: false,
            start_segment: seg(1, 0.0, 2.0, "오늘 회의는"),
            end_segment: seg(2, 2.0, 4.0, "일정 확인입니다"),
            segments: vec![
                DisplaySegment {
                    id: 1,
                    start: 0.0,
                    end: 2.0,
                    text: "오늘 회의는".into(),
                    display_text: "오늘 회의는".into(),
                },
                DisplaySegment {
                    id: 2,
                    start: 2.0,
                    end: 4.0,
                    text: "일정 확인입니다".into(),
                    display_text: "일정 확인입니다".into(),
                },
            ],
        };
        let edits = align_transcript_edit(&turn, "오늘 회의는 출시 일정 점검입니다");
        assert_eq!(edits.len(), 2);
        assert_eq!(edits[0].text, "오늘 회의는");
        assert_eq!(edits[1].text, "출시 일정 점검입니다");
    }
}
