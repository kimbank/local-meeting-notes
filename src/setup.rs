use crate::{
    diarization,
    store::{EMBEDDING, SEGMENTATION, WHISPER},
    workspace::Workspace,
    Result,
};
use std::{
    env, fs,
    io::{Read, Seek},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

const SHERPA_RELEASE_ARM64_URL: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.3/sherpa-onnx-v2.0.3-osx-arm64-static-no-tts.tar.bz2";
const WHISPER_MODEL_URL: &str =
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin";
const SHERPA_SEGMENTATION_URL: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-segmentation-models/sherpa-onnx-pyannote-segmentation-3-0.tar.bz2";
const SHERPA_EMBEDDING_URL: &str = "https://huggingface.co/csukuangfj/speaker-embedding-models/resolve/main/3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx";

pub enum SetupUpdate {
    Stage(String),
    Transfer(String),
}

#[derive(Clone, Debug)]
pub struct EngineCheck {
    pub name: &'static str,
    pub required: bool,
    pub path: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct DoctorReport {
    pub config_path: PathBuf,
    pub config_exists: bool,
    pub language: String,
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub meeting_count: usize,
    pub engines: Vec<EngineCheck>,
    pub whisper_model: Option<PathBuf>,
    pub speaker_models: Option<(PathBuf, PathBuf)>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SetupOptions {
    pub engines: bool,
    pub models: bool,
    pub speakers: bool,
}

impl SetupOptions {
    pub fn normalized(self) -> Self {
        if !self.engines && !self.models && !self.speakers {
            Self {
                engines: true,
                models: true,
                speakers: true,
            }
        } else {
            self
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SetupSummary {
    pub messages: Vec<String>,
}

pub fn collect_doctor_report(workspace: &Workspace) -> Result<DoctorReport> {
    let cfg = workspace.config_snapshot();
    let data_dir = cfg.data_dir()?;
    let meetings = workspace.store.list()?;
    let whisper_model = cfg.whisper_model().map(|m| m.whisper);
    let speaker_models = cfg.speaker_models().map(|s| (s.segmentation, s.embedding));
    let engines = vec![
        EngineCheck {
            name: "ffmpeg",
            required: true,
            path: cfg.engine("ffmpeg"),
        },
        EngineCheck {
            name: "whisper-cli",
            required: true,
            path: cfg.engine("whisper-cli"),
        },
        EngineCheck {
            name: diarization::ENGINE,
            required: false,
            path: cfg.engine(diarization::ENGINE),
        },
    ];
    Ok(DoctorReport {
        config_exists: cfg.config_path.exists(),
        config_path: cfg.config_path.clone(),
        language: cfg.language().to_owned(),
        db_path: data_dir.join("meetings.sqlite"),
        data_dir,
        meeting_count: meetings.len(),
        engines,
        whisper_model,
        speaker_models,
    })
}

pub fn print_doctor_report(workspace: &Workspace) -> Result<()> {
    let report = collect_doctor_report(workspace)?;
    println!("Sotes 진단 결과");
    println!(
        "  설정 파일   : {} ({})",
        report.config_path.display(),
        if report.config_exists {
            "로드됨"
        } else {
            "파일 없음 · 기본값 사용 중"
        }
    );
    println!("  데이터 폴더 : {}", report.data_dir.display());
    println!(
        "  SQLite DB   : {} (저장된 회의 {}건)",
        report.db_path.display(),
        report.meeting_count
    );
    println!("  전사 언어   : {}", report.language);
    println!("  엔진 탐색   :");
    for engine in &report.engines {
        let tag = if engine.required { "필수" } else { "선택" };
        match &engine.path {
            Some(path) => println!("    [OK]   {} ({}) -> {}", engine.name, tag, path.display()),
            None => println!("    [MISS] {} ({})", engine.name, tag),
        }
    }
    println!("  모델 파일   :");
    match &report.whisper_model {
        Some(path) => println!("    [OK]   whisper      -> {}", path.display()),
        None => println!("    [MISS] whisper      ({WHISPER})"),
    }
    match &report.speaker_models {
        Some((seg, emb)) => {
            println!("    [OK]   segmentation -> {}", seg.display());
            println!("    [OK]   embedding    -> {}", emb.display());
        }
        None => {
            println!("    [MISS] speakers     ({SEGMENTATION} + {EMBEDDING})");
        }
    }
    let missing_required = report
        .engines
        .iter()
        .any(|engine| engine.required && engine.path.is_none())
        || report.whisper_model.is_none();
    if missing_required {
        println!(
            "\n누락된 구성 요소가 있습니다. {} 에서 경로를 지정하거나 아래 명령으로 다운로드할 수 있습니다:",
            report.config_path.display()
        );
        println!("  sotes config --init");
        println!("  sotes setup");
    } else {
        println!("\n필수 전사 환경이 준비되었습니다.");
    }
    Ok(())
}

pub fn run_setup(
    workspace: &Workspace,
    options: SetupOptions,
    mut on_progress: impl FnMut(SetupUpdate),
) -> Result<SetupSummary> {
    let opts = options.normalized();
    let mut summary = SetupSummary::default();

    if opts.engines {
        setup_engines(workspace, &mut on_progress, &mut summary)?;
    }
    if opts.models {
        setup_whisper_model(workspace, &mut on_progress, &mut summary)?;
    }
    if opts.speakers {
        setup_speaker_models(workspace, &mut on_progress, &mut summary)?;
    }
    workspace.bump_revision();
    Ok(summary)
}

fn setup_engines(
    workspace: &Workspace,
    on_progress: &mut impl FnMut(SetupUpdate),
    summary: &mut SetupSummary,
) -> Result<()> {
    let cfg = workspace.config_snapshot();
    if cfg.engine("ffmpeg").is_some() {
        summary.messages.push("ffmpeg: 이미 준비됨".into());
    } else {
        on_progress(SetupUpdate::Stage("ffmpeg 설치 중 (Homebrew)...".into()));
        install_via_homebrew("ffmpeg")?;
        if cfg.engine("ffmpeg").is_none() {
            return Err("ffmpeg 설치 후에도 실행 파일을 찾을 수 없습니다.".into());
        }
        summary.messages.push("ffmpeg: 설치 완료".into());
    }

    if cfg.engine("whisper-cli").is_some() {
        summary.messages.push("whisper-cli: 이미 준비됨".into());
    } else {
        on_progress(SetupUpdate::Stage(
            "whisper-cpp 설치 중 (Homebrew)...".into(),
        ));
        install_via_homebrew("whisper-cpp")?;
        if cfg.engine("whisper-cli").is_none() {
            return Err("whisper-cpp 설치 후에도 whisper-cli 실행 파일을 찾을 수 없습니다.".into());
        }
        summary.messages.push("whisper-cli: 설치 완료".into());
    }

    if cfg.engine(diarization::ENGINE).is_some() {
        summary
            .messages
            .push(format!("{}: 이미 준비됨", diarization::ENGINE));
    } else {
        install_sherpa_engine(&cfg, on_progress)?;
        summary
            .messages
            .push(format!("{}: 설치 완료", diarization::ENGINE));
    }

    Ok(())
}

fn install_via_homebrew(formula: &str) -> Result<()> {
    if !cfg!(target_os = "macos") {
        return Err(format!("{formula} 자동 설치는 macOS Homebrew 환경에서 지원합니다.").into());
    }
    let brew = find_brew().ok_or_else(|| {
        format!(
            "Homebrew(brew)를 찾을 수 없습니다. Nix 또는 패키지 매니저로 '{formula}'를 직접 설치해 주세요."
        )
    })?;
    let output = Command::new(brew)
        .args(["install", formula])
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty());
        let mut message = format!("brew install {formula} 실패 ({})", output.status);
        if let Some(detail) = detail {
            message.push_str(" — ");
            message.extend(detail.chars().filter(|c| !c.is_control()).take(300));
        }
        return Err(message.into());
    }
    Ok(())
}

fn find_brew() -> Option<PathBuf> {
    for candidate in ["/opt/homebrew/bin/brew", "/usr/local/bin/brew"] {
        let path = PathBuf::from(candidate);
        if path.is_file() {
            return Some(path);
        }
    }
    env::var_os("PATH").and_then(|path_var| {
        env::split_paths(&path_var)
            .map(|dir| dir.join("brew"))
            .find(|path| path.is_file())
    })
}

fn install_sherpa_engine(
    cfg: &crate::config::RuntimeConfig,
    on_progress: &mut impl FnMut(SetupUpdate),
) -> Result<()> {
    if !(cfg!(target_os = "macos") && cfg!(target_arch = "aarch64")) {
        return Err(format!(
            "{} 자동 다운로드는 현재 Apple Silicon macOS(arm64)에서 지원합니다.",
            diarization::ENGINE
        )
        .into());
    }
    on_progress(SetupUpdate::Stage(
        "sherpa-onnx 실행 엔진 다운로드 중...".into(),
    ));
    let work = tempfile::tempdir()?;
    let archive = work.path().join("sherpa-onnx.tar.bz2");
    download_file(
        SHERPA_RELEASE_ARM64_URL,
        &archive,
        "sherpa-onnx",
        on_progress,
    )?;

    on_progress(SetupUpdate::Stage("sherpa-onnx 압축 해제 중...".into()));
    let extract_dir = work.path().join("extracted");
    fs::create_dir_all(&extract_dir)?;
    extract_tar_bz2(&archive, &extract_dir)?;

    let source_bin = find_named_file(&extract_dir, diarization::ENGINE).ok_or_else(|| {
        format!(
            "다운로드한 아카이브에서 {}를 찾을 수 없습니다.",
            diarization::ENGINE
        )
    })?;
    let engines_dir = cfg.engines_dir()?;
    fs::create_dir_all(&engines_dir)?;
    let dest = engines_dir.join(diarization::ENGINE);
    let temp_dest = engines_dir.join(format!("{}.tmp", diarization::ENGINE));
    fs::copy(&source_bin, &temp_dest)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&temp_dest, fs::Permissions::from_mode(0o755))?;
    }
    fs::rename(&temp_dest, &dest)?;
    strip_quarantine(&dest);
    Ok(())
}

fn setup_whisper_model(
    workspace: &Workspace,
    on_progress: &mut impl FnMut(SetupUpdate),
    summary: &mut SetupSummary,
) -> Result<()> {
    let cfg = workspace.config_snapshot();
    if let Some(existing) = cfg.whisper_model() {
        summary.messages.push(format!(
            "{WHISPER}: 이미 준비됨 ({})",
            existing.whisper.display()
        ));
        return Ok(());
    }
    let models_dir = cfg.models_dir()?;
    fs::create_dir_all(&models_dir)?;
    let dest = models_dir.join(WHISPER);
    let tmp = models_dir.join(format!("{WHISPER}.tmp"));

    on_progress(SetupUpdate::Stage(
        "Whisper Large V3 Turbo 모델 다운로드 중...".into(),
    ));
    download_file(WHISPER_MODEL_URL, &tmp, WHISPER, on_progress)?;
    fs::rename(&tmp, &dest)?;
    summary
        .messages
        .push(format!("{WHISPER}: 다운로드 완료 ({})", dest.display()));
    Ok(())
}

fn setup_speaker_models(
    workspace: &Workspace,
    on_progress: &mut impl FnMut(SetupUpdate),
    summary: &mut SetupSummary,
) -> Result<()> {
    let cfg = workspace.config_snapshot();
    if cfg.speaker_models().is_some() {
        summary
            .messages
            .push(format!("{SEGMENTATION} + {EMBEDDING}: 이미 준비됨"));
        return Ok(());
    }
    let models_dir = cfg.models_dir()?;
    fs::create_dir_all(&models_dir)?;
    let work = tempfile::tempdir()?;
    let extract = work.path().join("seg-extract");
    fs::create_dir_all(&extract)?;

    on_progress(SetupUpdate::Stage(
        "화자 분할 모델(segmentation.onnx) 다운로드 중...".into(),
    ));
    let seg_archive = work.path().join("segmentation.tar.bz2");
    download_file(
        SHERPA_SEGMENTATION_URL,
        &seg_archive,
        SEGMENTATION,
        on_progress,
    )?;
    on_progress(SetupUpdate::Stage("화자 분할 모델 압축 해제 중...".into()));
    extract_tar_bz2(&seg_archive, &extract)?;
    let model_onnx = find_named_file(&extract, "model.onnx")
        .ok_or("segmentation 아카이브에서 model.onnx를 찾을 수 없습니다.")?;
    let seg_tmp = models_dir.join(format!("{SEGMENTATION}.tmp"));
    fs::copy(model_onnx, &seg_tmp)?;
    fs::rename(&seg_tmp, models_dir.join(SEGMENTATION))?;

    on_progress(SetupUpdate::Stage(
        "화자 임베딩 모델(embedding.onnx) 다운로드 중...".into(),
    ));
    let emb_tmp = models_dir.join(format!("{EMBEDDING}.tmp"));
    download_file(SHERPA_EMBEDDING_URL, &emb_tmp, EMBEDDING, on_progress)?;
    fs::rename(&emb_tmp, models_dir.join(EMBEDDING))?;

    summary.messages.push(format!(
        "{SEGMENTATION} + {EMBEDDING}: 다운로드 완료 ({})",
        models_dir.display()
    ));
    Ok(())
}

// Redirect and proxy responses may have their own Content-Length.
fn response_length(headers: &str) -> Option<u64> {
    let mut length = None;
    let mut ok = false;
    for line in headers.lines() {
        if line.starts_with("HTTP/") {
            ok = line.split_whitespace().nth(1) == Some("200");
            length = None;
        } else if let Some((name, value)) = line.split_once(':') {
            if ok && name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().ok();
            }
        }
    }
    length.filter(|&n| n > 0)
}

fn download_file(
    url: &str,
    dest: &Path,
    label: &str,
    progress: &mut impl FnMut(SetupUpdate),
) -> Result<()> {
    let curl = if Path::new("/usr/bin/curl").is_file() {
        "/usr/bin/curl"
    } else {
        "curl"
    };
    let headers = tempfile::NamedTempFile::new()?;
    let mut errors = tempfile::tempfile()?;
    let mut child = Command::new(curl)
        .args(["-fsSL", "--retry", "2", "--dump-header"])
        .arg(headers.path())
        .arg("-o")
        .arg(dest)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(errors.try_clone()?)
        .spawn()?;
    let mut previous = String::new();
    loop {
        let status = child.try_wait()?;
        if let Some(status) = status {
            if !status.success() {
                errors.rewind()?;
                let mut message = String::new();
                errors.read_to_string(&mut message)?;
                return Err(format!("{label} 다운로드 실패 ({status}): {}", message.trim()).into());
            }
        }
        let bytes = fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
        let mib = bytes as f64 / 1_048_576.0;
        let raw = fs::read(headers.path()).unwrap_or_default();
        let detail = match response_length(&String::from_utf8_lossy(&raw)) {
            Some(total) => format!(
                "{mib:.1} / {:.1} MiB ({:.0}%)",
                total as f64 / 1_048_576.0,
                100.0 * bytes as f64 / total as f64
            ),
            None => format!("{mib:.1} MiB 수신"),
        };
        if status.is_some() {
            progress(SetupUpdate::Stage(format!(
                "{label} 다운로드 완료 · {detail}"
            )));
            return Ok(());
        }
        if previous != detail {
            progress(SetupUpdate::Transfer(format!("{label} · {detail}")));
            previous = detail;
        }
        std::thread::sleep(Duration::from_millis(750));
    }
}

fn extract_tar_bz2(archive: &Path, dest: &Path) -> Result<()> {
    let tar = if Path::new("/usr/bin/tar").is_file() {
        "/usr/bin/tar"
    } else {
        "tar"
    };
    let output = Command::new(tar)
        .arg("-xjf")
        .arg(archive)
        .arg("-C")
        .arg(dest)
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("압축 해제 실패: {}", stderr.trim()).into());
    }
    Ok(())
}

fn find_named_file(root: &Path, target: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_named_file(&path, target) {
                return Some(found);
            }
        } else if path.file_name().and_then(|n| n.to_str()) == Some(target) {
            return Some(path);
        }
    }
    None
}

fn strip_quarantine(path: &Path) {
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("/usr/bin/xattr")
            .args(["-d", "com.apple.quarantine"])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
    }
}

#[cfg(test)]
mod download_tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[test]
    fn reports_received_bytes_and_completion_for_a_slow_download() -> Result<()> {
        let server = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}/model", server.local_addr()?);
        let sender = std::thread::spawn(move || -> std::io::Result<()> {
            let (mut socket, _) = server.accept()?;
            for line in BufReader::new(&socket).lines() {
                if line?.is_empty() {
                    break;
                }
            }
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2097152\r\n\r\n")?;
            let chunk = vec![0; 1_048_576];
            socket.write_all(&chunk)?;
            std::thread::sleep(Duration::from_secs(2));
            socket.write_all(&chunk)
        });
        let dir = tempfile::tempdir()?;
        let mut events = Vec::new();
        download_file(&url, &dir.path().join("model"), "model", &mut |e| {
            events.push(e)
        })?;
        sender.join().unwrap()?;
        assert!(events.iter().any(
            |e| matches!(e, SetupUpdate::Transfer(line) if line.contains("1.0 / 2.0 MiB (50%)"))
        ));
        assert!(matches!(events.last(), Some(SetupUpdate::Stage(line)) if line.contains("100%")));
        Ok(())
    }

    #[test]
    fn unknown_size_after_redirect_has_no_percentage() {
        assert_eq!(response_length("HTTP/2 302\r\nContent-Length: 100\r\n\r\nHTTP/2 200\r\nTransfer-Encoding: chunked\r\n"), None);
    }
}
