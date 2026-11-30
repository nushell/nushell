"""Versioned argv transition tables for bounded completion fixtures."""

from __future__ import annotations

from dataclasses import dataclass
import json
from pathlib import Path
import re
from types import MappingProxyType
import unittest


@dataclass(frozen=True)
class Event:
    role: str
    phase: str
    index: int
    option: str | None = None
    # Logical offset within an attached value, not an outer edit offset.
    offset: int = 0


def compile_argv(spec):
    table = spec["transitions"]
    initial = spec["initial"]
    if initial not in table or not 1 <= len(table) <= 16:
        raise ValueError("invalid argv phase inventory")
    entries = {}
    for state, row in table.items():
        for event, (target, role) in row.items():
            if target not in table or event not in {"word", "option", "terminator"} or role not in {
                    "destination", "delimiter", "tail", "option"}:
                raise ValueError(f"invalid argv transition in {state}: {event}")
            entries[state, event] = target, role
    options = spec["options"]
    if any(len(k) != 1 or not k.isascii() or not k.isalnum() or v not in (0, 1) for k, v in options.items()):
        raise ValueError("invalid short-option arity")
    return initial, MappingProxyType(entries), MappingProxyType(dict(options))


OPENSSH = compile_argv(json.loads(Path(__file__).with_name("openssh-v1.json").read_text(encoding="utf-8")))


def compile_exact_argv(spec):
    """Fixed token transitions with a single exclusive operand edge per row."""
    states, initial, accept = spec["transitions"], spec["initial"], frozenset(spec["accept"])
    if not 1 <= len(states) <= 16 or initial not in states or not accept or not accept <= states.keys():
        raise ValueError("invalid exact argv states")
    edges = {}
    classes = spec.get("token-classes", {})
    if any(not key.startswith("@") or key == "@output-path" or not members or
           any(not re.fullmatch(r"-[A-Za-z0-9_:]+", word) for word in members)
           for key, members in classes.items()):
        raise ValueError("invalid exact argv token class")
    for state, row in states.items():
        if "*" in row and len(row) != 1:
            raise ValueError(f"operand overlaps an exact token in {state}")
        for token, (target, role) in row.items():
            if target not in states or not token or not role:
                raise ValueError(f"invalid exact argv transition in {state}")
            if token.startswith("@") and token != "@output-path" and token not in classes:
                raise ValueError(f"unknown token class {token}")
            for word in classes.get(token, (token,)):
                if (state, word) in edges:
                    raise ValueError(f"overlapping exact token {word} in {state}")
                edges[state, word] = target, role
    return initial, accept, MappingProxyType(edges)


FFMPEG_MAP = compile_exact_argv(json.loads(Path(__file__).with_name("ffmpeg-map-v2.json").read_text(encoding="utf-8")))
OUTPUT_PATH = re.compile(r"(?:/|\./|\.\./)?[A-Za-z0-9_][A-Za-z0-9_./-]*")


def route_exact_argv(words, profile, budget=None):
    state, accept, edges = profile
    events = []
    for index, word in enumerate(words):
        if budget is not None:
            budget.spend()
        edge = None if word is None else edges.get((state, "*"))
        if word is not None and edge is None:
            if word.startswith("@") or word == "*":
                return tuple(events), Event("unrecognized-token", state, index)
            edge = edges.get((state, word))
            if edge is None and OUTPUT_PATH.fullmatch(word):
                edge = edges.get((state, "@output-path"))
        if edge is None:
            return tuple(events), Event("dynamic-token" if word is None else "unrecognized-token", state, index)
        target, role = edge
        events.append(Event(role, state, index))
        state = target
    return tuple(events), None if state in accept else Event("incomplete-argv", state, len(words))


def classify(words, profile=OPENSSH, budget=None):
    """Classify static argv, keeping unknown option arity and runtime atoms opaque.

    The narrow profile handles the two getopt scans, a literal destination,
    short clusters and attached operands. It never evaluates the tail.
    """
    state, transitions, options = profile
    waiting = None
    events = []
    for index, word in enumerate(words):
        if budget is not None:
            budget.spend()
        if word is None:
            return (*events, Event("opaque", state, index))
        if waiting is not None:
            events.append(Event("option-value", state, index, waiting))
            waiting = None
            continue
        event = "word"
        if (state, "option") in transitions and word.startswith("-") and word != "-":
            event = "terminator" if word == "--" else "option"
        transition = transitions.get((state, event))
        if transition is None:
            return (*events, Event("opaque", state, index))
        target, role = transition
        if role != "option":
            events.append(Event(role, state, index))
        else:
            for offset, letter in enumerate(word[1:], 1):
                if budget is not None:
                    budget.spend()
                if letter not in options:
                    return (*events, Event("opaque", state, index))
                name = "-" + letter
                events.append(Event(role, state, index, name, offset))
                if options[letter]:
                    if offset + 1 < len(word):
                        events.append(Event("option-value", state, index, name, offset + 1))
                    else:
                        waiting = name
                    break
        state = target
    return tuple(events)


class ArgvPhaseTests(unittest.TestCase):
    def test_exact_router_binds_operands_before_classifying_spelling(self):
        words = ["-filter_complex", "-map", "-map", "[label]"]
        self.assertEqual(route_exact_argv(words, FFMPEG_MAP)[0][1], Event("graph", "graph-value", 1))
        self.assertEqual(route_exact_argv(words + ["-map"], FFMPEG_MAP)[1], Event("incomplete-argv", "map-value", 5))
        self.assertEqual(route_exact_argv(words[:2] + ["--", *words[2:]], FFMPEG_MAP)[1],
                         Event("unrecognized-token", "first-map", 2))
        spec = {"initial": "s", "accept": ["s"], "transitions": {"s": {"*": ["s", "value"], "-x": ["s", "option"]}}}
        with self.assertRaisesRegex(ValueError, "overlaps"):
            compile_exact_argv(spec)

    def test_terminator_changes_ownership_not_just_spelling(self):
        self.assertEqual(classify(["web", "-J", "hop"])[-1], Event("option-value", "after-destination", 2, "-J"))
        for words in (["--", "web", "-J", "hop"], ["web", "--", "-J", "hop"], ["web", "cat", "-J", "hop"]):
            with self.subTest(words=words):
                self.assertEqual(classify(words)[-1], Event("tail", "tail", 3))

    def test_clusters_and_operand_that_looks_like_a_terminator(self):
        events = classify(["-vJhop", "web", "-p", "--", "cat"])
        self.assertEqual(events[2], Event("option-value", "before-destination", 0, "-J", 3))
        self.assertEqual(events[-2], Event("option-value", "after-destination", 3, "-p"))
        self.assertEqual(events[-1], Event("tail", "after-destination", 4))
        self.assertEqual(classify(["web", "-Z", "-J", "hop"])[-1].role, "opaque")
        self.assertEqual(classify(["web", None, "-J", "hop"])[-1].role, "opaque")


if __name__ == "__main__":
    unittest.main(verbosity=2)
