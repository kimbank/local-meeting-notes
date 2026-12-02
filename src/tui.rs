use crate::{
    app::{
        AppState, FileBrowserState, Focus, Modal, NoteModalState, SettingsSection, SettingsState,
        SetupProgressState, SpeakerModalState, TranscriptEditState,
    },
    config::SUPPORTED_LANGUAGE_PRESETS,
    store::{AccentColor, Meeting},
    transcript::{clock, format_date_millis, group_live_transcript, DisplayTurn},
};
use ratatui::{
    layout::{Constraint, Direction, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Clear, Gauge, List, ListItem, Paragraph, Wrap},
    Frame,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub fn accent_rgb(accent: AccentColor) -> Color {
    let (r, g, b) = accent.rgb();
    Color::Rgb(r, g, b)
}

fn contrast_fg(accent: AccentColor) -> Color {
    match accent {
        AccentColor::Yellow => Color::Black,
        _ => Color::White,
    }
}

fn speaker_color(id: u32) -> Color {
    match (id.saturating_sub(1)) % 4 {
        0 => Color::Rgb(59, 130, 246),
        1 => Color::Rgb(22, 163, 74),
        2 => Color::Rgb(217, 119, 6),
        _ => Color::Rgb(168, 85, 247),
    }
}

pub fn draw(frame: &mut Frame, app: &mut AppState) {
    let area = frame.area();
    app.regions = Default::default();

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(8),
            Constraint::Length(3),
        ])
        .split(area);

    draw_top_bar(frame, app, chunks[0]);
    draw_main_body(frame, app, chunks[1]);
    draw_bottom_bar(frame, app, chunks[2]);

    if let Some(modal) = app.modal.clone() {
        draw_modal(frame, app, &modal, area);
    } else if app.searching {
        // Place terminal cursor at sidebar search input.
        let sidebar_width = if area.width >= 90 { 36 } else { area.width * 36 / 100 };
        let inner_x = chunks[1].x + 1 + 6; // border + "/ 검색: "
        let max_cols = sidebar_width.saturating_sub(9).max(1);
        let (_, rel_col) = app.search_query.visible_slice(max_cols);
        frame.set_cursor_position(Position::new(
            (inner_x + rel_col).min(chunks[1].x + sidebar_width.saturating_sub(2)),
            chunks[1].y + 1,
        ));
    }
}

fn draw_top_bar(frame: &mut Frame, app: &AppState, area: Rect) {
    let accent = accent_rgb(app.overview.accent);
    let mut top_spans = vec![
        Span::styled("▌▌▌ ", Style::default().fg(accent).add_modifier(Modifier::BOLD)),
        Span::styled("Sotes", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw("  "),
    ];

    if app.overview.recording_status == "recording" {
        top_spans.push(Span::styled(
            format!(" ● 녹음 중 {} ", clock(app.overview.recording_elapsed as f64)),
            Style::default()
                .bg(Color::Rgb(200, 45, 60))
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ));
        top_spans.push(Span::raw("  "));
    } else if app.overview.recording_status == "saved" {
        top_spans.push(Span::styled(
            " ⚠ 녹음 저장 대기 (r: 재시도) ",
            Style::default()
                .bg(Color::Rgb(217, 119, 6))
                .fg(Color::Black)
                .add_modifier(Modifier::BOLD),
        ));
        top_spans.push(Span::raw("  "));
    }

    let busy_count = app
        .overview
        .meetings
        .iter()
        .filter(|m| {
            matches!(m.status.as_str(), "queued" | "transcribing")
                || matches!(m.diarization.status.as_deref(), Some("queued" | "running"))
        })
        .count();
    if busy_count > 0 {
        top_spans.push(Span::styled(
            format!("⟳ 처리 중 {busy_count}건"),
            Style::default().fg(Color::Rgb(234, 179, 8)),
        ));
    }

    let right_hint = "[?] 도움말  [S] 설정";
    let left_len: usize = top_spans.iter().map(|s| UnicodeWidthStr::width(s.content.as_ref())).sum();
    let right_len = UnicodeWidthStr::width(right_hint);
    let gap = usize::from(area.width).saturating_sub(left_len + right_len);
    if gap > 0 {
        top_spans.push(Span::raw(" ".repeat(gap)));
        top_spans.push(Span::styled(right_hint, Style::default().fg(Color::Gray)));
    }

    let mut status_spans = Vec::new();
    let ffmpeg_ok = !app.overview.missing_engines.iter().any(|e| e == "ffmpeg");
    let whisper_ok = !app.overview.missing_engines.iter().any(|e| e == "whisper-cli");
    status_spans.push(Span::styled(
        format!(
            "언어: {} · Whisper {} · FFmpeg {} · 모델 {} · 참여자분리 {}",
            app.overview.language,
            if whisper_ok { "✓" } else { "✗" },
            if ffmpeg_ok { "✓" } else { "✗" },
            if app.overview.models_ready { "✓" } else { "✗" },
            if app.overview.speaker_engine_ready && app.overview.speaker_models_ready {
                "✓"
            } else {
                "미설정"
            },
        ),
        Style::default().fg(Color::DarkGray),
    ));
    if app.setup_needed() {
        status_spans.push(Span::styled(
            "   │  [D] 자동 다운로드  [m] 모델 파일 지정",
            Style::default().fg(Color::Rgb(234, 179, 8)),
        ));
    }

    frame.render_widget(
        Paragraph::new(vec![Line::from(top_spans), Line::from(status_spans)]),
        area,
    );
}

fn draw_main_body(frame: &mut Frame, app: &mut AppState, area: Rect) {
    let sidebar_constraint = if area.width >= 90 {
        Constraint::Length(36)
    } else {
        Constraint::Percentage(36)
    };
    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([sidebar_constraint, Constraint::Min(30)])
        .split(area);

    draw_sidebar(frame, app, panes[0]);
    draw_detail(frame, app, panes[1]);
}

fn draw_sidebar(frame: &mut Frame, app: &mut AppState, area: Rect) {
    let accent = accent_rgb(app.overview.accent);
    let border_style = if app.focus == Focus::Sidebar {
        Style::default().fg(accent)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let title = format!(" 회의 목록 ({}) ", app.overview.meetings.len());
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 3 || inner.width < 8 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(inner);

    // Search line
    let (query_vis, _) = app
        .search_query
        .visible_slice(chunks[0].width.saturating_sub(7).max(1));
    let search_line = if app.searching {
        Line::from(vec![
            Span::styled("검색: ", Style::default().fg(accent).add_modifier(Modifier::BOLD)),
            Span::raw(query_vis),
        ])
    } else if app.search_query.as_str().is_empty() {
        Line::from(Span::styled(
            "[/] 제목 검색...",
            Style::default().fg(Color::DarkGray),
        ))
    } else {
        Line::from(vec![
            Span::styled("검색: ", Style::default().fg(accent)),
            Span::raw(query_vis),
        ])
    };
    frame.render_widget(Paragraph::new(search_line), chunks[0]);

    // Meeting rows (2 lines per meeting)
    app.regions.sidebar_list = chunks[1];
    let filtered: Vec<Meeting> = app.filtered_meetings().into_iter().cloned().collect();
    let selected_id = app.selected_meeting().map(|m| m.id.clone());
    let list_height = usize::from(chunks[1].height);
    let items_per_page = (list_height / 2).max(1);
    let selected_idx = selected_id
        .as_deref()
        .and_then(|id| filtered.iter().position(|m| m.id == id))
        .unwrap_or(0);
    if selected_idx < app.sidebar_scroll {
        app.sidebar_scroll = selected_idx;
    } else if selected_idx >= app.sidebar_scroll + items_per_page {
        app.sidebar_scroll = selected_idx + 1 - items_per_page;
    }

    let mut y = chunks[1].y;
    let max_width = usize::from(chunks[1].width.saturating_sub(2));
    let mut items = Vec::new();
    for meeting in filtered.iter().skip(app.sidebar_scroll).take(items_per_page) {
        let is_selected = selected_id.as_deref() == Some(meeting.id.as_str());
        let marker = if is_selected { "▌" } else { " " };
        let marker_style = if is_selected {
            Style::default().fg(accent).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let note_tag = if meeting.note.trim().is_empty() {
            ""
        } else {
            " 📝"
        };
        let title_budget = max_width.saturating_sub(UnicodeWidthStr::width(note_tag));
        let title_str = truncate_display(&meeting.title, title_budget);
        let title_style = if is_selected {
            Style::default().add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };

        let status_span = meeting_compact_status(meeting, app);
        let meta_line = Line::from(vec![
            Span::raw("  "),
            Span::styled(
                format_date_millis(meeting.created_at),
                Style::default().fg(Color::DarkGray),
            ),
            if meeting.duration > 0.0 || meeting.status == "recording" {
                Span::styled(
                    format!(" · {}", clock(meeting.duration)),
                    Style::default().fg(Color::DarkGray),
                )
            } else {
                Span::raw("")
            },
            status_span,
        ]);

        let row_bg = if is_selected {
            Style::default().bg(Color::Rgb(42, 44, 52))
        } else {
            Style::default()
        };
        items.push(
            ListItem::new(vec![
                Line::from(vec![
                    Span::styled(marker, marker_style),
                    Span::raw(" "),
                    Span::styled(title_str, title_style),
                    Span::styled(note_tag, Style::default().fg(Color::Rgb(234, 179, 8))),
                ]),
                meta_line,
            ])
            .style(row_bg),
        );

        app.regions.meeting_rows.push((y, meeting.id.clone()));
        if y + 1 < chunks[1].y + chunks[1].height {
            app.regions.meeting_rows.push((y + 1, meeting.id.clone()));
        }
        y = y.saturating_add(2);
    }

    if filtered.is_empty() {
        let msg = if app.search_query.as_str().trim().is_empty() {
            "저장된 회의가 없습니다.\n[r] 녹음 또는 [i] 가져오기"
        } else {
            "일치하는 회의가 없습니다."
        };
        frame.render_widget(
            Paragraph::new(msg).style(Style::default().fg(Color::DarkGray)),
            chunks[1],
        );
    } else {
        frame.render_widget(List::new(items), chunks[1]);
    }

    // Sidebar bottom action hint
    let rec_hint = if app.overview.recording_status == "recording" {
        "[r] 녹음종료"
    } else {
        "[r] 녹음"
    };
    let footer_text = truncate_display(
        &format!("{rec_hint}  [i] 가져오기  [d] 삭제"),
        usize::from(chunks[2].width),
    );
    frame.render_widget(
        Paragraph::new(footer_text).style(Style::default().fg(Color::Gray)),
        chunks[2],
    );
}

fn meeting_compact_status(meeting: &Meeting, app: &AppState) -> Span<'static> {
    match meeting.status.as_str() {
        "recording" => Span::styled(
            " · ●녹음",
            Style::default()
                .fg(Color::Rgb(248, 113, 113))
                .add_modifier(Modifier::BOLD),
        ),
        "waiting" => Span::styled(" · 대기", Style::default().fg(Color::Yellow)),
        "queued" => Span::styled(" · 전사대기", Style::default().fg(Color::Yellow)),
        "transcribing" => {
            let pct = app
                .active_processing_percent(meeting)
                .map_or(String::new(), |p| format!(" {p}%"));
            Span::styled(
                format!(" · 전사중{pct}"),
                Style::default().fg(Color::Rgb(250, 204, 21)),
            )
        }
        "failed" => Span::styled(" · 실패", Style::default().fg(Color::Rgb(248, 113, 113))),
        _ => match meeting.diarization.status.as_deref() {
            Some("queued") => Span::styled(" · 화자대기", Style::default().fg(Color::Cyan)),
            Some("running") => {
                let pct = app
                    .active_processing_percent(meeting)
                    .map_or(String::new(), |p| format!(" {p}%"));
                Span::styled(format!(" · 화자분리{pct}"), Style::default().fg(Color::Cyan))
            }
            Some("failed") => Span::styled(" · 화자실패", Style::default().fg(Color::Rgb(248, 113, 113))),
            _ => Span::raw(""),
        },
    }
}

fn draw_detail(frame: &mut Frame, app: &mut AppState, area: Rect) {
    let accent = accent_rgb(app.overview.accent);
    let border_style = if app.focus == Focus::Detail {
        Style::default().fg(accent)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(" 회의 상세 ");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 4 || inner.width < 12 {
        return;
    }

    let setup_height = if app.setup_needed() { 2 } else { 0 };
    let note_height = if app.pinned_note && app.selected_meeting().is_some() {
        (inner.height / 4).clamp(4, 9)
    } else {
        0
    };

    let mut constraints = Vec::new();
    if setup_height > 0 {
        constraints.push(Constraint::Length(setup_height));
    }
    constraints.push(Constraint::Length(4)); // detail header
    constraints.push(Constraint::Min(3)); // transcript body
    if note_height > 0 {
        constraints.push(Constraint::Length(note_height));
    }
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(inner);

    let mut idx = 0usize;
    if setup_height > 0 {
        draw_setup_banner(frame, app, sections[idx]);
        idx += 1;
    }
    let header_area = sections[idx];
    idx += 1;
    let body_area = sections[idx];
    idx += 1;
    let note_area = (note_height > 0).then(|| sections[idx]);

    let Some(meeting) = app.selected_meeting().cloned() else {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    "저장된 회의가 없습니다",
                    Style::default().add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from("• [i] M4A, MP3 또는 WAV 파일 가져오기 (터미널로 파일 드래그 가능)"),
                Line::from("• [r] 마이크 녹음 시작 (실시간 임시 전사 + 종료 후 화자 분리)"),
                Line::from("• [D] 필요한 실행 엔진과 로컬 모델 자동 설치"),
            ])
            .wrap(Wrap { trim: false }),
            body_area,
        );
        return;
    };

    draw_detail_header(frame, app, &meeting, header_area);
    app.regions.detail_body = body_area;
    draw_detail_body(frame, app, &meeting, body_area);

    if let Some(n_area) = note_area {
        let note_block = Block::default()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(Color::DarkGray))
            .title(" 고정 메모 ([n] 편집 · Ctrl+P 고정 해제) ");
        let note_text = if meeting.note.trim().is_empty() {
            "메모가 비어 있습니다. [n] 키로 입력하세요.".to_owned()
        } else {
            meeting.note.clone()
        };
        frame.render_widget(
            Paragraph::new(note_text)
                .block(note_block)
                .wrap(Wrap { trim: false }),
            n_area,
        );
    }
}

fn draw_setup_banner(frame: &mut Frame, app: &AppState, area: Rect) {
    let mut lines = Vec::new();
    let headline = if !app.overview.missing_engines.is_empty() {
        format!(
            "⚠ 실행 엔진이 필요합니다: {}",
            app.overview.missing_engines.join(", ")
        )
    } else {
        "⚠ Whisper 모델 파일(.bin)이 필요합니다".into()
    };
    lines.push(Line::from(Span::styled(
        headline,
        Style::default()
            .fg(Color::Rgb(250, 204, 21))
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(Span::styled(
        "  [m] 로컬 모델 파일 직접 지정(복사 없음)   [D] 기본 모델 자동 다운로드   [S] 설정",
        Style::default().fg(Color::Gray),
    )));
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_detail_header(frame: &mut Frame, app: &AppState, meeting: &Meeting, area: Rect) {
    let accent = accent_rgb(app.overview.accent);
    let mut meta_spans = vec![Span::styled(
        format_date_millis(meeting.created_at),
        Style::default().fg(Color::Gray),
    )];
    if meeting.duration > 0.0 || meeting.status == "recording" {
        meta_spans.push(Span::styled(
            format!(" · {}", clock(meeting.duration)),
            Style::default().fg(Color::Gray),
        ));
    }

    match meeting.status.as_str() {
        "recording" => {
            if app.overview.recording_status == "recording" {
                meta_spans.push(Span::styled(
                    "  │  실시간 전사중 · 녹음 종료 후 참여자를 구분합니다",
                    Style::default().fg(Color::Rgb(248, 113, 113)),
                ));
            } else {
                meta_spans.push(Span::styled(
                    "  │  저장 대기 ([r] 다시 시도)",
                    Style::default().fg(Color::Yellow),
                ));
            }
        }
        "waiting" => meta_spans.push(Span::styled(
            "  │  처리 대기 ([P] 전사 시작)",
            Style::default().fg(Color::Yellow),
        )),
        "queued" => meta_spans.push(Span::styled(
            "  │  전사 대기 중",
            Style::default().fg(Color::Yellow),
        )),
        "transcribing" => {
            let pct = app
                .active_processing_percent(meeting)
                .map_or(String::new(), |p| format!(" - {p}%"));
            meta_spans.push(Span::styled(
                format!("  │  전사 중{pct}"),
                Style::default().fg(Color::Rgb(250, 204, 21)),
            ));
        }
        "failed" => meta_spans.push(Span::styled(
            "  │  전사 실패 ([R] 다시 시도)",
            Style::default().fg(Color::Rgb(248, 113, 113)),
        )),
        _ => {}
    }

    match meeting.diarization.status.as_deref() {
        Some("queued") => meta_spans.push(Span::styled(
            "  │  참여자 분리 대기 중",
            Style::default().fg(Color::Cyan),
        )),
        Some("running") => {
            let pct = app
                .active_processing_percent(meeting)
                .map_or(String::new(), |p| format!(" - {p}%"));
            meta_spans.push(Span::styled(
                format!("  │  참여자 분리 중{pct}"),
                Style::default().fg(Color::Cyan),
            ));
        }
        Some("failed") if !meeting.segments.is_empty() => meta_spans.push(Span::styled(
            "  │  참여자 분리 실패 ([a] 다시 시도)",
            Style::default().fg(Color::Rgb(248, 113, 113)),
        )),
        _ => {}
    }

    let note_indicator = if meeting.note.trim().is_empty() {
        ""
    } else {
        "  [📝 메모]"
    };
    let title_line = Line::from(vec![
        Span::styled(
            truncate_display(&meeting.title, usize::from(area.width).saturating_sub(12)),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::styled(note_indicator, Style::default().fg(Color::Rgb(234, 179, 8))),
    ]);

    let actions = if meeting.status == "recording" {
        "[r] 녹음 종료   [n] 메모   [S] 설정"
    } else if meeting.status == "ready" {
        "[c] 전사복사  [y] 요약복사  [Y] 파일복사  [n] 메모  [e] 편집  [t] 제목  [p] 참여자"
    } else {
        "[R/P] 재시도/시작  [n] 메모  [Y] 파일복사  [d] 삭제"
    };

    let sep = "─".repeat(usize::from(area.width));
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(meta_spans),
            title_line,
            Line::from(Span::styled(
                truncate_display(actions, usize::from(area.width)),
                Style::default().fg(accent),
            )),
            Line::from(Span::styled(sep, Style::default().fg(Color::DarkGray))),
        ]),
        area,
    );
}

fn draw_detail_body(frame: &mut Frame, app: &mut AppState, meeting: &Meeting, area: Rect) {
    if area.height == 0 || area.width == 0 {
        return;
    }

    if meeting.status == "recording" {
        let mut lines: Vec<Line<'static>> = Vec::new();
        if app.overview.recording_status != "recording" {
            lines.push(Line::from(Span::styled(
                "녹음 저장을 다시 시도해 주세요. ([r] 녹음 저장 재시도)",
                Style::default().fg(Color::Yellow),
            )));
        } else if app.setup_needed() {
            lines.push(Line::from(Span::styled(
                "모델 파일과 실행 엔진이 준비되면 저장한 녹음을 전사할 수 있습니다.",
                Style::default().fg(Color::Gray),
            )));
        } else if meeting.segments.is_empty() {
            lines.push(Line::from(Span::styled(
                "음성이 들어오면 실시간 임시 전사문을 표시합니다...",
                Style::default().fg(Color::Gray),
            )));
        }
        let paragraphs = group_live_transcript(&meeting.segments);
        let width = usize::from(area.width.saturating_sub(2)).max(10);
        for para in paragraphs {
            let time_label = format!("[{}] ", clock(para[0].start));
            let text: String = para
                .iter()
                .map(|s| s.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let wrapped = wrap_display_text(&text, width.saturating_sub(8));
            for (idx, line_str) in wrapped.into_iter().enumerate() {
                if idx == 0 {
                    lines.push(Line::from(vec![
                        Span::styled(time_label.clone(), Style::default().fg(Color::Gray)),
                        Span::raw(line_str),
                    ]));
                } else {
                    lines.push(Line::from(vec![
                        Span::raw(" ".repeat(time_label.len())),
                        Span::raw(line_str),
                    ]));
                }
            }
            lines.push(Line::from(""));
        }
        let total = lines.len();
        let scroll = total.saturating_sub(usize::from(area.height));
        frame.render_widget(Paragraph::new(lines).scroll((scroll as u16, 0)), area);
        return;
    }

    if meeting.status == "failed" {
        let reason = meeting
            .error
            .as_deref()
            .unwrap_or("전사 작업을 완료하지 못했습니다.");
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    reason,
                    Style::default().fg(Color::Rgb(248, 113, 113)),
                )),
                Line::from(""),
                Line::from("[R] 키를 눌러 전사를 다시 시도할 수 있습니다."),
            ])
            .wrap(Wrap { trim: false }),
            area,
        );
        return;
    }

    if meeting.status == "waiting" {
        let msg = meeting
            .error
            .as_deref()
            .unwrap_or("원본을 저장했습니다. 모델과 실행 엔진이 준비되면 전사할 수 있습니다.");
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(msg),
                Line::from(""),
                Line::from("[P] 전사 시작   │   [m] 모델 파일 지정   │   [D] 자동 다운로드"),
            ])
            .wrap(Wrap { trim: false }),
            area,
        );
        return;
    }

    if meeting.segments.is_empty() {
        let msg = match meeting.status.as_str() {
            "queued" => {
                if app.overview.recording_status == "recording" {
                    "현재 녹음이 끝나면 이 회의의 전사를 시작합니다."
                } else {
                    "전사 대기 중입니다. 곧 전사를 시작합니다."
                }
            }
            "transcribing" => "음성 전사를 실행하는 중입니다...",
            _ => "표시할 전사 구간이 없습니다.",
        };
        frame.render_widget(
            Paragraph::new(msg).style(Style::default().fg(Color::Gray)),
            area,
        );
        return;
    }

    let turns = app.current_turns(meeting);
    if turns.is_empty() {
        frame.render_widget(
            Paragraph::new("표시할 전사 구간이 없습니다.").style(Style::default().fg(Color::Gray)),
            area,
        );
        return;
    }
    if app.selected_turn_idx >= turns.len() {
        app.selected_turn_idx = turns.len() - 1;
    }

    let accent_color = accent_rgb(app.overview.accent);
    let active_fg = contrast_fg(app.overview.accent);
    let playback_time = app.player_snap.position_secs;
    let playback_active = app.player_snap.playing || playback_time > 0.0;
    let active_segment_id = if playback_active {
        meeting
            .segments
            .iter()
            .find(|s| playback_time >= s.start && playback_time < s.end)
            .map(|s| s.id)
    } else {
        None
    };

    let width = usize::from(area.width.saturating_sub(3)).max(12);
    let mut rendered_lines: Vec<Line<'static>> = Vec::new();
    let mut turn_line_bounds: Vec<(usize, usize, usize, f64)> = Vec::new();

    for (turn_idx, turn) in turns.iter().enumerate() {
        let is_selected = turn_idx == app.selected_turn_idx && app.focus == Focus::Detail;
        let prefix = if is_selected { "▎ " } else { "  " };
        let prefix_style = if is_selected {
            Style::default()
                .fg(accent_color)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };

        let start_line = rendered_lines.len();
        let speaker_name = turn
            .speaker
            .and_then(|id| meeting.diarization.labels.speakers.get(&id))
            .cloned();
        let time_str = clock(turn.start_segment.start);

        if !turn.continuation {
            if let (Some(spk_id), Some(name)) = (turn.speaker, speaker_name) {
                let spk_col = speaker_color(spk_id);
                rendered_lines.push(Line::from(vec![
                    Span::styled(prefix, prefix_style),
                    Span::styled(
                        format!("● {name}"),
                        Style::default().fg(spk_col).add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(" "),
                    Span::styled(format!("[{time_str}]"), Style::default().fg(Color::DarkGray)),
                ]));
            } else {
                rendered_lines.push(Line::from(vec![
                    Span::styled(prefix, prefix_style),
                    Span::styled(format!("[{time_str}]"), Style::default().fg(Color::Gray)),
                ]));
            }
        } else {
            rendered_lines.push(Line::from(vec![
                Span::styled(prefix, prefix_style),
                Span::styled(format!("↳ [{time_str}]"), Style::default().fg(Color::DarkGray)),
            ]));
        }

        let body_lines = build_segment_wrapped_lines(
            turn,
            width,
            prefix,
            prefix_style,
            active_segment_id,
            accent_color,
            active_fg,
        );
        rendered_lines.extend(body_lines);
        let end_line = rendered_lines.len().saturating_sub(1);
        turn_line_bounds.push((start_line, end_line, turn_idx, turn.start_segment.start));
        rendered_lines.push(Line::from(""));
    }

    let view_h = usize::from(area.height);
    if let Some(&(t_start, t_end, _, _)) = turn_line_bounds.get(app.selected_turn_idx) {
        if t_start < app.detail_scroll {
            app.detail_scroll = t_start;
        } else if t_end >= app.detail_scroll + view_h {
            app.detail_scroll = t_end + 1 - view_h.min(t_end + 1);
        }
    }
    let max_scroll = rendered_lines.len().saturating_sub(view_h);
    app.detail_scroll = app.detail_scroll.min(max_scroll);

    for (start_l, end_l, tidx, start_secs) in turn_line_bounds {
        if end_l < app.detail_scroll || start_l >= app.detail_scroll + view_h {
            continue;
        }
        let vis_start = area.y + start_l.saturating_sub(app.detail_scroll) as u16;
        let vis_end = area.y + (end_l.saturating_sub(app.detail_scroll) as u16).min(area.height - 1);
        app.regions
            .turn_rows
            .push((vis_start, vis_end, tidx, start_secs));
    }

    frame.render_widget(
        Paragraph::new(rendered_lines).scroll((app.detail_scroll as u16, 0)),
        area,
    );
}

fn build_segment_wrapped_lines(
    turn: &DisplayTurn,
    max_width: usize,
    prefix: &'static str,
    prefix_style: Style,
    active_segment_id: Option<usize>,
    accent: Color,
    active_fg: Color,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut cur_spans: Vec<Span<'static>> = vec![Span::styled(prefix, prefix_style)];
    let mut cur_width = 0usize;

    for (seg_idx, seg) in turn.segments.iter().enumerate() {
        let is_active = active_segment_id == Some(seg.id);
        let style = if is_active {
            Style::default()
                .bg(accent)
                .fg(active_fg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let mut tokens: Vec<String> = Vec::new();
        if seg_idx > 0 {
            tokens.push(" ".to_owned());
        }
        for (w_idx, word) in seg.display_text.split(' ').enumerate() {
            if w_idx > 0 {
                tokens.push(" ".to_owned());
            }
            if !word.is_empty() {
                tokens.push(word.to_owned());
            }
        }

        for token in tokens {
            let tw = UnicodeWidthStr::width(token.as_str());
            if token == " " {
                if cur_width > 0 && cur_width + 1 <= max_width {
                    cur_spans.push(Span::styled(" ", style));
                    cur_width += 1;
                }
                continue;
            }
            if cur_width > 0 && cur_width + tw > max_width {
                lines.push(Line::from(std::mem::take(&mut cur_spans)));
                cur_spans.push(Span::styled(prefix, prefix_style));
                cur_width = 0;
            }
            if tw <= max_width {
                cur_spans.push(Span::styled(token, style));
                cur_width += tw;
            } else {
                for chunk in wrap_display_text(&token, max_width) {
                    if cur_width > 0 {
                        lines.push(Line::from(std::mem::take(&mut cur_spans)));
                        cur_spans.push(Span::styled(prefix, prefix_style));
                    }
                    cur_width = UnicodeWidthStr::width(chunk.as_str());
                    cur_spans.push(Span::styled(chunk, style));
                }
            }
        }
    }
    if cur_width > 0 || lines.is_empty() {
        lines.push(Line::from(cur_spans));
    }
    lines
}

fn draw_bottom_bar(frame: &mut Frame, app: &AppState, area: Rect) {
    let accent = accent_rgb(app.overview.accent);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1), Constraint::Length(1)])
        .split(area);

    let sep = "─".repeat(usize::from(area.width));
    frame.render_widget(
        Paragraph::new(sep).style(Style::default().fg(Color::DarkGray)),
        rows[0],
    );

    if app.overview.recording_status == "recording" {
        let elapsed = clock(app.overview.recording_elapsed as f64);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    format!(" ● 녹음 진행 중 {elapsed} "),
                    Style::default()
                        .fg(Color::Rgb(248, 113, 113))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "  [r] 녹음 종료 및 확정 전사 시작",
                    Style::default().fg(Color::Gray),
                ),
            ])),
            rows[1],
        );
    } else if let Some(meeting) = app.selected_meeting() {
        let total = if app.player_snap.duration_secs > 0.0 {
            app.player_snap.duration_secs
        } else {
            meeting.duration
        };
        let pos = app.player_snap.position_secs.min(total);
        let ratio = if total > 0.0 {
            (pos / total).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let icon = if app.player_snap.playing { "⏸" } else { "▶" };
        let left_label = format!(" {icon} {} ", clock(pos));
        let right_label = format!(" {}  [Space] 재생  [,/.] ±10s", clock(total));

        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(UnicodeWidthStr::width(left_label.as_str()) as u16),
                Constraint::Min(10),
                Constraint::Length(UnicodeWidthStr::width(right_label.as_str()) as u16),
            ])
            .split(rows[1]);

        frame.render_widget(
            Paragraph::new(left_label).style(Style::default().fg(accent).add_modifier(Modifier::BOLD)),
            cols[0],
        );
        frame.render_widget(
            Gauge::default()
                .gauge_style(Style::default().fg(accent).bg(Color::DarkGray))
                .ratio(ratio)
                .label(""),
            cols[1],
        );
        frame.render_widget(
            Paragraph::new(right_label).style(Style::default().fg(Color::Gray)),
            cols[2],
        );
    } else {
        frame.render_widget(
            Paragraph::new(" 오디오 플레이어 대기 중").style(Style::default().fg(Color::DarkGray)),
            rows[1],
        );
    }

    if let Some(err) = &app.player_snap.error {
        frame.render_widget(
            Paragraph::new(format!(" ⚠ {err}"))
                .style(Style::default().fg(Color::Rgb(248, 113, 113))),
            rows[2],
        );
    } else if let Some((msg, is_err, _)) = &app.toast {
        let style = if *is_err {
            Style::default()
                .fg(Color::Rgb(248, 113, 113))
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .fg(Color::Rgb(74, 222, 128))
                .add_modifier(Modifier::BOLD)
        };
        frame.render_widget(Paragraph::new(format!(" {msg}")).style(style), rows[2]);
    } else {
        let hints = " [Tab] 창전환  [j/k] 이동  [Enter] 재생  [i] 가져오기  [r] 녹음  [p] 참여자  [e] 편집  [n] 메모  [?] 도움말  [q] 종료";
        frame.render_widget(
            Paragraph::new(truncate_display(hints, usize::from(area.width)))
                .style(Style::default().fg(Color::Gray)),
            rows[2],
        );
    }
}

fn draw_modal(frame: &mut Frame, app: &AppState, modal: &Modal, area: Rect) {
    let accent = accent_rgb(app.overview.accent);
    match modal {
        Modal::Help => draw_help_modal(frame, accent, area),
        Modal::ImportAudio(browser) => {
            draw_file_browser_modal(frame, accent, " 녹음 파일 가져오기 (.m4a/.mp3/.wav) ", browser, area);
        }
        Modal::PickModel { slot, browser } => {
            let title = format!(" {} 경로 지정 (복사 없이 바로 참조) ", slot.label());
            draw_file_browser_modal(frame, accent, &title, browser, area);
        }
        Modal::NewRecordingTitle(input) => {
            let popup = centered_rect(60, 64, 30, 8, area);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(accent))
                .title(" 새 녹음 시작 ");
            let inner = block.inner(popup);
            frame.render_widget(block, popup);
            let (vis, col) = input.visible_slice(inner.width.saturating_sub(2).max(1));
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from("회의 제목을 입력한 뒤 Enter를 누르세요:"),
                    Line::from(""),
                    Line::from(Span::styled(vis, Style::default().add_modifier(Modifier::BOLD))),
                    Line::from(""),
                    Line::from(Span::styled("[Enter] 녹음 시작   [Esc] 취소", Style::default().fg(Color::Gray))),
                ]),
                inner,
            );
            frame.set_cursor_position(Position::new(inner.x + col, inner.y + 2));
        }
        Modal::ConfirmDelete { title, error, .. } => {
            let popup = centered_rect(60, 64, 30, 9, area);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Rgb(220, 68, 84)))
                .title(" 녹음 삭제 확인 ");
            let inner = block.inner(popup);
            frame.render_widget(block, popup);
            let mut lines = vec![
                Line::from(format!("'{title}' 회의를 삭제할까요?")),
                Line::from(Span::styled(
                    "진행 중인 작업은 중단되고, Sotes에 보관된 음성과 전사 기록이 삭제됩니다.",
                    Style::default().fg(Color::Gray),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "[y / Enter] 삭제   [n / Esc] 취소",
                    Style::default().fg(Color::Rgb(248, 113, 113)).add_modifier(Modifier::BOLD),
                )),
            ];
            if let Some(err) = error {
                lines.push(Line::from(Span::styled(
                    err.as_str(),
                    Style::default().fg(Color::Rgb(248, 113, 113)),
                )));
            }
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }
        Modal::ConfirmQuitRecording => {
            let popup = centered_rect(60, 60, 30, 8, area);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Rgb(234, 179, 8)))
                .title(" 녹음이 진행 중입니다 ");
            let inner = block.inner(popup);
            frame.render_widget(block, popup);
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from("종료하기 전에 현재 녹음을 어떻게 처리할까요?"),
                    Line::from(""),
                    Line::from("[s / Enter] 녹음 저장 후 종료"),
                    Line::from("[x] 녹음 취소 및 삭제 후 종료"),
                    Line::from("[Esc] 계속 녹음"),
                ])
                .wrap(Wrap { trim: false }),
                inner,
            );
        }
        Modal::MeetingNote(note) => draw_note_modal(frame, app, accent, note, area),
        Modal::EditTitle { input, error, .. } => {
            let popup = centered_rect(66, 72, 30, 9, area);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(accent))
                .title(" 회의 제목 편집 ");
            let inner = block.inner(popup);
            frame.render_widget(block, popup);
            let (vis, col) = input.visible_slice(inner.width.saturating_sub(2).max(1));
            let mut lines = vec![
                Line::from("새 회의 제목:"),
                Line::from(Span::styled(vis, Style::default().add_modifier(Modifier::BOLD))),
                Line::from(""),
                Line::from(Span::styled("[Enter / Ctrl+S] 저장   [Esc] 취소", Style::default().fg(Color::Gray))),
            ];
            if let Some(err) = error {
                lines.push(Line::from(Span::styled(
                    err.as_str(),
                    Style::default().fg(Color::Rgb(248, 113, 113)),
                )));
            }
            frame.render_widget(Paragraph::new(lines), inner);
            frame.set_cursor_position(Position::new(inner.x + col, inner.y + 1));
        }
        Modal::EditTranscript(edit) => draw_transcript_edit_modal(frame, accent, edit, area),
        Modal::SpeakerChange(spk) => draw_speaker_modal(frame, accent, spk, area),
        Modal::Settings(settings) => draw_settings_modal(frame, app, accent, settings, area),
        Modal::SetupProgress(progress) => draw_setup_progress_modal(frame, accent, progress, area),
    }
}

fn draw_file_browser_modal(
    frame: &mut Frame,
    accent: Color,
    title: &str,
    browser: &FileBrowserState,
    area: Rect,
) {
    let popup = centered_rect(80, 92, 75, 28, area);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(accent))
        .title(title);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(5),
            Constraint::Length(2),
        ])
        .split(inner);

    let input_prefix = if browser.focus_input { "경로입력> " } else { "현재폴더: " };
    let max_cols = chunks[0].width.saturating_sub(11).max(1);
    let (vis, col) = browser.input.visible_slice(max_cols);
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(vec![
                Span::styled(
                    input_prefix,
                    Style::default()
                        .fg(if browser.focus_input { accent } else { Color::Gray })
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(vis),
            ]),
            Line::from(Span::styled(
                "─".repeat(usize::from(chunks[0].width)),
                Style::default().fg(Color::DarkGray),
            )),
        ]),
        chunks[0],
    );

    let list_h = usize::from(chunks[1].height).max(1);
    let scroll = if browser.selected >= list_h {
        browser.selected + 1 - list_h
    } else {
        0
    };
    let items: Vec<ListItem> = browser
        .entries
        .iter()
        .skip(scroll)
        .take(list_h)
        .enumerate()
        .map(|(offset, entry)| {
            let idx = scroll + offset;
            let selected = !browser.focus_input && idx == browser.selected;
            let style = if selected {
                Style::default()
                    .bg(accent)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD)
            } else if entry.is_dir {
                Style::default().fg(Color::Rgb(96, 165, 250))
            } else {
                Style::default()
            };
            let suffix = if !entry.is_dir && entry.size > 0 {
                format!(" ({:.1} MB)", entry.size as f64 / (1024.0 * 1024.0))
            } else {
                String::new()
            };
            ListItem::new(format!(" {}{suffix}", entry.name)).style(style)
        })
        .collect();
    frame.render_widget(List::new(items), chunks[1]);

    let help = "[Enter] 파일 선택/폴더 이동  [Tab] 경로직접입력(드래그앤드롭 붙여넣기 가능)  [Backspace] 상위  [Esc] 취소";
    let err_line = browser
        .error
        .as_deref()
        .map(|e| Line::from(Span::styled(e, Style::default().fg(Color::Rgb(248, 113, 113)))))
        .unwrap_or_else(|| Line::from(""));
    frame.render_widget(
        Paragraph::new(vec![
            err_line,
            Line::from(Span::styled(
                truncate_display(help, usize::from(chunks[2].width)),
                Style::default().fg(Color::Gray),
            )),
        ]),
        chunks[2],
    );

    if browser.focus_input {
        frame.set_cursor_position(Position::new(chunks[0].x + 10 + col, chunks[0].y));
    }
}

fn draw_note_modal(
    frame: &mut Frame,
    app: &AppState,
    accent: Color,
    note: &NoteModalState,
    area: Rect,
) {
    let popup = centered_rect(76, 86, 65, 24, area);
    frame.render_widget(Clear, popup);
    let pin_badge = if app.pinned_note { " [고정됨]" } else { "" };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(accent))
        .title(format!(" 회의 메모 — {}{} ", note.title, pin_badge));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(4), Constraint::Length(2)])
        .split(inner);

    let mut editor = note.editor.clone();
    let (lines, cx, cy) = editor.render_lines_and_cursor(chunks[0].width, chunks[0].height);
    let text = Text::from(lines.into_iter().map(Line::from).collect::<Vec<_>>());
    frame.render_widget(Paragraph::new(text), chunks[0]);

    let footer = vec![
        note.error
            .as_deref()
            .map(|e| Line::from(Span::styled(e, Style::default().fg(Color::Rgb(248, 113, 113)))))
            .unwrap_or_else(|| Line::from("")),
        Line::from(Span::styled(
            "[Ctrl+S / Esc] 저장 후 닫기   [Ctrl+P] 상세 화면 하단에 메모 고정",
            Style::default().fg(Color::Gray),
        )),
    ];
    frame.render_widget(Paragraph::new(footer), chunks[1]);
    frame.set_cursor_position(Position::new(chunks[0].x + cx, chunks[0].y + cy));
}

fn draw_transcript_edit_modal(
    frame: &mut Frame,
    accent: Color,
    edit: &TranscriptEditState,
    area: Rect,
) {
    let popup = centered_rect(82, 96, 65, 24, area);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(accent))
        .title(format!(
            " 전사문 · 제목 편집 [{}] ",
            clock(edit.turn.start_segment.start)
        ));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(5),
            Constraint::Length(2),
        ])
        .split(inner);

    let (title_vis, title_col) = edit
        .title_input
        .visible_slice(chunks[0].width.saturating_sub(7).max(1));
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(vec![
                Span::styled(
                    "제목: ",
                    Style::default()
                        .fg(if edit.focus_title { accent } else { Color::Gray })
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(title_vis),
            ]),
            Line::from(Span::styled(
                "─".repeat(usize::from(chunks[0].width)),
                Style::default().fg(Color::DarkGray),
            )),
        ]),
        chunks[0],
    );

    let mut body = edit.body_editor.clone();
    let (body_lines, bx, by) = body.render_lines_and_cursor(chunks[1].width, chunks[1].height);
    frame.render_widget(
        Paragraph::new(Text::from(
            body_lines.into_iter().map(Line::from).collect::<Vec<_>>(),
        )),
        chunks[1],
    );

    let footer = vec![
        edit.error
            .as_deref()
            .map(|e| Line::from(Span::styled(e, Style::default().fg(Color::Rgb(248, 113, 113)))))
            .unwrap_or_else(|| Line::from("")),
        Line::from(Span::styled(
            "[Ctrl+S] 저장   [Tab] 제목/본문 전환   [Esc] 취소",
            Style::default().fg(Color::Gray),
        )),
    ];
    frame.render_widget(Paragraph::new(footer), chunks[2]);

    if edit.focus_title {
        frame.set_cursor_position(Position::new(chunks[0].x + 6 + title_col, chunks[0].y));
    } else {
        frame.set_cursor_position(Position::new(chunks[1].x + bx, chunks[1].y + by));
    }
}

fn draw_speaker_modal(
    frame: &mut Frame,
    accent: Color,
    spk: &SpeakerModalState,
    area: Rect,
) {
    let popup = centered_rect(64, 70, 65, 22, area);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(accent))
        .title(" 참여자 변경 ");
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(5),
            Constraint::Length(3),
            Constraint::Length(3),
        ])
        .split(inner);

    let mut rows: Vec<ListItem> = spk
        .speakers
        .iter()
        .enumerate()
        .map(|(idx, (id, name))| {
            let selected = idx == spk.selected_idx && !spk.adding;
            if let Some((rid, rename_input)) = &spk.renaming {
                if *rid == *id {
                    let (vis, _) = rename_input.visible_slice(chunks[0].width.saturating_sub(12).max(1));
                    return ListItem::new(Line::from(vec![
                        Span::styled("이름 수정: ", Style::default().fg(accent)),
                        Span::raw(vis),
                    ]));
                }
            }
            let current_mark = if Some(*id) == spk.source { " (현재)" } else { "" };
            let style = if selected {
                Style::default()
                    .bg(accent)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            ListItem::new(Line::from(vec![
                Span::styled(" ● ", Style::default().fg(speaker_color(*id))),
                Span::raw(format!("{name}{current_mark}")),
            ]))
            .style(style)
        })
        .collect();

    if spk.adding {
        let (vis, _) = spk.add_input.visible_slice(chunks[0].width.saturating_sub(14).max(1));
        rows.push(ListItem::new(Line::from(vec![
            Span::styled(" + 새 이름: ", Style::default().fg(accent).add_modifier(Modifier::BOLD)),
            Span::raw(vis),
        ])));
    } else {
        let add_selected = spk.selected_idx >= spk.speakers.len();
        rows.push(
            ListItem::new(" + 직접 추가").style(if add_selected {
                Style::default()
                    .bg(accent)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Gray)
            }),
        );
    }
    frame.render_widget(List::new(rows), chunks[0]);

    let scopes = ["이 구간만", "이 구간부터", "전체 구간"];
    let mut scope_spans = vec![Span::styled("적용 범위: ", Style::default().fg(Color::Gray))];
    for (idx, label) in scopes.iter().enumerate() {
        let mark = if idx == spk.scope_idx { "◉" } else { "○" };
        let style = if idx == spk.scope_idx {
            Style::default().fg(accent).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Gray)
        };
        scope_spans.push(Span::styled(format!("[{mark} {label}] "), style));
    }
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(Span::styled(
                "─".repeat(usize::from(chunks[1].width)),
                Style::default().fg(Color::DarkGray),
            )),
            Line::from(scope_spans),
        ]),
        chunks[1],
    );

    let err_line = spk
        .error
        .as_deref()
        .map(|e| Line::from(Span::styled(e, Style::default().fg(Color::Rgb(248, 113, 113)))))
        .unwrap_or_else(|| Line::from(""));
    frame.render_widget(
        Paragraph::new(vec![
            err_line,
            Line::from(Span::styled(
                "[Enter] 적용  [r] 이름 수정  [a] 직접 추가  [1/2/3/Tab] 범위  [Esc] 닫기",
                Style::default().fg(Color::Gray),
            )),
        ]),
        chunks[2],
    );

    if let Some((rid, rename_input)) = &spk.renaming {
        if let Some(pos_idx) = spk.speakers.iter().position(|(id, _)| id == rid) {
            let (_, col) = rename_input.visible_slice(chunks[0].width.saturating_sub(12).max(1));
            frame.set_cursor_position(Position::new(
                chunks[0].x + 11 + col,
                chunks[0].y + pos_idx as u16,
            ));
        }
    } else if spk.adding {
        let (_, col) = spk.add_input.visible_slice(chunks[0].width.saturating_sub(14).max(1));
        frame.set_cursor_position(Position::new(
            chunks[0].x + 12 + col,
            chunks[0].y + spk.speakers.len() as u16,
        ));
    }
}

fn draw_settings_modal(
    frame: &mut Frame,
    app: &AppState,
    accent: Color,
    settings: &SettingsState,
    area: Rect,
) {
    let popup = centered_rect(86, 104, 88, 35, area);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(accent))
        .title(" 설정 (Tab: 섹션 이동 · Esc: 닫기) ");
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(5),
            Constraint::Length(9),
            Constraint::Length(2),
        ])
        .split(inner);

    // Section 1: Accent palette
    let accent_border = if settings.section == SettingsSection::Accent {
        accent
    } else {
        Color::DarkGray
    };
    let accent_block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(accent_border))
        .title(" 1. 테마 색상 (←/→ 선택) ");
    let mut swatches = Vec::new();
    for (idx, color) in AccentColor::ALL.iter().enumerate() {
        let rgb = accent_rgb(*color);
        let chosen = idx == settings.accent_idx;
        let label = if chosen {
            format!(" [✓ {}] ", color.label())
        } else {
            format!("  {}  ", color.label())
        };
        swatches.push(Span::styled(
            label,
            if chosen {
                Style::default()
                    .bg(rgb)
                    .fg(contrast_fg(*color))
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(rgb)
            },
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(swatches)).block(accent_block), chunks[0]);

    // Section 2: Transcription language
    let lang_border = if settings.section == SettingsSection::Language {
        accent
    } else {
        Color::DarkGray
    };
    let lang_block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(lang_border))
        .title(" 2. 전사 언어 (←/→ 선택 · 기타 코드는 config.toml의 language에 입력) ");
    let mut lang_spans = Vec::new();
    let current_lang = app.overview.language.as_str();
    let mut matched_preset = false;
    for &(code, label) in SUPPORTED_LANGUAGE_PRESETS {
        let chosen = code == current_lang;
        if chosen {
            matched_preset = true;
        }
        let text = if chosen {
            format!(" [✓ {label} ({code})] ")
        } else {
            format!("  {label} ({code})  ")
        };
        lang_spans.push(Span::styled(
            text,
            if chosen {
                Style::default()
                    .bg(accent)
                    .fg(contrast_fg(app.overview.accent))
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Gray)
            },
        ));
    }
    if !matched_preset {
        lang_spans.push(Span::styled(
            format!(" [✓ 사용자 지정 ({current_lang})] "),
            Style::default()
                .bg(accent)
                .fg(contrast_fg(app.overview.accent))
                .add_modifier(Modifier::BOLD),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(lang_spans)).block(lang_block), chunks[1]);

    // Section 3: Summary prompt
    let prompt_border = if settings.section == SettingsSection::Prompt {
        accent
    } else {
        Color::DarkGray
    };
    let prompt_block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(prompt_border))
        .title(" 3. 요약 프롬프트 (Ctrl+S 저장 · Ctrl+D 기본값 복원) ");
    let prompt_inner = prompt_block.inner(chunks[2]);
    frame.render_widget(prompt_block, chunks[2]);

    let mut prompt_editor = settings.prompt_editor.clone();
    let (p_lines, px, py) =
        prompt_editor.render_lines_and_cursor(prompt_inner.width, prompt_inner.height);
    frame.render_widget(
        Paragraph::new(Text::from(p_lines.into_iter().map(Line::from).collect::<Vec<_>>())),
        prompt_inner,
    );
    if settings.section == SettingsSection::Prompt {
        frame.set_cursor_position(Position::new(prompt_inner.x + px, prompt_inner.y + py));
    }

    // Section 4: Config, Engines & Models
    let models_border = if settings.section == SettingsSection::Models {
        accent
    } else {
        Color::DarkGray
    };
    let models_block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(models_border))
        .title(" 4. 설정 · 엔진 · 모델 ([w] Whisper .bin · [g] seg .onnx · [b] emb .onnx · [d] 자동다운로드) ");
    let mut model_lines = Vec::new();
    if let Some(doc) = &settings.doctor {
        model_lines.push(Line::from(format!(
            "설정 파일: {}  │  데이터: {}",
            doc.config_path.display(),
            doc.data_dir.display()
        )));
        for eng in &doc.engines {
            let status = match &eng.path {
                Some(p) => format!("[OK] {}", p.display()),
                None => "[MISS] 미설치".into(),
            };
            model_lines.push(Line::from(format!("  {}: {status}", eng.name)));
        }
        let w_status = match &app.overview.whisper_model_path {
            Some(p) => format!("[OK] {}", p.display()),
            None => "[MISS] 미지정".into(),
        };
        model_lines.push(Line::from(format!("  whisper     : {w_status}")));
        match &app.overview.speaker_model_paths {
            Some((seg, emb)) => {
                model_lines.push(Line::from(format!("  segmentation: [OK] {}", seg.display())));
                model_lines.push(Line::from(format!("  embedding   : [OK] {}", emb.display())));
            }
            None => {
                model_lines.push(Line::from("  speakers    : [MISS] segmentation.onnx + embedding.onnx 미지정"));
            }
        }
    }
    frame.render_widget(
        Paragraph::new(model_lines)
            .block(models_block)
            .wrap(Wrap { trim: false }),
        chunks[3],
    );

    // Feedback row
    let status_line = if let Some(err) = &settings.error {
        Line::from(Span::styled(
            format!("⚠ {err}"),
            Style::default().fg(Color::Rgb(248, 113, 113)),
        ))
    } else if let Some(msg) = &settings.feedback {
        Line::from(Span::styled(
            format!("✓ {msg}"),
            Style::default().fg(Color::Rgb(74, 222, 128)),
        ))
    } else {
        Line::from(Span::styled(
            format!(
                "Tab: 섹션 이동  │  설정 파일: {}  │  Esc: 닫기",
                app.overview.config_path.display()
            ),
            Style::default().fg(Color::Gray),
        ))
    };
    frame.render_widget(Paragraph::new(status_line), chunks[4]);
}

fn draw_setup_progress_modal(
    frame: &mut Frame,
    accent: Color,
    progress: &SetupProgressState,
    area: Rect,
) {
    let popup = centered_rect(76, 84, 55, 18, area);
    frame.render_widget(Clear, popup);
    let title = if progress.running {
        " 엔진 · 모델 자동 설치 중... "
    } else {
        " 엔진 · 모델 설치 결과 "
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(accent))
        .title(title);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let mut lines: Vec<Line<'static>> = progress
        .logs
        .iter()
        .map(|l| Line::from(l.clone()))
        .collect();
    if let Some(transfer) = &progress.transfer {
        lines.push(Line::from(transfer.clone()));
    }
    if let Some(err) = &progress.error {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            format!("오류: {err}"),
            Style::default().fg(Color::Rgb(248, 113, 113)),
        )));
        lines.push(Line::from("Enter 또는 Esc를 눌러 닫으세요."));
    }
    let scroll = lines.len().saturating_sub(usize::from(inner.height));
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll as u16, 0)),
        inner,
    );
}

fn draw_help_modal(frame: &mut Frame, accent: Color, area: Rect) {
    let popup = centered_rect(76, 84, 76, 26, area);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(accent))
        .title(" Sotes TUI 단축키 안내 (Esc / Enter 닫기) ");
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let lines = vec![
        Line::from(Span::styled("탐색 및 창 전환", Style::default().fg(accent).add_modifier(Modifier::BOLD))),
        Line::from("  Tab / h / l       회의 목록 <-> 전사문 상세 이동"),
        Line::from("  j / k / ↑ / ↓     항목/발언 위아래 이동 (마우스 클릭·휠 지원)"),
        Line::from("  /                 회의 제목 검색"),
        Line::from("  g / G / Ctrl+u/d  전사문 맨 위 / 맨 아래 / 반 페이지 스크롤"),
        Line::from(""),
        Line::from(Span::styled("녹음 및 가져오기", Style::default().fg(accent).add_modifier(Modifier::BOLD))),
        Line::from("  r / N             마이크 녹음 시작·종료 / 제목 지정 녹음"),
        Line::from("  i                 오디오 파일 가져오기 (.m4a, .mp3, .wav · 드래그앤드롭 가능)"),
        Line::from("  d / R / P / a     회의 삭제 / 전사 재시도·시작 / 참여자 재분석"),
        Line::from(""),
        Line::from(Span::styled("재생 · 편집 · 복사", Style::default().fg(accent).add_modifier(Modifier::BOLD))),
        Line::from("  Enter / Space     선택 발언 위치 재생 / 재생·일시정지"),
        Line::from("  , / . 또는 ← / →  10초 뒤로 / 10초 앞으로"),
        Line::from("  p / e / t / n     참여자 변경·이름수정 / 전사문 편집 / 제목 수정 / 메모"),
        Line::from("  c / y / Y         전사문 복사 / 요약용 복사 / 녹음 파일 복사"),
        Line::from(""),
        Line::from(Span::styled("설정 및 설치", Style::default().fg(accent).add_modifier(Modifier::BOLD))),
        Line::from("  S / m / D / q     설정(테마·언어·경로) / 모델 파일 지정 / 자동 다운로드 / 종료"),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn centered_rect(percent_x: u16, max_w: u16, percent_y: u16, max_h: u16, area: Rect) -> Rect {
    let w = ((area.width * percent_x) / 100)
        .min(max_w)
        .min(area.width.saturating_sub(2))
        .max(20.min(area.width));
    let h = ((area.height * percent_y) / 100)
        .min(max_h)
        .min(area.height.saturating_sub(2))
        .max(6.min(area.height));
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    Rect::new(x, y, w, h)
}

fn truncate_display(text: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(text) <= max_cols {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0usize;
    let budget = max_cols.saturating_sub(1);
    for ch in text.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

fn wrap_display_text(text: &str, max_cols: usize) -> Vec<String> {
    let max_cols = max_cols.max(1);
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut cur_w = 0usize;
    for ch in text.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if cur_w > 0 && cur_w + w > max_cols {
            lines.push(std::mem::take(&mut current));
            cur_w = 0;
        }
        current.push(ch);
        cur_w += w;
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::RuntimeConfig,
        store::{Segment, SpeakerLabels},
        workspace::Workspace,
    };
    use ratatui::{backend::TestBackend, Terminal};
    use std::collections::BTreeMap;

    #[test]
    fn renders_korean_meetings_and_modals_without_panics() -> crate::Result<()> {
        let temp = tempfile::tempdir()?;
        let cfg = RuntimeConfig::for_test(temp.path().to_path_buf());
        let workspace = Workspace::open(cfg)?;

        let wav = temp.path().join("product_sync.wav");
        std::fs::write(&wav, b"RIFF")?;
        let meeting = workspace.import_audio(&wav)?;
        let segments = vec![
            Segment {
                id: 1,
                start: 0.0,
                end: 2.5,
                text: "안녕하세요. 오늘 제품 회의 시작하겠습니다.".into(),
            },
            Segment {
                id: 2,
                start: 3.0,
                end: 6.2,
                text: "네, 일정부터 함께 확인해 보시죠.".into(),
            },
        ];
        workspace.store.save_transcript(&meeting.id, &segments, 6.2, false)?;
        workspace.store.queue_speakers(&meeting.id)?;
        workspace.store.save_speakers(
            &meeting.id,
            &SpeakerLabels {
                speakers: BTreeMap::from([(1, "김하늘".into()), (2, "이도윤".into())]),
                assignments: BTreeMap::from([(1, 1), (2, 2)]),
                ..Default::default()
            },
        )?;

        let mut app = AppState::new(workspace)?;
        for (w, h) in [(80, 24), (130, 40)] {
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend)?;
            terminal.draw(|frame| draw(frame, &mut app))?;

            app.modal = Some(Modal::Help);
            terminal.draw(|frame| draw(frame, &mut app))?;

            app.modal = None;
            app.handle_event(crossterm::event::Event::Key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('p'),
                crossterm::event::KeyModifiers::NONE,
            )));
            terminal.draw(|frame| draw(frame, &mut app))?;

            app.modal = None;
            app.handle_event(crossterm::event::Event::Key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('S'),
                crossterm::event::KeyModifiers::SHIFT,
            )));
            terminal.draw(|frame| draw(frame, &mut app))?;
            app.modal = None;
        }
        Ok(())
    }
}
