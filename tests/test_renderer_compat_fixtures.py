#!/usr/bin/env python3
"""Offline checks of the synthetic renderer fixtures."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

GENERATOR = Path(__file__).with_name("renderer_compat_fixtures.py")


def generate(path):
    return subprocess.run(
        [sys.executable, "-I", "-B", str(GENERATOR), str(path)],
        capture_output=True, check=False,
    )


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


class RendererFixtures(unittest.TestCase):
    def test_local_fixtures_and_matched_controls(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "generated"
            result = generate(root)
            self.assertEqual(result.returncode, 0, result.stderr.decode())
            names = {p.name for p in root.iterdir()}
            self.assertEqual(names, {
                "assets", "baseline", "shader", "pointer", "vector", "spectrum", "text",
                "effect-on", "effect-off", "effect-toggle", "vortex", "audio-vortex",
            })
            for name in names - {"assets"}:
                with self.subTest(project=name):
                    metadata = read_json(root / name / "project.json")
                    self.assertEqual(metadata["type"], "scene")
                    self.assertTrue((root / name / metadata["file"]).is_file())
                    self.assertNotIn("workshopid", metadata)

            def layers(name):
                return read_json(root / name / "scene.json")["objects"]

            on = layers("effect-on")
            off = layers("effect-off")
            self.assertTrue(on[0]["effects"][0]["visible"])
            self.assertFalse(off[0]["effects"][0]["visible"])
            off[0]["effects"][0]["visible"] = True
            self.assertEqual(on, off)

            particle_file = layers("vortex")[0]["particle"]
            plain = read_json(root / "vortex" / particle_file)
            audio = read_json(root / "audio-vortex" / particle_file)
            self.assertEqual(plain["operator"][1]["audioprocessingmode"], 0)
            self.assertEqual(audio["operator"][1]["audioprocessingmode"], 3)
            audio["operator"][1]["audioprocessingmode"] = 0
            self.assertEqual(plain, audio)

    def test_existing_directory_is_untouched(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            keep = root / "keep"
            keep.write_text("existing content", encoding="utf-8")
            self.assertNotEqual(generate(root).returncode, 0)
            self.assertEqual(list(root.iterdir()), [keep])
            self.assertEqual(keep.read_text(encoding="utf-8"), "existing content")


if __name__ == "__main__":
    unittest.main()
