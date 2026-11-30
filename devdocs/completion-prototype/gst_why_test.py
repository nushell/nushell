"""End-to-end checks for the author-facing diagnostic."""

import json
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import unittest

from domain_plan import Capture, bind_captures, compile_plan, evaluate
from grammar import compile_grammar
from gst_why import explain, read_json
from probe import NuParser


class GstWhy(unittest.TestCase):
    def test_composite_capture_keeps_lexical_types_and_synthetic_origin(self):
        grammar = compile_grammar('syntax fixture over argv { root = path:("word" "join" "word") }')
        tokens = ("word", "join", "word")
        atoms = ("my", " ", "notes")
        spans = ((10, 12), None, (16, 21))
        bindings = (("path", "root.path", tokens),)
        witness = grammar.captures(tokens)
        self.assertIsNotNone(witness)
        self.assertEqual(bind_captures(witness, atoms, tokens, spans, bindings), {"path": Capture(atoms, spans)})
        self.assertIsNone(bind_captures(witness, atoms, ("word", "space", "word"), spans, bindings))
        self.assertIsNone(bind_captures(witness, atoms, tokens, spans, (("path", "root.path", "word"),)))
        for invalid in (((10, 12), None, (11, 16)), ((10, 12), None, (4, 9)),
                        ((10, 12), None, (16, 16))):
            with self.subTest(origins=invalid):
                self.assertIsNone(bind_captures(witness, atoms, tokens, invalid, bindings))

    def test_optional_and_repeated_captures_do_not_collapse_to_first_match(self):
        grammar = compile_grammar('syntax fixtures over argv { root = "link" mode:"mode"? peer:"element"* }')
        bindings = (("mode", "root.mode", "mode", "optional"), ("peers", "root.peer", "element", "many"))
        for atoms, tokens, expected in (
            (("link",), ("link",), {"mode": None, "peers": ()}),
            (("link", "live", "a", "a"), ("link", "mode", "element", "element"),
              {"mode": Capture("live", ((2, 3),)), "peers": (Capture("a", ((4, 5),)), Capture("a", ((6, 7),)))}),
        ):
            with self.subTest(atoms=atoms):
                witness = grammar.captures(tokens)
                self.assertIsNotNone(witness)
                spans = tuple((2*i, 2*i+1) for i in range(len(atoms)))
                self.assertEqual(bind_captures(witness, atoms, tokens, spans, bindings), expected)
                if expected["peers"]:
                    self.assertIsNone(bind_captures(witness, atoms, tokens, spans, (("peer", "root.peer", "element"),)))
                    self.assertIsNone(bind_captures(witness, atoms, tokens, spans, (("peer", "root.peer", "element", "optional"),)))

    def test_same_plan_accepts_typed_inputs_from_different_grammar(self):
        here = Path(__file__).parent
        plan = compile_plan(read_json(here / "gst-domain.json")["plan"])
        # This fixture declares receiver before sender. Its capture names also
        # differ from the GStreamer grammar; the domain artifact is unchanged.
        grammar = compile_grammar('syntax fixture.connection over argv { '
                                  'root = "connect" receiver:"element" "from" sender:"element" }')
        tokens = ("connect", "element", "from", "element")
        witness = grammar.captures(tokens)
        self.assertIsNotNone(witness)
        atoms = ("connect", "monitor", "from", "camera")
        bindings = (("upstream", "root.sender", "element"), ("downstream", "root.receiver", "element"))
        spans = ((0, 7), (8, 15), (16, 20), (21, 27))
        bound = bind_captures(witness, atoms, tokens, spans, bindings)
        self.assertEqual(bound, {"upstream": Capture("camera", ((21, 27),)),
                                 "downstream": Capture("monitor", ((8, 15),))})
        captures = {name: capture.value for name, capture in bound.items()}
        self.assertEqual(captures, {"upstream": "camera", "downstream": "monitor"})
        wrong_grammar = compile_grammar('syntax fixture.connection over argv { '
                                        'root = "connect" receiver:"label" "from" sender:"element" }')
        wrong_tokens = ("connect", "label", "from", "element")
        wrong_witness = wrong_grammar.captures(wrong_tokens)
        self.assertIsNotNone(wrong_witness)
        self.assertIsNone(bind_captures(wrong_witness, atoms, wrong_tokens, spans, bindings))
        self.assertIsNone(bind_captures((*witness, ("root.receiver", 3, 4)), atoms, tokens, spans, bindings))
        src = ("render", "src", "camera")
        sink = ("render", "sink", "monitor")
        for fact, status, values in ((frozenset({"RGBA"}), "known", {"RGBA"}),
                                     (frozenset({"NV12"}), "known", set()),
                                     (None, "unknown", set()), ("denied", "denied", set())):
            inventory = {src: frozenset({"RGBA"}), sink: fact}
            with self.subTest(status=status, fact=fact):
                actual, offered, _ = evaluate(plan, "render", captures, inventory)
                self.assertEqual((actual, offered), (status, values))

    def test_nu_preview_agrees_with_mounted_plan_on_closed_and_missing_evidence(self):
        nu = shutil.which("nu")
        self.assertIsNotNone(nu, "Nushell is required for preview")
        here = Path(__file__).parent
        plan = read_json(here / "gst-domain.json")["plan"]
        captures = {"upstream": "camera", "downstream": "monitor"}
        rows = [{"world": "render", "name": "camera:src", "status": "known", "values": ["RGB", "RGBA"]},
                {"world": "render", "name": "monitor:sink", "status": "known", "values": ["RGBA"]}]
        cases = [{"world": world, "rows": facts, "captures": bound, "prefix": prefix}
                 for world, facts, bound, prefix in (
                     ("render", rows, captures, "R"),
                     ("render", rows, captures, "X"),
                     ("render", [rows[0], {**rows[1], "values": ["NV12"]}], captures, ""),
                     ("missing", rows, captures, ""),
                     ("render", rows, {"upstream": "camera"}, ""),
                     ("render", [rows[0], {**rows[1], "status": "denied"}], captures, ""),
                 )]
        with TemporaryDirectory() as directory:
            fixture = Path(directory) / "cases.json"
            fixture.write_text(json.dumps({"plan": plan, "cases": cases}), encoding="utf-8")
            reply = subprocess.run([nu, "-n", str(here / "domain-preview.nu"), str(fixture)],
                                   check=True, capture_output=True, text=True, timeout=90)
        expected = []
        for case in cases:
            inventory = {}
            for row in case["rows"]:
                element, direction = row["name"].split(":")
                inventory[row["world"], direction, element] = (
                    "denied" if row["status"] == "denied" else frozenset(row["values"]))
            status, values, _ = evaluate(compile_plan(plan), case["world"], case["captures"], inventory)
            expected.append({"status": status, "values": sorted(v for v in values if v.startswith(case["prefix"]))})
        self.assertEqual(json.loads(reply.stdout), expected)
        self.assertEqual([x["status"] for x in expected], ["known", "known", "known", "unknown", "unknown", "denied"])

    def test_distinguishes_missing_remote_evidence_from_policy_and_prefix(self):
        nu = shutil.which("nu")
        self.assertIsNotNone(nu, "Nushell is required for the AST oracle")
        here = Path(__file__).parent
        mount = read_json(here / "gst-domain.json")
        inventory = read_json(here / "gst-inventory.json")
        line = "^ssh render 'gst-launch-1.0 videotestsrc ! video/x-raw,format=R⌶ ! videoconvert' | lines"
        remote_missing = line.replace("ssh render", "ssh local")
        prefix_miss = line.replace("R⌶", "X⌶")
        expected_edit = line.replace("R⌶", "RGBA")
        shapes = NuParser(nu).ast_lines(text.replace("⌶", "")
                                      for text in (line, remote_missing, prefix_miss, expected_edit))

        class FixtureOracle:
            ast = staticmethod(shapes.__getitem__)

        parser = FixtureOracle()
        supported = explain(parser, mount, inventory, line)
        (edit,) = supported["edits"]
        self.assertEqual(supported["evidence"]["slot"], ["gst-launch-1.0", "caps.format"])
        self.assertEqual(supported["evidence"]["captures"], {"upstream": "videotestsrc", "downstream": "videoconvert"})
        source = line.replace("⌶", "").encode()
        for name, (start, end) in supported["evidence"]["capture_spans"].items():
            self.assertEqual(source[start:end].decode(), supported["evidence"]["captures"][name])
        self.assertEqual(edit["edited"], expected_edit)
        a, b = edit["span"]
        self.assertEqual(line.replace("⌶", "").encode()[a:b], b"R")

        policy = {**mount, "plan": {"op": "meet", "left": mount["plan"],
                                    "right": {"op": "words", "values": ["RGB"]}}}
        for artifact, marked, reason in (
            (mount, remote_missing, "unknown-pad"),
            (policy, line, "no-intersection"),
            (mount, prefix_miss, "prefix-miss"),
        ):
            with self.subTest(reason=reason):
                result = explain(parser, artifact, inventory, marked)
                self.assertEqual(result["edits"], [])
                self.assertIn(f"result={reason}", result["trace"])
                evidence = result["evidence"]
                self.assertEqual(evidence["reason"], reason)
                self.assertFalse(evidence["fallback"])
                expected_read = "missing" if reason == "unknown-pad" else "known"
                self.assertEqual({read["status"] for read in evidence["reads"]}, {expected_read})
                if reason == "no-intersection":
                    steps = evidence["steps"]
                    left, right = (steps[i] for i in steps[-1]["inputs"])
                    self.assertEqual((left["op"], left["values"]), ("meet", ["RGBA"]))
                    self.assertEqual((right["op"], right["values"]), ("words", ["RGB"]))
                    self.assertEqual(steps[-1]["values"], [])

        incompatible = [{**row, "formats": ["NV12"]} if row["world"] == "ssh:render"
                        and row["direction"] == "sink" else row for row in inventory]
        evidence = explain(parser, mount, incompatible, line)["evidence"]
        self.assertEqual(evidence["reason"], "no-intersection")
        steps = evidence["steps"]
        pad_intersection = steps[steps[-1]["inputs"][0]]
        self.assertEqual(pad_intersection["values"], [])
        self.assertEqual([steps[i]["op"] for i in pad_intersection["inputs"]], ["pad", "pad"])


if __name__ == "__main__":
    unittest.main()
