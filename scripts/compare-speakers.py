"""Compare local Sherpa and Community-1 against a labeled 16 kHz mono WAV."""
import argparse
import os
from pathlib import Path
import re
import subprocess
from time import perf_counter
import wave

SEGMENT = re.compile(r"^\s*(\d+(?:\.\d+)?)\s+--\s+(\d+(?:\.\d+)?)\s+(speaker_\d+)\s*$", re.M)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("audio", type=Path)
    parser.add_argument("reference", type=Path, help="Single-recording ground truth RTTM")
    parser.add_argument("sherpa", type=Path, help="Sherpa speaker diarization executable")
    parser.add_argument("speaker_pack", type=Path)
    parser.add_argument("community", type=Path, help="Pre-downloaded Community-1 model directory")
    parser.add_argument("--speakers", type=int, choices=range(1, 17))
    args = parser.parse_args()

    os.environ["HF_HUB_OFFLINE"] = "1"
    os.environ["TRANSFORMERS_OFFLINE"] = "1"
    from pyannote.audio import Pipeline
    from pyannote.core import Annotation, Segment, Timeline
    from pyannote.database.util import load_rttm
    from pyannote.metrics.diarization import DiarizationErrorRate

    if not args.community.is_dir():
        parser.error("Community-1 requires a pre-downloaded local model directory.")
    with wave.open(str(args.audio)) as wav:
        if (wav.getframerate(), wav.getnchannels(), wav.getsampwidth()) != (16000, 1, 2):
            parser.error("Audio must be a 16 kHz mono 16-bit PCM WAV.")
        duration = wav.getnframes() / wav.getframerate()

    annotations = load_rttm(str(args.reference))
    if len(annotations) != 1:
        parser.error("Reference RTTM must describe exactly one recording.")
    reference = next(iter(annotations.values()))
    evaluation_range = Timeline([Segment(0, duration)])
    scorer = DiarizationErrorRate(collar=0.25, skip_overlap=False)

    start = perf_counter()
    stdout = subprocess.run(
        [str(args.sherpa.resolve()),
         "--segmentation.pyannote-model=" + str(args.speaker_pack / "segmentation.onnx"),
         "--embedding.model=" + str(args.speaker_pack / "embedding.onnx"),
         "--clustering.cluster-threshold=0.90",
         "--clustering.num-clusters=" + str(args.speakers or -1), str(args.audio)],
        check=True, capture_output=True, text=True,
    ).stdout
    sherpa_time = perf_counter() - start
    sherpa = Annotation(uri=reference.uri)
    for track, match in enumerate(SEGMENT.finditer(stdout)):
        begin, end, speaker = match.groups()
        sherpa[Segment(float(begin), float(end)), track] = speaker

    start = perf_counter()
    pipeline = Pipeline.from_pretrained(str(args.community.resolve()))
    options = {"num_speakers": args.speakers} if args.speakers else {}
    community = pipeline(str(args.audio), **options).speaker_diarization
    community_time = perf_counter() - start
    community.uri = reference.uri

    for name, result, elapsed in [
        ("Sherpa", sherpa, sherpa_time), ("Community-1", community, community_time)
    ]:
        der = scorer(reference, result, uem=evaluation_range)
        print(f"{name}: DER {der:.1%}, {len(result.labels())} speakers, RTF {elapsed / duration:.3f}")


if __name__ == "__main__":
    main()
