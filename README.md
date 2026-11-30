# Sotes

Sotes는 Apple Silicon Mac에서 한국어 회의를 녹음하고 전사문을 만드는 데스크톱 앱입니다. 모델과 실행 엔진을 준비한 뒤에는 인터넷 연결 없이 사용할 수 있습니다. 녹음, 전사문, 참여자 이름, 메모는 기기에 저장됩니다.

## 주요 기능

아래 화면은 김하늘과 이도윤이 번갈아 말하는 **제품 회의 예제**입니다. 합성 음성으로 만든 녹음을 Sotes에서 처리한 뒤, 예제 대본에 맞춰 전사문과 참여자 배정을 정리했습니다.

### 녹음, 전사, 재생

왼쪽 아래의 **녹음 시작**을 누르면 회의 목록에 새 항목이 생기고 실시간 전사가 시간과 함께 표시됩니다. 녹음을 종료하면 같은 항목에 확정 전사와 참여자 분리 결과가 붙습니다. **녹음 가져오기**에서는 M4A, MP3, WAV 파일을 열 수 있습니다.

전사문의 시간이나 발언을 누르면 원본 녹음의 해당 위치부터 재생됩니다. 하단에서 재생 위치를 옮기거나 10초씩 앞뒤로 이동할 수 있습니다. 확정 전사와 참여자 분리의 대기 상태 및 진행률은 상세 화면에서 확인할 수 있습니다.

회의 목록에서 제목을 검색할 수 있습니다. 회의 옆 휴지통을 누르고 삭제를 확인하면 해당 회의의 녹음·전사·참여자 분리 작업을 먼저 중단하고, 앱에 저장된 녹음과 전사문을 삭제합니다.

![두 참여자가 번갈아 말하는 제품 회의 전사문과 원본 재생 컨트롤](docs/images/two-speaker-demo/meeting.png)

### 참여자 변경

참여자 모델을 준비하면 확정 전사 뒤에 발언을 참여자별로 자동 분리합니다. 전사에서 참여자 이름이나 이어지는 발언 옆 화살표를 눌러 배정을 바꿀 수 있습니다. 이름이나 연필 위에 마우스를 올리면 행 전체가 강조됩니다. 선택된 참여자는 테마 색상의 배경으로 표시되고, 연필을 누르면 이름을 수정할 수 있습니다.

새 참여자는 목록 아래 원형 **+**가 있는 **직접 추가**에서 입력합니다. 입력칸은 참여자 이름과 같은 열에 열립니다. **이 구간만**, **이 구간부터**, **전체 구간** 중 하나를 선택하고 **변경**을 누르면 선택한 범위에 배정됩니다.

![기존 참여자 두 명, 새 이름 입력칸, 변경 범위가 표시된 참여자 변경 창](docs/images/two-speaker-demo/speaker-add.png)

### 전사문과 회의 제목 편집

회의 제목 오른쪽의 연필을 누르면 제목과 전사문을 수정할 수 있습니다. 보기 화면에서 타임스탬프 하나로 묶인 발언마다 입력칸 하나가 열립니다.

![회의 제목과 타임스탬프별 전사문을 편집하는 화면](docs/images/two-speaker-demo/transcript-edit.png)

### 회의 메모

제목 오른쪽의 메모 아이콘으로 일반 텍스트를 적을 수 있습니다. **×**로 저장하고 닫을 수 있고, 핀을 켜면 전사문을 클릭해도 메모 창이 열린 상태로 유지됩니다. 모서리를 드래그해 창 크기를 바꿀 수 있습니다.

![가상의 회의 후속 작업을 적은 메모 창](docs/images/two-speaker-demo/note.png)

### 복사와 설정

상단에서 **녹음 파일 복사**, **전사문 복사**, **요약용 복사**를 사용할 수 있습니다. 요약용 복사는 요약 지시문과 현재 회의의 전사문을 클립보드에 담습니다. 원하는 도구에 붙여넣어 요약할 수 있습니다. 설정에서는 요약 지시문과 9가지 테마 색상을 바꿀 수 있습니다.

`⌘+`와 `⌘-`로 화면을 확대·축소하고 `⌘0`으로 100%로 돌아갑니다.

![아홉 가지 테마 색상과 요약 프롬프트 편집기가 표시된 설정 화면](docs/images/two-speaker-demo/settings.png)

## 개발 실행

Apple Silicon Mac, Node.js 22, Rust stable, Xcode Command Line Tools가 필요합니다. 아래 환경변수에는 Mac용 arm64 실행 파일 세 개를 넣은 폴더의 절대 경로를 지정합니다.

- `ffmpeg`
- `whisper-cli`
- `sherpa-onnx-offline-speaker-diarization`

```sh
npm ci
MEETING_ENGINE_DIR=/absolute/path/to/engines npm run tauri -- dev
```

`npm run build`로 프런트엔드를 빌드하고, `cargo test --manifest-path src-tauri/Cargo.toml`로 Rust 기본 테스트를 실행할 수 있습니다.

## 로컬 모델 설치

**전사.** [Whisper Large V3 Turbo Q5_0](https://huggingface.co/ggerganov/whisper.cpp/blob/main/ggml-large-v3-turbo-q5_0.bin)을 `ggml-large-v3-turbo-q5_0.bin` 이름으로 폴더에 저장합니다. 아래 명령으로 `manifest.json`을 만든 뒤, 앱 첫 화면의 **오프라인 모델 팩 설치 → 모델 팩 선택**에서 폴더를 엽니다.

```sh
npm run pack:models -- /absolute/path/to/model-pack
```

**참여자 분리.** [Sherpa의 pyannote segmentation 3.0 릴리스](https://github.com/k2-fsa/sherpa-onnx/releases/tag/speaker-segmentation-models)의 `sherpa-onnx-pyannote-segmentation-3-0.tar.bz2`에서 `model.onnx`를 꺼내 `segmentation.onnx`로 저장합니다. 같은 폴더에 [Sherpa에서 변환한 3D-Speaker ERes2Net Base](https://huggingface.co/csukuangfj/speaker-embedding-models/blob/main/3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx)를 `embedding.onnx` 이름으로 저장합니다. 아래 명령을 실행한 뒤 **설정 → 참여자 분리 모델 → 참여자 모델 팩 선택**에서 폴더를 엽니다.

```sh
npm run pack:models -- /absolute/path/to/speaker-model-pack --speakers
```

두 모델 팩은 폴더 전체를 옮겨 오프라인 기기에서도 설치할 수 있습니다. 참여자 분리에 실패하면 회의 상세 화면에서 **다시 시도**를 누를 수 있습니다.

## macOS 번들 빌드

빌드 대상은 Apple Silicon과 macOS 15.0 이상입니다. 별도 동적 라이브러리 없이 실행되는 arm64 엔진을 준비합니다. Whisper에는 `CMAKE_OSX_DEPLOYMENT_TARGET=15.0`, `GGML_NATIVE=OFF`, `BUILD_SHARED_LIBS=OFF`, `GGML_METAL=ON`, `GGML_METAL_EMBED_LIBRARY=ON`을 지정합니다. FFmpeg의 컴파일·링크에는 `-mmacosx-version-min=15.0`을 적용하며, M4A·MP3·WAV 입력과 PCM WAV 출력을 활성화합니다. Sherpa는 [공식 릴리스](https://github.com/k2-fsa/sherpa-onnx/releases)의 macOS arm64 정적 빌드를 사용할 수 있습니다. 준비 스크립트는 번들에 선언한 최소 macOS 버전보다 높은 대상을 요구하는 엔진을 거부합니다.

```sh
npm run prepare:runtime -- /absolute/path/to/engines
npm run bundle:mac
```

빌드 명령은 두 모델 팩의 SHA-256을 검증하고, 모델과 실행 엔진을 동봉한 `src-tauri/target/release/bundle/macos/Sotes.app`을 생성합니다. 기본 모델 팩 경로는 `.local/model-pack`과 `.local/speaker-model-pack`입니다. 다른 경로를 쓸 때는 다음과 같이 지정합니다.

```sh
npm run bundle:mac -- /absolute/path/to/model-pack /absolute/path/to/speaker-model-pack
```

기존에 사용자가 설치한 팩이 있으면 앱이 그 팩을 우선 사용합니다. 소스 저장소에서는 빌드 산출물, 실행 엔진과 모델 가중치를 제외합니다.

설치본을 지인에게 공유할 때도 함께 전달하는 엔진과 모델의 라이선스 조건이 적용됩니다. 공유할 파일에 필요한 라이선스 전문, 저작권 고지, FFmpeg 소스 제공 방법은 [제3자 고지](THIRD_PARTY_NOTICES.md#설치본을-공유할-때)를 확인하세요.

## 라이선스

Sotes의 소스 코드와 자체 제작 아이콘은 [MIT 라이선스](LICENSE)를 따릅니다. 엔진, 모델 가중치, 오픈소스 의존성의 출처와 라이선스는 [제3자 고지](THIRD_PARTY_NOTICES.md)에 정리했습니다.
