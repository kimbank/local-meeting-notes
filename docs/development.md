# 개발 및 macOS 빌드

Apple Silicon Mac, Node.js 22, Rust stable, Xcode Command Line Tools가 필요합니다. 저장소 루트에서 npm 의존성을 설치합니다.

```sh
npm ci
```

## 실행 엔진 준비

아래 macOS arm64 실행 파일 세 개를 한 폴더에 준비합니다.

- `ffmpeg`
- `whisper-cli`
- `sherpa-onnx-offline-speaker-diarization`

macOS 15.0 대상 번들에는 시스템 라이브러리만 사용하는 arm64 엔진이 필요합니다. Whisper에는 `CMAKE_OSX_DEPLOYMENT_TARGET=15.0`, `GGML_NATIVE=OFF`, `BUILD_SHARED_LIBS=OFF`, `GGML_METAL=ON`, `GGML_METAL_EMBED_LIBRARY=ON`을 지정합니다. FFmpeg의 컴파일·링크에는 `-mmacosx-version-min=15.0`을 적용하고 M4A·MP3·WAV 입력과 PCM WAV 출력을 활성화합니다. Sherpa는 공식 릴리스의 macOS arm64 정적 빌드를 사용할 수 있습니다. [Sherpa ONNX 공식 릴리스](https://github.com/k2-fsa/sherpa-onnx/releases)

준비한 엔진 폴더의 절대 경로를 지정합니다. 이 명령은 엔진의 아키텍처, 최소 macOS 버전, 동적 라이브러리 의존성을 확인해 `src-tauri/runtime/`에 복사합니다.

```sh
npm run prepare:runtime -- "/absolute/path/to/engines"
```

## 모델 팩 준비

- **전사.** `.local/model-pack/`에 `ggml-large-v3-turbo-q5_0.bin`을 저장합니다. [Whisper Large V3 Turbo Q5_0](https://huggingface.co/ggerganov/whisper.cpp/blob/main/ggml-large-v3-turbo-q5_0.bin)
- **참여자 분리.** `.local/speaker-model-pack/`에 두 ONNX 파일을 저장합니다. `sherpa-onnx-pyannote-segmentation-3-0.tar.bz2`의 `model.onnx`는 `segmentation.onnx`로, ERes2Net Base 변환본은 `embedding.onnx`로 저장합니다. [Sherpa segmentation 3.0 릴리스](https://github.com/k2-fsa/sherpa-onnx/releases/tag/speaker-segmentation-models) · [ERes2Net Base 변환본](https://huggingface.co/csukuangfj/speaker-embedding-models/blob/main/3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx)

각 모델 폴더에 SHA-256 체크섬이 담긴 `manifest.json`을 생성합니다.

```sh
npm run pack:models -- .local/model-pack
npm run pack:models -- .local/speaker-model-pack --speakers
```

## 개발 모드 실행

```sh
MEETING_ENGINE_DIR="$PWD/src-tauri/runtime" npm run tauri -- dev
```

개발 모드에서 모델이 필요하다는 안내가 나오면, 전사 모델은 첫 화면의 **모델 팩 선택**, 참여자 분리 모델은 **설정 → 참여자 분리 모델 → 참여자 모델 팩 선택**에서 준비한 폴더를 엽니다.

프런트엔드와 Rust는 각각 `npm run build`, `cargo test --manifest-path src-tauri/Cargo.toml`로 확인할 수 있습니다.

## macOS 번들 빌드

```sh
npm run bundle:mac
```

`bundle:mac`은 두 모델 팩의 SHA-256을 검증하고, 엔진과 모델을 동봉한 `src-tauri/target/release/bundle/macos/Sotes.app`을 생성합니다. 기본 모델 팩 경로는 `.local/model-pack`과 `.local/speaker-model-pack`입니다. 다른 경로를 쓸 때는 다음과 같이 지정합니다.

```sh
npm run bundle:mac -- "/absolute/path/to/model-pack" "/absolute/path/to/speaker-model-pack"
```

기존에 사용자가 설치한 팩이 있으면 앱이 그 팩을 우선 사용합니다. 소스 저장소에서는 빌드 산출물, 실행 엔진과 모델 가중치를 제외합니다.
