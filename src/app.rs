use crate::{
    config::{SaveOutcome, SUPPORTED_LANGUAGE_PRESETS},
    diarization,
    editor::{normalize_input_path, LineInput, MultilineEditor},
    player::{AudioPlayer, PlayerSnapshot},
    setup::{self, DoctorReport, SetupOptions},
    store::{
        AccentColor, Meeting, SpeakerChange, SpeakerScope, SpeakerTarget, TitleEdit,
        DEFAULT_SUMMARY_PROMPT,
    },
    transcript::{
        align_transcript_edit, format_copy_transcript, format_summary_copy, group_transcript,
        DisplayTurn,
    },
    tui,
    workspace::{ModelSlot, Overview, Workspace},
    Result,
};
use chrono::Local;
use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, layout::Rect, Terminal};
use std::{
    collections::BTreeMap,
    env, fs, io,
    path::{Path, PathBuf},
    sync::{
        mpsc::{self, Receiver},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Sidebar,
    Detail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsSection {
    Accent,
    Language,
    Prompt,
    Models,
}

#[derive(Clone, Debug)]
pub struct BrowserEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Clone, Debug)]
pub struct FileBrowserState {
    pub dir: PathBuf,
    pub entries: Vec<BrowserEntry>,
    pub selected: usize,
    pub input: LineInput,
    pub focus_input: bool,
    pub extensions: &'static [&'static str],
    pub error: Option<String>,
}

impl FileBrowserState {
    pub fn new(start_dir: PathBuf, extensions: &'static [&'static str]) -> Self {
        let dir = if start_dir.is_dir() {
            start_dir
        } else {
            env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
        };
        let mut state = Self {
            dir: dir.clone(),
            entries: Vec::new(),
            selected: 0,
            input: LineInput::new(dir.display().to_string()),
            focus_input: false,
            extensions,
            error: None,
        };
        state.reload();
        state
    }

    pub fn reload(&mut self) {
        self.entries.clear();
        self.error = None;
        if let Some(parent) = self.dir.parent() {
            self.entries.push(BrowserEntry {
                name: ".. (상위 폴더)".into(),
                path: parent.to_path_buf(),
                is_dir: true,
                size: 0,
            });
        }
        match fs::read_dir(&self.dir) {
            Ok(read_dir) => {
                let mut dirs = Vec::new();
                let mut files = Vec::new();
                for item in read_dir.flatten() {
                    let path = item.path();
                    let Some(name) = item.file_name().to_str().map(str::to_owned) else {
                        continue;
                    };
                    if name.starts_with('.') && !matches!(name.as_str(), ".sotes" | ".local" | ".cache") {
                        continue;
                    }
                    let Ok(meta) = item.metadata() else {
                        continue;
                    };
                    if meta.is_dir() {
                        dirs.push(BrowserEntry {
                            name: format!("{name}/"),
                            path,
                            is_dir: true,
                            size: 0,
                        });
                    } else if has_matching_extension(&path, self.extensions) {
                        files.push(BrowserEntry {
                            name,
                            path,
                            is_dir: false,
                            size: meta.len(),
                        });
                    }
                }
                dirs.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                files.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                self.entries.extend(dirs);
                self.entries.extend(files);
            }
            Err(err) => {
                self.error = Some(format!("폴더를 읽을 수 없습니다: {err}"));
            }
        }
        self.selected = 0;
        self.input.set_text(self.dir.display().to_string());
    }

    pub fn cd(&mut self, dir: PathBuf) {
        if dir.is_dir() {
            self.dir = dir;
            self.reload();
        }
    }
}

#[derive(Clone, Debug)]
pub struct SpeakerModalState {
    pub meeting_id: String,
    pub first_segment: usize,
    pub last_segment: usize,
    pub source: Option<u32>,
    pub speakers: Vec<(u32, String)>,
    pub selected_idx: usize,
    pub scope_idx: usize,
    pub adding: bool,
    pub add_input: LineInput,
    pub renaming: Option<(u32, LineInput)>,
    pub error: Option<String>,
}

impl SpeakerModalState {
    pub fn scope(&self) -> SpeakerScope {
        match self.scope_idx {
            0 => SpeakerScope::Turn,
            1 => SpeakerScope::Following,
            _ => SpeakerScope::All,
        }
    }
}

#[derive(Clone, Debug)]
pub struct TranscriptEditState {
    pub meeting_id: String,
    pub turn: DisplayTurn,
    pub title_input: LineInput,
    pub original_title: String,
    pub body_editor: MultilineEditor,
    pub focus_title: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct NoteModalState {
    pub meeting_id: String,
    pub title: String,
    pub editor: MultilineEditor,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SettingsState {
    pub section: SettingsSection,
    pub accent_idx: usize,
    pub language_idx: usize,
    pub prompt_editor: MultilineEditor,
    pub doctor: Option<DoctorReport>,
    pub feedback: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SetupProgressState {
    pub transfer: Option<String>,
    pub logs: Vec<String>,
    pub running: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub enum Modal {
    Help,
    ImportAudio(FileBrowserState),
    PickModel {
        slot: ModelSlot,
        browser: FileBrowserState,
    },
    NewRecordingTitle(LineInput),
    ConfirmDelete {
        id: String,
        title: String,
        error: Option<String>,
    },
    ConfirmQuitRecording,
    MeetingNote(NoteModalState),
    EditTitle {
        meeting_id: String,
        original: String,
        input: LineInput,
        error: Option<String>,
    },
    EditTranscript(TranscriptEditState),
    SpeakerChange(SpeakerModalState),
    Settings(SettingsState),
    SetupProgress(SetupProgressState),
}

#[derive(Default, Clone)]
pub struct LayoutRegions {
    pub sidebar_list: Rect,
    pub detail_body: Rect,
    pub meeting_rows: Vec<(u16, String)>,
    pub turn_rows: Vec<(u16, u16, usize, f64)>,
}

pub enum SetupEvent {
    Progress(setup::SetupUpdate),
    Done(std::result::Result<Vec<String>, String>),
}

pub struct AppState {
    pub workspace: Arc<Workspace>,
    pub player: AudioPlayer,
    pub overview: Overview,
    pub player_snap: PlayerSnapshot,
    pub focus: Focus,
    pub active_id: Option<String>,
    pub search_query: LineInput,
    pub searching: bool,
    pub sidebar_scroll: usize,
    pub selected_turn_idx: usize,
    pub detail_scroll: usize,
    pub pinned_note: bool,
    pub modal: Option<Modal>,
    pub toast: Option<(String, bool, Instant)>,
    pub should_quit: bool,
    pub last_workspace_rev: u64,
    pub last_player_rev: u64,
    pub regions: LayoutRegions,
    pub setup_rx: Option<Receiver<SetupEvent>>,
}

impl AppState {
    pub fn new(workspace: Arc<Workspace>) -> Result<Self> {
        let player = AudioPlayer::new(Arc::clone(&workspace.config));
        let overview = workspace.overview()?;
        let active_id = overview.meetings.first().map(|m| m.id.clone());
        let last_workspace_rev = workspace.revision();
        let last_player_rev = player.revision();
        Ok(Self {
            workspace,
            player,
            overview,
            player_snap: PlayerSnapshot::default(),
            focus: Focus::Sidebar,
            active_id,
            search_query: LineInput::default(),
            searching: false,
            sidebar_scroll: 0,
            selected_turn_idx: 0,
            detail_scroll: 0,
            pinned_note: false,
            modal: None,
            toast: None,
            should_quit: false,
            last_workspace_rev,
            last_player_rev,
            regions: LayoutRegions::default(),
            setup_rx: None,
        })
    }

    pub fn filtered_meetings(&self) -> Vec<&Meeting> {
        let q = self.search_query.as_str().trim().to_lowercase();
        self.overview
            .meetings
            .iter()
            .filter(|m| q.is_empty() || m.title.to_lowercase().contains(&q))
            .collect()
    }

    pub fn selected_meeting(&self) -> Option<&Meeting> {
        let filtered = self.filtered_meetings();
        if let Some(active) = &self.active_id {
            if let Some(found) = filtered.iter().copied().find(|m| &m.id == active) {
                return Some(found);
            }
        }
        filtered
            .first()
            .copied()
            .or_else(|| self.overview.meetings.first())
    }

    pub fn current_turns(&self, meeting: &Meeting) -> Vec<DisplayTurn> {
        let labels = &meeting.diarization.labels;
        let has_speakers = !meeting.diarization.needs_review && !labels.speakers.is_empty();
        let diarization_busy = matches!(
            meeting.diarization.status.as_deref(),
            Some("queued" | "running")
        );
        let omit_inferred_fillers =
            meeting.status == "ready" && !diarization_busy && !meeting.diarization.needs_review;
        group_transcript(
            &meeting.segments,
            has_speakers.then_some(&labels.assignments),
            omit_inferred_fillers,
            &labels.linked_segments,
        )
    }

    pub fn show_toast(&mut self, msg: impl Into<String>, is_error: bool) {
        self.toast = Some((msg.into(), is_error, Instant::now() + Duration::from_secs(4)));
    }

    pub fn refresh_overview(&mut self) {
        match self.workspace.overview() {
            Ok(overview) => {
                self.overview = overview;
                if let Some(active) = &self.active_id {
                    if !self.overview.meetings.iter().any(|m| &m.id == active) {
                        self.active_id = self.overview.meetings.first().map(|m| m.id.clone());
                        self.selected_turn_idx = 0;
                        self.detail_scroll = 0;
                    }
                } else {
                    self.active_id = self.overview.meetings.first().map(|m| m.id.clone());
                }
            }
            Err(err) => {
                self.show_toast(err.to_string(), true);
            }
        }
    }

    pub fn sync_background_state(&mut self) -> bool {
        let mut dirty = false;

        if let Some(rx) = &self.setup_rx {
            let mut finished = None;
            while let Ok(ev) = rx.try_recv() {
                dirty = true;
                match ev {
                    SetupEvent::Progress(line) => {
                        if let Some(Modal::SetupProgress(state)) = &mut self.modal {
                            match line {
                                setup::SetupUpdate::Stage(message) => {
                                    state.transfer = None;
                                    state.logs.push(message);
                                }
                                setup::SetupUpdate::Transfer(message) => state.transfer = Some(message),
                            }
                        }
                    }
                    SetupEvent::Done(res) => {
                        finished = Some(res);
                    }
                }
            }
            if let Some(res) = finished {
                self.setup_rx = None;
                match res {
                    Ok(messages) => {
                        if let Some(Modal::SetupProgress(state)) = &mut self.modal {
                            state.running = false;
                            for msg in messages {
                                state.logs.push(format!("✓ {msg}"));
                            }
                            state.logs.push("설치가 완료되었습니다. Enter 또는 Esc로 닫으세요.".into());
                        }
                        self.refresh_overview();
                        self.show_toast("엔진·모델 준비가 완료되었습니다.", false);
                    }
                    Err(err) => {
                        if let Some(Modal::SetupProgress(state)) = &mut self.modal {
                            state.running = false;
                            state.error = Some(err.clone());
                        }
                        self.show_toast(err, true);
                    }
                }
            }
        }

        let ws_rev = self.workspace.revision();
        if ws_rev != self.last_workspace_rev {
            self.last_workspace_rev = ws_rev;
            self.refresh_overview();
            dirty = true;
        }

        let player_rev = self.player.revision();
        if player_rev != self.last_player_rev {
            self.last_player_rev = player_rev;
            dirty = true;
        }
        let selected_id = self.selected_meeting().map(|m| m.id.clone());
        let next_snap = self.player.snapshot(selected_id.as_deref());
        if next_snap.playing != self.player_snap.playing
            || (next_snap.position_secs - self.player_snap.position_secs).abs() >= 0.05
            || next_snap.error != self.player_snap.error
            || next_snap.meeting_id != self.player_snap.meeting_id
        {
            self.player_snap = next_snap;
            dirty = true;
        }

        if let Some((_, _, expires)) = self.toast {
            if Instant::now() >= expires {
                self.toast = None;
                dirty = true;
            }
        }
        dirty
    }

    pub fn handle_event(&mut self, ev: Event) {
        match ev {
            Event::Key(key) if key.kind == KeyEventKind::Press => self.handle_key(key),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            Event::Paste(text) => self.handle_paste(&text),
            Event::Resize(_, _) => {}
            _ => {}
        }
    }

    fn handle_paste(&mut self, text: &str) {
        if let Some(modal) = &mut self.modal {
            match modal {
                Modal::ImportAudio(browser) | Modal::PickModel { browser, .. } => {
                    browser.focus_input = true;
                    browser.input.insert_str(text);
                }
                Modal::NewRecordingTitle(input) | Modal::EditTitle { input, .. } => {
                    input.insert_str(text);
                }
                Modal::MeetingNote(note) => {
                    note.editor.insert_str(text);
                }
                Modal::EditTranscript(edit) => {
                    if edit.focus_title {
                        edit.title_input.insert_str(text);
                    } else {
                        edit.body_editor.insert_str(text);
                    }
                }
                Modal::SpeakerChange(spk) => {
                    if let Some((_, input)) = &mut spk.renaming {
                        input.insert_str(text);
                    } else if spk.adding {
                        spk.add_input.insert_str(text);
                    }
                }
                Modal::Settings(settings) if settings.section == SettingsSection::Prompt => {
                    settings.prompt_editor.insert_str(text);
                }
                _ => {}
            }
            return;
        }

        if self.searching {
            self.search_query.insert_str(text);
            return;
        }

        let path = normalize_input_path(text);
        if path.is_file() && is_supported_audio(&path) {
            self.import_file_path(&path);
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) {
        if self.modal.is_some() {
            return;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let col = mouse.column;
                let row = mouse.row;
                if rect_contains(self.regions.sidebar_list, col, row) {
                    self.focus = Focus::Sidebar;
                    if let Some((_, id)) = self
                        .regions
                        .meeting_rows
                        .iter()
                        .find(|(y, _)| *y == row)
                        .cloned()
                    {
                        self.select_meeting(id);
                    }
                } else if rect_contains(self.regions.detail_body, col, row) {
                    self.focus = Focus::Detail;
                    if let Some((_, _, turn_idx, start_secs)) = self
                        .regions
                        .turn_rows
                        .iter()
                        .find(|(y0, y1, _, _)| row >= *y0 && row <= *y1)
                        .copied()
                    {
                        let already_selected = self.selected_turn_idx == turn_idx;
                        self.selected_turn_idx = turn_idx;
                        if already_selected {
                            self.play_at_seconds(start_secs);
                        }
                    }
                }
            }
            MouseEventKind::ScrollUp => {
                if rect_contains(self.regions.sidebar_list, mouse.column, mouse.row) {
                    self.move_meeting_selection(-1);
                } else if rect_contains(self.regions.detail_body, mouse.column, mouse.row) {
                    self.detail_scroll = self.detail_scroll.saturating_sub(3);
                }
            }
            MouseEventKind::ScrollDown => {
                if rect_contains(self.regions.sidebar_list, mouse.column, mouse.row) {
                    self.move_meeting_selection(1);
                } else if rect_contains(self.regions.detail_body, mouse.column, mouse.row) {
                    self.detail_scroll = self.detail_scroll.saturating_add(3);
                }
            }
            _ => {}
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.request_quit();
            return;
        }

        if self.modal.is_some() {
            self.handle_modal_key(key);
            return;
        }

        if self.searching {
            match key.code {
                KeyCode::Esc => {
                    self.search_query.clear();
                    self.searching = false;
                }
                KeyCode::Enter => {
                    self.searching = false;
                    self.focus = Focus::Sidebar;
                }
                _ => {
                    if self.search_query.handle_key(key) {
                        self.selected_turn_idx = 0;
                        self.detail_scroll = 0;
                    }
                }
            }
            return;
        }

        match key.code {
            KeyCode::Char('q') => self.request_quit(),
            KeyCode::Char('?') | KeyCode::F(1) => self.modal = Some(Modal::Help),
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = match self.focus {
                    Focus::Sidebar => Focus::Detail,
                    Focus::Detail => Focus::Sidebar,
                };
            }
            KeyCode::Char('/') => {
                self.searching = true;
                self.focus = Focus::Sidebar;
            }
            KeyCode::Char('i') => {
                let start = default_browse_dir();
                self.modal = Some(Modal::ImportAudio(FileBrowserState::new(
                    start,
                    AUDIO_EXTENSIONS,
                )));
            }
            KeyCode::Char('r') => self.toggle_recording_quick(),
            KeyCode::Char('N') => {
                if self.overview.recording_status == "idle" {
                    self.modal = Some(Modal::NewRecordingTitle(LineInput::new(default_recording_title())));
                } else {
                    self.toggle_recording_quick();
                }
            }
            KeyCode::Char('S') => self.open_settings(),
            KeyCode::Char('m') => {
                let start = self.default_model_browse_dir();
                self.modal = Some(Modal::PickModel {
                    slot: ModelSlot::Whisper,
                    browser: FileBrowserState::new(start, ModelSlot::Whisper.extensions()),
                });
            }
            KeyCode::Char('D') => {
                self.start_background_setup(SetupOptions::default());
            }
            KeyCode::Char(' ') => self.toggle_playback(),
            KeyCode::Char(',') | KeyCode::Left => {
                if self.overview.recording_status != "recording" {
                    self.player.seek_relative(-10.0);
                }
            }
            KeyCode::Char('.') | KeyCode::Right => {
                if self.overview.recording_status != "recording" {
                    self.player.seek_relative(10.0);
                }
            }
            KeyCode::Char('c') => self.copy_transcript(),
            KeyCode::Char('y') => self.copy_summary(),
            KeyCode::Char('Y') => self.copy_audio_file(),
            KeyCode::Char('n') => self.open_note_modal(),
            KeyCode::Char('t') => self.open_title_edit_modal(),
            KeyCode::Char('e') => self.open_transcript_edit_modal(),
            KeyCode::Char('p') => self.open_speaker_modal(),
            KeyCode::Char('a') => self.retry_speakers(),
            KeyCode::Char('R') | KeyCode::Char('P') => self.retry_or_start_selected(),
            KeyCode::Char('d')
                if self.focus == Focus::Detail
                    && key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                self.detail_scroll = self.detail_scroll.saturating_add(10);
            }
            KeyCode::Char('d') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.open_delete_modal();
            }
            KeyCode::Delete | KeyCode::Backspace if self.focus == Focus::Sidebar => {
                self.open_delete_modal();
            }
            KeyCode::Char('h') if self.focus == Focus::Detail => {
                self.focus = Focus::Sidebar;
            }
            KeyCode::Char('l') if self.focus == Focus::Sidebar => {
                self.focus = Focus::Detail;
            }
            KeyCode::Char('j') | KeyCode::Down => match self.focus {
                Focus::Sidebar => self.move_meeting_selection(1),
                Focus::Detail => self.move_turn_selection(1),
            },
            KeyCode::Char('k') | KeyCode::Up => match self.focus {
                Focus::Sidebar => self.move_meeting_selection(-1),
                Focus::Detail => self.move_turn_selection(-1),
            },
            KeyCode::Char('g') if self.focus == Focus::Detail => {
                self.selected_turn_idx = 0;
                self.detail_scroll = 0;
            }
            KeyCode::Char('G') if self.focus == Focus::Detail => {
                if let Some(meeting) = self.selected_meeting().cloned() {
                    let count = self.current_turns(&meeting).len();
                    if count > 0 {
                        self.selected_turn_idx = count - 1;
                    }
                }
            }
            KeyCode::Char('u')
                if self.focus == Focus::Detail
                    && key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                self.detail_scroll = self.detail_scroll.saturating_sub(10);
            }
            KeyCode::PageUp => self.detail_scroll = self.detail_scroll.saturating_sub(10),
            KeyCode::PageDown => self.detail_scroll = self.detail_scroll.saturating_add(10),
            KeyCode::Enter => match self.focus {
                Focus::Sidebar => self.focus = Focus::Detail,
                Focus::Detail => self.play_selected_turn(),
            },
            _ => {}
        }
    }

    fn handle_modal_key(&mut self, key: KeyEvent) {
        let Some(mut modal) = self.modal.take() else {
            return;
        };
        let mut keep = true;
        match &mut modal {
            Modal::Help => match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') | KeyCode::Char('?') => {
                    keep = false;
                }
                _ => {}
            },
            Modal::ConfirmQuitRecording => match key.code {
                KeyCode::Char('s') | KeyCode::Enter => {
                    match self.workspace.stop_recording() {
                        Ok(_) => {
                            self.should_quit = true;
                            keep = false;
                        }
                        Err(err) => {
                            self.show_toast(err.to_string(), true);
                            keep = false;
                        }
                    }
                }
                KeyCode::Char('x') => {
                    let _ = self.workspace.cancel_active_recording();
                    self.should_quit = true;
                    keep = false;
                }
                KeyCode::Esc | KeyCode::Char('c') => keep = false,
                _ => {}
            },
            Modal::ConfirmDelete { id, error, .. } => match key.code {
                KeyCode::Esc | KeyCode::Char('n') => keep = false,
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('d') => {
                    self.player.stop_if_meeting(id);
                    match self.workspace.delete_meeting(id) {
                        Ok(()) => {
                            self.refresh_overview();
                            self.show_toast("회의를 삭제했습니다.", false);
                            keep = false;
                        }
                        Err(err) => {
                            *error = Some(err.to_string());
                        }
                    }
                }
                _ => {}
            },
            Modal::NewRecordingTitle(input) => match key.code {
                KeyCode::Esc => keep = false,
                KeyCode::Enter => {
                    let title = input.as_str().trim().to_owned();
                    keep = false;
                    self.start_recording_with_title(&title);
                }
                _ => {
                    input.handle_key(key);
                }
            },
            Modal::EditTitle {
                meeting_id,
                original,
                input,
                error,
            } => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                match key.code {
                    KeyCode::Esc => keep = false,
                    KeyCode::Enter | KeyCode::Char('s') if key.code == KeyCode::Enter || ctrl => {
                        let text = input.as_str().trim().to_owned();
                        if text.is_empty() {
                            *error = Some("회의 제목을 입력해 주세요.".into());
                        } else if text == *original {
                            keep = false;
                        } else {
                            match self.workspace.edit_transcript(
                                meeting_id,
                                Vec::new(),
                                Some(TitleEdit {
                                    original: original.clone(),
                                    text,
                                }),
                            ) {
                                Ok(()) => {
                                    self.refresh_overview();
                                    self.show_toast("제목을 저장했습니다.", false);
                                    keep = false;
                                }
                                Err(err) => *error = Some(err.to_string()),
                            }
                        }
                    }
                    _ => {
                        *error = None;
                        input.handle_key(key);
                    }
                }
            }
            Modal::ImportAudio(browser) => {
                let imported = handle_file_browser_key(browser, key);
                match imported {
                    BrowserAction::Cancel => keep = false,
                    BrowserAction::Picked(path) => {
                        if path.is_file() {
                            keep = false;
                            self.import_file_path(&path);
                        } else {
                            browser.error = Some("오디오 파일(.m4a, .mp3, .wav)을 선택해 주세요.".into());
                        }
                    }
                    BrowserAction::None => {}
                }
            }
            Modal::PickModel { slot, browser } => {
                let chosen_slot = *slot;
                match handle_file_browser_key(browser, key) {
                    BrowserAction::Cancel => keep = false,
                    BrowserAction::Picked(path) => {
                        match self.workspace.set_model_path(chosen_slot, Some(path.clone())) {
                            Ok(outcome) => {
                                self.refresh_overview();
                                let msg = format_save_feedback(
                                    &format!("{} 경로 설정: {}", chosen_slot.label(), path.display()),
                                    outcome,
                                );
                                self.show_toast(msg, false);
                                keep = false;
                            }
                            Err(err) => browser.error = Some(err.to_string()),
                        }
                    }
                    BrowserAction::None => {}
                }
            }
            Modal::MeetingNote(note) => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                match key.code {
                    KeyCode::Char('p') if ctrl => {
                        self.pinned_note = !self.pinned_note;
                    }
                    KeyCode::Char('s') if ctrl => {
                        let text = note.editor.text();
                        match self.workspace.save_meeting_note(&note.meeting_id, &text) {
                            Ok(()) => {
                                self.refresh_overview();
                                self.show_toast("메모를 저장했습니다.", false);
                                keep = false;
                            }
                            Err(err) => note.error = Some(err.to_string()),
                        }
                    }
                    KeyCode::Esc => {
                        let text = note.editor.text();
                        match self.workspace.save_meeting_note(&note.meeting_id, &text) {
                            Ok(()) => {
                                self.refresh_overview();
                                keep = false;
                            }
                            Err(err) => note.error = Some(err.to_string()),
                        }
                    }
                    _ => {
                        note.error = None;
                        note.editor.handle_key(key);
                    }
                }
            }
            Modal::EditTranscript(edit) => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                match key.code {
                    KeyCode::Esc => keep = false,
                    KeyCode::Tab | KeyCode::BackTab => {
                        edit.focus_title = !edit.focus_title;
                    }
                    KeyCode::Char('s') if ctrl => {
                        let title_trimmed = edit.title_input.as_str().trim().to_owned();
                        let body_trimmed = edit.body_editor.text().trim().to_owned();
                        if title_trimmed.is_empty() {
                            edit.error = Some("회의 제목을 입력해 주세요.".into());
                        } else if body_trimmed.is_empty() {
                            edit.error = Some("구간 전체를 비울 수 없습니다.".into());
                        } else {
                            let title_edit = (title_trimmed != edit.original_title).then(|| TitleEdit {
                                original: edit.original_title.clone(),
                                text: title_trimmed,
                            });
                            let blocks = if edit.body_editor.text().trim() == edit.turn.joined_text().trim() {
                                Vec::new()
                            } else {
                                vec![align_transcript_edit(&edit.turn, &edit.body_editor.text())]
                            };
                            if blocks.is_empty() && title_edit.is_none() {
                                keep = false;
                            } else {
                                match self.workspace.edit_transcript(
                                    &edit.meeting_id,
                                    blocks,
                                    title_edit,
                                ) {
                                    Ok(()) => {
                                        self.refresh_overview();
                                        self.show_toast("전사문을 저장했습니다.", false);
                                        keep = false;
                                    }
                                    Err(err) => edit.error = Some(err.to_string()),
                                }
                            }
                        }
                    }
                    _ => {
                        edit.error = None;
                        if edit.focus_title {
                            edit.title_input.handle_key(key);
                        } else {
                            edit.body_editor.handle_key(key);
                        }
                    }
                }
            }
            Modal::SpeakerChange(spk) => {
                if let Some((speaker_id, mut rename_input)) = spk.renaming.take() {
                    match key.code {
                        KeyCode::Esc => {}
                        KeyCode::Enter => {
                            let new_name = rename_input.as_str().trim().to_owned();
                            if new_name.is_empty() {
                                spk.error = Some("참여자 이름을 입력해 주세요.".into());
                                spk.renaming = Some((speaker_id, rename_input));
                            } else {
                                let names = BTreeMap::from([(speaker_id, new_name.clone())]);
                                match self.workspace.rename_speakers(&spk.meeting_id, names) {
                                    Ok(()) => {
                                        if let Some((_, label)) =
                                            spk.speakers.iter_mut().find(|(id, _)| *id == speaker_id)
                                        {
                                            *label = new_name;
                                        }
                                        self.refresh_overview();
                                        self.show_toast("참여자 이름을 변경했습니다.", false);
                                    }
                                    Err(err) => {
                                        spk.error = Some(err.to_string());
                                        spk.renaming = Some((speaker_id, rename_input));
                                    }
                                }
                            }
                        }
                        _ => {
                            rename_input.handle_key(key);
                            spk.renaming = Some((speaker_id, rename_input));
                        }
                    }
                } else if spk.adding {
                    match key.code {
                        KeyCode::Esc => {
                            spk.adding = false;
                            spk.add_input.clear();
                            spk.error = None;
                        }
                        KeyCode::Tab => {
                            spk.scope_idx = (spk.scope_idx + 1) % 3;
                        }
                        KeyCode::Enter => {
                            let name = spk.add_input.as_str().trim().to_owned();
                            if name.is_empty() {
                                spk.error = Some("새 참여자 이름을 입력해 주세요.".into());
                            } else {
                                let change = SpeakerChange {
                                    first_segment: spk.first_segment,
                                    last_segment: spk.last_segment,
                                    source: spk.source,
                                    scope: spk.scope(),
                                    target: SpeakerTarget::New { name },
                                };
                                match self.workspace.assign_speaker(&spk.meeting_id, change) {
                                    Ok(()) => {
                                        self.refresh_overview();
                                        self.show_toast("참여자를 변경했습니다.", false);
                                        keep = false;
                                    }
                                    Err(err) => spk.error = Some(err.to_string()),
                                }
                            }
                        }
                        _ => {
                            spk.error = None;
                            spk.add_input.handle_key(key);
                        }
                    }
                } else {
                    let max_idx = spk.speakers.len();
                    match key.code {
                        KeyCode::Esc => keep = false,
                        KeyCode::Char('j') | KeyCode::Down => {
                            spk.selected_idx = (spk.selected_idx + 1).min(max_idx);
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            spk.selected_idx = spk.selected_idx.saturating_sub(1);
                        }
                        KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                            spk.scope_idx = (spk.scope_idx + 1) % 3;
                        }
                        KeyCode::Left | KeyCode::Char('h') => {
                            spk.scope_idx = (spk.scope_idx + 2) % 3;
                        }
                        KeyCode::Char('1') => spk.scope_idx = 0,
                        KeyCode::Char('2') => spk.scope_idx = 1,
                        KeyCode::Char('3') => spk.scope_idx = 2,
                        KeyCode::Char('a') => {
                            spk.selected_idx = spk.speakers.len();
                            spk.adding = true;
                            spk.error = None;
                        }
                        KeyCode::Char('r') => {
                            if let Some((id, name)) = spk.speakers.get(spk.selected_idx) {
                                spk.renaming = Some((*id, LineInput::new(name.clone())));
                                spk.error = None;
                            }
                        }
                        KeyCode::Enter => {
                            if spk.selected_idx >= spk.speakers.len() {
                                spk.adding = true;
                                spk.error = None;
                            } else {
                                let (target_id, _) = spk.speakers[spk.selected_idx];
                                if Some(target_id) == spk.source {
                                    keep = false;
                                } else {
                                    let change = SpeakerChange {
                                        first_segment: spk.first_segment,
                                        last_segment: spk.last_segment,
                                        source: spk.source,
                                        scope: spk.scope(),
                                        target: SpeakerTarget::Existing { id: target_id },
                                    };
                                    match self.workspace.assign_speaker(&spk.meeting_id, change) {
                                        Ok(()) => {
                                            self.refresh_overview();
                                            self.show_toast("참여자를 변경했습니다.", false);
                                            keep = false;
                                        }
                                        Err(err) => spk.error = Some(err.to_string()),
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            Modal::Settings(settings) => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                match key.code {
                    KeyCode::Esc => keep = false,
                    KeyCode::Tab => {
                        settings.section = match settings.section {
                            SettingsSection::Accent => SettingsSection::Language,
                            SettingsSection::Language => SettingsSection::Prompt,
                            SettingsSection::Prompt => SettingsSection::Models,
                            SettingsSection::Models => SettingsSection::Accent,
                        };
                    }
                    KeyCode::BackTab => {
                        settings.section = match settings.section {
                            SettingsSection::Accent => SettingsSection::Models,
                            SettingsSection::Language => SettingsSection::Accent,
                            SettingsSection::Prompt => SettingsSection::Language,
                            SettingsSection::Models => SettingsSection::Prompt,
                        };
                    }
                    _ => match settings.section {
                        SettingsSection::Accent => match key.code {
                            KeyCode::Left | KeyCode::Char('h') => {
                                settings.accent_idx = (settings.accent_idx + AccentColor::ALL.len() - 1)
                                    % AccentColor::ALL.len();
                                let color = AccentColor::ALL[settings.accent_idx];
                                match self.workspace.set_accent(color) {
                                    Ok(outcome) => {
                                        self.refresh_overview();
                                        settings.feedback = Some(format_save_feedback(
                                            &format!("테마: {}", color.label()),
                                            outcome,
                                        ));
                                        settings.error = None;
                                    }
                                    Err(err) => settings.error = Some(err.to_string()),
                                }
                            }
                            KeyCode::Right | KeyCode::Char('l') => {
                                settings.accent_idx = (settings.accent_idx + 1) % AccentColor::ALL.len();
                                let color = AccentColor::ALL[settings.accent_idx];
                                match self.workspace.set_accent(color) {
                                    Ok(outcome) => {
                                        self.refresh_overview();
                                        settings.feedback = Some(format_save_feedback(
                                            &format!("테마: {}", color.label()),
                                            outcome,
                                        ));
                                        settings.error = None;
                                    }
                                    Err(err) => settings.error = Some(err.to_string()),
                                }
                            }
                            KeyCode::Char('j') | KeyCode::Down => {
                                settings.section = SettingsSection::Language;
                            }
                            _ => {}
                        },
                        SettingsSection::Language => match key.code {
                            KeyCode::Left | KeyCode::Char('h') => {
                                settings.language_idx =
                                    (settings.language_idx + SUPPORTED_LANGUAGE_PRESETS.len() - 1)
                                        % SUPPORTED_LANGUAGE_PRESETS.len();
                                let (code, label) = SUPPORTED_LANGUAGE_PRESETS[settings.language_idx];
                                match self.workspace.set_language(code) {
                                    Ok(outcome) => {
                                        self.refresh_overview();
                                        settings.doctor =
                                            setup::collect_doctor_report(&self.workspace).ok();
                                        settings.feedback = Some(format_save_feedback(
                                            &format!("전사 언어: {label} ({code})"),
                                            outcome,
                                        ));
                                        settings.error = None;
                                    }
                                    Err(err) => settings.error = Some(err.to_string()),
                                }
                            }
                            KeyCode::Right | KeyCode::Char('l') => {
                                settings.language_idx =
                                    (settings.language_idx + 1) % SUPPORTED_LANGUAGE_PRESETS.len();
                                let (code, label) = SUPPORTED_LANGUAGE_PRESETS[settings.language_idx];
                                match self.workspace.set_language(code) {
                                    Ok(outcome) => {
                                        self.refresh_overview();
                                        settings.doctor =
                                            setup::collect_doctor_report(&self.workspace).ok();
                                        settings.feedback = Some(format_save_feedback(
                                            &format!("전사 언어: {label} ({code})"),
                                            outcome,
                                        ));
                                        settings.error = None;
                                    }
                                    Err(err) => settings.error = Some(err.to_string()),
                                }
                            }
                            KeyCode::Char('k') | KeyCode::Up => {
                                settings.section = SettingsSection::Accent;
                            }
                            KeyCode::Char('j') | KeyCode::Down => {
                                settings.section = SettingsSection::Prompt;
                            }
                            _ => {}
                        },
                        SettingsSection::Prompt => match key.code {
                            KeyCode::Char('s') if ctrl => {
                                let text = settings.prompt_editor.text();
                                match self.workspace.set_summary_prompt(&text) {
                                    Ok(outcome) => {
                                        self.refresh_overview();
                                        settings.feedback = Some(format_save_feedback(
                                            "요약 프롬프트를 저장했습니다.",
                                            outcome,
                                        ));
                                        settings.error = None;
                                    }
                                    Err(err) => settings.error = Some(err.to_string()),
                                }
                            }
                            KeyCode::Char('d') if ctrl => {
                                settings.prompt_editor = MultilineEditor::new(DEFAULT_SUMMARY_PROMPT);
                                settings.prompt_editor.move_cursor_to_start();
                                match self.workspace.set_summary_prompt(DEFAULT_SUMMARY_PROMPT) {
                                    Ok(outcome) => {
                                        self.refresh_overview();
                                        settings.feedback = Some(format_save_feedback(
                                            "기본 문구로 복원했습니다.",
                                            outcome,
                                        ));
                                        settings.error = None;
                                    }
                                    Err(err) => settings.error = Some(err.to_string()),
                                }
                            }
                            _ => {
                                settings.error = None;
                                settings.feedback = None;
                                settings.prompt_editor.handle_key(key);
                            }
                        },
                        SettingsSection::Models => match key.code {
                            KeyCode::Char('w') => {
                                let start = self.default_model_browse_dir();
                                modal = Modal::PickModel {
                                    slot: ModelSlot::Whisper,
                                    browser: FileBrowserState::new(
                                        start,
                                        ModelSlot::Whisper.extensions(),
                                    ),
                                };
                            }
                            KeyCode::Char('g') => {
                                let start = self.default_model_browse_dir();
                                modal = Modal::PickModel {
                                    slot: ModelSlot::Segmentation,
                                    browser: FileBrowserState::new(
                                        start,
                                        ModelSlot::Segmentation.extensions(),
                                    ),
                                };
                            }
                            KeyCode::Char('b') => {
                                let start = self.default_model_browse_dir();
                                modal = Modal::PickModel {
                                    slot: ModelSlot::Embedding,
                                    browser: FileBrowserState::new(
                                        start,
                                        ModelSlot::Embedding.extensions(),
                                    ),
                                };
                            }
                            KeyCode::Char('d') => {
                                keep = false;
                                self.start_background_setup(SetupOptions::default());
                            }
                            KeyCode::Char('k') | KeyCode::Up => {
                                settings.section = SettingsSection::Prompt;
                            }
                            _ => {}
                        },
                    },
                }
            }
            Modal::SetupProgress(progress) => {
                if !progress.running
                    && matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q'))
                {
                    keep = false;
                }
            }
        }
        if keep && self.modal.is_none() {
            self.modal = Some(modal);
        }
    }

    fn request_quit(&mut self) {
        if self.overview.recording_status == "recording" {
            self.modal = Some(Modal::ConfirmQuitRecording);
        } else {
            self.should_quit = true;
        }
    }

    fn select_meeting(&mut self, id: String) {
        if self.active_id.as_deref() != Some(id.as_str()) {
            self.active_id = Some(id);
            self.selected_turn_idx = 0;
            self.detail_scroll = 0;
        }
    }

    fn move_meeting_selection(&mut self, delta: isize) {
        let filtered = self.filtered_meetings();
        if filtered.is_empty() {
            return;
        }
        let current = self
            .active_id
            .as_deref()
            .and_then(|id| filtered.iter().position(|m| m.id == id))
            .unwrap_or(0);
        let next = (current as isize + delta).clamp(0, (filtered.len() - 1) as isize) as usize;
        let next_id = filtered[next].id.clone();
        self.select_meeting(next_id);
    }

    fn move_turn_selection(&mut self, delta: isize) {
        let Some(meeting) = self.selected_meeting().cloned() else {
            return;
        };
        let count = self.current_turns(&meeting).len();
        if count == 0 {
            self.selected_turn_idx = 0;
            return;
        }
        self.selected_turn_idx =
            (self.selected_turn_idx as isize + delta).clamp(0, (count - 1) as isize) as usize;
    }

    fn import_file_path(&mut self, path: &Path) {
        match self.workspace.import_audio(path) {
            Ok(meeting) => {
                self.search_query.clear();
                self.active_id = Some(meeting.id.clone());
                self.selected_turn_idx = 0;
                self.detail_scroll = 0;
                self.refresh_overview();
                self.show_toast(format!("가져오기 완료: {}", meeting.title), false);
            }
            Err(err) => {
                self.show_toast(err.to_string(), true);
            }
        }
    }

    fn toggle_recording_quick(&mut self) {
        if self.overview.recording_status != "idle" {
            match self.workspace.stop_recording() {
                Ok(meeting) => {
                    self.active_id = Some(meeting.id.clone());
                    self.selected_turn_idx = 0;
                    self.detail_scroll = 0;
                    self.refresh_overview();
                    self.show_toast("녹음을 저장하고 전사를 시작합니다.", false);
                }
                Err(err) => {
                    self.refresh_overview();
                    self.show_toast(err.to_string(), true);
                }
            }
        } else {
            let title = default_recording_title();
            self.start_recording_with_title(&title);
        }
    }

    fn start_recording_with_title(&mut self, title: &str) {
        self.player.pause();
        match self.workspace.start_recording(title) {
            Ok(meeting) => {
                self.search_query.clear();
                self.active_id = Some(meeting.id.clone());
                self.selected_turn_idx = 0;
                self.detail_scroll = 0;
                self.refresh_overview();
                self.show_toast("녹음을 시작했습니다. (r: 종료)", false);
            }
            Err(err) => {
                self.refresh_overview();
                self.show_toast(err.to_string(), true);
            }
        }
    }

    fn toggle_playback(&mut self) {
        if self.overview.recording_status == "recording" {
            self.show_toast("녹음 중에는 재생할 수 없습니다.", true);
            return;
        }
        let Some(meeting) = self.selected_meeting().cloned() else {
            return;
        };
        self.player
            .toggle(&meeting.id, &meeting.original, meeting.duration);
    }

    fn play_selected_turn(&mut self) {
        let Some(meeting) = self.selected_meeting().cloned() else {
            return;
        };
        if meeting.status == "recording" {
            return;
        }
        let turns = self.current_turns(&meeting);
        let Some(turn) = turns.get(self.selected_turn_idx) else {
            self.toggle_playback();
            return;
        };
        let start = turn.start_segment.start;
        self.play_at_seconds(start);
    }

    fn play_at_seconds(&mut self, seconds: f64) {
        if self.overview.recording_status == "recording" {
            self.show_toast("녹음 중에는 재생할 수 없습니다.", true);
            return;
        }
        let Some(meeting) = self.selected_meeting().cloned() else {
            return;
        };
        if meeting.status == "recording" {
            return;
        }
        self.player.play_at(&meeting.id, &meeting.original, seconds);
    }

    fn copy_transcript(&mut self) {
        let Some(meeting) = self.selected_meeting().cloned() else {
            return;
        };
        if meeting.status == "recording" {
            self.show_toast("녹음 중에는 복사할 수 없습니다.", true);
            return;
        }
        let turns = self.current_turns(&meeting);
        if turns.is_empty() {
            self.show_toast("복사할 전사문이 없습니다.", true);
            return;
        }
        let text = format_copy_transcript(&turns, &meeting.diarization.labels.speakers);
        match self.workspace.copy_text(&text) {
            Ok(()) => self.show_toast("전사문을 클립보드에 복사했습니다.", false),
            Err(err) => self.show_toast(err.to_string(), true),
        }
    }

    fn copy_summary(&mut self) {
        let Some(meeting) = self.selected_meeting().cloned() else {
            return;
        };
        if meeting.status == "recording" {
            self.show_toast("녹음 중에는 복사할 수 없습니다.", true);
            return;
        }
        let turns = self.current_turns(&meeting);
        if turns.is_empty() {
            self.show_toast("복사할 전사문이 없습니다.", true);
            return;
        }
        let transcript = format_copy_transcript(&turns, &meeting.diarization.labels.speakers);
        let text = format_summary_copy(&self.overview.summary_prompt, &transcript);
        match self.workspace.copy_text(&text) {
            Ok(()) => self.show_toast("요약용 프롬프트와 전사문을 복사했습니다.", false),
            Err(err) => self.show_toast(err.to_string(), true),
        }
    }

    fn copy_audio_file(&mut self) {
        let Some(meeting) = self.selected_meeting().cloned() else {
            return;
        };
        if meeting.status == "recording" {
            self.show_toast("녹음 중에는 복사할 수 없습니다.", true);
            return;
        }
        match self.workspace.copy_audio(&meeting.id) {
            Ok(()) => self.show_toast("원본 녹음 파일을 클립보드에 복사했습니다.", false),
            Err(err) => self.show_toast(err.to_string(), true),
        }
    }

    fn open_note_modal(&mut self) {
        let Some(meeting) = self.selected_meeting().cloned() else {
            return;
        };
        let mut editor = MultilineEditor::new(&meeting.note);
        editor.move_cursor_to_start();
        self.modal = Some(Modal::MeetingNote(NoteModalState {
            meeting_id: meeting.id,
            title: meeting.title,
            editor,
            error: None,
        }));
    }

    fn open_title_edit_modal(&mut self) {
        let Some(meeting) = self.selected_meeting().cloned() else {
            return;
        };
        if meeting.status != "ready" {
            self.show_toast("전사가 완료된 회의에서 제목을 수정할 수 있습니다.", true);
            return;
        }
        self.modal = Some(Modal::EditTitle {
            meeting_id: meeting.id,
            original: meeting.title.clone(),
            input: LineInput::new(meeting.title),
            error: None,
        });
    }

    fn open_transcript_edit_modal(&mut self) {
        let Some(meeting) = self.selected_meeting().cloned() else {
            return;
        };
        if meeting.status != "ready" || meeting.segments.is_empty() {
            self.show_toast("전사가 완료된 회의에서 편집할 수 있습니다.", true);
            return;
        }
        let turns = self.current_turns(&meeting);
        let Some(turn) = turns.get(self.selected_turn_idx).cloned() else {
            self.open_title_edit_modal();
            return;
        };
        let mut body_editor = MultilineEditor::new(&turn.joined_text());
        body_editor.move_cursor_to_start();
        self.modal = Some(Modal::EditTranscript(TranscriptEditState {
            meeting_id: meeting.id,
            turn,
            title_input: LineInput::new(meeting.title.clone()),
            original_title: meeting.title,
            body_editor,
            focus_title: false,
            error: None,
        }));
    }

    fn open_speaker_modal(&mut self) {
        let Some(meeting) = self.selected_meeting().cloned() else {
            return;
        };
        let busy = matches!(meeting.status.as_str(), "queued" | "transcribing")
            || matches!(
                meeting.diarization.status.as_deref(),
                Some("queued" | "running")
            );
        if meeting.diarization.needs_review || busy || meeting.segments.is_empty() {
            self.show_toast("전사와 참여자 분리가 끝난 뒤 변경할 수 있습니다.", true);
            return;
        }
        let turns = self.current_turns(&meeting);
        let Some(turn) = turns.get(self.selected_turn_idx).cloned() else {
            self.show_toast("선택된 전사 구간이 없습니다.", true);
            return;
        };
        let speakers: Vec<(u32, String)> = meeting
            .diarization
            .labels
            .speakers
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .collect();
        let selected_idx = turn
            .speaker
            .and_then(|id| speakers.iter().position(|(sid, _)| *sid == id))
            .unwrap_or(0);
        self.modal = Some(Modal::SpeakerChange(SpeakerModalState {
            meeting_id: meeting.id,
            first_segment: turn.start_segment.id,
            last_segment: turn.end_segment.id,
            source: turn.speaker,
            speakers,
            selected_idx,
            scope_idx: 0,
            adding: false,
            add_input: LineInput::default(),
            renaming: None,
            error: None,
        }));
    }

    fn retry_speakers(&mut self) {
        let Some(meeting) = self.selected_meeting().cloned() else {
            return;
        };
        match self.workspace.start_speaker_analysis(&meeting.id) {
            Ok(()) => {
                self.refresh_overview();
                self.show_toast("참여자 분리를 대기열에 추가했습니다.", false);
            }
            Err(err) => self.show_toast(err.to_string(), true),
        }
    }

    fn retry_or_start_selected(&mut self) {
        let Some(meeting) = self.selected_meeting().cloned() else {
            return;
        };
        if matches!(meeting.status.as_str(), "waiting" | "failed") {
            match self.workspace.start_processing(&meeting.id) {
                Ok(()) => {
                    self.refresh_overview();
                    self.show_toast("전사를 대기열에 추가했습니다.", false);
                }
                Err(err) => self.show_toast(err.to_string(), true),
            }
        } else if meeting.diarization.status.as_deref() == Some("failed") {
            self.retry_speakers();
        }
    }

    fn open_delete_modal(&mut self) {
        let Some(meeting) = self.selected_meeting().cloned() else {
            return;
        };
        self.modal = Some(Modal::ConfirmDelete {
            id: meeting.id,
            title: meeting.title,
            error: None,
        });
    }

    fn open_settings(&mut self) {
        let accent_idx = AccentColor::ALL
            .iter()
            .position(|c| *c == self.overview.accent)
            .unwrap_or(0);
        let language_idx = SUPPORTED_LANGUAGE_PRESETS
            .iter()
            .position(|(code, _)| *code == self.overview.language)
            .unwrap_or(0);
        let mut prompt_editor = MultilineEditor::new(&self.overview.summary_prompt);
        prompt_editor.move_cursor_to_start();
        let doctor = setup::collect_doctor_report(&self.workspace).ok();
        self.modal = Some(Modal::Settings(SettingsState {
            section: SettingsSection::Accent,
            accent_idx,
            language_idx,
            prompt_editor,
            doctor,
            feedback: None,
            error: None,
        }));
    }

    fn start_background_setup(&mut self, options: SetupOptions) {
        if self.setup_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.setup_rx = Some(rx);
        self.modal = Some(Modal::SetupProgress(SetupProgressState {
            transfer: None,
            logs: vec!["자동 설치를 준비하는 중...".into()],
            running: true,
            error: None,
        }));
        let workspace = Arc::clone(&self.workspace);
        thread::spawn(move || {
            let result = setup::run_setup(&workspace, options, |msg| {
                let _ = tx.send(SetupEvent::Progress(msg));
            });
            let mapped = match result {
                Ok(summary) => Ok(summary.messages),
                Err(err) => Err(err.to_string()),
            };
            let _ = tx.send(SetupEvent::Done(mapped));
        });
    }

    fn default_model_browse_dir(&self) -> PathBuf {
        if let Some(parent) = self
            .overview
            .whisper_model_path
            .as_deref()
            .and_then(Path::parent)
            .filter(|p| p.is_dir())
        {
            return parent.to_path_buf();
        }
        if let Ok(models_dir) = self.workspace.config_snapshot().models_dir() {
            if models_dir.is_dir() {
                return models_dir;
            }
        }
        default_browse_dir()
    }

    pub fn active_processing_percent(&self, meeting: &Meeting) -> Option<u8> {
        let stage = if meeting.status == "transcribing" {
            crate::workspace::ProcessingStage::Transcript
        } else if meeting.diarization.status.as_deref() == Some("running") {
            crate::workspace::ProcessingStage::Speakers
        } else {
            return None;
        };
        self.overview
            .processing_progress
            .iter()
            .find(|p| p.meeting_id == meeting.id && p.stage == stage)
            .map(|p| p.percent)
    }

    pub fn setup_needed(&self) -> bool {
        !self.overview.models_ready || !self.overview.missing_engines.is_empty()
    }
}

const AUDIO_EXTENSIONS: &[&str] = &["m4a", "mp3", "wav"];

fn format_save_feedback(base: &str, outcome: SaveOutcome) -> String {
    match outcome {
        SaveOutcome::Saved => base.to_owned(),
        SaveOutcome::ReadOnlySymlink => {
            format!("{base} (읽기 전용 심볼릭 링크 설정 — 이번 세션에만 적용)")
        }
    }
}

enum BrowserAction {
    None,
    Cancel,
    Picked(PathBuf),
}

fn handle_file_browser_key(browser: &mut FileBrowserState, key: KeyEvent) -> BrowserAction {
    if key.code == KeyCode::Esc {
        return BrowserAction::Cancel;
    }
    if key.code == KeyCode::Tab || key.code == KeyCode::BackTab {
        browser.focus_input = !browser.focus_input;
        return BrowserAction::None;
    }

    if browser.focus_input {
        if key.code == KeyCode::Enter {
            let path = normalize_input_path(browser.input.as_str());
            if path.is_file() {
                return BrowserAction::Picked(path);
            } else if path.is_dir() {
                browser.cd(path);
            } else {
                browser.error = Some("존재하지 않는 파일/폴더 경로입니다.".into());
            }
            return BrowserAction::None;
        }
        browser.error = None;
        browser.input.handle_key(key);
        return BrowserAction::None;
    }

    match key.code {
        KeyCode::Char('j') | KeyCode::Down => {
            if !browser.entries.is_empty() {
                browser.selected = (browser.selected + 1).min(browser.entries.len() - 1);
            }
        }
        KeyCode::Char('k') | KeyCode::Up => {
            browser.selected = browser.selected.saturating_sub(1);
        }
        KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') => {
            if let Some(parent) = browser.dir.parent().map(Path::to_path_buf) {
                browser.cd(parent);
            }
        }
        KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
            if let Some(entry) = browser.entries.get(browser.selected).cloned() {
                if entry.is_dir {
                    browser.cd(entry.path);
                } else if key.code == KeyCode::Enter {
                    return BrowserAction::Picked(entry.path);
                }
            }
        }
        _ => {}
    }
    BrowserAction::None
}

fn default_browse_dir() -> PathBuf {
    if let Some(home) = env::var_os("HOME") {
        let downloads = PathBuf::from(&home).join("Downloads");
        if downloads.is_dir() {
            return downloads;
        }
        let home_dir = PathBuf::from(home);
        if home_dir.is_dir() {
            return home_dir;
        }
    }
    env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
}

fn default_recording_title() -> String {
    Local::now().format("새 녹음 %Y-%m-%d %H-%M-%S").to_string()
}

fn has_matching_extension(path: &Path, allowed: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| allowed.iter().any(|candidate| ext.eq_ignore_ascii_case(candidate)))
}

fn is_supported_audio(path: &Path) -> bool {
    has_matching_extension(path, AUDIO_EXTENSIONS)
}

fn rect_contains(rect: Rect, x: u16, y: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && x >= rect.x
        && x < rect.x + rect.width
        && y >= rect.y
        && y < rect.y + rect.height
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(
            stdout,
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste
        )?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

fn restore_terminal() {
    let _ = disable_raw_mode();
    let mut stdout = io::stdout();
    let _ = execute!(
        stdout,
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen
    );
}

pub fn run_tui(workspace: Arc<Workspace>) -> Result<()> {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        default_hook(info);
    }));

    let _guard = TerminalGuard::enter()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let mut app = AppState::new(Arc::clone(&workspace))?;
    let mut last_tick_refresh = Instant::now();
    let mut needs_draw = true;

    while !app.should_quit {
        if app.sync_background_state() {
            needs_draw = true;
        }
        if app.overview.recording_status == "recording"
            && last_tick_refresh.elapsed() >= Duration::from_millis(500)
        {
            app.refresh_overview();
            last_tick_refresh = Instant::now();
            needs_draw = true;
        }

        if needs_draw {
            terminal.draw(|frame| tui::draw(frame, &mut app))?;
            needs_draw = false;
        }

        let poll_timeout = if app.overview.recording_status == "recording"
            || app.player_snap.playing
            || app.setup_rx.is_some()
            || app.overview.meetings.iter().any(|m| {
                matches!(m.status.as_str(), "queued" | "transcribing")
                    || matches!(
                        m.diarization.status.as_deref(),
                        Some("queued" | "running")
                    )
            }) {
            Duration::from_millis(80)
        } else {
            Duration::from_millis(200)
        };

        if event::poll(poll_timeout)? {
            let ev = event::read()?;
            app.handle_event(ev);
            while event::poll(Duration::ZERO)? {
                let ev = event::read()?;
                app.handle_event(ev);
                if app.should_quit {
                    break;
                }
            }
            needs_draw = true;
        }
    }

    drop(app);
    workspace.shutdown();
    let _ = &diarization::ENGINE;
    Ok(())
}
