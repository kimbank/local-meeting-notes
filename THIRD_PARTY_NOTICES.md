# 제3자 소프트웨어 및 모델 고지

Sotes의 [MIT 라이선스](LICENSE)는 프로젝트 자체 코드, 문서, 자체 제작 아이콘에 적용됩니다. 아래 엔진·모델과 의존성에는 각 제공자가 정한 조건이 적용됩니다. 소스 저장소에는 엔진 실행 파일이나 모델 가중치를 포함하지 않습니다.

## 설치본을 공유할 때

지인에게 설치 파일을 직접 건넬 때도 다음 항목을 확인합니다.

- **엔진과 모델 고지.** 설치본에 실제로 들어간 구성 요소의 라이선스 전문, 저작권 고지와 적용되는 `NOTICE`를 설치 파일과 함께 제공합니다.
- **FFmpeg.** 동봉한 실행 파일과 일치하는 소스 코드 및 빌드 설정을 설치 파일과 함께 제공합니다. 같은 곳에서 파일을 내려받게 하는 방식도 사용할 수 있습니다. [FFmpeg 배포 안내](https://ffmpeg.org/legal.html)
- **모델 포함판.** ERes2Net의 현재 ONNX 변환 출처와 고지 조건을 확인한 뒤 동봉합니다. 기본 `Sotes.app`은 실행 엔진을 포함하고, `Sotes Offline.app`은 모델 가중치도 포함합니다.

## 모델 가중치

| 로컬 파일 | 출처 및 라이선스 | 변환 및 배포 확인 |
| --- | --- | --- |
| `ggml-large-v3-turbo-q5_0.bin` | [OpenAI Whisper Large V3 Turbo](https://github.com/openai/whisper) · MIT. [whisper.cpp 배포본](https://huggingface.co/ggerganov/whisper.cpp/blob/main/ggml-large-v3-turbo-q5_0.bin) · MIT | whisper.cpp의 GGML 변환 및 Q5_0 양자화 버전. 로컬 팩과 원본 배포 페이지의 SHA-256이 일치합니다. |
| `segmentation.onnx` | [pyannote segmentation 3.0](https://huggingface.co/pyannote/segmentation-3.0) · MIT · Copyright (c) 2022 CNRS. [Sherpa ONNX 배포판](https://github.com/k2-fsa/sherpa-onnx/releases/tag/speaker-segmentation-models) | 로컬 팩은 Sherpa 아카이브의 `model.onnx`와 일치합니다. 배포할 때 아카이브의 MIT 전문과 저작권 고지를 포함합니다. |
| `embedding.onnx` | [ModelScope 3D-Speaker ERes2Net Base 원본 가중치](https://www.modelscope.cn/models/iic/speech_eres2net_base_sv_zh-cn_3dspeaker_16k) · Apache-2.0. [원본 가중치에 대한 관리자의 확인](https://github.com/modelscope/3D-Speaker/issues/268) | [Sherpa 변환 ONNX](https://huggingface.co/csukuangfj/speaker-embedding-models/blob/main/3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx)와 로컬 팩의 SHA-256이 일치합니다. 이 ONNX의 변환에 사용한 원본 체크포인트 리비전과 변환본에 적용되는 별도 고지는 확인이 남아 있습니다. 모델을 동봉하기 전에 출처를 확인하거나, 라이선스가 확인된 체크포인트에서 공식 도구로 직접 변환하고 기록합니다. |

[Community-1](https://huggingface.co/pyannote/speaker-diarization-community-1)은 비교 평가에만 사용했습니다. 현재 앱의 참여자 분리는 Sherpa와 위의 두 모델을 사용합니다.

## 실행 엔진

| 구성 요소 | 라이선스·고지 |
| --- | --- |
| [whisper.cpp](https://github.com/ggml-org/whisper.cpp/blob/master/LICENSE) | MIT. 엔진 배포 시 원본 저작권 고지와 라이선스 전문을 포함합니다. |
| [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx/blob/master/LICENSE) | Apache-2.0. 함께 제공하는 ONNX Runtime 등 실제 빌드에 포함된 구성 요소의 라이선스 및 고지도 확인합니다. |
| [FFmpeg](https://ffmpeg.org/legal.html) | 로컬 7.1.3 실행 파일은 `ffmpeg -L`에서 LGPL-2.1-or-later를 표시합니다. 동봉할 바이너리의 구성 옵션을 다시 확인하고, 해당 바이너리와 일치하는 소스 및 빌드 정보와 라이선스 고지를 준비합니다. |

## 소스 코드 의존성과 아이콘

직접 의존성의 패키지 메타데이터를 기준으로 확인한 주요 항목입니다. 버전은 `package-lock.json`과 `src-tauri/Cargo.lock`에 고정합니다.

| 구성 요소 | 라이선스 |
| --- | --- |
| React, React DOM, Vite, @vitejs/plugin-react | MIT |
| TypeScript | Apache-2.0 |
| Tauri API·CLI·Dialog와 Rust의 tauri·tauri-build·tauri-plugin-dialog | MIT 또는 Apache-2.0 |
| CPAL, Hound | Apache-2.0 |
| rusqlite | MIT. 함께 빌드되는 [SQLite](https://www.sqlite.org/copyright.html)는 퍼블릭 도메인으로 공개됩니다. |
| serde, serde_json, sha2, tempfile, uuid | MIT 또는 Apache-2.0 |
| block2, objc2, objc2-foundation | MIT |
| objc2-app-kit, objc2-av-foundation | Zlib, Apache-2.0 또는 MIT |

UI 아이콘은 `src/Icon.tsx`, 앱 아이콘 원본은 `src-tauri/icons/mark.svg`에서 관리합니다. 둘 다 저장소에서 직접 제작한 자산입니다. 설치본을 공유하기 전에 실제로 포함되는 전이 의존성과 엔진의 고지를 버전별로 수집합니다. 이 문서는 출처를 정리한 목록이며, 배포 시 필요한 원본 라이선스 전문은 해당 설치본과 함께 제공합니다.
