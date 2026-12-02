# Sotes TUI (`sotes`)

Sotes는 터미널에서 회의를 녹음하거나 오디오 파일을 가져와 오프라인으로 음성 전사(`whisper.cpp`) 및 화자 분리(`sherpa-onnx`)를 수행하는 Rust TUI 애플리케이션입니다. Tauri 데스크톱 번들(`.app`)이나 macOS 코드 서명 없이 단일 바이너리(`sotes`)로 동작합니다.

## 경로 및 설정 규칙 (`~/.sotes`)

Sotes는 설정과 녹음·전사 데이터를 모두 `~/.sotes/` 한곳에서 관리합니다.

```text
~/.sotes/
├── config.toml       # 전사 언어, 테마, 엔진·모델 경로 설정
├── meetings.sqlite   # 회의 목록·전사문·화자 데이터
├── meetings/         # 회의별 녹음/가져온 오디오
└── models/           # sotes setup 시 내려받는 기본 모델
```

- **기존 XDG 경로 호환**: `~/.sotes/`에 설정 또는 데이터가 아직 없고 기존 XDG 경로(`~/.config/sotes/config.toml`·`$XDG_CONFIG_HOME/sotes/config.toml` 또는 `~/.local/share/sotes`·`$XDG_DATA_HOME/sotes`)가 이미 있으면 해당 경로를 계속 사용합니다.
- **모델 참조**: `config.toml`의 `[models]`에 파일 경로를 지정하면 **복사나 별도 `manifest.json` 포장 없이 해당 경로의 모델 파일을 직접 참조**합니다. 생략하면 `<data_dir>/models/` 아래 기본 파일명을 탐색합니다.

### `~/.sotes/config.toml` 예시

`sotes config --init`으로 기본 템플릿을 생성할 수 있습니다.

```toml
# 전사 언어 ("ko", "en", "ja", "zh", "auto" 등 whisper-cli -l 코드)
language = "ko"

# 테마 색상 (red, orange, yellow, green, teal, blue, indigo, purple, pink)
accent = "red"

# 회의 녹음·SQLite 저장 경로 (생략 시 ~/.sotes)
# data_dir = "~/.sotes"

[engines]
# 생략 시 PATH 및 Homebrew/Nix 경로에서 자동 탐색
# ffmpeg = "ffmpeg"
# whisper = "whisper-cli"
# sherpa = "sherpa-onnx-offline-speaker-diarization"

[models]
# 로컬에 이미 받은 모델 파일을 복사 없이 직접 참조
# whisper = "~/Models/ggml-large-v3-turbo-q5_0.bin"
# segmentation = "~/Models/segmentation.onnx"
# embedding = "~/Models/embedding.onnx"
```

## 빌드 및 실행

자세한 엔진·모델 준비 방법은 [개발 및 빌드 안내](docs/development.md)를 참고하세요.

```sh
cargo build --release
ln -sf "$PWD/target/release/sotes" ~/.local/bin/sotes
```

```sh
sotes config --init   # (선택) ~/.sotes/config.toml 템플릿 생성
sotes doctor          # 설정·엔진·모델 경로 점검
sotes setup           # (선택) 누락된 기본 모델을 ~/.sotes/models/ 에 다운로드
sotes                 # 대화형 TUI 실행
```

첫 녹음 시 macOS **시스템 설정 → 개인정보 보호 및 보안 → 마이크**에서 현재 사용 중인 터미널 앱(Ghostty, WezTerm, iTerm2, Terminal 등)의 마이크 권한을 허용해 주세요.

## 주요 단축키 및 마우스 조작

### 탐색 · 패널 조절 · 컨텍스트 메뉴
- `Tab` / `h` / `l`: 회의 목록 ↔ 전사문 상세 이동
- `j` / `k` 또는 `↑` / `↓`: 항목·발언 이동 (마우스 클릭·휠 지원)
- `[` / `]` / `=` / `\`: 회의 목록 패널 폭 조절 / 기본 폭 복원 / 접기·펼치기 (경계선 드래그·더블클릭 지원)
- `x` 또는 우클릭: 회의 목록·전사 발언 컨텍스트 메뉴 열기 (상세 메뉴·모달 내 클릭/스크롤·바깥 클릭 닫기 지원)
- `/`: 회의 제목 검색 (검색 상자 클릭 지원, `Esc`로 종료)
- `?`: 전체 단축키 도움말 (상단·하단 액션 버튼 클릭 및 호버 하이라이트 지원)

### 녹음 · 가져오기 · 삭제
- `r` / `N`: 마이크 녹음 시작·종료 / 제목 지정 녹음
- `i`: M4A, MP3, WAV 파일 가져오기 (터미널 창으로 드래그앤드롭 가능)
- `d`: 선택한 회의 삭제
- `R` / `P` / `a`: 전사 재시도·시작 / 참여자 분리 재시도

### 재생 · 참여자 변경 · 편집 · 메모 · 복사 · 설정
- `Enter` / `Space`: 선택한 발언 위치부터 재생 / 재생·일시정지 (하단 재생 버튼·시크바 클릭/드래그 탐색 지원)
- `,` / `.` 또는 `←` / `→`: 10초 뒤로 / 10초 앞으로 이동
- `p`: 참여자 변경 (`이 구간만` · `이 구간부터` · `전체 구간`, `[r]` 이름 수정, `[a]` 추가)
- `e` / `t` / `n`: 전사문·제목 편집 / 제목 수정 / 회의 메모 (`Ctrl+P` 하단 고정)
- `c` / `y` / `Y`: 전사문 복사 / 요약용 프롬프트+전사문 복사 / 원본 오디오 파일 복사
- `S`: 설정 (테마 색상, **전사 언어**, 요약 프롬프트, 모델 파일 경로 지정)
- `m` / `D`: Whisper 모델 파일(`.bin`) 직접 선택 / 기본 모델 자동 다운로드

## CLI 사용법

```sh
sotes [OPTIONS] [COMMAND]

Options:
  -c, --config <FILE>     설정 파일 경로 [env: SOTES_CONFIG]
      --data-dir <DIR>    데이터/SQLite 저장 폴더 [env: SOTES_DATA_DIR]
  -l, --language <LANG>   전사 언어 재정의 (ko, en, ja, zh, auto 등) [env: SOTES_LANGUAGE]
  -h, --help              도움말 출력
  -V, --version           버전 출력

Commands:
  doctor                  설정·엔진·모델 상태 점검
  config [--path|--init]  현재 유효 설정 출력 / 설정 경로 확인 / 기본 config.toml 생성
  setup [--engines|--models|--speakers]
                          누락된 엔진·기본 모델 자동 다운로드
  import <PATH> [--wait]  오디오 파일 가져오기 (--wait: 전사 완료까지 대기 후 출력)
```

## 라이선스

소스 코드는 [MIT 라이선스](LICENSE)를 따릅니다. 엔진, 모델 가중치, 오픈소스 의존성의 출처와 라이선스는 [제3자 고지](THIRD_PARTY_NOTICES.md)에 정리했습니다.
