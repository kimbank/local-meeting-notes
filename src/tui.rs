use crate::{
    app::{
        AppState, FileBrowserState, Focus, Modal, ModalClick, NoteModalState, SettingsSection,
        SettingsState, SetupProgressState, SpeakerModalState, TranscriptEditState, UiAction,
    },
    config::SUPPORTED_LANGUAGE_PRESETS,
    store::{AccentColor, Meeting},
    transcript::{clock, format_date_millis, group_live_transcript, DisplayTurn},
    workspace::ModelSlot,
};
use ratatui::{
    layout::{Constraint, Direction, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{
        Block, BorderType, Borders, Clear, Gauge, List, ListItem, Paragraph, Scrollbar,
        ScrollbarState, Wrap,
    },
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

fn point_in_rect(rect: Rect, pos: Option<(u16, u16)>) -> bool {
    let Some((x, y)) = pos else {
        return false;
    };
    rect.width > 0
        && rect.height > 0
        && x >= rect.x
        && x < rect.x + rect.width
        && y >= rect.y
        && y < rect.y + rect.height
}

#[derive(Clone, Copy)]
struct Chip<'a, T: Copy> {
    label: &'a str,
    target: T,
    accent_key: bool,
    destructive: bool,
}

impl<'a, T: Copy> Chip<'a, T> {
    fn new(label: &'a str, target: T) -> Self {
        Self {
            label,
            target,
            accent_key: true,
            destructive: false,
        }
    }

    fn subtle(label: &'a str, target: T) -> Self {
        Self {
            label,
            target,
            accent_key: false,
            destructive: false,
        }
    }

    fn destructive(label: &'a str, target: T) -> Self {
        Self {
            label,
            target,
            accent_key: false,
            destructive: true,
        }
    }
}

fn chip_spans<T: Copy>(
    chip: &Chip<'_, T>,
    hovered: bool,
    accent: Color,
    active_fg: Color,
) -> Vec<Span<'static>> {
    if hovered {
        let (bg, fg) = if chip.destructive {
            (Color::Rgb(220, 68, 84), Color::White)
        } else {
            (accent, active_fg)
        };
        return vec![Span::styled(
            chip.label.to_owned(),
            Style::default().bg(bg).fg(fg).add_modifier(Modifier::BOLD),
        )];
    }

    let bg = Color::Rgb(35, 38, 46);
    if chip.destructive {
        return vec![Span::styled(
            chip.label.to_owned(),
            Style::default().bg(bg).fg(Color::Rgb(248, 113, 113)),
        )];
    }

    if chip.accent_key {
        if let Some(close) = chip.label.find(']') {
            let (key_part, rest) = chip.label.split_at(close + 1);
            let mut spans = vec![Span::styled(
                key_part.to_owned(),
                Style::default()
                    .bg(bg)
                    .fg(accent)
                    .add_modifier(Modifier::BOLD),
            )];
            if !rest.is_empty() {
                spans.push(Span::styled(
                    rest.to_owned(),
                    Style::default().bg(bg).fg(Color::Rgb(226, 232, 240)),
                ));
            }
            return spans;
        }
    }

    let fg = if chip.accent_key {
        accent
    } else {
        Color::Gray
    };
    vec![Span::styled(chip.label.to_owned(), Style::default().bg(bg).fg(fg))]
}

fn render_chip_row<T: Copy>(
    frame: &mut Frame,
    area: Rect,
    chips: &[Chip<'_, T>],
    right_align: bool,
    hover_pos: Option<(u16, u16)>,
    accent: Color,
    active_fg: Color,
    out_hits: &mut Vec<(Rect, T)>,
) {
    if area.width == 0 || area.height == 0 || chips.is_empty() {
        return;
    }

    let mut chosen: Vec<&Chip<'_, T>> = Vec::new();
    let mut total_w = 0u16;
    for chip in chips {
        let w = UnicodeWidthStr::width(chip.label) as u16;
        if w == 0 {
            continue;
        }
        let gap = if chosen.is_empty() { 0 } else { 1 };
        if total_w + gap + w > area.width {
            break;
        }
        chosen.push(chip);
        total_w += gap + w;
    }
    if chosen.is_empty() {
        return;
    }

    let start_x = if right_align {
        area.x + area.width.saturating_sub(total_w)
    } else {
        area.x
    };

    let mut x = start_x;
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (idx, chip) in chosen.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::raw(" "));
            x += 1;
        }
        let w = UnicodeWidthStr::width(chip.label) as u16;
        let rect = Rect::new(x, area.y, w, 1);
        let hovered = point_in_rect(rect, hover_pos);
        spans.extend(chip_spans(chip, hovered, accent, active_fg));
        out_hits.push((rect, chip.target));
        x += w;
    }

    frame.render_widget(
        Paragraph::new(Line::from(spans)),
        Rect::new(start_x, area.y, total_w, 1),
    );
}

pub fn draw(frame: &mut Frame, app: &mut AppState) {
    let area = frame.area();
    let prev_hovered_turn = if app.modal.is_none() && app.context_menu.is_none() {
        app.hover_pos
            .filter(|&(c, r)| point_in_rect(app.regions.detail_body, Some((c, r))))
            .and_then(|(_, r)| {
                app.regions
                    .turn_rows
                    .iter()
                    .find(|(y0, y1, _, _)| r >= *y0 && r <= *y1)
                    .map(|t| t.2)
            })
    } else {
        None
    };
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
    draw_main_body(frame, app, chunks[1], prev_hovered_turn);
    draw_bottom_bar(frame, app, chunks[2]);

    if let Some(modal) = app.modal.clone() {
        draw_modal(frame, app, &modal, area);
    } else if app.context_menu.is_some() {
        draw_context_menu(frame, app, area);
    } else if app.searching && !app.sidebar_collapsed && app.regions.search_box.width > 7 {
        let sb = app.regions.search_box;
        let inner_x = sb.x + 6; // "검색: "
        let max_cols = sb.width.saturating_sub(7).max(1);
        let (_, rel_col) = app.search_query.visible_slice(max_cols);
        frame.set_cursor_position(Position::new(
            (inner_x + rel_col).min(sb.x + sb.width.saturating_sub(1)),
            sb.y,
        ));
    }
}

fn draw_top_bar(frame: &mut Frame, app: &mut AppState, area: Rect) {
    if area.width == 0 || area.height < 2 {
        return;
    }
    let accent = accent_rgb(app.overview.accent);
    let active_fg = contrast_fg(app.overview.accent);
    let hover = (app.modal.is_none() && app.context_menu.is_none())
        .then_some(app.hover_pos)
        .flatten();

    let row0 = Rect::new(area.x, area.y, area.width, 1);
    let toggle_label = if app.sidebar_collapsed {
        "[▶ 목록]"
    } else {
        "[◀ 목록]"
    };
    let right_chips = [
        Chip::subtle(toggle_label, UiAction::ToggleSidebar),
        Chip::subtle("[?] 도움말", UiAction::OpenHelp),
        Chip::subtle("[S] 설정", UiAction::OpenSettings),
    ];
    let right_budget = 28u16.min(row0.width);
    let top_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(10), Constraint::Length(right_budget)])
        .split(row0);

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

    frame.render_widget(Paragraph::new(Line::from(top_spans)), top_cols[0]);
    render_chip_row(
        frame,
        top_cols[1],
        &right_chips,
        true,
        hover,
        accent,
        active_fg,
        &mut app.regions.buttons,
    );

    let row1 = Rect::new(area.x, area.y + 1, area.width, 1);
    let ffmpeg_ok = !app.overview.missing_engines.iter().any(|e| e == "ffmpeg");
    let whisper_ok = !app.overview.missing_engines.iter().any(|e| e == "whisper-cli");
    let status_text = format!(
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
    );

    if app.setup_needed() && row1.width > 36 {
        let setup_chips = [
            Chip::new("[D] 자동 다운로드", UiAction::StartSetup),
            Chip::new("[m] 모델 지정", UiAction::PickWhisperModel),
        ];
        let chip_budget = 34u16.min(row1.width / 2);
        let row1_cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(10), Constraint::Length(chip_budget)])
            .split(row1);
        frame.render_widget(
            Paragraph::new(truncate_display(&status_text, usize::from(row1_cols[0].width)))
                .style(Style::default().fg(Color::DarkGray)),
            row1_cols[0],
        );
        render_chip_row(
            frame,
            row1_cols[1],
            &setup_chips,
            true,
            hover,
            accent,
            active_fg,
            &mut app.regions.buttons,
        );
    } else {
        frame.render_widget(
            Paragraph::new(truncate_display(&status_text, usize::from(row1.width)))
                .style(Style::default().fg(Color::DarkGray)),
            row1,
        );
    }
}

fn draw_main_body(
    frame: &mut Frame,
    app: &mut AppState,
    area: Rect,
    hovered_turn: Option<usize>,
) {
    app.regions.main_area = area;
    if app.sidebar_collapsed || area.width < AppState::MIN_SIDEBAR_WIDTH + AppState::MIN_DETAIL_WIDTH + 1 {
        app.regions.sidebar_area = Rect::default();
        app.regions.divider = Rect::default();
        app.regions.detail_area = area;
        draw_detail(frame, app, area, hovered_turn);
        return;
    }

    let sidebar_w = app.resolved_sidebar_width(area.width);
    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(sidebar_w),
            Constraint::Length(1),
            Constraint::Min(AppState::MIN_DETAIL_WIDTH),
        ])
        .split(area);

    app.regions.sidebar_area = panes[0];
    app.regions.detail_area = panes[2];
    let div = panes[1];
    let hit_x = div.x.saturating_sub(1).max(area.x);
    let hit_w = 3u16.min((area.x + area.width).saturating_sub(hit_x));
    app.regions.divider = Rect::new(hit_x, div.y, hit_w, div.height);

    let divider_active = app.dragging_divider || app.is_hovered(app.regions.divider);
    draw_sidebar(frame, app, panes[0]);
    draw_divider(frame, div, divider_active, accent_rgb(app.overview.accent));
    draw_detail(frame, app, panes[2], hovered_turn);
}

fn draw_divider(frame: &mut Frame, area: Rect, active: bool, accent: Color) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let mid = area.height / 2;
    let style = if active {
        Style::default().fg(accent).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let line_ch = if active { "┃" } else { "│" };
    let lines: Vec<Line<'static>> = (0..area.height)
        .map(|row| {
            let glyph = if row == mid || (area.height >= 6 && row + 1 == mid) {
                "⋮"
            } else {
                line_ch
            };
            Line::from(Span::styled(glyph, style))
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_sidebar(frame: &mut Frame, app: &mut AppState, area: Rect) {
    let accent = accent_rgb(app.overview.accent);
    let active_fg = contrast_fg(app.overview.accent);
    let hover = (app.modal.is_none() && app.context_menu.is_none())
        .then_some(app.hover_pos)
        .flatten();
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
    app.regions.search_box = chunks[0];
    let search_hovered = !app.searching && app.is_hovered(chunks[0]);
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
            Style::default().fg(if search_hovered { Color::Gray } else { Color::DarkGray }),
        ))
    } else {
        Line::from(vec![
            Span::styled("검색: ", Style::default().fg(accent)),
            Span::raw(query_vis),
        ])
    };
    let search_widget = if search_hovered {
        Paragraph::new(search_line).style(Style::default().bg(Color::Rgb(30, 32, 40)))
    } else {
        Paragraph::new(search_line)
    };
    frame.render_widget(search_widget, chunks[0]);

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
        let row_rect = Rect::new(
            chunks[1].x,
            y,
            chunks[1].width,
            2.min((chunks[1].y + chunks[1].height).saturating_sub(y)),
        );
        let is_hovered = !is_selected && point_in_rect(row_rect, hover);
        let marker = if is_selected {
            "▌"
        } else if is_hovered {
            "▎"
        } else {
            " "
        };
        let marker_style = if is_selected {
            Style::default().fg(accent).add_modifier(Modifier::BOLD)
        } else if is_hovered {
            Style::default().fg(Color::Gray)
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
        } else if is_hovered {
            Style::default().bg(Color::Rgb(30, 32, 40))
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

    // Sidebar bottom action chips
    let rec_label = if app.overview.recording_status == "recording" {
        "[r] 종료"
    } else {
        "[r] 녹음"
    };
    let footer_chips = [
        Chip::new(rec_label, UiAction::ToggleRecording),
        Chip::new("[i] 가져오기", UiAction::OpenImport),
        Chip::destructive("[d] 삭제", UiAction::DeleteMeeting),
    ];
    render_chip_row(
        frame,
        chunks[2],
        &footer_chips,
        false,
        hover,
        accent,
        active_fg,
        &mut app.regions.buttons,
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

fn draw_detail(
    frame: &mut Frame,
    app: &mut AppState,
    area: Rect,
    hovered_turn: Option<usize>,
) {
    let accent = accent_rgb(app.overview.accent);
    let active_fg = contrast_fg(app.overview.accent);
    let hover = (app.modal.is_none() && app.context_menu.is_none())
        .then_some(app.hover_pos)
        .flatten();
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
        let intro_h = 5.min(body_area.height);
        let btn_row = Rect::new(
            body_area.x,
            body_area.y.saturating_add(intro_h + 1),
            body_area.width,
            1,
        );
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    "저장된 회의가 없습니다",
                    Style::default().add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from("• M4A, MP3 또는 WAV 파일 가져오기 (터미널로 파일 드래그 가능)"),
                Line::from("• 마이크 녹음 시작 (임시 전사 미리보기)"),
                Line::from("• 필요한 실행 엔진과 로컬 모델 자동 설치"),
            ])
            .wrap(Wrap { trim: false }),
            Rect::new(body_area.x, body_area.y, body_area.width, intro_h),
        );
        if btn_row.y < body_area.y + body_area.height {
            let chips = [
                Chip::new("[i] 파일 가져오기", UiAction::OpenImport),
                Chip::new("[r] 마이크 녹음", UiAction::ToggleRecording),
                Chip::new("[D] 자동 설치", UiAction::StartSetup),
            ];
            render_chip_row(
                frame,
                btn_row,
                &chips,
                false,
                hover,
                accent,
                active_fg,
                &mut app.regions.buttons,
            );
        }
        return;
    };

    draw_detail_header(frame, app, &meeting, header_area);
    app.regions.detail_body = body_area;
    draw_detail_body(frame, app, &meeting, body_area, hovered_turn);

    if let Some(n_area) = note_area {
        app.regions.pinned_note_area = n_area;
        let note_hovered = point_in_rect(n_area, hover);
        let note_block = Block::default()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(if note_hovered {
                accent
            } else {
                Color::DarkGray
            }))
            .title(" 고정 메모 ([n] / 클릭으로 편집 · Ctrl+P 고정 해제) ");
        let note_text = if meeting.note.trim().is_empty() {
            "메모가 비어 있습니다. [n] 키 또는 클릭으로 입력하세요.".to_owned()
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

fn draw_setup_banner(frame: &mut Frame, app: &mut AppState, area: Rect) {
    if area.height < 2 || area.width == 0 {
        return;
    }
    let accent = accent_rgb(app.overview.accent);
    let active_fg = contrast_fg(app.overview.accent);
    let hover = (app.modal.is_none() && app.context_menu.is_none())
        .then_some(app.hover_pos)
        .flatten();

    let headline = if !app.overview.missing_engines.is_empty() {
        format!(
            "⚠ 실행 엔진이 필요합니다: {}",
            app.overview.missing_engines.join(", ")
        )
    } else {
        "⚠ Whisper 모델 파일(.bin)이 필요합니다".into()
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            headline,
            Style::default()
                .fg(Color::Rgb(250, 204, 21))
                .add_modifier(Modifier::BOLD),
        ))),
        Rect::new(area.x, area.y, area.width, 1),
    );
    let chips = [
        Chip::new("[m] 모델 파일 지정", UiAction::PickWhisperModel),
        Chip::new("[D] 기본 모델 다운로드", UiAction::StartSetup),
        Chip::new("[S] 설정", UiAction::OpenSettings),
    ];
    let chip_row = Rect::new(
        area.x.saturating_add(2),
        area.y + 1,
        area.width.saturating_sub(2),
        1,
    );
    render_chip_row(
        frame,
        chip_row,
        &chips,
        false,
        hover,
        accent,
        active_fg,
        &mut app.regions.buttons,
    );
}

fn draw_detail_header(frame: &mut Frame, app: &mut AppState, meeting: &Meeting, area: Rect) {
    if area.height < 4 || area.width == 0 {
        return;
    }
    let accent = accent_rgb(app.overview.accent);
    let active_fg = contrast_fg(app.overview.accent);
    let hover = (app.modal.is_none() && app.context_menu.is_none())
        .then_some(app.hover_pos)
        .flatten();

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
                    "  │  녹음 중 · 임시 전사 미리보기",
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
            "  │  원본 저장됨 ([P] 전체 전사)",
            Style::default().fg(Color::Yellow),
        )),
        "ready" => meta_spans.push(Span::styled(
            "  │  전사 완료",
            Style::default().fg(Color::Green),
        )),
        "queued" => meta_spans.insert(
            0,
            Span::styled(
                if meeting.segments.is_empty() {
                    "전사 대기 중  │  "
                } else {
                    "재전사 대기 중  │  "
                },
                Style::default().fg(Color::Yellow),
            ),
        ),
        "transcribing" => {
            let pct = app
                .active_processing_percent(meeting)
                .map_or(String::new(), |p| format!(" - {p}%"));
            let phase = app
                .active_processing_detail(meeting)
                .unwrap_or_else(|| "전사 준비 중".into());
            meta_spans.insert(
                0,
                Span::styled(
                    format!("{phase}{pct}  │  "),
                    Style::default().fg(Color::Rgb(250, 204, 21)),
                ),
            );
        }
        "failed" => meta_spans.push(Span::styled(
            if meeting.segments.is_empty() {
                "  │  전사 실패 ([R] 다시 시도)"
            } else {
                "  │  재전사 실패 · 기존 전사 보관"
            },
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

    frame.render_widget(
        Paragraph::new(Line::from(meta_spans)),
        Rect::new(area.x, area.y, area.width, 1),
    );

    let title_row = Rect::new(area.x, area.y + 1, area.width, 1);
    if !meeting.note.trim().is_empty() && title_row.width > 18 {
        let note_budget = 11u16;
        let t_cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(6), Constraint::Length(note_budget)])
            .split(title_row);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                truncate_display(&meeting.title, usize::from(t_cols[0].width)),
                Style::default().add_modifier(Modifier::BOLD),
            ))),
            t_cols[0],
        );
        let note_chip = [Chip::new("[📝 메모]", UiAction::OpenNote)];
        render_chip_row(
            frame,
            t_cols[1],
            &note_chip,
            true,
            hover,
            accent,
            active_fg,
            &mut app.regions.buttons,
        );
    } else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                truncate_display(&meeting.title, usize::from(area.width)),
                Style::default().add_modifier(Modifier::BOLD),
            ))),
            title_row,
        );
    }

    let action_row = Rect::new(area.x, area.y + 2, area.width, 1);
    let mut chips: Vec<Chip<'static, UiAction>> = Vec::new();
    if meeting.status == "recording" {
        chips.push(Chip::destructive("[r] 녹음 종료", UiAction::ToggleRecording));
        chips.push(Chip::new("[n] 메모", UiAction::OpenNote));
        chips.push(Chip::new("[S] 설정", UiAction::OpenSettings));
    } else if meeting.status == "ready" {
        chips.push(Chip::new("[c] 전사복사", UiAction::CopyTranscript));
        chips.push(Chip::new("[P] 재전사", UiAction::Retranscribe));
        chips.push(Chip::new("[y] 요약복사", UiAction::CopySummary));
        chips.push(Chip::new("[Y] 파일복사", UiAction::CopyAudio));
        chips.push(Chip::new("[n] 메모", UiAction::OpenNote));
        chips.push(Chip::new("[e] 편집", UiAction::EditTranscript));
        chips.push(Chip::new("[t] 제목", UiAction::EditTitle));
        chips.push(Chip::new("[p] 참여자", UiAction::OpenSpeaker));
        if meeting.diarization.status.as_deref() == Some("failed") {
            chips.push(Chip::new("[a] 화자재시도", UiAction::RetrySpeakers));
        }
    } else {
        if matches!(meeting.status.as_str(), "waiting" | "failed") {
            let action = if meeting.segments.is_empty() {
                let label = if meeting.status == "waiting" {
                    "[P] 전체 전사"
                } else {
                    "[R] 재시도"
                };
                Chip::new(label, UiAction::RetryOrStart)
            } else {
                Chip::new("[P] 재전사", UiAction::Retranscribe)
            };
            chips.push(action);
        }
        chips.push(Chip::new("[n] 메모", UiAction::OpenNote));
        chips.push(Chip::new("[Y] 파일복사", UiAction::CopyAudio));
        chips.push(Chip::destructive("[d] 삭제", UiAction::DeleteMeeting));
    }
    render_chip_row(
        frame,
        action_row,
        &chips,
        false,
        hover,
        accent,
        active_fg,
        &mut app.regions.buttons,
    );

    let sep = "─".repeat(usize::from(area.width));
    frame.render_widget(
        Paragraph::new(Span::styled(sep, Style::default().fg(Color::DarkGray))),
        Rect::new(area.x, area.y + 3, area.width, 1),
    );
}

fn draw_detail_body(
    frame: &mut Frame,
    app: &mut AppState,
    meeting: &Meeting,
    area: Rect,
    hovered_turn: Option<usize>,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }

    let accent = accent_rgb(app.overview.accent);
    let active_fg = contrast_fg(app.overview.accent);
    let hover = (app.modal.is_none() && app.context_menu.is_none())
        .then_some(app.hover_pos)
        .flatten();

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
        frame.render_widget(Paragraph::new(lines.split_off(scroll)), area);
        return;
    }

    if meeting.status == "failed" && meeting.segments.is_empty() {
        let reason = meeting
            .error
            .as_deref()
            .unwrap_or("전사 작업을 완료하지 못했습니다.");
        let msg_h = area.height.saturating_sub(2).max(1);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                reason,
                Style::default().fg(Color::Rgb(248, 113, 113)),
            )))
            .wrap(Wrap { trim: false }),
            Rect::new(area.x, area.y, area.width, msg_h),
        );
        if area.height >= 3 {
            let btn_row = Rect::new(area.x, area.y + 2, area.width, 1);
            let chips = [
                Chip::new("[R] 전사 재시도", UiAction::RetryOrStart),
                Chip::new("[S] 설정 열기", UiAction::OpenSettings),
            ];
            render_chip_row(
                frame,
                btn_row,
                &chips,
                false,
                hover,
                accent,
                active_fg,
                &mut app.regions.buttons,
            );
        }
        return;
    }

    if meeting.status == "waiting" {
        let msg = meeting
            .error
            .as_deref()
            .unwrap_or("원본을 저장했습니다. 모델과 실행 엔진이 준비되면 전사할 수 있습니다.");
        let msg_h = area.height.saturating_sub(2).max(1);
        frame.render_widget(
            Paragraph::new(msg).wrap(Wrap { trim: false }),
            Rect::new(area.x, area.y, area.width, msg_h),
        );
        if area.height >= 3 {
            let btn_row = Rect::new(area.x, area.y + 2, area.width, 1);
            let chips = [
                Chip::new("[P] 전체 원본 전사", UiAction::RetryOrStart),
                Chip::new("[m] 모델 파일 지정", UiAction::PickWhisperModel),
                Chip::new("[D] 자동 다운로드", UiAction::StartSetup),
            ];
            render_chip_row(
                frame,
                btn_row,
                &chips,
                false,
                hover,
                accent,
                active_fg,
                &mut app.regions.buttons,
            );
        }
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
            "transcribing" => "전체 원본을 처리하고 있습니다.",
            "ready" => "저장된 전사 구간이 없습니다. [P]로 원본을 다시 전사할 수 있습니다.",
            _ => "표시할 전사 구간이 없습니다.",
        };
        frame.render_widget(
            Paragraph::new(msg).style(Style::default().fg(Color::Gray)),
            area,
        );
        return;
    }

    let area = if meeting.status == "failed" {
        let reason = meeting
            .error
            .as_deref()
            .unwrap_or("원본 재전사를 완료하지 못했습니다.");
        let rows = Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).split(area);
        frame.render_widget(
            Paragraph::new(format!("재전사 실패 · 기존 전사문을 표시합니다. {reason}"))
                .style(Style::default().fg(Color::LightRed))
                .wrap(Wrap { trim: false }),
            rows[0],
        );
        rows[1]
    } else {
        area
    };
    if area.is_empty() {
        return;
    }
    app.regions.detail_body = area;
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

    let width = usize::from(area.width.saturating_sub(3)).max(1);
    let mut rendered_lines: Vec<Line<'static>> = Vec::new();

    for (turn_idx, turn) in turns.iter().enumerate() {
        let is_selected = turn_idx == app.selected_turn_idx && app.focus == Focus::Detail;
        let is_hovered = !is_selected && hovered_turn == Some(turn_idx);
        let prefix = if is_selected {
            "▎ "
        } else if is_hovered {
            "┆ "
        } else {
            "  "
        };
        let prefix_style = if is_selected {
            Style::default().fg(accent).add_modifier(Modifier::BOLD)
        } else if is_hovered {
            Style::default().fg(Color::Gray)
        } else {
            Style::default()
        };

        if turn_idx > 0 {
            rendered_lines.push(Line::from(""));
        }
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
            accent,
            active_fg,
        );
        rendered_lines.extend(body_lines);
        app.regions.turn_lines.push(start_line..rendered_lines.len());
    }

    let height = usize::from(area.height);
    let max_scroll = rendered_lines.len().saturating_sub(height);
    app.detail_scroll = app.detail_scroll.min(max_scroll);
    let viewport = app.detail_scroll..app.detail_scroll + height;
    for (idx, lines) in app.regions.turn_lines.iter().enumerate() {
        let start = lines.start.max(viewport.start);
        let end = lines.end.min(viewport.end);
        if start < end {
            let y = area.y + (start - viewport.start) as u16;
            let last_y = area.y + (end - 1 - viewport.start) as u16;
            app.regions.turn_rows.push((y, last_y, idx, turns[idx].start_segment.start));
        }
    }

    let visible: Vec<_> = rendered_lines.into_iter().skip(viewport.start).take(height).collect();
    frame.render_widget(Paragraph::new(visible), area);
    if max_scroll > 0 {
        let scrollbar = Scrollbar::default()
            .begin_symbol(None)
            .end_symbol(None)
            .style(Style::default().fg(Color::DarkGray));
        let mut state = ScrollbarState::new(max_scroll + 1)
            .position(viewport.start)
            .viewport_content_length(height);
        frame.render_stateful_widget(scrollbar, area, &mut state);
    }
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

fn draw_bottom_bar(frame: &mut Frame, app: &mut AppState, area: Rect) {
    let accent = accent_rgb(app.overview.accent);
    let active_fg = contrast_fg(app.overview.accent);
    let hover = (app.modal.is_none() && app.context_menu.is_none())
        .then_some(app.hover_pos)
        .flatten();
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
        let prefix = format!(" ● 녹음 진행 중 {elapsed}  ");
        let prefix_w = (UnicodeWidthStr::width(prefix.as_str()) as u16).min(rows[1].width);
        let rec_cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(prefix_w), Constraint::Min(10)])
            .split(rows[1]);
        frame.render_widget(
            Paragraph::new(Span::styled(
                prefix,
                Style::default()
                    .fg(Color::Rgb(248, 113, 113))
                    .add_modifier(Modifier::BOLD),
            )),
            rec_cols[0],
        );
        let rec_chips = [Chip::destructive(
            "[r] 녹음 종료 및 저장",
            UiAction::ToggleRecording,
        )];
        render_chip_row(
            frame,
            rec_cols[1],
            &rec_chips,
            false,
            hover,
            accent,
            active_fg,
            &mut app.regions.buttons,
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
        let total_label = format!(" {} ", clock(total));
        let right_budget = (UnicodeWidthStr::width(total_label.as_str()) + 19) as u16;

        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(UnicodeWidthStr::width(left_label.as_str()) as u16),
                Constraint::Min(10),
                Constraint::Length(right_budget.min(rows[1].width.saturating_sub(14))),
            ])
            .split(rows[1]);

        let play_hovered = point_in_rect(cols[0], hover);
        let play_style = if play_hovered {
            Style::default()
                .bg(accent)
                .fg(active_fg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(accent).add_modifier(Modifier::BOLD)
        };
        frame.render_widget(Paragraph::new(left_label).style(play_style), cols[0]);
        app.regions.buttons.push((cols[0], UiAction::TogglePlayback));

        app.regions.player_seekbar = cols[1];
        app.regions.player_total_secs = total;
        let seek_active = app.dragging_seekbar || point_in_rect(cols[1], hover);
        let track_bg = if seek_active {
            Color::Rgb(68, 72, 86)
        } else {
            Color::DarkGray
        };
        frame.render_widget(
            Gauge::default()
                .gauge_style(Style::default().fg(accent).bg(track_bg))
                .ratio(ratio)
                .label(""),
            cols[1],
        );

        let dur_w = (UnicodeWidthStr::width(total_label.as_str()) as u16).min(cols[2].width);
        let r_cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(dur_w), Constraint::Min(0)])
            .split(cols[2]);
        frame.render_widget(
            Paragraph::new(total_label).style(Style::default().fg(Color::Gray)),
            r_cols[0],
        );
        let seek_chips = [
            Chip::subtle("[, -10s]", UiAction::SeekBack),
            Chip::subtle("[. +10s]", UiAction::SeekForward),
        ];
        render_chip_row(
            frame,
            r_cols[1],
            &seek_chips,
            false,
            hover,
            accent,
            active_fg,
            &mut app.regions.buttons,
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
        let hints = " [F2] 작업 메뉴  [Tab] 창전환  [우클릭/x] 항목 메뉴  [[/]] 폭조절  [\\] 목록숨김  [=] 폭초기화  [?] 도움말  [q] 종료";
        frame.render_widget(
            Paragraph::new(truncate_display(hints, usize::from(area.width)))
                .style(Style::default().fg(Color::Gray)),
            rows[2],
        );
    }
}

fn draw_context_menu(frame: &mut Frame, app: &mut AppState, area: Rect) {
    let Some(mut menu) = app.context_menu.take() else {
        return;
    };
    if menu.items.is_empty() || area.width < 12 || area.height < 5 {
        return;
    }

    let accent = accent_rgb(app.overview.accent);
    let active_fg = contrast_fg(app.overview.accent);
    let sep_count = menu
        .items
        .iter()
        .enumerate()
        .filter(|(idx, item)| *idx > 0 && item.separator_before)
        .count();
    let inner_h = ((menu.items.len() + sep_count) as u16).max(1);

    let title_w = UnicodeWidthStr::width(menu.title.as_str()) + 4;
    let max_row_w = menu
        .items
        .iter()
        .map(|item| {
            let label_w = UnicodeWidthStr::width(item.label);
            let sc_w = item
                .shortcut
                .map_or(0, |s| UnicodeWidthStr::width(s) + 3);
            2 + label_w + sc_w + 2
        })
        .max()
        .unwrap_or(20);
    let box_w = ((max_row_w.max(title_w) + 2) as u16)
        .clamp(24.min(area.width), area.width.saturating_sub(2).max(12));
    let box_h = (inner_h + 2).min(area.height.saturating_sub(2).max(4));

    let x = menu
        .anchor_col
        .min((area.x + area.width).saturating_sub(box_w))
        .max(area.x);
    let y = if menu.anchor_row + box_h <= area.y + area.height {
        menu.anchor_row.max(area.y)
    } else {
        menu.anchor_row
            .saturating_sub(box_h)
            .min((area.y + area.height).saturating_sub(box_h))
            .max(area.y)
    };
    let popup = Rect::new(x, y, box_w, box_h);

    frame.render_widget(Clear, popup);
    let title = truncate_display(&menu.title, usize::from(box_w.saturating_sub(4)));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(accent))
        .title(format!(" {title} "));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    menu.popup_rect = popup;
    menu.item_rows.clear();

    let inner_w = usize::from(inner.width);
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (idx, item) in menu.items.iter().enumerate() {
        if lines.len() >= usize::from(inner.height) {
            break;
        }
        if idx > 0 && item.separator_before {
            lines.push(Line::from(Span::styled(
                "─".repeat(inner_w),
                Style::default().fg(Color::DarkGray),
            )));
            if lines.len() >= usize::from(inner.height) {
                break;
            }
        }
        let row_y = inner.y + lines.len() as u16;
        menu.item_rows.push((row_y, idx));

        let selected = idx == menu.selected;
        let sc_text = item.shortcut.map_or(String::new(), |s| format!("[{s}]"));
        let sc_w = UnicodeWidthStr::width(sc_text.as_str());
        let label_budget = inner_w.saturating_sub(sc_w + 4);
        let label_vis = truncate_display(item.label, label_budget);
        let label_w = UnicodeWidthStr::width(label_vis.as_str());
        let pad = inner_w.saturating_sub(2 + label_w + sc_w + 1);

        let (base_style, sc_style) = if selected {
            let (bg, fg) = if item.destructive {
                (Color::Rgb(220, 68, 84), Color::White)
            } else {
                (accent, active_fg)
            };
            let s = Style::default().bg(bg).fg(fg).add_modifier(Modifier::BOLD);
            (s, s)
        } else if item.destructive {
            (
                Style::default().fg(Color::Rgb(248, 113, 113)),
                Style::default().fg(Color::Rgb(248, 113, 113)),
            )
        } else {
            (
                Style::default().fg(Color::Rgb(226, 232, 240)),
                Style::default().fg(Color::Gray),
            )
        };

        let mut row_spans = vec![
            Span::styled(format!("  {label_vis}"), base_style),
            Span::styled(" ".repeat(pad), base_style),
        ];
        if !sc_text.is_empty() {
            row_spans.push(Span::styled(sc_text, sc_style));
        }
        row_spans.push(Span::styled(" ", base_style));
        lines.push(Line::from(row_spans));
    }

    frame.render_widget(Paragraph::new(lines), inner);
    app.context_menu = Some(menu);
}

fn draw_modal(frame: &mut Frame, app: &mut AppState, modal: &Modal, area: Rect) {
    let accent = accent_rgb(app.overview.accent);
    let active_fg = contrast_fg(app.overview.accent);
    let hover = app.hover_pos;
    match modal {
        Modal::Help => draw_help_modal(frame, app, accent, active_fg, hover, area),
        Modal::ImportAudio(browser) => {
            draw_file_browser_modal(
                frame,
                app,
                accent,
                active_fg,
                hover,
                " 녹음 파일 가져오기 (.m4a/.mp3/.wav) ",
                browser,
                area,
            );
        }
        Modal::PickModel { slot, browser } => {
            let title = format!(" {} 경로 지정 (복사 없이 바로 참조) ", slot.label());
            draw_file_browser_modal(
                frame,
                app,
                accent,
                active_fg,
                hover,
                &title,
                browser,
                area,
            );
        }
        Modal::NewRecordingTitle(input) => {
            let popup = centered_rect(60, 64, 30, 8, area);
            app.regions.modal_rect = popup;
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(accent))
                .title(" 새 녹음 시작 ");
            let inner = block.inner(popup);
            frame.render_widget(block, popup);
            let (vis, col) = input.visible_slice(inner.width.saturating_sub(2).max(1));
            let text_h = inner.height.saturating_sub(1);
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from("회의 제목을 입력한 뒤 Enter를 누르세요:"),
                    Line::from(""),
                    Line::from(Span::styled(vis, Style::default().add_modifier(Modifier::BOLD))),
                ]),
                Rect::new(inner.x, inner.y, inner.width, text_h),
            );
            if inner.height >= 4 {
                let chips = [
                    Chip::new("[Enter] 녹음 시작", ModalClick::ConfirmPrimary),
                    Chip::subtle("[Esc] 취소", ModalClick::CloseModal),
                ];
                render_chip_row(
                    frame,
                    Rect::new(inner.x, inner.y + inner.height - 1, inner.width, 1),
                    &chips,
                    false,
                    hover,
                    accent,
                    active_fg,
                    &mut app.regions.modal_hits,
                );
            }
            frame.set_cursor_position(Position::new(inner.x + col, inner.y + 2));
        }
        Modal::ConfirmDelete { title, error, .. } => {
            let popup = centered_rect(60, 64, 30, 9, area);
            app.regions.modal_rect = popup;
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
            ];
            if let Some(err) = error {
                lines.push(Line::from(Span::styled(
                    err.as_str(),
                    Style::default().fg(Color::Rgb(248, 113, 113)),
                )));
            }
            frame.render_widget(
                Paragraph::new(lines).wrap(Wrap { trim: false }),
                Rect::new(inner.x, inner.y, inner.width, inner.height.saturating_sub(1)),
            );
            if inner.height >= 4 {
                let chips = [
                    Chip::destructive("[y / Enter] 삭제", ModalClick::ConfirmDeleteYes),
                    Chip::subtle("[n / Esc] 취소", ModalClick::CloseModal),
                ];
                render_chip_row(
                    frame,
                    Rect::new(inner.x, inner.y + inner.height - 1, inner.width, 1),
                    &chips,
                    false,
                    hover,
                    accent,
                    active_fg,
                    &mut app.regions.modal_hits,
                );
            }
        }
        Modal::TranscribeRecording { .. } | Modal::ConfirmRetranscribe { .. } => {
            let (title, message, confirm, cancel) = if matches!(
                modal,
                Modal::ConfirmRetranscribe { .. }
            ) {
                (
                    " 원본 다시 전사 ",
                    "원본 전체를 다시 전사할까요? 성공하면 수정한 전사문과 참여자 이름·배정이 교체됩니다. 실패하면 기존 결과를 보관합니다.",
                    Chip::destructive("[Enter] 다시 전사", ModalClick::ConfirmPrimary),
                    "[Esc] 취소",
                )
            } else {
                (
                    " 녹음 저장 완료 ",
                    "저장한 원본 전체를 지금 전사할까요? 나중에 회의를 선택해 P를 눌러도 됩니다.",
                    Chip::new("[Enter] 지금 전사", ModalClick::ConfirmPrimary),
                    "[Esc] 나중에",
                )
            };
            let popup = centered_rect(90, 66, 60, 12, area);
            app.regions.modal_rect = popup;
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(accent))
                .title(title);
            let inner = block.inner(popup);
            frame.render_widget(block, popup);
            let mut chips = vec![confirm];
            if matches!(
                modal,
                Modal::ConfirmRetranscribe {
                    has_glossary: true,
                    ..
                }
            ) {
                chips.push(Chip::destructive(
                    "[2] 사전 없이",
                    ModalClick::RetranscribeWithoutGlossary,
                ));
            }
            chips.push(Chip::subtle(cancel, ModalClick::CloseModal));
            let button_rows = chips.len() as u16;
            frame.render_widget(
                Paragraph::new(message).wrap(Wrap { trim: false }),
                Rect::new(
                    inner.x,
                    inner.y,
                    inner.width,
                    inner.height.saturating_sub(button_rows),
                ),
            );
            if inner.height >= button_rows {
                for (i, chip) in chips.iter().enumerate() {
                    let y = inner.bottom() - button_rows + i as u16;
                    render_chip_row(
                        frame,
                        Rect::new(inner.x, y, inner.width, 1),
                        std::slice::from_ref(chip),
                        false,
                        hover,
                        accent,
                        active_fg,
                        &mut app.regions.modal_hits,
                    );
                }
            }
        }
        Modal::ConfirmQuitRecording => {
            let popup = centered_rect(60, 64, 34, 9, area);
            app.regions.modal_rect = popup;
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Rgb(234, 179, 8)))
                .title(" 녹음이 진행 중입니다 ");
            let inner = block.inner(popup);
            frame.render_widget(block, popup);
            frame.render_widget(
                Paragraph::new("종료하기 전에 현재 녹음을 어떻게 처리할까요?"),
                Rect::new(inner.x, inner.y, inner.width, 1),
            );
            let rows_y = [2u16, 3, 4];
            let items = [
                Chip::new("[s / Enter] 녹음 저장 후 종료", ModalClick::ConfirmQuitSave),
                Chip::destructive("[x] 녹음 취소 및 삭제 후 종료", ModalClick::ConfirmQuitDiscard),
                Chip::subtle("[Esc] 계속 녹음", ModalClick::CloseModal),
            ];
            for (idx, chip) in items.iter().enumerate() {
                let y = inner.y + rows_y[idx];
                if y < inner.y + inner.height {
                    render_chip_row(
                        frame,
                        Rect::new(inner.x, y, inner.width, 1),
                        std::slice::from_ref(chip),
                        false,
                        hover,
                        accent,
                        active_fg,
                        &mut app.regions.modal_hits,
                    );
                }
            }
        }
        Modal::MeetingNote(note) => {
            draw_note_modal(frame, app, accent, active_fg, hover, note, area)
        }
        Modal::EditTitle { input, error, .. } => {
            let popup = centered_rect(66, 72, 30, 9, area);
            app.regions.modal_rect = popup;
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
            ];
            if let Some(err) = error {
                lines.push(Line::from(Span::styled(
                    err.as_str(),
                    Style::default().fg(Color::Rgb(248, 113, 113)),
                )));
            }
            frame.render_widget(
                Paragraph::new(lines),
                Rect::new(inner.x, inner.y, inner.width, inner.height.saturating_sub(1)),
            );
            if inner.height >= 4 {
                let chips = [
                    Chip::new("[Enter / Ctrl+S] 저장", ModalClick::ConfirmPrimary),
                    Chip::subtle("[Esc] 취소", ModalClick::CloseModal),
                ];
                render_chip_row(
                    frame,
                    Rect::new(inner.x, inner.y + inner.height - 1, inner.width, 1),
                    &chips,
                    false,
                    hover,
                    accent,
                    active_fg,
                    &mut app.regions.modal_hits,
                );
            }
            frame.set_cursor_position(Position::new(inner.x + col, inner.y + 1));
        }
        Modal::EditTranscript(edit) => {
            draw_transcript_edit_modal(frame, app, accent, active_fg, hover, edit, area)
        }
        Modal::SpeakerChange(spk) => {
            draw_speaker_modal(frame, app, accent, active_fg, hover, spk, area)
        }
        Modal::Settings(settings) => {
            draw_settings_modal(frame, app, accent, active_fg, hover, settings, area)
        }
        Modal::SetupProgress(progress) => {
            draw_setup_progress_modal(frame, app, accent, active_fg, hover, progress, area)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_file_browser_modal(
    frame: &mut Frame,
    app: &mut AppState,
    accent: Color,
    active_fg: Color,
    hover: Option<(u16, u16)>,
    title: &str,
    browser: &FileBrowserState,
    area: Rect,
) {
    let popup = centered_rect(80, 92, 75, 28, area);
    app.regions.modal_rect = popup;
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

    app.regions
        .modal_hits
        .push((chunks[0], ModalClick::BrowserFocusInput));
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
    let mut items: Vec<ListItem> = Vec::new();
    for (offset, entry) in browser.entries.iter().skip(scroll).take(list_h).enumerate() {
        let idx = scroll + offset;
        let row_rect = Rect::new(chunks[1].x, chunks[1].y + offset as u16, chunks[1].width, 1);
        app.regions
            .modal_hits
            .push((row_rect, ModalClick::BrowserRow(idx)));
        let selected = !browser.focus_input && idx == browser.selected;
        let hovered = !selected && point_in_rect(row_rect, hover);
        let style = if selected {
            Style::default()
                .bg(accent)
                .fg(active_fg)
                .add_modifier(Modifier::BOLD)
        } else if hovered {
            Style::default()
                .bg(Color::Rgb(34, 37, 46))
                .fg(if entry.is_dir {
                    Color::Rgb(147, 197, 253)
                } else {
                    Color::White
                })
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
        items.push(ListItem::new(format!(" {}{suffix}", entry.name)).style(style));
    }
    frame.render_widget(List::new(items), chunks[1]);

    let err_line = browser
        .error
        .as_deref()
        .map(|e| Line::from(Span::styled(e, Style::default().fg(Color::Rgb(248, 113, 113)))))
        .unwrap_or_else(|| Line::from(""));
    frame.render_widget(
        Paragraph::new(err_line),
        Rect::new(chunks[2].x, chunks[2].y, chunks[2].width, 1),
    );
    let foot_row = Rect::new(chunks[2].x, chunks[2].y + 1, chunks[2].width, 1);
    let foot_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(10), Constraint::Length(12)])
        .split(foot_row);
    let help = "클릭: 선택  더블클릭/Enter: 열기  [Tab] 경로직접입력  [Backspace] 상위";
    frame.render_widget(
        Paragraph::new(truncate_display(help, usize::from(foot_cols[0].width)))
            .style(Style::default().fg(Color::Gray)),
        foot_cols[0],
    );
    render_chip_row(
        frame,
        foot_cols[1],
        &[Chip::subtle("[Esc] 닫기", ModalClick::CloseModal)],
        true,
        hover,
        accent,
        active_fg,
        &mut app.regions.modal_hits,
    );

    if browser.focus_input {
        frame.set_cursor_position(Position::new(chunks[0].x + 10 + col, chunks[0].y));
    }
}

fn draw_note_modal(
    frame: &mut Frame,
    app: &mut AppState,
    accent: Color,
    active_fg: Color,
    hover: Option<(u16, u16)>,
    note: &NoteModalState,
    area: Rect,
) {
    let popup = centered_rect(76, 86, 65, 24, area);
    app.regions.modal_rect = popup;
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

    let err_line = note
        .error
        .as_deref()
        .map(|e| Line::from(Span::styled(e, Style::default().fg(Color::Rgb(248, 113, 113)))))
        .unwrap_or_else(|| Line::from(""));
    frame.render_widget(
        Paragraph::new(err_line),
        Rect::new(chunks[1].x, chunks[1].y, chunks[1].width, 1),
    );
    let pin_label = if app.pinned_note {
        "[Ctrl+P] 하단 고정 해제"
    } else {
        "[Ctrl+P] 하단에 메모 고정"
    };
    render_chip_row(
        frame,
        Rect::new(chunks[1].x, chunks[1].y + 1, chunks[1].width, 1),
        &[
            Chip::new("[Ctrl+S / Esc] 저장 후 닫기", ModalClick::ConfirmPrimary),
            Chip::subtle(pin_label, ModalClick::NoteTogglePin),
        ],
        false,
        hover,
        accent,
        active_fg,
        &mut app.regions.modal_hits,
    );
    frame.set_cursor_position(Position::new(chunks[0].x + cx, chunks[0].y + cy));
}

fn draw_transcript_edit_modal(
    frame: &mut Frame,
    app: &mut AppState,
    accent: Color,
    active_fg: Color,
    hover: Option<(u16, u16)>,
    edit: &TranscriptEditState,
    area: Rect,
) {
    let popup = centered_rect(82, 96, 65, 24, area);
    app.regions.modal_rect = popup;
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

    let err_line = edit
        .error
        .as_deref()
        .map(|e| Line::from(Span::styled(e, Style::default().fg(Color::Rgb(248, 113, 113)))))
        .unwrap_or_else(|| Line::from(""));
    frame.render_widget(
        Paragraph::new(err_line),
        Rect::new(chunks[2].x, chunks[2].y, chunks[2].width, 1),
    );
    let foot_row = Rect::new(chunks[2].x, chunks[2].y + 1, chunks[2].width, 1);
    render_chip_row(
        frame,
        foot_row,
        &[
            Chip::new("[Ctrl+S] 저장", ModalClick::ConfirmPrimary),
            Chip::subtle("[Esc] 취소", ModalClick::CloseModal),
        ],
        false,
        hover,
        accent,
        active_fg,
        &mut app.regions.modal_hits,
    );

    if edit.focus_title {
        frame.set_cursor_position(Position::new(chunks[0].x + 6 + title_col, chunks[0].y));
    } else {
        frame.set_cursor_position(Position::new(chunks[1].x + bx, chunks[1].y + by));
    }
}

fn draw_speaker_modal(
    frame: &mut Frame,
    app: &mut AppState,
    accent: Color,
    active_fg: Color,
    hover: Option<(u16, u16)>,
    spk: &SpeakerModalState,
    area: Rect,
) {
    let popup = centered_rect(64, 70, 65, 22, area);
    app.regions.modal_rect = popup;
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
            let row_rect = Rect::new(chunks[0].x, chunks[0].y + idx as u16, chunks[0].width, 1);
            if row_rect.y < chunks[0].y + chunks[0].height {
                app.regions
                    .modal_hits
                    .push((row_rect, ModalClick::SpeakerRow(idx)));
            }
            let selected = idx == spk.selected_idx && !spk.adding;
            let hovered = !selected && point_in_rect(row_rect, hover);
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
                    .fg(active_fg)
                    .add_modifier(Modifier::BOLD)
            } else if hovered {
                Style::default().bg(Color::Rgb(34, 37, 46))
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

    let add_y = chunks[0].y + spk.speakers.len() as u16;
    if add_y < chunks[0].y + chunks[0].height {
        app.regions.modal_hits.push((
            Rect::new(chunks[0].x, add_y, chunks[0].width, 1),
            ModalClick::SpeakerAddNew,
        ));
    }
    if spk.adding {
        let (vis, _) = spk.add_input.visible_slice(chunks[0].width.saturating_sub(14).max(1));
        rows.push(ListItem::new(Line::from(vec![
            Span::styled(" + 새 이름: ", Style::default().fg(accent).add_modifier(Modifier::BOLD)),
            Span::raw(vis),
        ])));
    } else {
        let add_selected = spk.selected_idx >= spk.speakers.len();
        let add_hovered = !add_selected
            && point_in_rect(Rect::new(chunks[0].x, add_y, chunks[0].width, 1), hover);
        rows.push(
            ListItem::new(" + 직접 추가").style(if add_selected {
                Style::default()
                    .bg(accent)
                    .fg(active_fg)
                    .add_modifier(Modifier::BOLD)
            } else if add_hovered {
                Style::default().bg(Color::Rgb(34, 37, 46)).fg(Color::White)
            } else {
                Style::default().fg(Color::Gray)
            }),
        );
    }
    frame.render_widget(List::new(rows), chunks[0]);

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "─".repeat(usize::from(chunks[1].width)),
            Style::default().fg(Color::DarkGray),
        ))),
        Rect::new(chunks[1].x, chunks[1].y, chunks[1].width, 1),
    );
    let scopes = ["이 구간만", "이 구간부터", "전체 구간"];
    let scope_row_y = chunks[1].y + 1;
    let prefix = "적용 범위: ";
    let mut sx = chunks[1].x;
    let mut scope_spans = vec![Span::styled(prefix, Style::default().fg(Color::Gray))];
    sx += UnicodeWidthStr::width(prefix) as u16;
    for (idx, label) in scopes.iter().enumerate() {
        let mark = if idx == spk.scope_idx { "◉" } else { "○" };
        let token = format!("[{mark} {label}]");
        let w = UnicodeWidthStr::width(token.as_str()) as u16;
        let rect = Rect::new(sx, scope_row_y, w, 1);
        let hovered = point_in_rect(rect, hover);
        if idx == spk.scope_idx {
            scope_spans.push(Span::styled(
                token,
                Style::default().fg(accent).add_modifier(Modifier::BOLD),
            ));
        } else if hovered {
            scope_spans.push(Span::styled(
                token,
                Style::default().bg(accent).fg(active_fg).add_modifier(Modifier::BOLD),
            ));
        } else {
            scope_spans.push(Span::styled(token, Style::default().fg(Color::Gray)));
        }
        scope_spans.push(Span::raw(" "));
        app.regions
            .modal_hits
            .push((rect, ModalClick::SpeakerScope(idx)));
        sx += w + 1;
    }
    frame.render_widget(
        Paragraph::new(Line::from(scope_spans)),
        Rect::new(chunks[1].x, scope_row_y, chunks[1].width, 1),
    );

    let err_line = spk
        .error
        .as_deref()
        .map(|e| Line::from(Span::styled(e, Style::default().fg(Color::Rgb(248, 113, 113)))))
        .unwrap_or_else(|| Line::from(""));
    frame.render_widget(
        Paragraph::new(err_line),
        Rect::new(chunks[2].x, chunks[2].y, chunks[2].width, 1),
    );
    let foot_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(10), Constraint::Length(12)])
        .split(Rect::new(chunks[2].x, chunks[2].y + 1, chunks[2].width, 1));
    frame.render_widget(
        Paragraph::new(truncate_display(
            "클릭/Enter: 적용  [r] 이름 수정  [a] 직접 추가  [1/2/3/Tab] 범위",
            usize::from(foot_cols[0].width),
        ))
        .style(Style::default().fg(Color::Gray)),
        foot_cols[0],
    );
    render_chip_row(
        frame,
        foot_cols[1],
        &[Chip::subtle("[Esc] 닫기", ModalClick::CloseModal)],
        true,
        hover,
        accent,
        active_fg,
        &mut app.regions.modal_hits,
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
    app: &mut AppState,
    accent: Color,
    active_fg: Color,
    hover: Option<(u16, u16)>,
    settings: &SettingsState,
    area: Rect,
) {
    let popup = centered_rect(88, 108, 90, 36, area);
    app.regions.modal_rect = popup;
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(accent))
        .title(" 설정 (클릭 또는 Tab: 섹션 이동 · Esc: 닫기) ");
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(6),
            Constraint::Length(10),
            Constraint::Length(1),
        ])
        .split(inner);

    app.regions
        .modal_hits
        .push((chunks[0], ModalClick::SettingsSection(SettingsSection::Accent)));
    app.regions
        .modal_hits
        .push((chunks[1], ModalClick::SettingsSection(SettingsSection::Language)));
    app.regions
        .modal_hits
        .push((chunks[3], ModalClick::SettingsSection(SettingsSection::Models)));

    // Section 1: Accent palette
    let accent_border = if settings.section == SettingsSection::Accent {
        accent
    } else {
        Color::DarkGray
    };
    let accent_block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(accent_border))
        .title(" 1. 테마 색상 (클릭 / ←/→ 선택) ");
    let accent_inner = accent_block.inner(chunks[0]);
    frame.render_widget(accent_block, chunks[0]);
    let mut swatches = Vec::new();
    let mut sx = accent_inner.x;
    for (idx, color) in AccentColor::ALL.iter().enumerate() {
        let rgb = accent_rgb(*color);
        let chosen = idx == settings.accent_idx;
        let label = if chosen {
            format!(" [✓ {}] ", color.label())
        } else {
            format!("  {}  ", color.label())
        };
        let w = UnicodeWidthStr::width(label.as_str()) as u16;
        let rect = Rect::new(sx, accent_inner.y, w, 1);
        let hovered = point_in_rect(rect, hover);
        let style = if chosen {
            Style::default()
                .bg(rgb)
                .fg(contrast_fg(*color))
                .add_modifier(Modifier::BOLD)
        } else if hovered {
            Style::default()
                .bg(Color::Rgb(42, 46, 56))
                .fg(rgb)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(rgb)
        };
        swatches.push(Span::styled(label, style));
        app.regions
            .modal_hits
            .push((rect, ModalClick::SettingsAccent(idx)));
        sx += w;
    }
    frame.render_widget(Paragraph::new(Line::from(swatches)), accent_inner);

    // Section 2: Transcription language
    let lang_border = if settings.section == SettingsSection::Language {
        accent
    } else {
        Color::DarkGray
    };
    let lang_block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(lang_border))
        .title(" 2. 전사 언어 (클릭 / ←/→ 선택 · 기타 코드는 config.toml의 language에 입력) ");
    let lang_inner = lang_block.inner(chunks[1]);
    frame.render_widget(lang_block, chunks[1]);
    let mut lang_spans = Vec::new();
    let mut lx = lang_inner.x;
    let current_lang = app.overview.language.as_str();
    let mut matched_preset = false;
    for (idx, &(code, label)) in SUPPORTED_LANGUAGE_PRESETS.iter().enumerate() {
        let chosen = code == current_lang;
        if chosen {
            matched_preset = true;
        }
        let text = if chosen {
            format!(" [✓ {label} ({code})] ")
        } else {
            format!("  {label} ({code})  ")
        };
        let w = UnicodeWidthStr::width(text.as_str()) as u16;
        let rect = Rect::new(lx, lang_inner.y, w, 1);
        let hovered = point_in_rect(rect, hover);
        let style = if chosen {
            Style::default()
                .bg(accent)
                .fg(active_fg)
                .add_modifier(Modifier::BOLD)
        } else if hovered {
            Style::default()
                .bg(Color::Rgb(42, 46, 56))
                .fg(Color::White)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Gray)
        };
        lang_spans.push(Span::styled(text, style));
        app.regions
            .modal_hits
            .push((rect, ModalClick::SettingsLanguage(idx)));
        lx += w;
    }
    if !matched_preset {
        lang_spans.push(Span::styled(
            format!(" [✓ 사용자 지정 ({current_lang})] "),
            Style::default()
                .bg(accent)
                .fg(active_fg)
                .add_modifier(Modifier::BOLD),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(lang_spans)), lang_inner);

    let editing_prompt = settings.section == SettingsSection::Prompt;
    let editing_glossary = settings.section == SettingsSection::Glossary;
    let active_editor = if editing_prompt { SettingsSection::Prompt } else { SettingsSection::Glossary };
    app.regions.modal_hits.push((chunks[2], ModalClick::SettingsSection(active_editor)));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if editing_prompt || editing_glossary { accent } else { Color::DarkGray }))
        .title(if editing_prompt { " 3. 요약 프롬프트 " } else { " 3. 전사 용어 사전 · 한 줄에 한 용어 " });
    let inner_editor = block.inner(chunks[2]);
    frame.render_widget(block, chunks[2]);
    let rows = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(inner_editor);
    let mut editor = if editing_prompt { settings.prompt_editor.clone() } else { settings.glossary_editor.clone() };
    let (lines, x, y) = editor.render_lines_and_cursor(rows[0].width, rows[0].height);
    frame.render_widget(Paragraph::new(Text::from(lines.into_iter().map(Line::from).collect::<Vec<_>>())), rows[0]);
    if editing_prompt || editing_glossary {
        frame.set_cursor_position(Position::new(rows[0].x + x, rows[0].y + y));
    }
    let buttons = if editing_prompt {
        vec![
            Chip::new("[Ctrl+S] 저장", ModalClick::SettingsSavePrompt),
            Chip::subtle("용어 사전", ModalClick::SettingsSection(SettingsSection::Glossary)),
            Chip::subtle("[Ctrl+D] 기본값 복원", ModalClick::SettingsResetPrompt),
        ]
    } else {
        vec![
            Chip::new("[Ctrl+S] 저장", ModalClick::SettingsSaveGlossary),
            Chip::subtle("요약 프롬프트", ModalClick::SettingsSection(SettingsSection::Prompt)),
        ]
    };
    render_chip_row(frame, rows[1], &buttons, false, hover, accent, active_fg, &mut app.regions.modal_hits);

    // Section 4: Config, Engines & Models
    let models_border = if settings.section == SettingsSection::Models {
        accent
    } else {
        Color::DarkGray
    };
    let models_block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(models_border))
        .title(" 4. 설정 · 엔진 · 모델 ");
    let models_inner = models_block.inner(chunks[3]);
    frame.render_widget(models_block, chunks[3]);
    let model_rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(4), Constraint::Length(1)])
        .split(models_inner);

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
        Paragraph::new(model_lines).wrap(Wrap { trim: false }),
        model_rows[0],
    );
    render_chip_row(
        frame,
        model_rows[1],
        &[
            Chip::new(
                "[w] Whisper .bin",
                ModalClick::SettingsPickModel(ModelSlot::Whisper),
            ),
            Chip::new(
                "[g] seg .onnx",
                ModalClick::SettingsPickModel(ModelSlot::Segmentation),
            ),
            Chip::new(
                "[b] emb .onnx",
                ModalClick::SettingsPickModel(ModelSlot::Embedding),
            ),
            Chip::new("[d] 자동 다운로드", ModalClick::SettingsRunSetup),
        ],
        false,
        hover,
        accent,
        active_fg,
        &mut app.regions.modal_hits,
    );

    // Feedback row
    let fb_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(10), Constraint::Length(12)])
        .split(chunks[4]);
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
                "Tab: 섹션 이동  │  설정 파일: {}",
                app.overview.config_path.display()
            ),
            Style::default().fg(Color::Gray),
        ))
    };
    frame.render_widget(Paragraph::new(status_line), fb_cols[0]);
    render_chip_row(
        frame,
        fb_cols[1],
        &[Chip::subtle("[Esc] 닫기", ModalClick::CloseModal)],
        true,
        hover,
        accent,
        active_fg,
        &mut app.regions.modal_hits,
    );
}

fn draw_setup_progress_modal(
    frame: &mut Frame,
    app: &mut AppState,
    accent: Color,
    active_fg: Color,
    hover: Option<(u16, u16)>,
    progress: &SetupProgressState,
    area: Rect,
) {
    let popup = centered_rect(76, 84, 55, 18, area);
    app.regions.modal_rect = popup;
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
    }
    let body_area = if !progress.running && inner.height >= 3 {
        let foot = Rect::new(inner.x, inner.y + inner.height - 1, inner.width, 1);
        render_chip_row(
            frame,
            foot,
            &[Chip::new("[Enter / Esc] 닫기", ModalClick::CloseModal)],
            true,
            hover,
            accent,
            active_fg,
            &mut app.regions.modal_hits,
        );
        Rect::new(inner.x, inner.y, inner.width, inner.height - 1)
    } else {
        inner
    };
    let scroll = lines.len().saturating_sub(usize::from(body_area.height));
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll as u16, 0)),
        body_area,
    );
}

fn draw_help_modal(
    frame: &mut Frame,
    app: &mut AppState,
    accent: Color,
    active_fg: Color,
    hover: Option<(u16, u16)>,
    area: Rect,
) {
    let popup = centered_rect(78, 88, 84, 30, area);
    app.regions.modal_rect = popup;
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(accent))
        .title(" Sotes TUI 단축키 · 마우스 안내 ");
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let body_h = inner.height.saturating_sub(1).max(1);
    let lines = vec![
        Line::from(Span::styled(
            "탐색 · 패널 크기 · 마우스",
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        )),
        Line::from("  Tab / h / l       회의 목록 <-> 전사문 상세 이동"),
        Line::from("  j / k / ↑ / ↓     항목/발언 위아래 이동 (클릭 · 휠 스크롤 지원)"),
        Line::from(
            "  드래그 / [ / ]    경계선 드래그 또는 [ / ] 로 목록 폭 조절 (= 초기화 · \\ 접기)",
        ),
        Line::from("  F2                작업 메뉴 열기 · ↑/↓ 선택 · Enter 실행 · Esc 닫기"),
        Line::from("  우클릭 / x        회의·발언 메뉴 (두벌식 ㅓ/ㅏ 이동 · ㅌ 메뉴 · ㅖ 재전사)"),
        Line::from("  /                 회의 제목 검색"),
        Line::from("  g / G             전사문 처음 / 끝 (Home / End) · PgUp / PgDn 한 페이지"),
        Line::from("  Ctrl+u / Ctrl+d   전사문 반 페이지 위 / 아래"),
        Line::from(""),
        Line::from(Span::styled(
            "녹음 및 가져오기",
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        )),
        Line::from("  r / N             마이크 녹음 시작·종료 / 제목 지정 녹음"),
        Line::from(
            "  i                 오디오 파일 가져오기 (.m4a, .mp3, .wav · 드래그앤드롭 가능)",
        ),
        Line::from(
            "  P / R / a / d     원본 전사·재전사 / 실패 재시도 / 참여자 재분석 / 회의 삭제",
        ),
        Line::from(""),
        Line::from(Span::styled(
            "재생 · 편집 · 복사",
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        )),
        Line::from(
            "  Enter / Space     선택 발언 위치 재생 / 재생·일시정지 (하단 재생바 드래그 탐색)",
        ),
        Line::from("  , / . 또는 ← / →  10초 뒤로 / 10초 앞으로"),
        Line::from("  p / e / t / n     참여자 변경·이름수정 / 전사문 편집 / 제목 수정 / 메모"),
        Line::from("  c / y / Y         전사문 복사 / 요약용 복사 / 녹음 파일 복사"),
        Line::from(""),
        Line::from(Span::styled("설정 및 설치", Style::default().fg(accent).add_modifier(Modifier::BOLD))),
        Line::from("  S / m / D / q     설정(테마·언어·경로) / 모델 파일 지정 / 자동 다운로드 / 종료"),
    ];
    frame.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }),
        Rect::new(inner.x, inner.y, inner.width, body_h),
    );
    if inner.height >= 2 {
        render_chip_row(
            frame,
            Rect::new(inner.x, inner.y + inner.height - 1, inner.width, 1),
            &[Chip::new("[Esc / Enter] 닫기", ModalClick::CloseModal)],
            true,
            hover,
            accent,
            active_fg,
            &mut app.regions.modal_hits,
        );
    }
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
        app::{Modal, ModalClick, UiAction},
        config::RuntimeConfig,
        store::{Segment, SpeakerLabels},
        workspace::Workspace,
    };
    use crossterm::event::{
        Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ratatui::{backend::TestBackend, Terminal};
    use std::collections::BTreeMap;

    fn mouse(kind: MouseEventKind, col: u16, row: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind,
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn sample_app() -> crate::Result<(tempfile::TempDir, AppState)> {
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

        let app = AppState::new(workspace)?;
        Ok((temp, app))
    }

    fn body_text(terminal: &Terminal<TestBackend>, area: Rect) -> String {
        let buffer = terminal.backend().buffer();
        (area.top()..area.bottom())
            .map(|y| {
                (area.left()..area.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn long_transcript_pages_and_wheel_reach_the_last_meeting_segment() -> crate::Result<()> {
        let (_temp, mut app) = sample_app()?;
        const LAST: usize = 476;
        let meeting = &mut app.overview.meetings[0];
        meeting.segments = (0..=LAST)
            .map(|id| {
                let start = (39 * 60 + 4) as f64 * id as f64 / LAST as f64;
                Segment {
                    id,
                    start,
                    end: start + 1.0,
                    text: format!("발언 row{id:03}"),
                }
            })
            .collect();
        let mut terminal = Terminal::new(TestBackend::new(90, 24))?;
        terminal.draw(|f| draw(f, &mut app))?;
        let body = app.regions.detail_body;
        let height = usize::from(body.height);
        assert!(body_text(&terminal, body).contains("row000"));

        app.handle_event(key(KeyCode::PageDown));
        terminal.draw(|f| draw(f, &mut app))?;
        assert_eq!(app.detail_scroll, height);
        assert!(!body_text(&terminal, body).contains("row000"));
        app.handle_event(mouse(MouseEventKind::ScrollDown, body.x + 2, body.y + 1));
        terminal.draw(|f| draw(f, &mut app))?;
        assert_eq!(app.detail_scroll, height + 3);
        let visible = body_text(&terminal, body);
        terminal.draw(|f| draw(f, &mut app))?;
        assert_eq!(app.detail_scroll, height + 3);
        // The hover style can update after scrolling, but the same text stays visible.
        assert_eq!(visible.replace('┆', " "), body_text(&terminal, body).replace('┆', " "));
        app.handle_event(mouse(MouseEventKind::ScrollUp, body.x + 2, body.y + 1));
        terminal.draw(|f| draw(f, &mut app))?;
        assert_eq!(app.detail_scroll, height);
        app.handle_event(key(KeyCode::PageUp));
        terminal.draw(|f| draw(f, &mut app))?;
        assert_eq!(app.detail_scroll, 0);

        for _ in 0..=LAST {
            app.handle_event(mouse(MouseEventKind::ScrollDown, body.x + 2, body.y + 1));
        }
        terminal.draw(|f| draw(f, &mut app))?;
        assert!(body_text(&terminal, body).contains("row476"));
        app.handle_event(key(KeyCode::PageUp));
        terminal.draw(|f| draw(f, &mut app))?;
        assert!(!body_text(&terminal, body).contains("row476"));
        app.handle_event(key(KeyCode::Tab));
        app.handle_event(key(KeyCode::Char('G')));
        terminal.draw(|f| draw(f, &mut app))?;
        let last_page = body_text(&terminal, body);
        assert!(last_page.contains("row476") && last_page.contains("39:04"));
        assert_eq!(app.selected_turn_idx, LAST);
        let previous = app.regions.turn_rows.iter().find(|r| r.2 == LAST - 1).unwrap().0;
        app.handle_event(mouse(MouseEventKind::Down(MouseButton::Left), body.x + 2, previous));
        assert_eq!(app.selected_turn_idx, LAST - 1);
        app.handle_event(key(KeyCode::Down));
        terminal.draw(|f| draw(f, &mut app))?;
        assert_eq!(app.selected_turn_idx, LAST);
        assert!(body_text(&terminal, body).contains("row476"));
        app.handle_event(key(KeyCode::Home));
        terminal.draw(|f| draw(f, &mut app))?;
        assert!(body_text(&terminal, body).contains("row000"));
        Ok(())
    }

    #[test]
    fn wrapped_turn_longer_than_a_page_stays_at_the_requested_line() -> crate::Result<()> {
        let (_temp, mut app) = sample_app()?;
        app.overview.meetings[0].segments[1].text =
            format!("START {} FINISH", "긴 한국어 발언을 이어갑니다. ".repeat(100));
        let mut terminal = Terminal::new(TestBackend::new(80, 24))?;
        terminal.draw(|f| draw(f, &mut app))?;
        let body = app.regions.detail_body;
        app.handle_event(key(KeyCode::Tab));
        app.handle_event(key(KeyCode::Down));
        terminal.draw(|f| draw(f, &mut app))?;
        let start = app.detail_scroll;
        assert!(body_text(&terminal, body).contains("START"));
        app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)));
        terminal.draw(|f| draw(f, &mut app))?;
        let half = usize::from(body.height) / 2;
        assert_eq!(app.detail_scroll, start + half);
        terminal.draw(|f| draw(f, &mut app))?;
        assert_eq!(app.detail_scroll, start + half);
        app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)));
        terminal.draw(|f| draw(f, &mut app))?;
        assert_eq!(app.detail_scroll, start);
        app.handle_event(key(KeyCode::End));
        terminal.draw(|f| draw(f, &mut app))?;
        assert!(body_text(&terminal, body).contains("FINISH"));
        app.handle_event(key(KeyCode::Down));
        terminal.draw(|f| draw(f, &mut app))?;
        assert!(body_text(&terminal, body).contains("FINISH"));
        Ok(())
    }

    #[test]
    fn glossary_can_be_pasted_saved_and_reopened_in_settings() -> crate::Result<()> {
        let (_temp, mut app) = sample_app()?;
        app.handle_event(key(KeyCode::Char('S')));
        app.handle_event(key(KeyCode::Tab));
        app.handle_event(key(KeyCode::Tab));
        app.handle_event(Event::Paste("Sotes\nOG 이미지".into()));
        app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)));
        app.handle_event(key(KeyCode::Esc));
        app.handle_event(key(KeyCode::Char('S')));
        let Some(Modal::Settings(settings)) = &app.modal else { panic!("expected settings") };
        assert_eq!(settings.glossary_editor.text(), "Sotes\nOG 이미지");
        Ok(())
    }

    #[test]
    fn renders_korean_meetings_and_modals_without_panics() -> crate::Result<()> {
        let (_temp, mut app) = sample_app()?;
        for (w, h) in [(80, 24), (130, 40)] {
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend)?;
            terminal.draw(|frame| draw(frame, &mut app))?;

            app.modal = Some(Modal::Help);
            terminal.draw(|frame| draw(frame, &mut app))?;

            app.modal = None;
            app.handle_event(key(KeyCode::Char('p')));
            terminal.draw(|frame| draw(frame, &mut app))?;

            app.modal = None;
            app.handle_event(Event::Key(KeyEvent::new(
                KeyCode::Char('S'),
                KeyModifiers::SHIFT,
            )));
            terminal.draw(|frame| draw(frame, &mut app))?;
            app.modal = None;
        }
        Ok(())
    }

    #[test]
    fn retranscribe_existing_transcript_requires_confirmation_and_preserves_on_error(
    ) -> crate::Result<()> {
        let (_temp, mut app) = sample_app()?;
        let mut terminal = Terminal::new(TestBackend::new(80, 24))?;
        let original = app.selected_meeting().unwrap().segments[0].text.clone();
        app.handle_event(key(KeyCode::Char('P')));
        assert!(matches!(app.modal, Some(Modal::ConfirmRetranscribe { .. })));
        app.handle_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        terminal.draw(|frame| draw(frame, &mut app))?;
        let (rect, _) = app
            .regions
            .buttons
            .iter()
            .find(|(_, action)| *action == UiAction::Retranscribe)
            .unwrap();
        app.handle_event(mouse(
            MouseEventKind::Down(MouseButton::Left),
            rect.x,
            rect.y,
        ));
        assert!(matches!(app.modal, Some(Modal::ConfirmRetranscribe { .. })));
        terminal.draw(|frame| draw(frame, &mut app))?;
        let (rect, _) = app
            .regions
            .modal_hits
            .iter()
            .find(|(_, hit)| *hit == ModalClick::ConfirmPrimary)
            .unwrap();
        app.handle_event(mouse(
            MouseEventKind::Down(MouseButton::Left),
            rect.x,
            rect.y,
        ));
        assert!(app.modal.is_none());
        assert!(app.toast.as_ref().is_some_and(|(_, error, _)| *error));
        assert_eq!(app.selected_meeting().unwrap().segments[0].text, original);
        Ok(())
    }

    #[test]
    fn glossary_bypass_is_optional_and_works_by_number_or_click() -> crate::Result<()> {
        let (_temp, mut app) = sample_app()?;
        let mut terminal = Terminal::new(TestBackend::new(36, 20))?;
        let toggle = ModalClick::RetranscribeWithoutGlossary;
        app.handle_event(key(KeyCode::Char('P')));
        terminal.draw(|frame| draw(frame, &mut app))?;
        assert!(!app.regions.modal_hits.iter().any(|(_, hit)| *hit == toggle));
        app.handle_event(key(KeyCode::Char('2')));
        assert!(matches!(app.modal, Some(Modal::ConfirmRetranscribe { .. })));
        app.handle_event(key(KeyCode::Esc));

        app.workspace.set_glossary(vec!["나래팀".into()])?;
        for click in [false, true] {
            app.handle_event(key(KeyCode::Char('P')));
            terminal.draw(|frame| draw(frame, &mut app))?;
            let (button, _) = app
                .regions
                .modal_hits
                .iter()
                .find(|(_, hit)| *hit == toggle)
                .unwrap();
            let event = if click {
                mouse(MouseEventKind::Down(MouseButton::Left), button.x, button.y)
            } else {
                key(KeyCode::Char('2'))
            };
            app.handle_event(event);
            assert!(app.modal.is_none());
            // No model is installed in this workspace. Each input reached the queue check.
            assert!(app
                .toast
                .as_ref()
                .is_some_and(|(message, error, _)| *error && message.contains("Whisper")));
        }
        Ok(())
    }

    #[test]
    fn shift_p_retries_empty_ready_results_and_explains_busy_meetings() -> crate::Result<()> {
        let (_temp, mut app) = sample_app()?;
        app.overview.meetings[0].segments.clear();
        app.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char('p'),
            KeyModifiers::SHIFT,
        )));
        assert!(matches!(app.modal, Some(Modal::ConfirmRetranscribe { .. })));
        app.handle_event(key(KeyCode::Esc));
        for status in ["queued", "transcribing"] {
            app.overview.meetings[0].status = status.into();
            app.handle_event(key(KeyCode::Char('P')));
            assert!(app.modal.is_none());
            assert!(app
                .toast
                .as_ref()
                .is_some_and(|(msg, _, _)| msg.contains("전사 대기")));
        }
        Ok(())
    }

    #[test]
    fn saved_recording_can_be_deferred_then_transcribed_from_its_action() -> crate::Result<()> {
        let temp = tempfile::tempdir()?;
        let workspace = Workspace::open(RuntimeConfig::for_test(temp.path().to_owned()))?;
        let meeting = workspace.store.create_recording("녹음")?;
        workspace.store.finish_recording(&meeting.id, 12.0)?;
        let mut app = AppState::new(workspace)?;
        app.modal = Some(Modal::TranscribeRecording { meeting_id: meeting.id });
        let mut terminal = Terminal::new(TestBackend::new(80, 24))?;
        terminal.draw(|frame| draw(frame, &mut app))?;
        assert!(app.regions.modal_hits.iter().any(|(_, hit)| *hit == ModalClick::ConfirmPrimary));
        app.handle_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert_eq!(app.selected_meeting().unwrap().status, "waiting");
        terminal.draw(|frame| draw(frame, &mut app))?;
        let (rect, _) = app.regions.buttons.iter().find(|(_, action)| *action == UiAction::RetryOrStart).unwrap();
        app.handle_event(mouse(MouseEventKind::Down(MouseButton::Left), rect.x, rect.y));
        // The selected action reached the queue's model check.
        assert!(app.toast.as_ref().is_some_and(|(msg, error, _)| *error && msg.contains("Whisper")));
        Ok(())
    }

    #[test]
    fn mouse_click_on_action_buttons_and_settings_works() -> crate::Result<()> {
        let (_temp, mut app) = sample_app()?;
        let backend = TestBackend::new(130, 40);
        let mut terminal = Terminal::new(backend)?;
        terminal.draw(|frame| draw(frame, &mut app))?;

        let note_btn = app
            .regions
            .buttons
            .iter()
            .find(|(_, act)| *act == UiAction::OpenNote)
            .map(|(r, _)| *r)
            .expect("OpenNote button rendered");
        app.handle_event(mouse(
            MouseEventKind::Down(MouseButton::Left),
            note_btn.x,
            note_btn.y,
        ));
        assert!(matches!(app.modal, Some(Modal::MeetingNote(_))));

        app.modal = None;
        terminal.draw(|frame| draw(frame, &mut app))?;

        let settings_btn = app
            .regions
            .buttons
            .iter()
            .find(|(_, act)| *act == UiAction::OpenSettings)
            .map(|(r, _)| *r)
            .expect("OpenSettings button rendered");
        app.handle_event(mouse(
            MouseEventKind::Down(MouseButton::Left),
            settings_btn.x,
            settings_btn.y,
        ));
        assert!(matches!(app.modal, Some(Modal::Settings(_))));

        terminal.draw(|frame| draw(frame, &mut app))?;
        let en_btn = app
            .regions
            .modal_hits
            .iter()
            .find(|(_, hit)| *hit == ModalClick::SettingsLanguage(2))
            .map(|(r, _)| *r)
            .expect("SettingsLanguage(2) hit rendered");
        app.handle_event(mouse(
            MouseEventKind::Down(MouseButton::Left),
            en_btn.x,
            en_btn.y,
        ));
        assert_eq!(app.overview.language, "en");

        let modal_rect = app.regions.modal_rect;
        let out_col = if modal_rect.x > 0 { 0 } else { 129 };
        app.handle_event(mouse(MouseEventKind::Down(MouseButton::Left), out_col, 0));
        assert!(app.modal.is_none());
        Ok(())
    }

    #[test]
    fn dragging_divider_and_keyboard_shortcuts_resize_and_toggle_sidebar() -> crate::Result<()> {
        let (_temp, mut app) = sample_app()?;
        let backend = TestBackend::new(130, 40);
        let mut terminal = Terminal::new(backend)?;
        terminal.draw(|frame| draw(frame, &mut app))?;

        let div = app.regions.divider;
        assert!(div.width > 0);
        app.handle_event(mouse(
            MouseEventKind::Down(MouseButton::Left),
            div.x + 1,
            div.y + 1,
        ));
        assert!(app.dragging_divider);
        app.handle_event(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            50,
            div.y + 1,
        ));
        app.handle_event(mouse(
            MouseEventKind::Up(MouseButton::Left),
            50,
            div.y + 1,
        ));
        assert_eq!(app.sidebar_width, Some(50));
        assert!(!app.dragging_divider);

        terminal.draw(|frame| draw(frame, &mut app))?;
        let div2 = app.regions.divider;
        let click_x = div2.x + div2.width / 2;
        let click_y = div2.y + 1;
        app.handle_event(mouse(
            MouseEventKind::Down(MouseButton::Left),
            click_x,
            click_y,
        ));
        app.handle_event(mouse(
            MouseEventKind::Up(MouseButton::Left),
            click_x,
            click_y,
        ));
        app.handle_event(mouse(
            MouseEventKind::Down(MouseButton::Left),
            click_x,
            click_y,
        ));
        app.handle_event(mouse(
            MouseEventKind::Up(MouseButton::Left),
            click_x,
            click_y,
        ));
        assert!(app.sidebar_width.is_none());

        let base = app.resolved_sidebar_width(130);
        app.handle_event(key(KeyCode::Char(']')));
        let widened = app.sidebar_width.expect("width set after ]");
        assert!(widened > base);

        app.handle_event(key(KeyCode::Char('[')));
        let shrunk = app.sidebar_width.expect("width set after [");
        assert!(shrunk < widened);

        app.handle_event(key(KeyCode::Char('=')));
        assert!(app.sidebar_width.is_none());

        app.handle_event(key(KeyCode::Char('\\')));
        assert!(app.sidebar_collapsed);
        terminal.draw(|frame| draw(frame, &mut app))?;
        assert_eq!(app.regions.sidebar_area.width, 0);

        app.handle_event(key(KeyCode::Char('\\')));
        assert!(!app.sidebar_collapsed);
        Ok(())
    }

    #[test]
    fn right_click_opens_context_menu_and_executes_selected_item() -> crate::Result<()> {
        let (_temp, mut app) = sample_app()?;
        let backend = TestBackend::new(130, 40);
        let mut terminal = Terminal::new(backend)?;
        terminal.draw(|frame| draw(frame, &mut app))?;

        let row_y = app
            .regions
            .meeting_rows
            .first()
            .map(|(y, _)| *y)
            .expect("first meeting row rendered");
        let row_x = app.regions.sidebar_area.x + 2;

        app.handle_event(mouse(MouseEventKind::Down(MouseButton::Right), row_x, row_y));
        assert!(app.context_menu.is_some());

        terminal.draw(|frame| draw(frame, &mut app))?;
        let (popup, edit_y) = {
            let menu = app.context_menu.as_ref().expect("context menu open");
            let idx = menu
                .items
                .iter()
                .position(|item| item.action == UiAction::EditTitle)
                .expect("EditTitle in meeting context menu");
            let y = menu
                .item_rows
                .iter()
                .find(|&&(_, i)| i == idx)
                .map(|&(y, _)| y)
                .expect("EditTitle row rendered");
            (menu.popup_rect, y)
        };

        app.handle_event(mouse(
            MouseEventKind::Down(MouseButton::Left),
            popup.x + 2,
            edit_y,
        ));
        assert!(app.context_menu.is_none());
        assert!(matches!(app.modal, Some(Modal::EditTitle { .. })));

        app.modal = None;
        terminal.draw(|frame| draw(frame, &mut app))?;
        app.handle_event(mouse(MouseEventKind::Down(MouseButton::Right), row_x, row_y));
        assert!(app.context_menu.is_some());
        terminal.draw(|frame| draw(frame, &mut app))?;

        let popup2 = app.context_menu.as_ref().unwrap().popup_rect;
        let out_col = if popup2.x + popup2.width < 129 { 129 } else { 0 };
        app.handle_event(mouse(MouseEventKind::Down(MouseButton::Left), out_col, 39));
        assert!(app.context_menu.is_none());
        Ok(())
    }
}
