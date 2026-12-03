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
    workspace::{JobGlossary, ModelSlot, Overview, Workspace},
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
    collections::{BTreeMap, BTreeSet},
    env, fs, io,
    ops::Range,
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
    Glossary,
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
    pub glossary_editor: MultilineEditor,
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
    TranscribeRecording {
        meeting_id: String,
    },
    ConfirmRetranscribe {
        meeting_id: String,
        has_glossary: bool,
    },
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiAction {
    OpenContext,
    Quit,
    OpenHelp,
    OpenSettings,
    OpenImport,
    StartSetup,
    PickWhisperModel,
    ToggleRecording,
    StartSearch,
    CopyTranscript,
    CopySummary,
    CopyAudio,
    OpenNote,
    EditTranscript,
    EditTitle,
    OpenSpeaker,
    RetrySpeakers,
    RetryOrStart,
    Retranscribe,
    DeleteMeeting,
    PlaySelectedTurn,
    TogglePlayback,
    SeekBack,
    SeekForward,
    ToggleSidebar,
    ResetSidebarWidth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModalClick {
    CloseModal,
    ConfirmPrimary,
    RetranscribeWithoutGlossary,
    NoteTogglePin,
    SettingsAccent(usize),
    SettingsLanguage(usize),
    SettingsSection(SettingsSection),
    SettingsSavePrompt,
    SettingsSaveGlossary,
    SettingsResetPrompt,
    SettingsPickModel(ModelSlot),
    SettingsRunSetup,
    BrowserFocusInput,
    BrowserRow(usize),
    SpeakerRow(usize),
    SpeakerScope(usize),
    SpeakerAddNew,
    ConfirmDeleteYes,
    ConfirmQuitSave,
    ConfirmQuitDiscard,
}

#[derive(Clone, Debug)]
pub struct ContextMenuItem {
    pub label: &'static str,
    pub shortcut: Option<&'static str>,
    pub action: UiAction,
    pub destructive: bool,
    pub separator_before: bool,
}

#[derive(Clone, Debug)]
pub struct ContextMenu {
    pub anchor_col: u16,
    pub anchor_row: u16,
    pub title: String,
    pub items: Vec<ContextMenuItem>,
    pub selected: usize,
    pub popup_rect: Rect,
    pub item_rows: Vec<(u16, usize)>,
}

#[derive(Default, Clone)]
pub struct LayoutRegions {
    pub main_area: Rect,
    pub sidebar_area: Rect,
    pub sidebar_list: Rect,
    pub search_box: Rect,
    pub divider: Rect,
    pub detail_area: Rect,
    pub detail_body: Rect,
    pub pinned_note_area: Rect,
    pub player_seekbar: Rect,
    pub player_total_secs: f64,
    pub meeting_rows: Vec<(u16, String)>,
    pub turn_rows: Vec<(u16, u16, usize, f64)>,
    pub turn_lines: Vec<Range<usize>>,
    pub buttons: Vec<(Rect, UiAction)>,
    pub modal_rect: Rect,
    pub modal_hits: Vec<(Rect, ModalClick)>,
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
    pub sidebar_width: Option<u16>,
    pub sidebar_collapsed: bool,
    pub dragging_divider: bool,
    pub dragging_seekbar: bool,
    pub hover_pos: Option<(u16, u16)>,
    pub last_click: Option<(Instant, u16, u16)>,
    pub context_menu: Option<ContextMenu>,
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
    pending_retranscriptions: BTreeSet<String>,
}

impl AppState {
    pub const MIN_SIDEBAR_WIDTH: u16 = 22;
    pub const MIN_DETAIL_WIDTH: u16 = 28;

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
            sidebar_width: None,
            sidebar_collapsed: false,
            dragging_divider: false,
            dragging_seekbar: false,
            hover_pos: None,
            last_click: None,
            context_menu: None,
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
            pending_retranscriptions: BTreeSet::new(),
        })
    }

    pub fn resolved_sidebar_width(&self, total_width: u16) -> u16 {
        let max_w = total_width
            .saturating_sub(Self::MIN_DETAIL_WIDTH + 1)
            .max(Self::MIN_SIDEBAR_WIDTH);
        let desired = self.sidebar_width.unwrap_or_else(|| {
            if total_width >= 90 {
                36
            } else {
                (total_width * 36 / 100).max(Self::MIN_SIDEBAR_WIDTH)
            }
        });
        desired.clamp(Self::MIN_SIDEBAR_WIDTH, max_w)
    }

    pub fn resize_sidebar_by(&mut self, delta: i16) {
        self.sidebar_collapsed = false;
        let total = self.regions.main_area.width.max(80);
        let cur = self.resolved_sidebar_width(total) as i16;
        let max_w = total
            .saturating_sub(Self::MIN_DETAIL_WIDTH + 1)
            .max(Self::MIN_SIDEBAR_WIDTH) as i16;
        let next = (cur + delta).clamp(Self::MIN_SIDEBAR_WIDTH as i16, max_w) as u16;
        self.sidebar_width = Some(next);
    }

    pub fn is_pointer_in(&self, rect: Rect) -> bool {
        self.hover_pos
            .is_some_and(|(col, row)| rect_contains(rect, col, row))
    }

    pub fn is_hovered(&self, rect: Rect) -> bool {
        self.modal.is_none() && self.context_menu.is_none() && self.is_pointer_in(rect)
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
                let mut notices = Vec::new();
                let mut failed = false;
                self.pending_retranscriptions.retain(|id| {
                    let Some(meeting) = overview.meetings.iter().find(|meeting| &meeting.id == id)
                    else {
                        return false;
                    };
                    match meeting.status.as_str() {
                        "queued" | "transcribing" => return true,
                        "ready" => notices.push(format!("{} · 재전사 완료", meeting.title)),
                        "failed" => {
                            failed = true;
                            let reason = meeting.error.as_deref().unwrap_or("처리 오류");
                            notices.push(format!(
                                "{} · 재전사 실패 ({reason}). 기존 전사문을 보관했습니다.",
                                meeting.title
                            ));
                        }
                        _ => {}
                    }
                    false
                });
                if !notices.is_empty() {
                    self.show_toast(notices.join(" / "), failed);
                }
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

    pub fn handle_event(&mut self, ev: Event) -> bool {
        match ev {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                self.handle_key(key);
                true
            }
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            Event::Paste(text) => {
                self.handle_paste(&text);
                true
            }
            Event::Resize(_, _) => true,
            _ => false,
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
                Modal::Settings(settings) if settings.section == SettingsSection::Glossary => {
                    settings.glossary_editor.insert_str(text);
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

    pub fn execute_action(&mut self, action: UiAction) {
        self.context_menu = None;
        match action {
            UiAction::OpenContext => self.open_context_menu_for_focus(),
            UiAction::Quit => self.request_quit(),
            UiAction::OpenHelp => self.modal = Some(Modal::Help),
            UiAction::OpenSettings => self.open_settings(),
            UiAction::OpenImport => {
                let start = default_browse_dir();
                self.modal = Some(Modal::ImportAudio(FileBrowserState::new(
                    start,
                    AUDIO_EXTENSIONS,
                )));
            }
            UiAction::StartSetup => {
                self.start_background_setup(SetupOptions::default());
            }
            UiAction::PickWhisperModel => {
                self.modal = Some(self.open_pick_model_modal(ModelSlot::Whisper));
            }
            UiAction::ToggleRecording => self.toggle_recording_quick(),
            UiAction::StartSearch => {
                if self.sidebar_collapsed {
                    self.sidebar_collapsed = false;
                }
                self.searching = true;
                self.focus = Focus::Sidebar;
            }
            UiAction::CopyTranscript => self.copy_transcript(),
            UiAction::CopySummary => self.copy_summary(),
            UiAction::CopyAudio => self.copy_audio_file(),
            UiAction::OpenNote => self.open_note_modal(),
            UiAction::EditTranscript => self.open_transcript_edit_modal(),
            UiAction::EditTitle => self.open_title_edit_modal(),
            UiAction::OpenSpeaker => self.open_speaker_modal(),
            UiAction::RetrySpeakers => self.retry_speakers(),
            UiAction::RetryOrStart => self.retry_or_start_selected(),
            UiAction::Retranscribe => self.request_transcription(),
            UiAction::DeleteMeeting => self.open_delete_modal(),
            UiAction::PlaySelectedTurn => self.play_selected_turn(),
            UiAction::TogglePlayback => self.toggle_playback(),
            UiAction::SeekBack => {
                if self.overview.recording_status != "recording" {
                    self.player.seek_relative(-10.0);
                }
            }
            UiAction::SeekForward => {
                if self.overview.recording_status != "recording" {
                    self.player.seek_relative(10.0);
                }
            }
            UiAction::ToggleSidebar => {
                self.sidebar_collapsed = !self.sidebar_collapsed;
                if self.sidebar_collapsed {
                    self.searching = false;
                    self.focus = Focus::Detail;
                }
            }
            UiAction::ResetSidebarWidth => {
                self.sidebar_width = None;
                self.sidebar_collapsed = false;
                self.show_toast("목록 폭을 기본값으로 초기화했습니다.", false);
            }
        }
    }

    fn check_double_click(&mut self, col: u16, row: u16) -> bool {
        let now = Instant::now();
        if let Some((prev_at, prev_col, prev_row)) = self.last_click {
            if now.duration_since(prev_at) <= Duration::from_millis(400)
                && col.abs_diff(prev_col) <= 1
                && row == prev_row
            {
                self.last_click = None;
                return true;
            }
        }
        self.last_click = Some((now, col, row));
        false
    }

    fn seek_at_bar_column(&mut self, col: u16) {
        let bar = self.regions.player_seekbar;
        let total = self.regions.player_total_secs;
        if bar.width == 0 || total <= 0.0 || self.overview.recording_status == "recording" {
            return;
        }
        let rel = col.saturating_sub(bar.x).min(bar.width.saturating_sub(1));
        let ratio = if bar.width <= 1 {
            0.0
        } else {
            f64::from(rel) / f64::from(bar.width - 1)
        };
        let target = (ratio * total).clamp(0.0, total);
        self.play_at_seconds(target);
    }

    fn button_at(&self, col: u16, row: u16) -> Option<(usize, UiAction)> {
        self.regions
            .buttons
            .iter()
            .enumerate()
            .rev()
            .find(|(_, (rect, _))| rect_contains(*rect, col, row))
            .map(|(idx, (_, action))| (idx, *action))
    }

    fn modal_hit_at(&self, col: u16, row: u16) -> Option<(usize, ModalClick)> {
        self.regions
            .modal_hits
            .iter()
            .enumerate()
            .rev()
            .find(|(_, (rect, _))| rect_contains(*rect, col, row))
            .map(|(idx, (_, click))| (idx, *click))
    }

    fn hover_target(&self, col: u16, row: u16) -> HoverTarget {
        if self.modal.is_some() {
            return match self.modal_hit_at(col, row) {
                Some((idx, _)) => HoverTarget::ModalHit(idx),
                None => HoverTarget::None,
            };
        }
        if let Some(menu) = &self.context_menu {
            if rect_contains(menu.popup_rect, col, row) {
                if let Some(&(_, item_idx)) = menu.item_rows.iter().find(|(y, _)| *y == row) {
                    return HoverTarget::ContextItem(item_idx);
                }
            }
            return HoverTarget::None;
        }
        if !self.sidebar_collapsed && rect_contains(self.regions.divider, col, row) {
            return HoverTarget::Divider;
        }
        if let Some((idx, _)) = self.button_at(col, row) {
            return HoverTarget::Button(idx);
        }
        if rect_contains(self.regions.search_box, col, row) {
            return HoverTarget::SearchBox;
        }
        if self.regions.player_total_secs > 0.0 && rect_contains(self.regions.player_seekbar, col, row) {
            return HoverTarget::Seekbar;
        }
        if rect_contains(self.regions.pinned_note_area, col, row) {
            return HoverTarget::PinnedNote;
        }
        if rect_contains(self.regions.sidebar_list, col, row) {
            if self.regions.meeting_rows.iter().any(|(y, _)| *y == row) {
                return HoverTarget::MeetingRow(usize::from(row));
            }
        }
        if rect_contains(self.regions.detail_body, col, row) {
            if let Some((_, _, turn_idx, _)) = self
                .regions
                .turn_rows
                .iter()
                .find(|(y0, y1, _, _)| row >= *y0 && row <= *y1)
            {
                return HoverTarget::TurnRow(*turn_idx);
            }
        }
        HoverTarget::None
    }

    fn open_context_menu_for_focus(&mut self) {
        if self.focus == Focus::Detail {
            if let Some(meeting) = self.selected_meeting().cloned() {
                let turns = self.current_turns(&meeting);
                if !turns.is_empty() {
                    let row = self
                        .regions
                        .turn_rows
                        .iter()
                        .find(|(_, _, idx, _)| *idx == self.selected_turn_idx)
                        .map(|(y0, _, _, _)| *y0)
                        .unwrap_or(self.regions.detail_body.y + 1);
                    let col = self.regions.detail_body.x.saturating_add(4);
                    self.open_turn_context_menu(col, row);
                    return;
                }
            }
        }
        let col = self.regions.sidebar_list.x.saturating_add(4);
        let row = self
            .active_id
            .as_deref()
            .and_then(|id| {
                self.regions
                    .meeting_rows
                    .iter()
                    .find(|(_, mid)| mid == id)
                    .map(|(y, _)| *y)
            })
            .unwrap_or(self.regions.sidebar_list.y.saturating_add(1));
        if self.selected_meeting().is_some() {
            self.open_meeting_context_menu(col, row);
        } else {
            self.open_actions_menu(col, row);
        }
    }

    fn open_meeting_context_menu(&mut self, col: u16, row: u16) {
        let Some(meeting) = self.selected_meeting().cloned() else {
            self.open_actions_menu(col, row);
            return;
        };
        let mut items = Vec::new();
        if meeting.status == "recording" {
            items.push(ContextMenuItem {
                label: "녹음 종료 및 저장",
                shortcut: Some("r"),
                action: UiAction::ToggleRecording,
                destructive: false,
                separator_before: false,
            });
            items.push(ContextMenuItem {
                label: "회의 메모",
                shortcut: Some("n"),
                action: UiAction::OpenNote,
                destructive: false,
                separator_before: false,
            });
        } else {
            items.push(ContextMenuItem {
                label: "재생 / 일시정지",
                shortcut: Some("Space"),
                action: UiAction::TogglePlayback,
                destructive: false,
                separator_before: false,
            });
            if meeting.status == "ready" && !meeting.segments.is_empty() {
                items.push(ContextMenuItem {
                    label: "전사문 복사",
                    shortcut: Some("c"),
                    action: UiAction::CopyTranscript,
                    destructive: false,
                    separator_before: false,
                });
                items.push(ContextMenuItem {
                    label: "요약용 복사",
                    shortcut: Some("y"),
                    action: UiAction::CopySummary,
                    destructive: false,
                    separator_before: false,
                });
            }
            items.push(ContextMenuItem {
                label: "원본 오디오 복사",
                shortcut: Some("Y"),
                action: UiAction::CopyAudio,
                destructive: false,
                separator_before: false,
            });
            items.push(ContextMenuItem {
                label: "회의 메모",
                shortcut: Some("n"),
                action: UiAction::OpenNote,
                destructive: false,
                separator_before: true,
            });
            if meeting.status == "ready" {
                items.push(ContextMenuItem {
                    label: "제목 수정",
                    shortcut: Some("t"),
                    action: UiAction::EditTitle,
                    destructive: false,
                    separator_before: false,
                });
            }
            if meeting.status == "ready"
                || (meeting.status == "failed" && !meeting.segments.is_empty())
            {
                items.push(ContextMenuItem {
                    label: "원본 다시 전사…",
                    shortcut: Some("Shift+P"),
                    action: UiAction::Retranscribe,
                    destructive: false,
                    separator_before: false,
                });
            } else if matches!(meeting.status.as_str(), "waiting" | "failed") {
                items.push(ContextMenuItem {
                    label: "전체 원본 전사",
                    shortcut: Some(if meeting.status == "waiting" { "P" } else { "R" }),
                    action: UiAction::RetryOrStart,
                    destructive: false,
                    separator_before: false,
                });
            }
            if meeting.status == "ready" && !meeting.segments.is_empty() {
                items.push(ContextMenuItem {
                    label: "참여자 다시 분리",
                    shortcut: Some("a"),
                    action: UiAction::RetrySpeakers,
                    destructive: false,
                    separator_before: false,
                });
            }
        }
        items.push(ContextMenuItem {
            label: "회의 삭제",
            shortcut: Some("d"),
            action: UiAction::DeleteMeeting,
            destructive: true,
            separator_before: true,
        });

        self.context_menu = Some(ContextMenu {
            anchor_col: col,
            anchor_row: row,
            title: meeting.title,
            items,
            selected: 0,
            popup_rect: Rect::default(),
            item_rows: Vec::new(),
        });
    }

    fn open_turn_context_menu(&mut self, col: u16, row: u16) {
        let Some(meeting) = self.selected_meeting().cloned() else {
            return;
        };
        let mut items = vec![
            ContextMenuItem {
                label: "이 발언부터 재생",
                shortcut: Some("Enter"),
                action: UiAction::PlaySelectedTurn,
                destructive: false,
                separator_before: false,
            },
            ContextMenuItem {
                label: "참여자 변경 / 이름수정",
                shortcut: Some("p"),
                action: UiAction::OpenSpeaker,
                destructive: false,
                separator_before: false,
            },
            ContextMenuItem {
                label: "이 구간 전사문 편집",
                shortcut: Some("e"),
                action: UiAction::EditTranscript,
                destructive: false,
                separator_before: false,
            },
            ContextMenuItem {
                label: "전체 전사문 복사",
                shortcut: Some("c"),
                action: UiAction::CopyTranscript,
                destructive: false,
                separator_before: true,
            },
            ContextMenuItem {
                label: "요약용 복사",
                shortcut: Some("y"),
                action: UiAction::CopySummary,
                destructive: false,
                separator_before: false,
            },
            ContextMenuItem {
                label: "회의 메모",
                shortcut: Some("n"),
                action: UiAction::OpenNote,
                destructive: false,
                separator_before: false,
            },
        ];
        if meeting.diarization.status.as_deref() == Some("failed") {
            items.push(ContextMenuItem {
                label: "참여자 다시 분리",
                shortcut: Some("a"),
                action: UiAction::RetrySpeakers,
                destructive: false,
                separator_before: true,
            });
        }

        self.context_menu = Some(ContextMenu {
            anchor_col: col,
            anchor_row: row,
            title: "발언 메뉴".into(),
            items,
            selected: 0,
            popup_rect: Rect::default(),
            item_rows: Vec::new(),
        });
    }

    fn open_actions_menu(&mut self, col: u16, row: u16) {
        let recording_label = if self.overview.recording_status == "idle" {
            "새 녹음 시작"
        } else {
            "녹음 종료 및 저장"
        };
        let mut items = Vec::new();
        if let Some(meeting) = self.selected_meeting() {
            items.push(("선택한 항목의 메뉴", Some("x"), UiAction::OpenContext));
            if matches!(meeting.status.as_str(), "ready" | "failed" | "waiting") {
                let label = if meeting.segments.is_empty() {
                    "원본 전체 전사"
                } else {
                    "원본 다시 전사…"
                };
                items.push((label, Some("Shift+P"), UiAction::Retranscribe));
            }
        }
        items.extend([
            (recording_label, Some("r"), UiAction::ToggleRecording),
            ("오디오 파일 가져오기", Some("i"), UiAction::OpenImport),
            ("회의 제목 검색", Some("/"), UiAction::StartSearch),
            ("설정 열기", Some("S"), UiAction::OpenSettings),
            ("목록 폭 초기화", Some("="), UiAction::ResetSidebarWidth),
            ("종료", None, UiAction::Quit),
        ]);
        self.context_menu = Some(ContextMenu {
            anchor_col: col,
            anchor_row: row,
            title: "작업 메뉴".into(),
            items: items
                .into_iter()
                .map(|(label, shortcut, action)| ContextMenuItem {
                    label,
                    shortcut,
                    action,
                    destructive: false,
                    separator_before: false,
                })
                .collect(),
            selected: 0,
            popup_rect: Rect::default(),
            item_rows: Vec::new(),
        });
    }

    fn handle_context_menu_key(&mut self, key: KeyEvent) {
        let Some(mut menu) = self.context_menu.take() else {
            return;
        };
        if menu.items.is_empty() {
            return;
        }
        match key.code {
            KeyCode::Esc | KeyCode::F(2) | KeyCode::Char('q') => {}
            KeyCode::Char('j') | KeyCode::Down => {
                menu.selected = (menu.selected + 1) % menu.items.len();
                self.context_menu = Some(menu);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                menu.selected = (menu.selected + menu.items.len() - 1) % menu.items.len();
                self.context_menu = Some(menu);
            }
            KeyCode::Enter => {
                let action = menu.items[menu.selected].action;
                self.execute_action(action);
            }
            KeyCode::Char(ch) => {
                let needle = ch.to_string();
                if let Some(item) = menu.items.iter().find(|item| {
                    item.shortcut.is_some_and(|shortcut| {
                        shortcut == needle
                            || (ch.is_ascii_uppercase()
                                && shortcut.strip_prefix("Shift+") == Some(needle.as_str()))
                    })
                }) {
                    let action = item.action;
                    self.execute_action(action);
                } else {
                    self.context_menu = Some(menu);
                }
            }
            _ => {
                self.context_menu = Some(menu);
            }
        }
    }

    fn handle_context_menu_mouse(&mut self, mouse: MouseEvent) -> bool {
        let col = mouse.column;
        let row = mouse.row;
        match mouse.kind {
            MouseEventKind::Moved => {
                if let Some(menu) = &mut self.context_menu {
                    if rect_contains(menu.popup_rect, col, row) {
                        if let Some(&(_, item_idx)) = menu.item_rows.iter().find(|(y, _)| *y == row)
                        {
                            if menu.selected != item_idx {
                                menu.selected = item_idx;
                                return true;
                            }
                        }
                    }
                }
                false
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let inside = self
                    .context_menu
                    .as_ref()
                    .is_some_and(|menu| rect_contains(menu.popup_rect, col, row));
                if !inside {
                    self.context_menu = None;
                    return true;
                }
                let clicked_action = self.context_menu.as_ref().and_then(|menu| {
                    menu.item_rows
                        .iter()
                        .find(|(y, _)| *y == row)
                        .map(|&(_, idx)| menu.items[idx].action)
                });
                if let Some(action) = clicked_action {
                    self.context_menu = None;
                    self.execute_action(action);
                    true
                } else {
                    false
                }
            }
            MouseEventKind::Down(MouseButton::Right) => {
                let inside = self
                    .context_menu
                    .as_ref()
                    .is_some_and(|menu| rect_contains(menu.popup_rect, col, row));
                if inside {
                    return false;
                }
                self.context_menu = None;
                self.handle_main_right_click(col, row);
                true
            }
            MouseEventKind::ScrollUp => {
                if let Some(menu) = &mut self.context_menu {
                    if !menu.items.is_empty() {
                        menu.selected = (menu.selected + menu.items.len() - 1) % menu.items.len();
                        return true;
                    }
                }
                false
            }
            MouseEventKind::ScrollDown => {
                if let Some(menu) = &mut self.context_menu {
                    if !menu.items.is_empty() {
                        menu.selected = (menu.selected + 1) % menu.items.len();
                        return true;
                    }
                }
                false
            }
            _ => false,
        }
    }

    fn handle_main_right_click(&mut self, col: u16, row: u16) {
        self.searching = false;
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
                self.open_meeting_context_menu(col, row);
            } else {
                self.open_actions_menu(col, row);
            }
        } else if rect_contains(self.regions.detail_body, col, row) {
            self.focus = Focus::Detail;
            if let Some((_, _, turn_idx, _)) = self
                .regions
                .turn_rows
                .iter()
                .find(|(y0, y1, _, _)| row >= *y0 && row <= *y1)
                .copied()
            {
                self.selected_turn_idx = turn_idx;
                self.open_turn_context_menu(col, row);
            } else if self.selected_meeting().is_some() {
                self.open_meeting_context_menu(col, row);
            }
        } else if rect_contains(self.regions.detail_area, col, row)
            && self.selected_meeting().is_some()
        {
            self.focus = Focus::Detail;
            self.open_meeting_context_menu(col, row);
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) -> bool {
        let col = mouse.column;
        let row = mouse.row;

        if self.modal.is_some() {
            return self.handle_modal_mouse(mouse);
        }
        if self.context_menu.is_some() {
            self.hover_pos = Some((col, row));
            return self.handle_context_menu_mouse(mouse);
        }

        match mouse.kind {
            MouseEventKind::Moved => {
                let prev = self
                    .hover_pos
                    .map_or(HoverTarget::None, |(c, r)| self.hover_target(c, r));
                self.hover_pos = Some((col, row));
                let next = self.hover_target(col, row);
                prev != next
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.hover_pos = Some((col, row));
                let was_dragging = self.dragging_divider || self.dragging_seekbar;
                self.dragging_divider = false;
                self.dragging_seekbar = false;
                was_dragging
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let prev_col = self.hover_pos.map(|(c, _)| c);
                self.hover_pos = Some((col, row));
                if self.dragging_divider {
                    let main_x = self.regions.main_area.x;
                    let total = self.regions.main_area.width.max(80);
                    let max_w = total
                        .saturating_sub(Self::MIN_DETAIL_WIDTH + 1)
                        .max(Self::MIN_SIDEBAR_WIDTH);
                    let target_w = col.saturating_sub(main_x).clamp(Self::MIN_SIDEBAR_WIDTH, max_w);
                    if self.sidebar_width != Some(target_w) || self.sidebar_collapsed {
                        self.sidebar_width = Some(target_w);
                        self.sidebar_collapsed = false;
                        return true;
                    }
                    false
                } else if self.dragging_seekbar {
                    if prev_col != Some(col) {
                        self.seek_at_bar_column(col);
                        return true;
                    }
                    false
                } else {
                    false
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.hover_pos = Some((col, row));
                let is_double = self.check_double_click(col, row);

                if !self.sidebar_collapsed && rect_contains(self.regions.divider, col, row) {
                    if is_double {
                        self.dragging_divider = false;
                        self.execute_action(UiAction::ResetSidebarWidth);
                    } else {
                        self.dragging_divider = true;
                    }
                    return true;
                }

                if let Some((_, action)) = self.button_at(col, row) {
                    if action != UiAction::StartSearch {
                        self.searching = false;
                    }
                    self.execute_action(action);
                    return true;
                }

                if rect_contains(self.regions.search_box, col, row) {
                    self.execute_action(UiAction::StartSearch);
                    return true;
                }

                if self.regions.player_total_secs > 0.0
                    && rect_contains(self.regions.player_seekbar, col, row)
                {
                    self.searching = false;
                    self.dragging_seekbar = true;
                    self.seek_at_bar_column(col);
                    return true;
                }

                if rect_contains(self.regions.pinned_note_area, col, row) {
                    self.searching = false;
                    self.open_note_modal();
                    return true;
                }

                if rect_contains(self.regions.sidebar_list, col, row) {
                    self.searching = false;
                    self.focus = Focus::Sidebar;
                    if let Some((_, id)) = self
                        .regions
                        .meeting_rows
                        .iter()
                        .find(|(y, _)| *y == row)
                        .cloned()
                    {
                        self.select_meeting(id);
                        if is_double {
                            self.focus = Focus::Detail;
                        }
                    }
                    return true;
                }

                if rect_contains(self.regions.detail_body, col, row) {
                    self.searching = false;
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
                        if already_selected || is_double {
                            self.play_at_seconds(start_secs);
                        }
                    }
                    return true;
                }

                if rect_contains(self.regions.sidebar_area, col, row) {
                    self.searching = false;
                    self.focus = Focus::Sidebar;
                    return true;
                }
                if rect_contains(self.regions.detail_area, col, row) {
                    self.searching = false;
                    self.focus = Focus::Detail;
                    return true;
                }
                false
            }
            MouseEventKind::Down(MouseButton::Right) => {
                self.hover_pos = Some((col, row));
                self.handle_main_right_click(col, row);
                true
            }
            MouseEventKind::ScrollUp => {
                self.hover_pos = Some((col, row));
                if rect_contains(self.regions.sidebar_area, col, row) {
                    self.move_meeting_selection(-1);
                    true
                } else if rect_contains(self.regions.detail_area, col, row) {
                    self.scroll_detail(-3);
                    true
                } else {
                    false
                }
            }
            MouseEventKind::ScrollDown => {
                self.hover_pos = Some((col, row));
                if rect_contains(self.regions.sidebar_area, col, row) {
                    self.move_meeting_selection(1);
                    true
                } else if rect_contains(self.regions.detail_area, col, row) {
                    self.scroll_detail(3);
                    true
                } else {
                    false
                }
            }
            _ => false,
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

        if self.context_menu.is_some() {
            self.handle_context_menu_key(dubeolsik_command_key(key));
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

        let key = dubeolsik_command_key(key);
        let page_height = self.regions.detail_body.height as isize;
        match key.code {
            KeyCode::Char('q') => self.request_quit(),
            KeyCode::Char('?') | KeyCode::F(1) => self.execute_action(UiAction::OpenHelp),
            KeyCode::F(2) => {
                self.open_actions_menu(self.regions.main_area.x, self.regions.main_area.y)
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = match self.focus {
                    Focus::Sidebar => Focus::Detail,
                    Focus::Detail => Focus::Sidebar,
                };
            }
            KeyCode::Char('/') => self.execute_action(UiAction::StartSearch),
            KeyCode::Char('i') => self.execute_action(UiAction::OpenImport),
            KeyCode::Char('r') => self.execute_action(UiAction::ToggleRecording),
            KeyCode::Char('N') => {
                if self.overview.recording_status == "idle" {
                    self.modal = Some(Modal::NewRecordingTitle(LineInput::new(
                        default_recording_title(),
                    )));
                } else {
                    self.execute_action(UiAction::ToggleRecording);
                }
            }
            KeyCode::Char('S') => self.execute_action(UiAction::OpenSettings),
            KeyCode::Char('m') => self.execute_action(UiAction::PickWhisperModel),
            KeyCode::Char('D') => self.execute_action(UiAction::StartSetup),
            KeyCode::Char('[') | KeyCode::Char('<') => self.resize_sidebar_by(-4),
            KeyCode::Char(']') | KeyCode::Char('>') => self.resize_sidebar_by(4),
            KeyCode::Char('=') => self.execute_action(UiAction::ResetSidebarWidth),
            KeyCode::Char('\\') => self.execute_action(UiAction::ToggleSidebar),
            KeyCode::Char('x') => self.open_context_menu_for_focus(),
            KeyCode::Char(' ') => self.execute_action(UiAction::TogglePlayback),
            KeyCode::Char(',') | KeyCode::Left => self.execute_action(UiAction::SeekBack),
            KeyCode::Char('.') | KeyCode::Right => self.execute_action(UiAction::SeekForward),
            KeyCode::Char('c') => self.execute_action(UiAction::CopyTranscript),
            KeyCode::Char('y') => self.execute_action(UiAction::CopySummary),
            KeyCode::Char('Y') => self.execute_action(UiAction::CopyAudio),
            KeyCode::Char('n') => self.execute_action(UiAction::OpenNote),
            KeyCode::Char('t') => self.execute_action(UiAction::EditTitle),
            KeyCode::Char('e') => self.execute_action(UiAction::EditTranscript),
            KeyCode::Char('p') if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.execute_action(UiAction::Retranscribe)
            }
            KeyCode::Char('p') => self.execute_action(UiAction::OpenSpeaker),
            KeyCode::Char('a') => self.execute_action(UiAction::RetrySpeakers),
            KeyCode::Char('P') => self.execute_action(UiAction::Retranscribe),
            KeyCode::Char('R') => self.execute_action(UiAction::RetryOrStart),
            KeyCode::Char('d')
                if self.focus == Focus::Detail
                    && key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                self.scroll_detail((page_height / 2).max(1));
            }
            KeyCode::Char('d') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.execute_action(UiAction::DeleteMeeting);
            }
            KeyCode::Delete | KeyCode::Backspace if self.focus == Focus::Sidebar => {
                self.execute_action(UiAction::DeleteMeeting);
            }
            KeyCode::Char('h') if self.focus == Focus::Detail => {
                if !self.sidebar_collapsed {
                    self.focus = Focus::Sidebar;
                }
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
            KeyCode::Char('g') | KeyCode::Home if self.focus == Focus::Detail => {
                self.selected_turn_idx = 0;
                self.detail_scroll = 0;
            }
            KeyCode::Char('G') | KeyCode::End if self.focus == Focus::Detail => {
                self.scroll_detail(isize::MAX);
                self.selected_turn_idx = self.regions.turn_lines.len().saturating_sub(1);
            }
            KeyCode::Char('u')
                if self.focus == Focus::Detail
                    && key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                self.scroll_detail(-(page_height / 2).max(1));
            }
            KeyCode::PageUp => self.scroll_detail(-page_height),
            KeyCode::PageDown => self.scroll_detail(page_height),
            KeyCode::Enter => match self.focus {
                Focus::Sidebar => self.focus = Focus::Detail,
                Focus::Detail => self.execute_action(UiAction::PlaySelectedTurn),
            },
            _ => {}
        }
    }

    fn submit_confirm_delete(&mut self, id: &str, error: &mut Option<String>) -> bool {
        self.player.stop_if_meeting(id);
        match self.workspace.delete_meeting(id) {
            Ok(()) => {
                self.refresh_overview();
                self.show_toast("회의를 삭제했습니다.", false);
                false
            }
            Err(err) => {
                *error = Some(err.to_string());
                true
            }
        }
    }

    fn submit_edit_title(
        &mut self,
        meeting_id: &str,
        original: &str,
        input: &LineInput,
        error: &mut Option<String>,
    ) -> bool {
        let text = input.as_str().trim().to_owned();
        if text.is_empty() {
            *error = Some("회의 제목을 입력해 주세요.".into());
            true
        } else if text == original {
            false
        } else {
            match self.workspace.edit_transcript(
                meeting_id,
                Vec::new(),
                Some(TitleEdit {
                    original: original.to_owned(),
                    text,
                }),
            ) {
                Ok(()) => {
                    self.refresh_overview();
                    self.show_toast("제목을 저장했습니다.", false);
                    false
                }
                Err(err) => {
                    *error = Some(err.to_string());
                    true
                }
            }
        }
    }

    fn submit_note(&mut self, note: &mut NoteModalState, toast: bool) -> bool {
        let text = note.editor.text();
        match self.workspace.save_meeting_note(&note.meeting_id, &text) {
            Ok(()) => {
                self.refresh_overview();
                if toast {
                    self.show_toast("메모를 저장했습니다.", false);
                }
                false
            }
            Err(err) => {
                note.error = Some(err.to_string());
                true
            }
        }
    }

    fn submit_edit_transcript(&mut self, edit: &mut TranscriptEditState) -> bool {
        let title_trimmed = edit.title_input.as_str().trim().to_owned();
        let body_trimmed = edit.body_editor.text().trim().to_owned();
        if title_trimmed.is_empty() {
            edit.error = Some("회의 제목을 입력해 주세요.".into());
            return true;
        }
        if body_trimmed.is_empty() {
            edit.error = Some("구간 전체를 비울 수 없습니다.".into());
            return true;
        }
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
            return false;
        }
        match self
            .workspace
            .edit_transcript(&edit.meeting_id, blocks, title_edit)
        {
            Ok(()) => {
                self.refresh_overview();
                self.show_toast("전사문을 저장했습니다.", false);
                false
            }
            Err(err) => {
                edit.error = Some(err.to_string());
                true
            }
        }
    }

    fn submit_speaker_pick(&mut self, spk: &mut SpeakerModalState) -> bool {
        if spk.selected_idx >= spk.speakers.len() {
            spk.adding = true;
            spk.error = None;
            return true;
        }
        let (target_id, _) = spk.speakers[spk.selected_idx];
        if Some(target_id) == spk.source {
            return false;
        }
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
                false
            }
            Err(err) => {
                spk.error = Some(err.to_string());
                true
            }
        }
    }

    fn apply_settings_accent(&mut self, settings: &mut SettingsState, idx: usize) {
        settings.accent_idx = idx % AccentColor::ALL.len();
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

    fn apply_settings_language(&mut self, settings: &mut SettingsState, idx: usize) {
        settings.language_idx = idx % SUPPORTED_LANGUAGE_PRESETS.len();
        let (code, label) = SUPPORTED_LANGUAGE_PRESETS[settings.language_idx];
        match self.workspace.set_language(code) {
            Ok(outcome) => {
                self.refresh_overview();
                settings.doctor = setup::collect_doctor_report(&self.workspace).ok();
                settings.feedback = Some(format_save_feedback(
                    &format!("전사 언어: {label} ({code})"),
                    outcome,
                ));
                settings.error = None;
            }
            Err(err) => settings.error = Some(err.to_string()),
        }
    }

    fn save_settings_glossary(&mut self, settings: &mut SettingsState) {
        let terms = settings.glossary_editor.text().lines().map(str::to_owned).collect();
        match self.workspace.set_glossary(terms) {
            Ok(outcome) => {
                settings.feedback = Some(format_save_feedback("전사 용어 사전을 저장했습니다.", outcome));
                settings.error = None;
            }
            Err(err) => {
                settings.feedback = None;
                settings.error = Some(err.to_string());
            }
        }
    }

    fn save_settings_prompt(&mut self, settings: &mut SettingsState) {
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

    fn reset_settings_prompt(&mut self, settings: &mut SettingsState) {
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

    fn open_pick_model_modal(&self, slot: ModelSlot) -> Modal {
        let start = self.default_model_browse_dir();
        Modal::PickModel {
            slot,
            browser: FileBrowserState::new(start, slot.extensions()),
        }
    }

    fn finish_import_pick(&mut self, browser: &mut FileBrowserState, path: &Path) -> bool {
        if path.is_file() {
            self.import_file_path(path);
            false
        } else {
            browser.error = Some("오디오 파일(.m4a, .mp3, .wav)을 선택해 주세요.".into());
            true
        }
    }

    fn finish_model_pick(
        &mut self,
        slot: ModelSlot,
        browser: &mut FileBrowserState,
        path: &Path,
    ) -> bool {
        match self.workspace.set_model_path(slot, Some(path.to_path_buf())) {
            Ok(outcome) => {
                self.refresh_overview();
                let msg = format_save_feedback(
                    &format!("{} 경로 설정: {}", slot.label(), path.display()),
                    outcome,
                );
                self.show_toast(msg, false);
                false
            }
            Err(err) => {
                browser.error = Some(err.to_string());
                true
            }
        }
    }

    fn handle_modal_mouse(&mut self, mouse: MouseEvent) -> bool {
        let col = mouse.column;
        let row = mouse.row;
        match mouse.kind {
            MouseEventKind::Moved => {
                let prev = self
                    .hover_pos
                    .and_then(|(c, r)| self.modal_hit_at(c, r))
                    .map(|(i, _)| i);
                self.hover_pos = Some((col, row));
                let next = self.modal_hit_at(col, row).map(|(i, _)| i);
                prev != next
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                self.hover_pos = Some((col, row));
                let up = matches!(mouse.kind, MouseEventKind::ScrollUp);
                match &mut self.modal {
                    Some(Modal::ImportAudio(browser) | Modal::PickModel { browser, .. }) => {
                        browser.focus_input = false;
                        if up {
                            browser.selected = browser.selected.saturating_sub(1);
                        } else if !browser.entries.is_empty() {
                            browser.selected =
                                (browser.selected + 1).min(browser.entries.len() - 1);
                        }
                        true
                    }
                    Some(Modal::SpeakerChange(spk))
                        if spk.renaming.is_none() && !spk.adding =>
                    {
                        if up {
                            spk.selected_idx = spk.selected_idx.saturating_sub(1);
                        } else {
                            spk.selected_idx = (spk.selected_idx + 1).min(spk.speakers.len());
                        }
                        true
                    }
                    _ => false,
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.hover_pos = Some((col, row));
                let is_double = self.check_double_click(col, row);
                let hit = self.modal_hit_at(col, row).map(|(_, click)| click);

                if hit.is_none() {
                    if self.regions.modal_rect.width > 0
                        && !rect_contains(self.regions.modal_rect, col, row)
                    {
                        let Some(mut modal) = self.modal.take() else {
                            return false;
                        };
                        let keep = match &mut modal {
                            Modal::EditTranscript(_) => true,
                            Modal::SetupProgress(progress) if progress.running => true,
                            Modal::MeetingNote(note) => self.submit_note(note, false),
                            _ => false,
                        };
                        if keep && self.modal.is_none() {
                            self.modal = Some(modal);
                        }
                        return true;
                    }
                    return false;
                }

                let click = hit.unwrap();
                let Some(mut modal) = self.modal.take() else {
                    return false;
                };
                let mut keep = true;
                match (&mut modal, click) {
                    (_, ModalClick::CloseModal) => {
                        keep = match &mut modal {
                            Modal::SetupProgress(progress) if progress.running => true,
                            Modal::MeetingNote(note) => self.submit_note(note, false),
                            _ => false,
                        };
                    }
                    (Modal::NewRecordingTitle(input), ModalClick::ConfirmPrimary) => {
                        let title = input.as_str().trim().to_owned();
                        keep = false;
                        self.start_recording_with_title(&title);
                    }
                    (
                        Modal::EditTitle {
                            meeting_id,
                            original,
                            input,
                            error,
                        },
                        ModalClick::ConfirmPrimary,
                    ) => {
                        keep = self.submit_edit_title(meeting_id, original, input, error);
                    }
                    (Modal::MeetingNote(note), ModalClick::ConfirmPrimary) => {
                        keep = self.submit_note(note, true);
                    }
                    (Modal::MeetingNote(_), ModalClick::NoteTogglePin) => {
                        self.pinned_note = !self.pinned_note;
                    }
                    (Modal::EditTranscript(edit), ModalClick::ConfirmPrimary) => {
                        keep = self.submit_edit_transcript(edit);
                    }
                    (Modal::ConfirmDelete { id, error, .. }, ModalClick::ConfirmDeleteYes) => {
                        keep = self.submit_confirm_delete(id, error);
                    }
                    (Modal::ConfirmRetranscribe { meeting_id, .. }, ModalClick::ConfirmPrimary) => {
                        self.enqueue_retranscription(meeting_id, JobGlossary::Configured);
                        keep = false;
                    }
                    (
                        Modal::ConfirmRetranscribe {
                            meeting_id,
                            has_glossary: true,
                        },
                        ModalClick::RetranscribeWithoutGlossary,
                    ) => {
                        self.enqueue_retranscription(meeting_id, JobGlossary::Omit);
                        keep = false;
                    }
                    (Modal::TranscribeRecording { meeting_id }, ModalClick::ConfirmPrimary) => {
                        self.enqueue_transcription(meeting_id);
                        keep = false;
                    }
                    (Modal::ConfirmQuitRecording, ModalClick::ConfirmQuitSave) => {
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
                    (Modal::ConfirmQuitRecording, ModalClick::ConfirmQuitDiscard) => {
                        let _ = self.workspace.cancel_active_recording();
                        self.should_quit = true;
                        keep = false;
                    }
                    (
                        Modal::ImportAudio(browser) | Modal::PickModel { browser, .. },
                        ModalClick::BrowserFocusInput,
                    ) => {
                        browser.focus_input = true;
                    }
                    (Modal::ImportAudio(browser), ModalClick::BrowserRow(idx)) => {
                        browser.focus_input = false;
                        if idx < browser.entries.len() {
                            let activate = browser.selected == idx || is_double;
                            browser.selected = idx;
                            if activate {
                                let entry = browser.entries[idx].clone();
                                if entry.is_dir {
                                    browser.cd(entry.path);
                                } else {
                                    keep = self.finish_import_pick(browser, &entry.path);
                                }
                            }
                        }
                    }
                    (Modal::PickModel { slot, browser }, ModalClick::BrowserRow(idx)) => {
                        browser.focus_input = false;
                        let chosen_slot = *slot;
                        if idx < browser.entries.len() {
                            let activate = browser.selected == idx || is_double;
                            browser.selected = idx;
                            if activate {
                                let entry = browser.entries[idx].clone();
                                if entry.is_dir {
                                    browser.cd(entry.path);
                                } else {
                                    keep = self.finish_model_pick(chosen_slot, browser, &entry.path);
                                }
                            }
                        }
                    }
                    (Modal::SpeakerChange(spk), ModalClick::SpeakerRow(idx)) => {
                        spk.renaming = None;
                        spk.adding = false;
                        if idx < spk.speakers.len() {
                            let activate = spk.selected_idx == idx || is_double;
                            spk.selected_idx = idx;
                            if activate {
                                keep = self.submit_speaker_pick(spk);
                            }
                        }
                    }
                    (Modal::SpeakerChange(spk), ModalClick::SpeakerAddNew) => {
                        spk.renaming = None;
                        spk.selected_idx = spk.speakers.len();
                        spk.adding = true;
                        spk.error = None;
                    }
                    (Modal::SpeakerChange(spk), ModalClick::SpeakerScope(scope)) => {
                        spk.scope_idx = scope.min(2);
                    }
                    (Modal::Settings(settings), ModalClick::SettingsAccent(idx)) => {
                        settings.section = SettingsSection::Accent;
                        self.apply_settings_accent(settings, idx);
                    }
                    (Modal::Settings(settings), ModalClick::SettingsLanguage(idx)) => {
                        settings.section = SettingsSection::Language;
                        self.apply_settings_language(settings, idx);
                    }
                    (Modal::Settings(settings), ModalClick::SettingsSection(section)) => {
                        settings.section = section;
                    }
                    (Modal::Settings(settings), ModalClick::SettingsSaveGlossary) => {
                        settings.section = SettingsSection::Glossary;
                        self.save_settings_glossary(settings);
                    }
                    (Modal::Settings(settings), ModalClick::SettingsSavePrompt) => {
                        settings.section = SettingsSection::Prompt;
                        self.save_settings_prompt(settings);
                    }
                    (Modal::Settings(settings), ModalClick::SettingsResetPrompt) => {
                        settings.section = SettingsSection::Prompt;
                        self.reset_settings_prompt(settings);
                    }
                    (Modal::Settings(_), ModalClick::SettingsPickModel(slot)) => {
                        modal = self.open_pick_model_modal(slot);
                    }
                    (Modal::Settings(_), ModalClick::SettingsRunSetup) => {
                        keep = false;
                        self.start_background_setup(SetupOptions::default());
                    }
                    _ => {}
                }
                if keep && self.modal.is_none() {
                    self.modal = Some(modal);
                }
                true
            }
            _ => false,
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
            Modal::ConfirmRetranscribe {
                meeting_id,
                has_glossary,
            } => match key.code {
                KeyCode::Enter | KeyCode::Char('y') => {
                    self.enqueue_retranscription(meeting_id, JobGlossary::Configured);
                    keep = false;
                }
                KeyCode::Char('2') if *has_glossary => {
                    self.enqueue_retranscription(meeting_id, JobGlossary::Omit);
                    keep = false;
                }
                KeyCode::Esc | KeyCode::Char('n') => keep = false,
                _ => {}
            },
            Modal::TranscribeRecording { meeting_id } => match key.code {
                KeyCode::Enter | KeyCode::Char('p' | 'P') => {
                    self.enqueue_transcription(meeting_id);
                    keep = false;
                }
                KeyCode::Esc | KeyCode::Char('n') => keep = false,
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
                    keep = self.submit_confirm_delete(id, error);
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
                        keep = self.submit_edit_title(meeting_id, original, input, error);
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
                        keep = self.finish_import_pick(browser, &path);
                    }
                    BrowserAction::None => {}
                }
            }
            Modal::PickModel { slot, browser } => {
                let chosen_slot = *slot;
                match handle_file_browser_key(browser, key) {
                    BrowserAction::Cancel => keep = false,
                    BrowserAction::Picked(path) => {
                        keep = self.finish_model_pick(chosen_slot, browser, &path);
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
                        keep = self.submit_note(note, true);
                    }
                    KeyCode::Esc => {
                        keep = self.submit_note(note, false);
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
                        keep = self.submit_edit_transcript(edit);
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
                            keep = self.submit_speaker_pick(spk);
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
                            SettingsSection::Language => SettingsSection::Glossary,
                            SettingsSection::Glossary => SettingsSection::Prompt,
                            SettingsSection::Prompt => SettingsSection::Models,
                            SettingsSection::Models => SettingsSection::Accent,
                        };
                    }
                    KeyCode::BackTab => {
                        settings.section = match settings.section {
                            SettingsSection::Accent => SettingsSection::Models,
                            SettingsSection::Language => SettingsSection::Accent,
                            SettingsSection::Prompt => SettingsSection::Glossary,
                            SettingsSection::Glossary => SettingsSection::Language,
                            SettingsSection::Models => SettingsSection::Prompt,
                        };
                    }
                    _ => match settings.section {
                        SettingsSection::Accent => match key.code {
                            KeyCode::Left | KeyCode::Char('h') => {
                                let next = (settings.accent_idx + AccentColor::ALL.len() - 1)
                                    % AccentColor::ALL.len();
                                self.apply_settings_accent(settings, next);
                            }
                            KeyCode::Right | KeyCode::Char('l') => {
                                let next = (settings.accent_idx + 1) % AccentColor::ALL.len();
                                self.apply_settings_accent(settings, next);
                            }
                            KeyCode::Char('j') | KeyCode::Down => {
                                settings.section = SettingsSection::Language;
                            }
                            _ => {}
                        },
                        SettingsSection::Language => match key.code {
                            KeyCode::Left | KeyCode::Char('h') => {
                                let next = (settings.language_idx
                                    + SUPPORTED_LANGUAGE_PRESETS.len()
                                    - 1)
                                    % SUPPORTED_LANGUAGE_PRESETS.len();
                                self.apply_settings_language(settings, next);
                            }
                            KeyCode::Right | KeyCode::Char('l') => {
                                let next =
                                    (settings.language_idx + 1) % SUPPORTED_LANGUAGE_PRESETS.len();
                                self.apply_settings_language(settings, next);
                            }
                            KeyCode::Char('k') | KeyCode::Up => {
                                settings.section = SettingsSection::Accent;
                            }
                            KeyCode::Char('j') | KeyCode::Down => {
                                settings.section = SettingsSection::Glossary;
                            }
                            _ => {}
                        },
                        SettingsSection::Glossary => match key.code {
                            KeyCode::Char('s') if ctrl => self.save_settings_glossary(settings),
                            _ => {
                                settings.error = None;
                                settings.feedback = None;
                                settings.glossary_editor.handle_key(key);
                            }
                        },
                        SettingsSection::Prompt => match key.code {
                            KeyCode::Char('s') if ctrl => self.save_settings_prompt(settings),
                            KeyCode::Char('d') if ctrl => self.reset_settings_prompt(settings),
                            _ => {
                                settings.error = None;
                                settings.feedback = None;
                                settings.prompt_editor.handle_key(key);
                            }
                        },
                        SettingsSection::Models => match key.code {
                            KeyCode::Char('w') => {
                                modal = self.open_pick_model_modal(ModelSlot::Whisper);
                            }
                            KeyCode::Char('g') => {
                                modal = self.open_pick_model_modal(ModelSlot::Segmentation);
                            }
                            KeyCode::Char('b') => {
                                modal = self.open_pick_model_modal(ModelSlot::Embedding);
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

    fn scroll_detail(&mut self, delta: isize) {
        let turns = &self.regions.turn_lines;
        let Some(last) = turns.last() else { return };
        let height = usize::from(self.regions.detail_body.height);
        self.detail_scroll = self
            .detail_scroll
            .saturating_add_signed(delta)
            .min(last.end.saturating_sub(height));

        // Keep keyboard actions on a visible turn when paging or using the wheel.
        let first_visible = turns.partition_point(|lines| lines.end <= self.detail_scroll);
        let after_visible = turns.partition_point(|lines| lines.start < self.detail_scroll + height);
        if first_visible < after_visible {
            self.selected_turn_idx = self.selected_turn_idx.clamp(first_visible, after_visible - 1);
        }
    }

    fn move_turn_selection(&mut self, delta: isize) {
        let turns = &self.regions.turn_lines;
        if turns.is_empty() {
            return;
        }
        let next = self.selected_turn_idx.saturating_add_signed(delta).min(turns.len() - 1);
        if next == self.selected_turn_idx {
            return;
        }
        self.selected_turn_idx = next;
        let target = &turns[self.selected_turn_idx];
        let height = usize::from(self.regions.detail_body.height);
        if target.start < self.detail_scroll || target.len() >= height {
            self.detail_scroll = target.start;
        } else if target.end > self.detail_scroll + height {
            self.detail_scroll = target.end - height;
        }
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
                    self.modal = Some(Modal::TranscribeRecording { meeting_id: meeting.id });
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

    fn request_transcription(&mut self) {
        let Some(meeting) = self.selected_meeting() else {
            self.show_toast("먼저 전사할 회의를 선택하세요.", true);
            return;
        };
        let id = meeting.id.clone();
        match meeting.status.as_str() {
            "recording" => self.show_toast("녹음을 저장한 뒤 전사를 시작할 수 있습니다.", true),
            "queued" | "transcribing" => {
                self.show_toast("이 회의는 전사 대기 중이거나 전사 중입니다.", false)
            }
            "ready" | "failed"
                if matches!(
                    meeting.diarization.status.as_deref(),
                    Some("queued" | "running")
                ) =>
            {
                self.show_toast(
                    "이 회의의 참여자 분리가 끝나면 다시 전사할 수 있습니다.",
                    false,
                );
            }
            "ready" | "failed" if meeting.status == "ready" || !meeting.segments.is_empty() => {
                let has_glossary = !self
                    .workspace
                    .config_snapshot()
                    .file_config
                    .glossary
                    .is_empty();
                self.modal = Some(Modal::ConfirmRetranscribe {
                    meeting_id: id,
                    has_glossary,
                });
            }
            "waiting" | "failed" => self.enqueue_transcription(&id),
            _ => self.show_toast("현재 상태에서 전사를 시작할 수 없습니다.", true),
        }
    }

    fn enqueue_retranscription(&mut self, meeting_id: &str, glossary: JobGlossary) {
        match self.workspace.retranscribe(meeting_id, glossary) {
            Ok(()) => {
                self.pending_retranscriptions.insert(meeting_id.to_owned());
                let message = match glossary {
                    JobGlossary::Configured => "원본 재전사를 대기열에 추가했습니다.",
                    JobGlossary::Omit => "이번 원본 재전사는 용어 사전 없이 진행합니다.",
                };
                self.show_toast(message, false);
                self.refresh_overview();
            }
            Err(err) => self.show_toast(err.to_string(), true),
        }
    }

    fn retry_or_start_selected(&mut self) {
        let Some(meeting) = self.selected_meeting().cloned() else {
            return;
        };
        if matches!(meeting.status.as_str(), "waiting" | "failed") {
            self.request_transcription();
        } else if meeting.diarization.status.as_deref() == Some("failed") {
            self.retry_speakers();
        }
    }

    fn enqueue_transcription(&mut self, meeting_id: &str) {
        match self.workspace.start_processing(meeting_id) {
            Ok(()) => {
                self.refresh_overview();
                self.show_toast("전체 원본 전사를 대기열에 추가했습니다.", false);
            }
            Err(err) => self.show_toast(err.to_string(), true),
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
            glossary_editor: MultilineEditor::new(&self.workspace.config_snapshot().file_config.glossary.join("\n")),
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

    fn active_processing(
        &self,
        meeting: &Meeting,
    ) -> Option<&crate::workspace::ProcessingProgress> {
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
    }

    pub fn active_processing_percent(&self, meeting: &Meeting) -> Option<u8> {
        self.active_processing(meeting)?.phase.percent()
    }

    pub fn active_processing_detail(&self, meeting: &Meeting) -> Option<String> {
        use crate::pipeline::JobProgress;
        let job = self.active_processing(meeting)?;
        let label = match job.phase {
            JobProgress::Preparing => "준비",
            JobProgress::ConvertingAudio => "오디오 변환",
            JobProgress::StartingEngine => "Whisper 시작",
            JobProgress::Inference(_) => "Whisper",
            JobProgress::RetryingWithoutGlossary(_) => "용어 사전 없이 재전사",
            JobProgress::CheckingRepeats => "반복 구간 재확인",
            JobProgress::Saving => "결과 저장",
        };
        let elapsed = job.started.elapsed().as_secs();
        Some(format!(
            "{label} · {}:{:02} 경과",
            elapsed / 60,
            elapsed % 60
        ))
    }

    pub fn setup_needed(&self) -> bool {
        !self.overview.models_ready || !self.overview.missing_engines.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HoverTarget {
    None,
    Divider,
    SearchBox,
    Seekbar,
    PinnedNote,
    Button(usize),
    MeetingRow(usize),
    TurnRow(usize),
    ContextItem(usize),
    ModalHit(usize),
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

// Only compatibility jamo are unambiguous here. A Unicode syllable in NFD
// arrives as successive conjoining jamo, which must not run commands.
fn dubeolsik_command_key(mut event: KeyEvent) -> KeyEvent {
    let KeyCode::Char(ch) = event.code else {
        return event;
    };
    if !(event.modifiers - KeyModifiers::SHIFT).is_empty() {
        return event;
    }
    let shifted = event.modifiers.contains(KeyModifiers::SHIFT);
    let letter: char = match ch {
        'ㅂ' => 'q',
        'ㄷ' => 'e',
        'ㄱ' => 'r',
        'ㄲ' => 'R',
        'ㅅ' => 't',
        'ㅛ' => 'y',
        'ㅑ' => 'i',
        'ㅔ' => 'p',
        'ㅖ' => 'P',
        'ㅁ' => 'a',
        'ㄴ' => 's',
        // ㅇ can mean d (delete) or D (download). Plain text loses Shift.
        'ㅇ' if shifted => 'D',
        'ㅎ' => 'g',
        'ㅗ' => 'h',
        'ㅓ' => 'j',
        'ㅏ' => 'k',
        'ㅣ' => 'l',
        'ㅌ' => 'x',
        'ㅊ' => 'c',
        'ㅜ' => 'n',
        'ㅡ' => 'm',
        _ => return event,
    };
    event.code = KeyCode::Char(if shifted {
        letter.to_ascii_uppercase()
    } else {
        letter
    });
    event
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
        } else if !app.overview.processing_progress.is_empty()
            && last_tick_refresh.elapsed() >= Duration::from_secs(1)
        {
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
            if app.handle_event(ev) {
                needs_draw = true;
            }
            while event::poll(Duration::ZERO)? {
                let ev = event::read()?;
                if app.handle_event(ev) {
                    needs_draw = true;
                }
                if app.should_quit {
                    break;
                }
            }
        }
    }

    drop(app);
    workspace.shutdown();
    let _ = &diarization::ENGINE;
    Ok(())
}

#[cfg(test)]
mod shortcut_tests {
    use super::*;
    use crate::config::RuntimeConfig;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn two_set_jamo_preserve_shift_boundaries_and_composed_text() {
        for (ch, expected) in [
            ('ㅓ', 'j'),
            ('ᅥ', 'ᅥ'),
            ('ㅏ', 'k'),
            ('ㅊ', 'c'),
            ('ㅖ', 'P'),
            ('ㄲ', 'R'),
            ('ㅎ', 'g'),
            ('ㅇ', 'ㅇ'),
            ('간', '간'),
            ('x', 'x'),
        ] {
            assert_eq!(
                dubeolsik_command_key(key(KeyCode::Char(ch))).code,
                KeyCode::Char(expected)
            );
        }
        let shifted = KeyEvent::new(KeyCode::Char('ㅎ'), KeyModifiers::SHIFT);
        assert_eq!(dubeolsik_command_key(shifted).code, KeyCode::Char('G'));
        for modifier in [
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
            KeyModifiers::SUPER,
        ] {
            let modified = KeyEvent::new(KeyCode::Char('ㅂ'), modifier);
            assert_eq!(dubeolsik_command_key(modified), modified);
        }
    }

    #[test]
    fn normal_commands_do_not_interpret_search_editor_or_paste_text() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let workspace = Workspace::open(RuntimeConfig::for_test(scratch.path().to_owned()))?;
        let mut app = AppState::new(workspace)?;

        app.handle_event(Event::Paste("ㅂ".into()));
        for ch in "밖밖".chars() {
            app.handle_event(Event::Key(key(KeyCode::Char(ch))));
        }
        assert!(!app.should_quit);
        app.handle_event(Event::Key(key(KeyCode::Char('/'))));
        for ch in "ㅂ회의".chars() {
            app.handle_event(Event::Key(key(KeyCode::Char(ch))));
        }
        assert_eq!(app.search_query.as_str(), "ㅂ회의");
        app.handle_event(Event::Key(key(KeyCode::Esc)));
        app.modal = Some(Modal::NewRecordingTitle(LineInput::default()));
        app.handle_event(Event::Key(key(KeyCode::Char('ㅂ'))));
        app.handle_event(Event::Paste("한글 ㅖ".into()));
        let Some(Modal::NewRecordingTitle(title)) = &app.modal else {
            panic!("expected title editor")
        };
        assert_eq!(title.as_str(), "ㅂ한글 ㅖ");
        assert!(!app.should_quit);

        app.handle_event(Event::Key(key(KeyCode::Esc)));
        app.handle_event(Event::Key(key(KeyCode::Char('ㅣ'))));
        assert_eq!(app.focus, Focus::Detail);
        app.handle_event(Event::Key(key(KeyCode::Char('ㅂ'))));
        assert!(app.should_quit);
        Ok(())
    }

    #[test]
    fn function_key_menu_runs_actions_without_latin_letters() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let workspace = Workspace::open(RuntimeConfig::for_test(scratch.path().to_owned()))?;
        let mut app = AppState::new(workspace)?;
        app.handle_event(Event::Key(key(KeyCode::F(2))));
        assert_eq!(app.context_menu.as_ref().unwrap().title, "작업 메뉴");
        app.handle_event(Event::Key(key(KeyCode::Down)));
        app.handle_event(Event::Key(key(KeyCode::Enter)));
        assert!(matches!(app.modal, Some(Modal::ImportAudio(_))));

        app.handle_event(Event::Key(key(KeyCode::Esc)));
        app.handle_event(Event::Key(key(KeyCode::F(2))));
        app.handle_event(Event::Key(key(KeyCode::Char('ㅓ'))));
        assert_eq!(app.context_menu.as_ref().unwrap().selected, 1);
        app.handle_event(Event::Key(key(KeyCode::Esc)));
        assert!(app.context_menu.is_none());
        Ok(())
    }
}
