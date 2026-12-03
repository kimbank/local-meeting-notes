# 개발 및 TUI 빌드 안내

Apple Silicon Mac(또는 Linux/macOS 환경)과 Rust stable(Cargo)이 필요합니다.

## 빌드 및 테스트

```sh
cargo test
cargo build --release
```

릴리스 바이너리는 `target/release/sotes`에 생성됩니다. `.app` 번들이나 macOS 코드 서명(`codesign`)이 필요하지 않습니다.

## 실행 엔진 및 모델 준비

### 1. Nix / Homebrew로 엔진 준비 (권장)

`sotes`는 `$PATH` 및 macOS 기본 경로(`/opt/homebrew/bin`, `/run/current-system/sw/bin`, `~/.nix-profile/bin`, `~/.local/bin`)에서 다음 실행 파일을 자동으로 찾습니다.

- `ffmpeg` (필수)
- `whisper-cli` (`whisper-cpp` 패키지, 필수)
- `sherpa-onnx-offline-speaker-diarization` (`sherpa-onnx` 패키지, 화자 분리 선택)

Nix(`home.packages` / `environment.systemPackages`) 예시:

```nix
with pkgs; [
  ffmpeg
  whisper-cpp
  sherpa-onnx
]
```

### 2. 모델 파일 준비 (복사 없는 직접 경로 지정 또는 자동 다운로드)

별도의 `manifest.json`이나 체크섬 패키징 없이 `.bin` / `.onnx` 모델 파일을 그대로 사용합니다.

1. **기본 경로 자동 다운로드**:
   ```sh
   sotes setup --models --speakers
   ```
   기본 데이터 폴더(`~/.sotes/models/`)에 다음 파일을 바로 내려받습니다. (기존 XDG 데이터 경로가 이미 있으면 그 경로를 유지합니다.)
   - `ggml-large-v3-turbo-q5_0.bin`
   - `segmentation.onnx`
   - `embedding.onnx`

2. **원하는 경로의 모델 직접 지정 (`~/.sotes/config.toml`)**:
   이미 다른 곳에 받아둔 모델(또는 다른 양자화/크기의 Whisper `.bin` 모델)이 있다면 파일 복사 없이 경로만 지정합니다. TUI 실행 중 `[m]` 또는 `[S]` 설정 화면에서도 바로 선택할 수 있습니다.
   ```toml
   language = "ko" # "auto", "en", "ja" 등 변경 가능

   [models]
   whisper = "~/Models/ggml-large-v3-turbo-q5_0.bin"
   segmentation = "~/Models/segmentation.onnx"
   embedding = "~/Models/embedding.onnx"
   ```

Home Manager(`home.file.".sotes/config.toml"`)처럼 설정 파일이 읽기 전용 심볼릭 링크로 관리되는 경우에도 `sotes`는 링크를 덮어쓰지 않고 안전하게 동작합니다.

## 주요 환경 변수 및 플래그

- `SOTES_CONFIG` / `--config <FILE>`: 설정 파일 경로 재정의 (기본 `~/.sotes/config.toml`, 기존 XDG 설정 유지)
- `SOTES_DATA_DIR` / `--data-dir <DIR>`: SQLite 및 녹음 저장 폴더 재정의 (기본 `~/.sotes`, 기존 XDG 데이터 유지)
- `SOTES_LANGUAGE` / `-l, --language <LANG>`: 전사 언어 재정의 (`ko`, `en`, `ja`, `zh`, `auto` 등)
