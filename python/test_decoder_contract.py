"""Integration checks using the same locked helper contract as the installed CLI.

Run with `python3 -m unittest discover -s python -p 'test_*.py'` after explicit
provisioning via `uv run --locked --script python/faster_whisper_helper.py --check`.
The tests themselves are offline and cannot download a model or interpreter.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

HELPER = Path(__file__).with_name("faster_whisper_helper.py").resolve()


class DecoderContractTests(unittest.TestCase):
    def run_helper(
        self, *args: str, helper: Path = HELPER
    ) -> subprocess.CompletedProcess[str]:
        uv = shutil.which("uv")
        assert uv is not None, "the existing global uv must be on PATH"
        env = dict(os.environ, HF_HUB_OFFLINE="1", PYTHONDONTWRITEBYTECODE="1")
        env.pop("UV_EXCLUDE_NEWER", None)
        return subprocess.run(
            [
                uv,
                "run",
                "--offline",
                "--no-python-downloads",
                "--no-config",
                "--no-env-file",
                "--no-build",
                "--locked",
                "--script",
                str(helper),
                "--check",
                *args,
            ],
            capture_output=True,
            text=True,
            env=env,
            check=False,
        )

    def test_real_pyav_pcm_decoder_and_versions(self) -> None:
        result = self.run_helper()
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report["status"], "decoder-ok")
        self.assertEqual(report["decoded_samples"], 1600)
        self.assertEqual(report["faster_whisper"], "1.2.1")
        self.assertEqual(report["av"], "16.0.1")
        self.assertTrue(report["ctranslate2"])
        self.assertTrue(report["python"])

    def test_corrupt_audio_fails_decoder_check(self) -> None:
        with tempfile.TemporaryDirectory() as root:
            invalid = Path(root) / "invalid.wav"
            invalid.write_bytes(b"not a WAV or any other audio container")
            result = self.run_helper("--audio", str(invalid))
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn('"status": "decoder-ok"', result.stdout)
        self.assertIn("InvalidDataError", result.stderr)

    def test_stale_or_missing_lock_cannot_run_or_rewrite_the_lock(self) -> None:
        with tempfile.TemporaryDirectory() as root:
            helper = Path(root) / HELPER.name
            helper.write_text(HELPER.read_text())
            missing = self.run_helper(helper=helper)
            self.assertNotEqual(missing.returncode, 0)
            lock = helper.with_suffix(".py.lock")
            self.assertFalse(lock.exists())
            original_lock = HELPER.with_suffix(".py.lock").read_bytes()
            lock.write_bytes(original_lock)
            helper.write_text(helper.read_text().replace("av==16.0.1", "av==16.0.2"))
            stale = self.run_helper(helper=helper)
            self.assertNotEqual(stale.returncode, 0)
            self.assertEqual(lock.read_bytes(), original_lock)


if __name__ == "__main__":
    unittest.main()
