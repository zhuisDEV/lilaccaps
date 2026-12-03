import tempfile
import unittest
import wave
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock

from faster_whisper_helper import second_listens


class LocalSecondListenTest(unittest.TestCase):
    def test_rechecks_only_local_uncertain_audio_with_a_bounded_budget(self):
        with tempfile.TemporaryDirectory() as folder:
            audio = Path(folder) / "input.wav"
            with wave.open(str(audio), "wb") as wav:
                wav.setparams((1, 2, 16_000, 0, "NONE", "not compressed"))
                wav.writeframes(bytes(2 * 16_000 * 40))

            def transcribe(clip, **options):
                with wave.open(clip, "rb") as wav:
                    self.assertLessEqual(wav.getnframes(), 8 * 16_000)
                self.assertEqual(options["language"], "zh")
                self.assertFalse(options["condition_on_previous_text"])
                return iter([SimpleNamespace(text="possible wording")]), None

            model = Mock()
            model.transcribe.side_effect = transcribe
            certain = {"start": 0, "end": 1, "confidence": 0.98}
            self.assertEqual(second_listens(model, audio, "zh", [certain]), [])
            self.assertFalse(model.transcribe.called)
            weak = [
                {"start": 2 + i * 3, "end": 2.2 + i * 3, "confidence": 0.09 + i / 100}
                for i in range(10)
            ]
            weak.insert(1, {"start": 2.3, "end": 2.6, "confidence": 0.15})
            readings = second_listens(model, audio, "zh", [certain, *weak])
            self.assertEqual(len(readings), 8)
            self.assertEqual(model.transcribe.call_count, 8)
            self.assertEqual(
                readings[0], {"start": 2, "end": 2.6, "text": "possible wording"}
            )


class InputSelectionTest(unittest.TestCase):
    @staticmethod
    def segment(text, confidence=0.95, silence=0.02, start=0):
        words = [
            SimpleNamespace(
                word=w, start=start + i, end=start + i + 0.8, probability=confidence
            )
            for i, w in enumerate(text.split())
        ]
        return SimpleNamespace(
            text=text,
            words=words,
            no_speech_prob=silence,
            start=start,
            end=start + len(words),
        )

    def test_prefers_material_supported_recovery_in_spaced_and_unspaced_text(self):
        from faster_whisper_helper import prefer_levelled

        for before, after in [
            ("The train", "The train arrives this afternoon."),
            ("今天", "今天下午一起去公园散步。"),
        ]:
            self.assertTrue(
                prefer_levelled([self.segment(before)], [self.segment(after)], True)
            )
        self.assertFalse(
            prefer_levelled(
                [self.segment("A train arrives today")],
                [
                    self.segment(
                        "A completely different invented conversation about concerts."
                    )
                ],
                True,
            )
        )

    def test_shorter_supported_passage_can_replace_an_uncertain_tail(self):
        from faster_whisper_helper import prefer_levelled

        shared = "The white door was closed when we reached the end of the corridor."
        unsupported = "Somehow a remarkable assortment of silver lanterns wandered across the mountain range."
        recovery = "The spare key was under the mat."
        original = [self.segment(shared), self.segment(unsupported, confidence=0.25)]
        recovered = [self.segment(shared), self.segment(recovery)]
        self.assertLess(len(recovery), len(unsupported))
        self.assertTrue(prefer_levelled(original, recovered, True))
        self.assertFalse(
            prefer_levelled(
                [self.segment(shared), self.segment(unsupported)], recovered, True
            )
        )
        self.assertFalse(
            prefer_levelled(
                original,
                [self.segment(shared), self.segment(recovery, confidence=0.2)],
                True,
            )
        )

    def test_keeps_original_on_ties_missing_evidence_no_speech_and_loops(self):
        from faster_whisper_helper import prefer_levelled

        text = "We asked Mara to bring the blue folder."
        for before, after in [
            ([self.segment(text, 0.4)], [self.segment(text, 0.99)]),
            ([self.segment(text)], [self.segment(text.replace("Mara", "Maria"))]),
            (
                [self.segment(text)],
                [self.segment(text + " Tomorrow morning.", silence=0.91)],
            ),
            (
                [self.segment(text)],
                [self.segment(text + " Tomorrow morning.", confidence=0.2)],
            ),
            ([], [self.segment("thank you " * 80)]),
            ([self.segment("We meet at noon")], []),
        ]:
            self.assertFalse(prefer_levelled(before, after, True))
        self.assertFalse(
            prefer_levelled(
                [self.segment(text)],
                [self.segment(text + " Before lunch tomorrow afternoon.")],
                False,
            )
        )

    def test_single_decode_without_gain_and_whole_winning_result_with_gain(self):
        from faster_whisper_helper import choose_reading

        raw_path, gain_path = Path("raw.wav"), Path("levelled.wav")
        raw = self.segment("the train")
        gained = self.segment("the train arrives this afternoon", start=3)
        raw_info = SimpleNamespace(language="en", duration_after_vad=2)
        gained_info = SimpleNamespace(language="en", duration_after_vad=5)

        def decode(path, **options):
            self.assertTrue(options["word_timestamps"])
            self.assertNotIn("temperature", options)
            return (
                (iter([raw]), raw_info)
                if path == str(raw_path)
                else (iter([gained]), gained_info)
            )

        model = Mock()
        model.transcribe.side_effect = decode
        segments, info, path = choose_reading(model, raw_path, None, "en")
        self.assertEqual((list(segments), info, path), ([raw], raw_info, raw_path))
        self.assertEqual(model.transcribe.call_count, 1)
        model.reset_mock()
        segments, info, path = choose_reading(model, raw_path, gain_path, "en")
        self.assertEqual(
            (list(segments), info, path), ([gained], gained_info, gain_path)
        )
        self.assertEqual(model.transcribe.call_count, 2)
        model.transcribe.side_effect = [
            (iter([raw]), raw_info),
            RuntimeError("unavailable"),
        ]
        segments, info, path = choose_reading(model, raw_path, gain_path, "en")
        self.assertEqual((list(segments), info, path), ([raw], raw_info, raw_path))

    def test_main_runs_second_listens_on_the_selected_audio_with_its_own_scores(self):
        import contextlib
        import io
        import json
        import sys
        from unittest.mock import patch

        import faster_whisper_helper as helper

        raw_path, gain_path = Path("original.wav"), Path("prepared.wav")
        with tempfile.TemporaryDirectory() as temp:
            args = SimpleNamespace(
                audio=raw_path,
                levelled_audio=gain_path,
                language="en",
                download_root=Path(temp),
                model="local-fixture",
                second_listen=True,
                check=False,
            )
            for original, alternative, expected in [
                ("the train", "the train arrives this afternoon", gain_path),
                ("the train arrives", "the train arrives", raw_path),
            ]:
                model = Mock()

                def decode(path, original=original, alternative=alternative, **kwargs):
                    raw = path == str(raw_path)
                    segment = self.segment(
                        original if raw else alternative, start=0 if raw else 3
                    )
                    info = SimpleNamespace(
                        language="en",
                        language_probability=0.97 if raw else 0.98,
                        duration=20,
                        duration_after_vad=10 if raw else 11,
                    )
                    return iter([segment]), info

                model.transcribe.side_effect = decode
                module = Mock()
                native = Mock()

                def load_model(*args, native=native, model=model, **kwargs):
                    native.set_random_seed.assert_called_once_with(0)
                    return model

                module.WhisperModel.side_effect = load_model
                out = io.StringIO()
                with (
                    patch.dict(
                        sys.modules,
                        {
                            "faster_whisper": module,
                            "faster_whisper.audio": Mock(),
                            "ctranslate2": native,
                        },
                    ),
                    patch.object(helper, "parse_args", return_value=args),
                    patch.object(helper, "second_listens", return_value=[]) as listen,
                    contextlib.redirect_stdout(out),
                ):
                    helper.main()
                result = json.loads(out.getvalue())
                module.WhisperModel.assert_called_once()
                self.assertEqual(model.transcribe.call_count, 2)
                self.assertEqual(
                    result["segments"][0]["text"],
                    original if expected == raw_path else alternative,
                )
                self.assertEqual(
                    result["segments"][0]["start"], 0 if expected == raw_path else 3
                )
                self.assertEqual(
                    result["duration_after_vad"], 10 if expected == raw_path else 11
                )
                listen.assert_called_once_with(
                    model, expected, "en", result["segments"][0]["words"]
                )
