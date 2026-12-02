use crate::{
    diarization,
    store::{AccentColor, Models, SpeakerModels, DEFAULT_SUMMARY_PROMPT, EMBEDDING, SEGMENTATION, WHISPER},
    Result,
};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

pub const SUPPORTED_LANGUAGE_PRESETS: &[(&str, &str)] = &[
    ("ko", "한국어"),
    ("auto", "자동 감지"),
    ("en", "영어"),
    ("ja", "일본어"),
    ("zh", "중국어"),
];

fn default_language() -> String {
    "ko".to_owned()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EnginesConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ffmpeg: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub whisper: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sherpa: Option<String>,
}

impl EnginesConfig {
    pub fn is_empty(&self) -> bool {
        self.ffmpeg.is_none() && self.whisper.is_none() && self.sherpa.is_none()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelsConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub whisper: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segmentation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embedding: Option<String>,
}

impl ModelsConfig {
    pub fn is_empty(&self) -> bool {
        self.whisper.is_none() && self.segmentation.is_none() && self.embedding.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<String>,
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub glossary: Vec<String>,
    #[serde(default)]
    pub accent: AccentColor,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "EnginesConfig::is_empty")]
    pub engines: EnginesConfig,
    #[serde(default, skip_serializing_if = "ModelsConfig::is_empty")]
    pub models: ModelsConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            data_dir: None,
            language: default_language(),
            glossary: Vec::new(),
            accent: AccentColor::default(),
            summary_prompt: None,
            engines: EnginesConfig::default(),
            models: ModelsConfig::default(),
        }
    }
}

impl Config {
    pub fn set_glossary(&mut self, terms: Vec<String>) -> Result<()> {
        // Whisper has 224 prompt-context tokens, one reserved for the history marker.
        // UTF-8 byte length is a conservative upper bound for byte-pair tokenization.
        const MAX_PROMPT_BYTES: usize = 223;
        let mut normalized = Vec::new();
        let mut bytes = 0;
        for term in terms {
            let term = term.trim();
            if term.is_empty() || normalized.iter().any(|existing| existing == term) {
                continue;
            }
            if term.chars().any(char::is_control) {
                return Err("용어에는 줄바꿈이나 제어 문자를 넣을 수 없습니다.".into());
            }
            if !normalized.is_empty() {
                bytes += ", ".len();
            }
            bytes += term.len();
            if bytes > MAX_PROMPT_BYTES {
                return Err("용어집이 너무 깁니다. 구분자를 포함해 UTF-8 223바이트 이내로 줄여 주세요.".into());
            }
            normalized.push(term.to_owned());
        }
        self.glossary = normalized;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveOutcome {
    Saved,
    ReadOnlySymlink,
}

#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    pub config_path: PathBuf,
    pub file_config: Config,
    pub cli_data_dir: Option<PathBuf>,
    pub cli_language: Option<String>,
}

impl RuntimeConfig {
    pub fn load(
        config_path: Option<PathBuf>,
        cli_data_dir: Option<PathBuf>,
        cli_language: Option<String>,
    ) -> Result<Self> {
        let config_path = match config_path {
            Some(path) => expand_path_buf(&path),
            None => default_config_path()?,
        };
        let mut file_config = if config_path.exists() {
            let raw = fs::read_to_string(&config_path).map_err(|err| {
                format!("설정 파일을 읽을 수 없습니다 ({}): {err}", config_path.display())
            })?;
            toml::from_str::<Config>(&raw).map_err(|err| {
                format!(
                    "설정 파일 형식이 올바르지 않습니다 ({}): {err}",
                    config_path.display()
                )
            })?
        } else {
            Config::default()
        };

        let terms = std::mem::take(&mut file_config.glossary);
        file_config.set_glossary(terms)
            .map_err(|err| format!("용어집 설정 오류 ({}): {err}", config_path.display()))?;

        Ok(Self {
            config_path,
            file_config,
            cli_data_dir: cli_data_dir.map(|p| expand_path_buf(&p)),
            cli_language: cli_language
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
        })
    }

    #[cfg(test)]
    pub fn for_test(data_dir: PathBuf) -> Self {
        Self {
            config_path: data_dir.join("config.toml"),
            file_config: Config::default(),
            cli_data_dir: Some(data_dir),
            cli_language: None,
        }
    }

    pub fn data_dir(&self) -> Result<PathBuf> {
        if let Some(dir) = &self.cli_data_dir {
            return Ok(dir.clone());
        }
        if let Some(raw) = self
            .file_config
            .data_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Ok(expand_path(raw));
        }
        default_data_dir()
    }

    pub fn models_dir(&self) -> Result<PathBuf> {
        Ok(self.data_dir()?.join("models"))
    }

    pub fn engines_dir(&self) -> Result<PathBuf> {
        Ok(self.data_dir()?.join("engines"))
    }

    pub fn language(&self) -> &str {
        if let Some(lang) = &self.cli_language {
            return lang;
        }
        let configured = self.file_config.language.trim();
        if configured.is_empty() {
            "ko"
        } else {
            configured
        }
    }

    pub fn accent(&self) -> AccentColor {
        self.file_config.accent
    }

    pub fn summary_prompt(&self) -> &str {
        self.file_config
            .summary_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_SUMMARY_PROMPT)
    }

    pub fn engine(&self, name: &str) -> Option<PathBuf> {
        let search_path = build_search_path();
        let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

        let configured = match name {
            "ffmpeg" => self.file_config.engines.ffmpeg.as_deref(),
            "whisper-cli" => self.file_config.engines.whisper.as_deref(),
            diarization::ENGINE => self.file_config.engines.sherpa.as_deref(),
            _ => None,
        }
        .map(str::trim)
        .filter(|s| !s.is_empty());

        if let Some(raw) = configured {
            return resolve_binary(raw, &search_path, &cwd);
        }

        if let Ok(engines_dir) = self.engines_dir() {
            let local_bin = engines_dir.join(name);
            if is_non_empty_file(&local_bin) {
                return which::which_in(name, Some(engines_dir.as_os_str()), &cwd).ok();
            }
        }

        let fallbacks: &[&str] = match name {
            "whisper-cli" => &["whisper-cli", "whisper-cpp"],
            _ => std::slice::from_ref(&name),
        };
        fallbacks
            .iter()
            .find_map(|bin| which::which_in(bin, Some(&search_path), &cwd).ok())
    }

    pub fn missing_engines(&self) -> Vec<String> {
        ["ffmpeg", "whisper-cli"]
            .into_iter()
            .filter(|name| self.engine(name).is_none())
            .map(str::to_owned)
            .collect()
    }

    pub fn whisper_model(&self) -> Option<Models> {
        let path = if let Some(raw) = self
            .file_config
            .models
            .whisper
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let expanded = expand_path(raw);
            if expanded.is_dir() {
                expanded.join(WHISPER)
            } else {
                expanded
            }
        } else {
            self.models_dir().ok()?.join(WHISPER)
        };
        is_non_empty_file(&path).then(|| Models {
            whisper: path,
            glossary_prompt: (!self.file_config.glossary.is_empty())
                .then(|| self.file_config.glossary.join(", ")),
        })
    }

    pub fn speaker_models(&self) -> Option<SpeakerModels> {
        let models_dir = self.models_dir().ok()?;
        let seg = match self
            .file_config
            .models
            .segmentation
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                let p = expand_path(raw);
                if p.is_dir() { p.join(SEGMENTATION) } else { p }
            }
            None => models_dir.join(SEGMENTATION),
        };
        let emb = match self
            .file_config
            .models
            .embedding
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                let p = expand_path(raw);
                if p.is_dir() { p.join(EMBEDDING) } else { p }
            }
            None => models_dir.join(EMBEDDING),
        };
        (is_non_empty_file(&seg) && is_non_empty_file(&emb)).then_some(SpeakerModels {
            segmentation: seg,
            embedding: emb,
        })
    }

    pub fn save(&self) -> Result<SaveOutcome> {
        if let Ok(meta) = fs::symlink_metadata(&self.config_path) {
            if meta.file_type().is_symlink()
                && fs::OpenOptions::new()
                    .write(true)
                    .open(&self.config_path)
                    .is_err()
            {
                return Ok(SaveOutcome::ReadOnlySymlink);
            }
        }
        if let Some(parent) = self.config_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let body = toml::to_string_pretty(&self.file_config)?;
        fs::write(&self.config_path, body)?;
        Ok(SaveOutcome::Saved)
    }

    pub fn default_template_toml() -> &'static str {
        r#"# Sotes TUI 설정 파일 (~/.sotes/config.toml)

# 전사 언어 ("ko", "en", "ja", "zh", "auto" 등 whisper-cli -l 값)
language = "ko"

# 전사 용어집: 회의에서 자주 쓰는 이름·약어의 표기 (구분자 포함 UTF-8 223바이트 이내)
# glossary = ["누리팀", "API", "릴리스"]

# 테마 색상 (red, orange, yellow, green, teal, blue, indigo, purple, pink)
accent = "red"

# 회의 녹음·SQLite 저장 경로 (생략 시 ~/.sotes)
# data_dir = "~/.sotes"

# 요약용 복사(y)에 사용할 커스텀 프롬프트 (생략 시 기본 프롬프트 사용)
# summary_prompt = "..."

[engines]
# 생략 시 PATH 및 macOS 기본 경로(/opt/homebrew/bin, Nix 등)에서 자동 탐색
# ffmpeg = "ffmpeg"
# whisper = "whisper-cli"
# sherpa = "sherpa-onnx-offline-speaker-diarization"

[models]
# 모델 파일 경로를 직접 지정 (복사 없음, 생략 시 <data_dir>/models/ 기본 경로 사용)
# whisper = "~/Models/ggml-large-v3-turbo-q5_0.bin"
# segmentation = "~/Models/segmentation.onnx"
# embedding = "~/Models/embedding.onnx"
"#
    }
}

pub fn default_config_path() -> Result<PathBuf> {
    let home = env::var_os("HOME").ok_or("HOME 환경 변수를 확인할 수 없습니다.")?;
    let xdg = env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    Ok(resolve_default_config_path(Path::new(&home), xdg.as_deref()))
}

pub fn default_data_dir() -> Result<PathBuf> {
    let home = env::var_os("HOME").ok_or("HOME 환경 변수를 확인할 수 없습니다.")?;
    let xdg = env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    Ok(resolve_default_data_dir(Path::new(&home), xdg.as_deref()))
}

fn resolve_default_config_path(home: &Path, xdg_config_home: Option<&Path>) -> PathBuf {
    let primary = home.join(".sotes").join("config.toml");
    if fs::symlink_metadata(&primary).is_ok() {
        return primary;
    }
    let legacy = match xdg_config_home {
        Some(xdg) if !xdg.as_os_str().is_empty() => xdg.join("sotes").join("config.toml"),
        _ => home.join(".config").join("sotes").join("config.toml"),
    };
    if fs::symlink_metadata(&legacy).is_ok() {
        return legacy;
    }
    primary
}

fn resolve_default_data_dir(home: &Path, xdg_data_home: Option<&Path>) -> PathBuf {
    let primary = home.join(".sotes");
    if has_runtime_data(&primary) {
        return primary;
    }
    let legacy = match xdg_data_home {
        Some(xdg) if !xdg.as_os_str().is_empty() => xdg.join("sotes"),
        _ => home.join(".local").join("share").join("sotes"),
    };
    if has_runtime_data(&legacy) {
        return legacy;
    }
    primary
}

fn has_runtime_data(dir: &Path) -> bool {
    dir.join("meetings.sqlite").exists()
        || dir.join("meetings").is_dir()
        || dir.join("models").is_dir()
        || dir.join("engines").is_dir()
}

pub fn expand_path(raw: &str) -> PathBuf {
    let expanded = shellexpand::full(raw).unwrap_or_else(|_| shellexpand::tilde(raw));
    PathBuf::from(expanded.as_ref())
}

pub fn expand_path_buf(path: &Path) -> PathBuf {
    match path.to_str() {
        Some(s) => expand_path(s),
        None => path.to_path_buf(),
    }
}

fn is_non_empty_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

fn resolve_binary(raw: &str, search_path: &std::ffi::OsStr, cwd: &Path) -> Option<PathBuf> {
    let expanded = expand_path(raw);
    if raw.contains('/') || raw.starts_with('~') {
        which::which_in(&expanded, Some(search_path), cwd).ok()
    } else {
        which::which_in(raw, Some(search_path), cwd).ok()
    }
}

fn build_search_path() -> std::ffi::OsString {
    let mut dirs: Vec<PathBuf> = env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect())
        .unwrap_or_default();
    let mut extras = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/run/current-system/sw/bin"),
    ];
    if let Some(home) = env::var_os("HOME") {
        let home = PathBuf::from(home);
        extras.push(home.join(".nix-profile/bin"));
        extras.push(home.join(".local/bin"));
    }
    for extra in extras {
        if !dirs.contains(&extra) {
            dirs.push(extra);
        }
    }
    env::join_paths(dirs).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_defaults_when_config_file_is_absent() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cfg = RuntimeConfig::load(
            Some(temp.path().join("missing.toml")),
            Some(temp.path().join("data")),
            None,
        )?;
        assert_eq!(cfg.language(), "ko");
        assert_eq!(cfg.accent(), AccentColor::Red);
        assert_eq!(cfg.summary_prompt(), DEFAULT_SUMMARY_PROMPT);
        assert_eq!(cfg.data_dir()?, temp.path().join("data"));
        Ok(())
    }

    #[test]
    fn parses_toml_and_resolves_direct_model_paths_without_copying() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let custom_whisper = temp.path().join("my-custom-whisper.bin");
        let seg = temp.path().join("seg.onnx");
        let emb = temp.path().join("emb.onnx");
        fs::write(&custom_whisper, b"weights")?;
        fs::write(&seg, b"seg")?;
        fs::write(&emb, b"emb")?;

        let config_path = temp.path().join("config.toml");
        fs::write(
            &config_path,
            format!(
                r#"
language = "en"
accent = "blue"
glossary = [" API ", "누리팀", "API"]

[models]
whisper = "{}"
segmentation = "{}"
embedding = "{}"
"#,
                custom_whisper.display(),
                seg.display(),
                emb.display()
            ),
        )?;

        let cfg = RuntimeConfig::load(Some(config_path), Some(temp.path().join("data")), None)?;
        assert_eq!(cfg.language(), "en");
        assert_eq!(cfg.accent(), AccentColor::Blue);
        let model = cfg.whisper_model().unwrap();
        assert_eq!(model.whisper, custom_whisper);
        assert_eq!(model.glossary_prompt.as_deref(), Some("API, 누리팀"));
        let spk = cfg.speaker_models().unwrap();
        assert_eq!(spk.segmentation, seg);
        assert_eq!(spk.embedding, emb);
        assert!(!temp.path().join("data").join("models").exists());
        Ok(())
    }

    #[test]
    fn glossary_normalizes_terms_and_rejects_an_oversized_edit_without_losing_previous_terms() -> Result<()> {
        let mut cfg = Config::default();
        cfg.set_glossary(vec![" API".into(), "누리 앱".into(), "API ".into(), "".into()])?;
        assert_eq!(cfg.glossary, ["API", "누리 앱"]);
        assert!(cfg.set_glossary(vec!["한".repeat(75)]).is_err());
        assert!(cfg.set_glossary(vec!["a\0b".into()]).is_err());
        assert_eq!(cfg.glossary, ["API", "누리 앱"]);
        Ok(())
    }

    #[test]
    fn rejects_unknown_fields_in_config_toml() {
        let temp = tempfile::tempdir().unwrap();
        let config_path = temp.path().join("config.toml");
        fs::write(&config_path, "lang = \"en\"\n").unwrap();
        let err = RuntimeConfig::load(Some(config_path), None, None).unwrap_err();
        assert!(err.to_string().contains("unknown field"));
    }

    #[cfg(unix)]
    #[test]
    fn does_not_clobber_read_only_symlinked_config() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir()?;
        let store_file = temp.path().join("nix-store-config.toml");
        fs::write(&store_file, "language = \"ko\"\n")?;
        fs::set_permissions(&store_file, fs::Permissions::from_mode(0o444))?;

        let link_path = temp.path().join("config.toml");
        std::os::unix::fs::symlink(&store_file, &link_path)?;

        let mut cfg = RuntimeConfig::load(Some(link_path.clone()), Some(temp.path().join("data")), None)?;
        cfg.file_config.language = "en".into();
        assert_eq!(cfg.save()?, SaveOutcome::ReadOnlySymlink);
        assert!(fs::symlink_metadata(&link_path)?.file_type().is_symlink());
        assert_eq!(fs::read_to_string(&store_file)?, "language = \"ko\"\n");
        Ok(())
    }

    #[test]
    fn defaults_to_dot_sotes_for_fresh_install() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path();
        let xdg_cfg = home.join("xdg-config");
        let xdg_data = home.join("xdg-data");

        assert_eq!(
            resolve_default_config_path(home, None),
            home.join(".sotes").join("config.toml")
        );
        assert_eq!(
            resolve_default_config_path(home, Some(&xdg_cfg)),
            home.join(".sotes").join("config.toml")
        );
        assert_eq!(resolve_default_data_dir(home, None), home.join(".sotes"));
        assert_eq!(
            resolve_default_data_dir(home, Some(&xdg_data)),
            home.join(".sotes")
        );
        Ok(())
    }

    #[test]
    fn falls_back_to_legacy_xdg_config_and_data_until_dot_sotes_is_present() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path();

        let legacy_cfg_dir = home.join(".config").join("sotes");
        fs::create_dir_all(&legacy_cfg_dir)?;
        let legacy_cfg = legacy_cfg_dir.join("config.toml");
        fs::write(&legacy_cfg, "language = \"ko\"\n")?;
        assert_eq!(resolve_default_config_path(home, None), legacy_cfg);

        let legacy_data_dir = home.join(".local").join("share").join("sotes");
        fs::create_dir_all(&legacy_data_dir)?;
        fs::write(legacy_data_dir.join("meetings.sqlite"), b"")?;
        assert_eq!(resolve_default_data_dir(home, None), legacy_data_dir);

        // Creating ~/.sotes/config.toml switches config path to ~/.sotes/config.toml,
        // but keeps legacy data dir until runtime data exists under ~/.sotes/.
        let dot_sotes = home.join(".sotes");
        fs::create_dir_all(&dot_sotes)?;
        let primary_cfg = dot_sotes.join("config.toml");
        fs::write(&primary_cfg, "language = \"en\"\n")?;
        assert_eq!(resolve_default_config_path(home, None), primary_cfg);
        assert_eq!(resolve_default_data_dir(home, None), legacy_data_dir);

        // Once runtime data exists in ~/.sotes, ~/.sotes wins for data too.
        fs::write(dot_sotes.join("meetings.sqlite"), b"")?;
        assert_eq!(resolve_default_data_dir(home, None), dot_sotes);

        // Custom XDG env paths are also honored when populated.
        let custom_home = home.join("custom");
        let custom_xdg_cfg = home.join("custom-xdg-cfg");
        let custom_xdg_data = home.join("custom-xdg-data");
        fs::create_dir_all(custom_xdg_cfg.join("sotes"))?;
        let custom_legacy_cfg = custom_xdg_cfg.join("sotes").join("config.toml");
        fs::write(&custom_legacy_cfg, "language = \"ja\"\n")?;
        fs::create_dir_all(custom_xdg_data.join("sotes").join("models"))?;
        assert_eq!(
            resolve_default_config_path(&custom_home, Some(&custom_xdg_cfg)),
            custom_legacy_cfg
        );
        assert_eq!(
            resolve_default_data_dir(&custom_home, Some(&custom_xdg_data)),
            custom_xdg_data.join("sotes")
        );
        Ok(())
    }
}
