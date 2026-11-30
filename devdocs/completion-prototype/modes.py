"""Bounded phase and resource analysis for the completion design experiments."""

from __future__ import annotations

from dataclasses import dataclass
from functools import lru_cache
import json
from pathlib import Path
import re
import shutil
import subprocess
import unittest

from probe import (NuParser, Verdict, covered_external_args, inner, replacement_group_choices,
                   retained_shapes_match, retained_substitute_roles)


@dataclass(frozen=True)
class Phase:
    role: str
    witness_line: int


def compile_phases(spec):
    """Compile a closed table of finite phases over trusted lexical events."""
    initial, states = spec["initial"], spec["states"]
    if initial not in states or "opaque" in states or not 1 <= len(states) <= 16:
        raise ValueError("invalid phase states")
    transitions = {}
    for origin, event, target in spec["transitions"]:
        key = (origin, event)
        if origin not in states or target not in states or key in transitions:
            raise ValueError(f"invalid or overlapping transition: {key}")
        if event not in {"open-input", "dot", "neutral", "unproved"}:
            raise ValueError(f"unknown event: {event}")
        transitions[key] = target
    return initial, transitions


def ed_event(line):
    if line == ".":
        return "dot"
    if re.fullmatch(r"(?:[0-9]+|[.$])?[aic]", line):
        return "open-input"
    if ed_addressed_substitution(line) is not None:
        return "neutral"
    return "neutral" if re.fullmatch(r"(?:[0-9]+|[.$])?[pnd=]?|Q", line) else "unproved"


ED_PROFILE = compile_phases(json.loads(Path(__file__).with_name("ed-phases.json").read_text(encoding="utf-8")))
ED_FIXTURE_BYTES = 4096


def ed_substitution(line):
    """Only an explicitly closed, single substitution, optionally under one `g`."""
    if not line.startswith(("s", "g")) or "|" in line or line.endswith("\\"):
        return None
    parsed = inner(line)
    if parsed is not None and sum(m.role == "closer" and m.owner == "substitute" for m in parsed[0]) == 2:
        return parsed
    return None


def ed_addressed_substitution(line):
    """Split a bounded address prefix from the child syntax it dispatches."""
    address = r"(?:[0-9]+|[.$])"
    matched = re.fullmatch(rf"((?:{address}(?:,{address})?)?)([sg].*)", line)
    if matched is None or (parsed := ed_substitution(matched[2])) is None:
        return None
    return matched[1], matched[2], parsed


def ed_phase(buffer: str, cursor: int, profile=ED_PROFILE) -> Phase:
    """Interpret complete preceding lines of a restricted ``ed`` script.

    The active line has not executed; typing `a` is not the same as submitting
    it. An unsupported command is an opaque mode barrier, not a command-mode
    assertion. Multi-command global lists, continuations, and arbitrary
    addresses are out of this profile; only LF terminates a line here.
    """
    raw = buffer.encode()
    if not 0 <= cursor <= len(raw) <= ED_FIXTURE_BYTES:
        return Phase("opaque", 0)
    try:
        left = raw[:cursor].decode()
    except UnicodeDecodeError:
        return Phase("opaque", 0)
    return tuple(phase_trace(left.split("\n")[:-1], profile))[-1]


def phase_trace(lines, profile=ED_PROFILE):
    """Record the state after each submitted line, up to the first opaque event."""
    initial, transitions = profile
    state = Phase(initial, 0)
    yield state
    for number, line in enumerate(lines, 1):
        target = transitions.get((state.role, ed_event(line)))
        if target is None:
            yield Phase("opaque", number)
            return
        if target != state.role:
            state = Phase(target, number)
        yield state


def ed_script_site(buffer: str, cursor: int) -> Verdict:
    owner, _ = ed_offer(buffer, cursor)
    return Verdict(owner)


def ed_offer(buffer, cursor):
    """Enter the global child only in command mode; return inert script edits."""
    phase = ed_phase(buffer, cursor)
    if phase.role != "command":
        return f"owned-{phase.role}:line-{phase.witness_line}", ()
    raw = buffer.encode()
    start = raw.rfind(b"\n", 0, cursor) + 1
    cut = raw.find(b"\n", cursor)
    end = cut if cut != -1 else len(raw)
    line = raw[start:end].decode()
    addressed = ed_addressed_substitution(line)
    if addressed is None:
        return "owned-command", ()
    address, child_line, parsed = addressed
    point = len(raw[start:cursor].decode()) - len(address)
    if point < 0:
        return "owned-address", ()
    roles = parsed[0]
    if child_line.startswith("g") and not any(mark.owner == "substitute" for mark in roles[:point]):
        return "owned-global-pattern", ()
    child = "global-child/" if child_line.startswith("g") else ""
    role = "owned-" + child + "substitution"
    if point not in parsed[2]:
        return role, ()
    before_trace = tuple(phase_trace(buffer.split("\n")[:-1]))
    edits = []
    for group in replacement_group_choices(child_line, point, parsed):
        edited = child_line[:point] + group + child_line[point:]
        after = ed_substitution(edited)
        if after is not None and retained_substitute_roles(parsed, after, point, len(group)):
            candidate = raw[:start].decode() + address + edited + raw[end:].decode()
            if (len(candidate.encode()) <= ED_FIXTURE_BYTES
                    and tuple(phase_trace(candidate.split("\n")[:-1])) == before_trace):
                edits.append((group, candidate))
    return f"{role}/replacement" if child else role, tuple(edits)


def ed_pipe_offer(nu, source, cursor):
    """Project a single literal piped to `^ed -s`; never run either side."""
    raw = source.encode()
    if not 0 <= cursor <= len(raw) <= ED_FIXTURE_BYTES:
        return "owned-opaque:budget", ()
    shapes = nu.ast(source)
    if [(node["shape"], node["content"]) for node in shapes[1:4]] != [
        ("shape_pipe", "|"), ("shape_external", "ed"), ("shape_externalarg", "-s"),
    ] or shapes[0]["shape"] != "shape_string":
        return "unowned", ()
    start, end = (shapes[0]["span"][key] for key in ("start", "end"))
    if (start != 0 or raw[start:end].count(b"'") != 2 or raw[start:start+1] != b"'"
            or raw[end-1:end] != b"'" or not start < cursor < end):
        return "owned-opaque", ()
    if (not re.fullmatch(rb"[ \t]*\|[ \t]*\^ed[ \t]+-s", raw[end:shapes[3]["span"]["end"]])
            or not covered_external_args(raw, shapes, 2, 4)):
        return "owned-opaque", ()
    owner, offers = ed_offer(raw[start+1:end-1].decode(), cursor - start - 1)
    edits = []
    withheld = set()
    for value, body in offers:
        literal = f"'{body}'".encode()
        replacement = raw[:start] + literal + raw[end:]
        if len(replacement) > ED_FIXTURE_BYTES:
            withheld.add("budget")
            continue
        edited = replacement.decode()
        post = nu.ast(edited)
        if (retained_shapes_match(shapes, post, 0, len(literal) - (end - start))
                and covered_external_args(edited.encode(), post, 2, 4)):
            edits.append((value, edited))
        else:
            withheld.add("outer-reparse-rejected")
    if offers and not edits:
        return f"owned-opaque:{','.join(sorted(withheld))}", ()
    return owner, tuple(edits)


LABEL = r"[a-zA-Z][a-zA-Z0-9_]*"
OUTPUTS = re.compile(rf"\[0:v\]split\[({LABEL})\]\[({LABEL})\]\Z")
MAP = re.compile(rf"\[({LABEL})\]\Z")


@dataclass(frozen=True)
class Labels:
    declared: tuple[str, ...]
    reserved: frozenset[str]

    def choices(self, prefix):
        return tuple(name for name in self.declared if name.startswith(prefix) and name not in self.reserved)


def map_labels(graph, retained_maps):
    """Only one split with two labelled outputs and literal maps is supported.

    `retained_maps` excludes the map being completed and contains maps on both
    sides of that atom. Unknown or duplicate retained uses have no witness.
    """
    split = OUTPUTS.fullmatch(graph)
    if split is None or split[1] == split[2]:
        return None
    declared = split.groups()
    names = set()
    for item in retained_maps:
        match = MAP.fullmatch(item)
        if match is None or match[1] not in declared or match[1] in names:
            return None
        names.add(match[1])
    return Labels(declared, frozenset(names))


class ModeTests(unittest.TestCase):
    def test_identical_substitution_text_changes_owner_by_parsed_phase(self):
        line = r"s#\(x\)#\1 #p"
        buffer = f"a\n{line}\n.\n{line}"
        first = len(("a\n" + line[:3]).encode())
        second = len(buffer.encode()) - len(line) + 3
        self.assertEqual(ed_script_site(buffer, 1).reason, "owned-command")
        self.assertEqual(ed_script_site(buffer, first).reason, "owned-input-text:line-1")
        self.assertEqual(ed_script_site(buffer, second).reason, "owned-substitution")

    def test_unsupported_prefix_is_not_a_proven_phase(self):
        self.assertEqual(ed_script_site("g/x/a\\\nexample", 12).reason, "owned-opaque:line-1")
        self.assertEqual(ed_phase("a\n .\ntext", 9), Phase("input-text", 1))
        self.assertEqual(ed_phase("a\né", 3), Phase("opaque", 0))

    def test_complete_substitution_does_not_hide_the_next_command(self):
        for prefix in ("s#x#y#p\n", "1s#x#y#p\n2p\n", "a\nx\n.\ns#x#y#p\n"):
            with self.subTest(prefix=prefix):
                self.assertEqual(ed_script_site(prefix, len(prefix.encode())).reason, "owned-command")
        self.assertEqual(ed_script_site("s#x#y#|p\n", 9).reason, "owned-opaque:line-1")

    def test_global_child_owns_replacement_and_uses_only_its_groups(self):
        left, right = r"g@^\(TODO\)@s#\(TODO\) \(.*\)#" + "\\", r" [\1]#p"
        owner, edits = ed_offer(left + right, len(left.encode()))
        self.assertEqual(owner, "owned-global-child/substitution/replacement")
        self.assertEqual([key for key, _ in edits], ["1", "2"])
        self.assertEqual(edits[-1][1], left + "2" + right)
        self.assertEqual(ed_offer("a\n" + left + right, len(left.encode()) + 2), ("owned-input-text:line-1", ()))
        self.assertEqual(ed_phase(edits[-1][1] + "\n", len(edits[-1][1].encode()) + 1), Phase("command", 0))

    def test_addressed_global_keeps_range_and_later_phase(self):
        left = r"1,2g@^TODO@s#\(TODO\) \(.*\)#" + "\\"
        right = r" [\1]#p" + "\na\ntext\n.\nQ"
        owner, edits = ed_offer(left + right, len(left.encode()))
        self.assertEqual(owner, "owned-global-child/substitution/replacement")
        self.assertEqual(dict(edits)["2"], left + "2" + right)
        self.assertEqual(ed_offer(left + right, 1), ("owned-address", ()))
        for script in (left + right, dict(edits)["2"]):
            point = len(script[:script.index("text")].encode())
            self.assertEqual(ed_phase(script, point), Phase("input-text", 2))
        self.assertEqual(tuple(phase_trace(dict(edits)["2"].split("\n")[:-1])),
                         tuple(phase_trace((left + right).split("\n")[:-1])))

    def test_ed_edit_cannot_grow_past_script_budget(self):
        left = r"s#\(x\)#" + "\\"
        original = left + " #p\na\n"
        original += "x" * (ED_FIXTURE_BYTES - len(original.encode()))
        self.assertEqual(ed_offer(original, len(left.encode())), ("owned-substitution", ()))

    def test_ed_pipeline_checks_outer_budget_before_parsing(self):
        class UnusedOracle:
            def ast(self, _):
                raise AssertionError("oversized input must not reach the parser")

        source = "'" + "Ω" * (ED_FIXTURE_BYTES // 2) + "' | ^ed -s"
        self.assertEqual(ed_pipe_offer(UnusedOracle(), source, 1), ("owned-opaque:budget", ()))

    def test_ed_pipeline_lifts_addressed_edit_through_literal_and_retains_commands(self):
        binary = shutil.which("nu")
        self.assertIsNotNone(binary, "Nushell is required for the AST oracle")
        left = "'a\ncafé\n.\n" + r"1,2g@^TODO@s#\(TODO\) \(.*\)#" + "\\"
        right = r" [\1]#p" + "\nQ\n' | ^ed -s | lines"
        source = left + right
        class Oracle:
            ast = staticmethod(lru_cache(maxsize=3)(NuParser(binary, timeout_seconds=90).ast))

        nu = Oracle()
        owner, edits = ed_pipe_offer(nu, source, len(left.encode()))
        self.assertEqual(owner, "owned-global-child/substitution/replacement")
        self.assertEqual(dict(edits)["2"], left + "2" + right)

        class ShiftedSuffix:
            def ast(self, text):
                nodes = nu.ast(text)
                if text == source:
                    return nodes
                moved = {**nodes[-1], "span": {key: value + 1 for key, value in nodes[-1]["span"].items()}}
                return [*nodes[:-1], moved]

        self.assertEqual(ed_pipe_offer(ShiftedSuffix(), source, len(left.encode())),
                         ("owned-opaque:outer-reparse-rejected", ()))

    @unittest.skipUnless(shutil.which("ed"), "ed vendor oracle is not installed")
    def test_ed_oracle_executes_the_offered_global_child_edit(self):
        left, right = r"g@^TODO@s#\(TODO\) \(.*\)#" + "\\", r" [\1]#p"
        _, edits = ed_offer(left + right, len(left.encode()))
        command = dict(edits)["2"]
        result = subprocess.run(["ed", "-s"], input=f"a\nTODO first\nTODO second\n.\n{command}\nQ\n",
                                text=True, capture_output=True, timeout=5, check=True)
        self.assertEqual(result.stdout, "first [TODO]\nsecond [TODO]\n")

    @unittest.skipUnless(shutil.which("ed"), "ed vendor oracle is not installed")
    def test_ed_oracle_limits_an_addressed_global_edit_to_the_range(self):
        left = r"1,2g@^TODO@s#\(TODO\) \(.*\)#" + "\\"
        right = r" [\1]#p"
        _, edits = ed_offer(left + right, len(left.encode()))
        command = dict(edits)["2"]
        result = subprocess.run(["ed", "-s"], input=f"a\nTODO first\nTODO second\nTODO third\n.\n{command}\n3p\nQ\n",
                                text=True, capture_output=True, timeout=5, check=True)
        self.assertEqual(result.stdout, "first [TODO]\nsecond [TODO]\nTODO third\n")

    @unittest.skipUnless(shutil.which("ed"), "ed vendor oracle is not installed")
    def test_ed_oracle_retained_backreference_cannot_become_literal_digit(self):
        left = r"g@^TODO@s#\(TODO\) \(.*\)#" + "\\"
        right = r"1 [\1]#p"
        self.assertEqual(ed_offer(left + right, len(left.encode())),
                         ("owned-global-child/substitution/replacement", ()))
        for inserted, expected in (("", "TODO [TODO]\n"), ("1", "TODO1 [TODO]\n")):
            with self.subTest(inserted=inserted):
                script = f"a\nTODO x\n.\n{left}{inserted}{right}\nQ\n"
                result = subprocess.run(["ed", "-s"], input=script, text=True, capture_output=True,
                                        timeout=5, check=True)
                self.assertEqual(result.stdout, expected)

    def test_state_change_is_authored_and_deterministic(self):
        spec = json.loads(Path(__file__).with_name("ed-phases.json").read_text(encoding="utf-8"))
        entering = ["command", "open-input", "input-text"]
        spec["transitions"].append(entering)
        with self.assertRaisesRegex(ValueError, "overlapping"):
            compile_phases(spec)
        spec["transitions"] = [row for row in spec["transitions"] if row != entering]
        strict = compile_phases(spec)
        self.assertEqual(ed_phase("a\nbody", 3, strict), Phase("opaque", 1))
        self.assertEqual(ed_phase("a\nbody", 3), Phase("input-text", 1))

    @unittest.skipUnless(shutil.which("ed"), "ed vendor oracle is not installed")
    def test_ed_oracle_prints_the_text_then_executed_substitution(self):
        script = "a\nx\ns#x#y#p\n.\n2p\n1s#x#y#p\nQ\n"
        result = subprocess.run(["ed", "-s"], input=script, text=True, capture_output=True,
                                timeout=5, check=True)
        self.assertEqual(result.stdout, "s#x#y#p\ny\n")


class ResourceTests(unittest.TestCase):
    def test_visible_label_is_not_always_available(self):
        graph = "[0:v]split[out_main][out_copy]"
        proof = map_labels(graph, ("[out_main]",))
        self.assertEqual(proof.declared, ("out_main", "out_copy"))
        self.assertEqual(proof.choices("out_"), ("out_copy",))
        self.assertIsNone(map_labels(graph, ("[out_main]", "[out_main]")))
        self.assertIsNone(map_labels(graph, ("[unknown]",)))

    @unittest.skipUnless(shutil.which("ffmpeg"), "FFmpeg vendor oracle is not installed")
    def test_ffmpeg_oracle_accepts_two_distinct_maps_and_rejects_a_double_use(self):
        prefix = ["ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
                  "color=size=16x16:duration=0.04", "-filter_complex", "[0:v]split[out_main][out_copy]"]
        tail = ["-map", "[out_main]", "-f", "null", "-"]
        for label, works in (("out_copy", True), ("out_main", False)):
            with self.subTest(label=label):
                result = subprocess.run([*prefix, "-map", f"[{label}]", *tail], capture_output=True,
                                        text=True, timeout=10)
                self.assertEqual(result.returncode == 0, works, result.stderr)

    @unittest.skipUnless(shutil.which("ffmpeg"), "FFmpeg vendor oracle is not installed")
    def test_ffmpeg_oracle_reserves_labels_across_two_output_groups(self):
        prefix = ["ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
                  "color=size=16x16:duration=0.04", "-filter_complex", "[0:v]split[out_main][out_copy]"]
        # Both paths are inert names: the explicitly selected null muxer writes no files.
        first = ["-map", "[out_main]", "-c:v", "wrapped_avframe", "-f", "null", "first.mp4"]
        for label, works in (("out_copy", True), ("out_main", False)):
            with self.subTest(label=label):
                second = ["-map", f"[{label}]", "-metadata", "title=Second", "-f", "null", "second.mp4"]
                result = subprocess.run([*prefix, *first, *second], capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode == 0, works, result.stderr)


if __name__ == "__main__":
    unittest.main(verbosity=2)
