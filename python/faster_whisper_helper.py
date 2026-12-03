# /// script
# requires-python = ">=3.10,<3.14"
# dependencies = [
#   "faster-whisper==1.2.1",
#   "av==16.0.1",
# ]
# ///

from __future__ import annotations

import argparse
import io
import json
import platform
import sys
import wave
from collections import deque
from collections.abc import Iterable
from importlib.metadata import version
from pathlib import Path
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from faster_whisper import WhisperModel  # ty: ignore[import-not-found]
    from faster_whisper.transcribe import (  # ty: ignore[import-not-found]
        Segment,
        TranscriptionInfo,
    )


def speech_evidence(segments: Iterable[Segment]) -> dict[str, float]:
    """Score distinct, confidence-supported character trigrams in spoken order."""
    evidence: dict[str, float] = {}
    recent: deque[tuple[str, float]] = deque(maxlen=3)
    for segment in segments:
        # Low speech likelihood or missing timings cannot support extra wording.
        if not 0 <= segment.no_speech_prob < 0.6 or not segment.words:
            recent.clear()
            continue
        for word in segment.words:
            if (
                word.start is None
                or word.end is None
                or word.probability is None
                or not (0 <= word.start < word.end and 0.5 <= word.probability <= 1)
            ):
                recent.clear()
                continue
            weight = word.probability**2 * (1 - segment.no_speech_prob)
            for char in word.word.casefold():
                if not char.isalnum():
                    continue
                recent.append((char, weight))
                if len(recent) == 3:
                    gram = "".join(c for c, _ in recent)
                    confidence = min(p for _, p in recent)
                    # Repeated phrases support a reading once, however long a
                    # decoder loops. Casing, spaces and punctuation add no credit.
                    evidence[gram] = max(evidence.get(gram, 0.0), confidence)
    return evidence


def prefer_levelled(
    original: list[Segment], levelled: list[Segment], same_language: bool
) -> bool:
    def wording(segments: list[Segment]) -> str:
        return "".join(c for s in segments for c in s.text.casefold() if c.isalnum())

    raw_text, gained_text = wording(original), wording(levelled)
    raw_grams = {raw_text[i : i + 3] for i in range(len(raw_text) - 2)}
    gained_grams = {gained_text[i : i + 3] for i in range(len(gained_text) - 2)}
    new_grams = gained_grams - raw_grams
    if len(new_grams) < max(3, 0.08 * len(raw_grams)):
        # Higher confidence in essentially the same wording cannot win.
        return False

    # A loop can turn one recognisable phrase into minutes of text. Check
    # local diversity so naturally repeated vocabulary in long talks is fine.
    loop_chars = 0
    for start in range(0, len(gained_text), 96):
        block = gained_text[start : start + 96]
        if len(block) >= 8:
            grams = {block[i : i + 3] for i in range(len(block) - 2)}
            if len(grams) < (len(block) - 2) * 0.45:
                loop_chars += len(block)
    if loop_chars > len(gained_text) / 2:
        return False
    before, after = speech_evidence(original), speech_evidence(levelled)
    if before and not same_language:
        # Character coverage is not comparable across different languages.
        return False
    # Compare the evidence for the *changed wording*. A noisy original can
    # be longer than the recovered speech. Weak or silent-window guesses
    # deserve little weight; losing well-supported original text is costly.
    raw_mass = sum(before.values())
    added = sum(after.get(gram, 0.0) for gram in new_grams)
    lost = sum(before.get(gram, 0.0) for gram in raw_grams - gained_grams)
    if added < max(2.5, 0.06 * raw_mass) or added < 1.25 * lost + 1.0:
        return False
    if sum(after.values()) < 0.95 * raw_mass:
        return False
    reliable = {gram for gram, score in before.items() if score >= 0.60}
    return len(reliable & after.keys()) >= 0.75 * len(reliable)


def choose_reading(
    model: WhisperModel,
    original_path: Path,
    levelled_path: Path | None,
    language: str | None,
) -> tuple[Iterable[Segment], TranscriptionInfo, Path]:
    def decode(path: Path):
        return model.transcribe(
            str(path),
            language=language,
            beam_size=5,
            word_timestamps=True,
            vad_filter=True,
            vad_parameters={"min_silence_duration_ms": 500},
        )

    segments, info = decode(original_path)
    if levelled_path is None:
        return segments, info, original_path
    original = list(segments)
    try:
        segments, alt_info = decode(levelled_path)
        alternative = list(segments)
    except (OSError, RuntimeError, ValueError):
        return original, info, original_path
    if alt_info.duration_after_vad > 0 and prefer_levelled(
        original, alternative, info.language == alt_info.language
    ):
        return alternative, alt_info, levelled_path
    return original, info, original_path


def second_listens(
    model: WhisperModel, audio_path: Path, language: str, words: list[dict[str, Any]]
) -> list[dict[str, Any]]:
    # Keep the primary transcript intact. A short decode without previous text
    # gives the reviewer an alternative with different context.
    spans: list[tuple[float, float, float]] = []
    for word in words:
        start, end, confidence = word["start"], word["end"], word["confidence"]
        if not (0 <= confidence < 0.5 and 0 <= start < end):
            continue
        if spans and start - spans[-1][1] <= 1.5 and end - spans[-1][0] <= 6:
            first, last, lowest = spans[-1]
            spans[-1] = first, max(end, last), min(lowest, confidence)
        else:
            spans.append((start, end, confidence))
    if not spans:
        return []
    results = []
    with wave.open(str(audio_path), "rb") as wav:
        rate, total = wav.getframerate(), wav.getnframes()
        # Bound extra inference on long recordings. All other low-confidence
        # words are still passed to the Rust review workflow.
        selected = sorted(spans, key=lambda span: span[2])[:8]
        for start, end, _ in sorted(selected):
            first = max(0, int((start - 1.0) * rate))
            last = min(total, int((min(end, start + 6.0) + 1.0) * rate))
            if first >= last:
                continue
            wav.setpos(first)
            sample = io.BytesIO()
            with wave.open(sample, "wb") as clip:
                clip.setparams(wav.getparams())
                clip.writeframes(wav.readframes(last - first))
            sample.seek(0)
            try:
                decoded, _ = model.transcribe(
                    sample,
                    language=language,
                    beam_size=8,
                    temperature=0.0,
                    vad_filter=False,
                    condition_on_previous_text=False,
                )
                text = "".join(segment.text for segment in decoded).strip()
            except (ValueError, RuntimeError) as error:
                print(
                    f"Local second listen unavailable ({type(error).__name__})",
                    file=sys.stderr,
                )
                continue
            if text:
                results.append(
                    {"start": start, "end": min(end, start + 6.0), "text": text}
                )
    return results


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--audio", type=Path)
    parser.add_argument("--levelled-audio", type=Path)
    parser.add_argument("--model")
    parser.add_argument("--download-root", type=Path)
    parser.add_argument("--language")
    parser.add_argument("--second-listen", action="store_true")
    parser.add_argument("--check", action="store_true")
    return parser.parse_args()


def check_decoder(audio: Path | None = None) -> dict[str, Any]:
    from faster_whisper.audio import decode_audio  # ty: ignore[import-not-found]

    # Exercise the actual PyAV decoding path, not merely an import. This fixture
    # needs neither a Whisper model nor network access. An explicit audio path
    # allows CI to prove a broken decoder/input is reported as a failure.
    fixture = io.BytesIO()
    with wave.open(fixture, "wb") as wav:
        wav.setnchannels(1)
        wav.setsampwidth(2)
        wav.setframerate(16000)
        wav.writeframes(b"\x00\x00" * 1600)
    fixture.seek(0)
    decoded = decode_audio(
        str(audio) if audio is not None else fixture, sampling_rate=16000
    )
    if len(decoded) == 0 or (audio is None and len(decoded) != 1600):
        raise RuntimeError(f"decoder fixture returned {len(decoded)} samples")
    return {
        "status": "decoder-ok",
        "python": platform.python_version(),
        "executable": sys.executable,
        "faster_whisper": version("faster-whisper"),
        "av": version("av"),
        "ctranslate2": version("ctranslate2"),
        "decoded_samples": len(decoded),
    }


def main() -> None:
    args = parse_args()
    if args.check:
        print(json.dumps(check_decoder(args.audio)))
        return
    if args.audio is None or args.model is None or args.download_root is None:
        raise SystemExit("transcription requires --audio, --model and --download-root")

    from ctranslate2 import set_random_seed  # ty: ignore[import-not-found]
    from faster_whisper import WhisperModel  # ty: ignore[import-not-found]

    args.download_root.mkdir(parents=True, exist_ok=True)
    # CTranslate2 seeds each worker's generator on first use. Seed before
    # constructing the model; raw and levelled then consume one repeatable
    # stream in fixed order, including faster-whisper's temperature fallback.
    set_random_seed(0)
    model = WhisperModel(
        args.model,
        device="auto",
        compute_type="int8",
        download_root=str(args.download_root),
    )
    segments, info, chosen_path = choose_reading(
        model, args.audio, args.levelled_audio, args.language
    )

    output_segments: list[dict[str, Any]] = []
    output_words: list[dict[str, Any]] = []
    for segment in segments:
        words: list[dict[str, Any]] = []
        for word in segment.words or []:
            if word.start is None or word.end is None or not word.word:
                continue
            item = {
                "text": word.word,
                "start": word.start,
                "end": word.end,
                "confidence": word.probability,
            }
            words.append(item)
            output_words.append(item)
        output_segments.append(
            {
                "text": segment.text,
                "start": segment.start,
                "end": segment.end,
                "words": words,
            }
        )

    print(
        json.dumps(
            {
                "audio_choice": "levelled"
                if chosen_path == args.levelled_audio
                else "original",
                "language": info.language,
                "language_probability": info.language_probability,
                "duration": info.duration,
                "duration_after_vad": info.duration_after_vad,
                "second_listens": second_listens(
                    model, chosen_path, info.language, output_words
                )
                if args.second_listen
                else [],
                "segments": output_segments,
            },
            ensure_ascii=False,
        )
    )


if __name__ == "__main__":
    main()
