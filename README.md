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

# 전사할 때 참고할 제품명·약어 (선택)
# glossary = ["Sotes", "CMS", "OG 이미지"]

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

## 전사 용어 사전

`S`로 설정을 열고 **전사 용어 사전**을 클릭하거나 Tab으로 이동합니다. 회의에서 자주 쓰는 이름이나 약어를 한 줄에 하나씩 입력하고 **저장**을 누르세요. Nix로 설정을 관리한다면 위 예시처럼 `config.toml` 최상위의 `glossary`에 선언할 수 있습니다. 빈 목록이 기본값입니다.

용어는 Whisper가 철자를 선택할 때 참고하는 힌트입니다. 짧은 목록으로 시작하세요. Sotes는 구분자를 포함해 UTF-8 223바이트까지 받습니다. 새 용어를 이전 회의에도 적용하려면 회의를 선택하고 `Shift+P`를 누르세요.

Sotes는 전사문 전체를 한 문장이 채우는 경우와, 회의 도중 몇 가지 문장이 오랫동안 되풀이되는 구간을 검사합니다. 반복 오류를 감지했고 용어 사전을 사용했다면 해당 작업에 한해 사전과 이전 문맥을 끄고 한 번 더 전사합니다. 이미 저장된 전사문에서 반복을 감지하면 `Shift+P`로 복구할 때 처음부터 사전 없이 진행합니다. 재전사도 반복 오류로 끝나면 기존 전사문을 보존하고 실패 원인을 표시합니다.

## 저장된 회의 다시 전사하기

1. 회의 목록에서 회의를 선택하고 `Shift+P`를 누르거나 상세 화면의 **[P] 재전사**를 클릭합니다.
2. `Enter`로 확인하면 현재 설정으로 원본 음성 전체를 다시 전사합니다. 용어 사전이 설정돼 있다면 `2`를 눌러 이번 전사에서만 사전을 제외할 수 있습니다. `Esc`로 취소할 수 있습니다.
3. 회의 상세 상단에서 대기 상태, 현재 작업 단계, 경과 시간, Whisper가 보고한 진행률을 확인합니다. 완료되면 새 전사문이 열립니다. 성공하면 직접 수정한 발언과 화자 배정도 새 결과로 교체되며, 실패하면 사유가 표시되고 기존 전사문과 화자 배정이 유지됩니다.

## 주요 단축키 및 마우스 조작

### 탐색 · 패널 조절 · 컨텍스트 메뉴
- `Tab` / `h` / `l`: 회의 목록 ↔ 전사문 상세 이동
- `j` / `k` 또는 `↑` / `↓`: 항목·발언 이동 (마우스 클릭·휠 지원)
- 긴 전사문은 상세 패널 위에서 휠로 스크롤하거나 `PageDown` / `PageUp`으로 한 화면씩 읽을 수 있습니다. 상세 패널에서 `g` / `Shift+G`를 누르면 처음 / 끝으로 이동합니다.
- `[` / `]` / `=` / `\`: 회의 목록 패널 폭 조절 / 기본 폭 복원 / 접기·펼치기 (경계선 드래그·더블클릭 지원)
- `x` 또는 우클릭: 회의 목록·전사 발언 컨텍스트 메뉴 열기 (상세 메뉴·모달 내 클릭/스크롤·바깥 클릭 닫기 지원)
- `/`: 회의 제목 검색 (검색 상자 클릭 지원, `Esc`로 종료)
- `?`: 전체 단축키 도움말 (상단·하단 액션 버튼 클릭 및 호버 하이라이트 지원)

### 한글 입력 상태에서 쓰기

목록이나 전사문에서 `F2`를 누르면 작업 메뉴가 열립니다. 맥의 기능 키가 밝기를 조절한다면 `Fn+F2`를 사용하세요. `↑`·`↓`로 고르고 `Enter`로 실행하거나 `Esc`로 닫습니다. 녹음·가져오기·검색·설정과 **선택한 항목의 메뉴**에 접근할 수 있습니다.

두벌식 자모 한 글자가 전달되면 `ㅓ`·`ㅏ`(`j`·`k`)로 이동하고, `ㅌ`(`x`)으로 항목 메뉴를 열고, `ㅖ`(`Shift+P`)로 재전사를 요청할 수 있습니다. 검색·메모 등 입력란에는 한글이 그대로 들어갑니다. 터미널이 조합 중인 글자를 보류하면 명령도 확정될 때까지 지연되므로 바로 조작하려면 방향키나 `F2`를 사용하세요. Shift 정보 없이 전달된 `ㅎ`은 `g`로 처리되며, 맨 아래로 이동하려면 `End`를 사용하세요. 키 구분이 사라지는 `ㅇ`은 삭제(`d`)나 다운로드(`D`)를 실행하지 않습니다.

### 녹음 · 가져오기 · 삭제
- `r` / `N`: 마이크 녹음 시작·종료 / 제목 지정 녹음
- 녹음 종료 시 원본 WAV가 저장됩니다. **지금 전사**(Enter)를 선택하면 원본 전체를 전사하고, **나중에**(Esc)를 선택하면 목록에서 다시 열어 `P` 또는 전사 버튼으로 시작할 수 있습니다. 녹음 중 표시되는 텍스트는 미리보기입니다.
- `i`: M4A, MP3, WAV 파일 가져오기 (터미널 창으로 드래그앤드롭 가능)
- `d`: 선택한 회의 삭제
- `Shift+P` / `R` / `a`: 원본 전체 전사·재전사 / 실패한 작업 재시도 / 참여자 분리 재시도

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
