"""Use the real Nushell completion engine to test a lowered native overlay shim."""

import json
import shutil
import subprocess
import tempfile
import unittest


BASE = """
def paint [format: string@[toml]] { $format }
alias baseline-paint = paint
"""
MODULE = """
module completion-fixture {
    def legacy [] { 'baseline-paint t' | commandline complete }
    def owned-empty [] { [] }
    def decline [] { null }

    @complete legacy
    export def paint [format: string@SLOT] { baseline-paint $format }
}
overlay use completion-fixture
"""
QUERY = """
{
    picks: ('paint t' | commandline complete --explain | select value source)
    execution: (paint sentinel)
} | to json -r
"""


class NativeEngine(unittest.TestCase):
    def setUp(self):
        self.nu = shutil.which("nu")
        self.assertIsNotNone(self.nu, "Nushell completion engine is required")

    def observe(self, setup):
        # A separate parse isolates each active module view. The fixture never
        # installs config or commands into the caller's session.
        with tempfile.TemporaryDirectory() as directory:
            result = subprocess.run([self.nu, "-n", "-c", BASE + setup + QUERY], cwd=directory,
                                    text=True, capture_output=True, timeout=60)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout, json.loads(result.stdout)

    def test_native_engine_owns_empty_and_delegates_only_on_decline(self):
        baseline, before = self.observe("")
        self.assertEqual([pick["value"] for pick in before["picks"]], ["toml"])
        for slot, expected in (("[text]", ["text"]), ("owned-empty", []), ("decline", ["toml"])):
            with self.subTest(slot=slot):
                _, after = self.observe(MODULE.replace("SLOT", slot))
                self.assertEqual([pick["value"] for pick in after["picks"]], expected)
                self.assertEqual(after["execution"], before["execution"])
                if slot == "decline":
                    self.assertIn("legacy", after["picks"][0]["source"])

        removed, _ = self.observe(MODULE.replace("SLOT", "[text]") + "overlay hide completion-fixture\n")
        self.assertEqual(removed, baseline)

        _, restored = self.observe(MODULE.replace("SLOT", "[text]") +
                                   "overlay hide completion-fixture\noverlay use completion-fixture\n")
        self.assertEqual([pick["value"] for pick in restored["picks"]], ["text"])
        self.assertEqual(restored["execution"], before["execution"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
