mod app;
mod clipboard;
mod config;
mod diarization;
mod editor;
mod pipeline;
mod player;
mod processing_queue;
mod recording;
mod setup;
mod store;
mod transcript;
mod tui;
mod workspace;

use crate::{
    config::{expand_path_buf, Config, RuntimeConfig},
    setup::SetupOptions,
    workspace::Workspace,
};
use clap::{Parser, Subcommand};
use std::io::{self, IsTerminal, Write};
use std::{fs, path::PathBuf, process, thread, time::Duration};

pub const INTERRUPTED: &str = "앱이 종료되어 처리가 중단되었습니다. 다시 시도할 수 있습니다.";
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Parser, Debug)]
#[command(
    name = "sotes",
    version,
    about = "오프라인 회의 녹음 · 음성 전사 · 화자 분리 TUI"
)]
struct Cli {
    /// 설정 파일 경로 (기본값: ~/.sotes/config.toml; 기존 XDG 설정이 있으면 유지)
    #[arg(short, long, global = true, env = "SOTES_CONFIG", value_name = "FILE")]
    config: Option<PathBuf>,

    /// 회의 녹음 및 SQLite 저장 폴더 (기본값: ~/.sotes; 기존 XDG 데이터가 있으면 유지)
    #[arg(long, global = true, env = "SOTES_DATA_DIR", value_name = "DIR")]
    data_dir: Option<PathBuf>,

    /// 전사 언어 코드 재정의 (예: ko, en, ja, zh, auto)
    #[arg(short, long, global = true, env = "SOTES_LANGUAGE", value_name = "LANG")]
    language: Option<String>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// 설정·엔진·모델 경로 상태 점검
    Doctor,
    /// 설정 파일 경로 확인, 기본 템플릿 생성, 또는 현재 유효 설정 출력
    Config {
        /// 설정 파일 경로만 출력
        #[arg(long)]
        path: bool,
        /// 기본 config.toml 템플릿 생성 (이미 있으면 덮어쓰지 않음)
        #[arg(long)]
        init: bool,
    },
    /// 누락된 실행 엔진 및 기본 모델을 자동 다운로드
    Setup {
        /// 실행 엔진(ffmpeg, whisper-cli, sherpa-onnx)만 준비
        #[arg(long)]
        engines: bool,
        /// Whisper 기본 모델만 다운로드
        #[arg(long)]
        models: bool,
        /// 화자 분리(segmentation + embedding) 기본 모델만 다운로드
        #[arg(long)]
        speakers: bool,
    },
    /// 오디오 파일(.m4a/.mp3/.wav) 가져오기
    Import {
        /// 가져올 오디오 파일 경로
        path: PathBuf,
        /// 전사 및 화자 분리 완료까지 대기한 뒤 결과 출력
        #[arg(long)]
        wait: bool,
    },
}

fn run_config_cli(cfg: &RuntimeConfig, path_only: bool, init: bool) -> Result<()> {
    if path_only {
        println!("{}", cfg.config_path.display());
        return Ok(());
    }
    if init {
        if cfg.config_path.exists() {
            return Err(format!(
                "설정 파일이 이미 존재합니다: {}",
                cfg.config_path.display()
            )
            .into());
        }
        if let Some(parent) = cfg.config_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&cfg.config_path, RuntimeConfig::default_template_toml())?;
        println!("기본 설정 파일을 생성했습니다: {}", cfg.config_path.display());
        return Ok(());
    }

    let effective = Config {
        data_dir: Some(cfg.data_dir()?.to_string_lossy().into_owned()),
        language: cfg.language().to_owned(),
        glossary: cfg.file_config.glossary.clone(),
        accent: cfg.accent(),
        summary_prompt: cfg.file_config.summary_prompt.clone(),
        engines: cfg.file_config.engines.clone(),
        models: cfg.file_config.models.clone(),
    };
    println!("# {}", cfg.config_path.display());
    print!("{}", toml::to_string_pretty(&effective)?);
    Ok(())
}

fn run_import_cli(
    workspace: &std::sync::Arc<Workspace>,
    path: &std::path::Path,
    wait: bool,
) -> Result<()> {
    let meeting = workspace.import_audio(path)?;
    println!("가져오기 완료: {} ({})", meeting.title, meeting.id);
    if !wait {
        println!("상태: {} — TUI(sotes)에서 결과를 확인하세요.", meeting.status);
        return Ok(());
    }
    if meeting.status == "waiting" {
        return Err(
            "전사에 필요한 Whisper 모델 또는 실행 엔진(ffmpeg, whisper-cli)이 준비되지 않았습니다. 'sotes doctor'로 확인하세요."
                .into(),
        );
    }

    let mut last_status = String::new();
    let mut last_percent: Option<u8> = None;
    loop {
        let overview = workspace.overview()?;
        let Some(current) = overview.meetings.iter().find(|m| m.id == meeting.id) else {
            return Err("가져온 회의 항목을 찾을 수 없습니다.".into());
        };
        let diarization_status = current.diarization.status.as_deref().unwrap_or("");
        let state_label = format!("{}:{diarization_status}", current.status);
        let pct = overview
            .processing_progress
            .iter()
            .find(|p| p.meeting_id == meeting.id)
            .and_then(|p| p.phase.percent());

        if state_label != last_status || pct != last_percent {
            match (current.status.as_str(), diarization_status, pct) {
                ("queued", _, _) => println!("전사 대기 중..."),
                ("transcribing", _, Some(p)) => println!("전사 중... {p}%"),
                ("transcribing", _, None) => println!("전사 중..."),
                ("ready", "queued", _) => println!("전사 완료. 참여자 분리 대기 중..."),
                ("ready", "running", Some(p)) => println!("참여자 분리 중... {p}%"),
                ("ready", "running", None) => println!("참여자 분리 중..."),
                _ => {}
            }
            last_status = state_label;
            last_percent = pct;
        }

        if current.status == "failed" {
            let reason = current.error.as_deref().unwrap_or("전사 실패");
            return Err(reason.into());
        }
        if current.status == "ready"
            && !matches!(
                current.diarization.status.as_deref(),
                Some("queued" | "running")
            )
        {
            println!(
                "처리 완료: {}개 구간 ({:.1}초)",
                current.segments.len(),
                current.duration
            );
            if current.diarization.status.as_deref() == Some("failed") {
                if let Some(err) = &current.diarization.error {
                    eprintln!("참고 — 참여자 분리 실패: {err}");
                }
            }
            let turns = crate::transcript::group_transcript(
                &current.segments,
                (!current.diarization.needs_review
                    && !current.diarization.labels.speakers.is_empty())
                .then_some(&current.diarization.labels.assignments),
                true,
                &current.diarization.labels.linked_segments,
            );
            println!();
            println!(
                "{}",
                crate::transcript::format_copy_transcript(
                    &turns,
                    &current.diarization.labels.speakers
                )
            );
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }
    Ok(())
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let runtime_cfg = RuntimeConfig::load(cli.config, cli.data_dir, cli.language)?;

    if let Some(Commands::Config { path, init }) = cli.command {
        return run_config_cli(&runtime_cfg, path, init);
    }

    let workspace = Workspace::open(runtime_cfg)?;

    match cli.command {
        None => app::run_tui(workspace),
        Some(Commands::Doctor) => setup::print_doctor_report(&workspace),
        Some(Commands::Import { path, wait }) => {
            let expanded = expand_path_buf(&path);
            run_import_cli(&workspace, &expanded, wait)
        }
        Some(Commands::Setup {
            engines,
            models,
            speakers,
        }) => {
            let opts = SetupOptions {
                engines,
                models,
                speakers,
            };
            let interactive = io::stdout().is_terminal();
            let mut updating = false;
            let result = setup::run_setup(&workspace, opts, |msg| {
                if updating {
                    print!("\r\x1b[2K");
                }
                match msg {
                    setup::SetupUpdate::Transfer(line) if interactive => {
                        print!("{line}");
                        let _ = io::stdout().flush();
                        updating = true;
                    }
                    setup::SetupUpdate::Stage(line) | setup::SetupUpdate::Transfer(line) => {
                        println!("-> {line}");
                        updating = false;
                    }
                }
            });
            if updating {
                println!();
            }
            let summary = result?;
            println!("\n설치 결과:");
            for msg in summary.messages {
                println!("  • {msg}");
            }
            Ok(())
        }
        Some(Commands::Config { .. }) => unreachable!(),
    }
}

fn main() {
    if let Err(err) = run() {
        eprintln!("오류: {err}");
        process::exit(1);
    }
}
