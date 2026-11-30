"""Executable laws for the RFC's ordered reads, indexed lookups and proofs.

This is an abstract-state experiment using typed fixture events and a small
static ImageMagick argv subset. The optional one-pixel oracle runs only fixed
ImageMagick arguments against in-memory images.
"""

from __future__ import annotations

from dataclasses import dataclass, replace
import re
import shutil
import subprocess
import unittest

from grammar import SearchBudget
from probe import NuParser, covered_external_args, retained_shapes_match


@dataclass(frozen=True)
class Images:
    frames: tuple[int, ...] = (0,)
    saved_settings: tuple[tuple[str, bool], ...] = ()
    color: str = "black"
    respect_parentheses: bool = False

    def step(self, event):
        tag, value = event
        if tag == "color":
            return replace(self, color=value)
        if tag == "scope":
            return replace(self, respect_parentheses=value)
        if tag == "push-settings":
            return replace(self, saved_settings=(*self.saved_settings, (self.color, self.respect_parentheses)))
        if tag == "pop-settings" and self.saved_settings:
            color, respect = self.saved_settings[-1]
            return replace(self, color=color, respect_parentheses=respect, saved_settings=self.saved_settings[:-1])
        if tag == "open":
            state = self.step(("push-settings", None)) if self.respect_parentheses else self
            return replace(state, frames=(*self.frames, 0))
        if tag == "known-image":
            return replace(self, frames=(*self.frames[:-1], self.frames[-1] + 1))
        if tag == "delete-image" and 0 <= value < self.frames[-1]:
            return replace(self, frames=(*self.frames[:-1], self.frames[-1] - 1))
        if tag == "close" and len(self.frames) > 1:
            frames = (*self.frames[:-2], self.frames[-2] + self.frames[-1])
            state = replace(self, frames=frames)
            return state.step(("pop-settings", None)) if self.respect_parentheses and self.saved_settings else state
        raise ValueError(f"unsupported fixture event {event!r}")


def replay(events, state=Images()):
    for event in events:
        state = state.step(event)
    return state


def image_argv_prefix(argv, stop):
    """Prove image counts and fill state at an argv boundary; never read a file."""
    if not image_argv_within_budget(argv, stop):
        return None, (0, "budget")
    return _fold_image_argv(argv, 0, stop, Images())


def image_argv_within_budget(argv, stop):
    return 0 <= stop <= len(argv) <= 128 and sum(len(word.encode()) for word in argv[:stop]) <= 4096


def _fold_image_argv(argv, i, stop, state):
    """Resume from a proved token boundary in an already bounded argv."""
    while i < stop:
        word = argv[i]
        if word == "-fill":
            if i + 1 == stop or not re.fullmatch(r"[a-z]+", argv[i + 1]):
                return None, (i, "unproved-fill")
            state = state.step(("color", argv[i + 1]))
            i += 2
            continue
        if word == "-delete":
            if i + 1 == stop or not re.fullmatch(r"0|[1-9][0-9]{0,2}", argv[i + 1]):
                return None, (i, "unproved-delete-index")
            index = int(argv[i + 1])
            if index >= state.frames[-1]:
                return None, (i + 1, "delete-index-out-of-range")
            state = state.step(("delete-image", index))
            i += 2
            continue
        if word in ("-respect-parentheses", "+respect-parentheses"):
            event = ("scope", word.startswith("-"))
        elif word == "(":
            event = ("open", None)
        elif word == ")" and len(state.frames) > 1:
            event = ("close", None)
        elif re.fullmatch(r"xc:[a-z]+", word):
            event = ("known-image", None)
        else:
            return None, (i, "unproved-token")
        state = state.step(event)
        i += 1
    return state, None


def image_delete_choices(argv, active, prefix, *, budget=None):
    """Offer single nonnegative indices only when the retained argv still folds."""
    if not 1 <= active < len(argv) or argv[active - 1] != "-delete" or not re.fullmatch(r"[0-9]*", prefix):
        return (), "unowned"
    before, failure = image_argv_prefix(argv, active - 1)
    if failure is not None:
        return (), f"owned-opaque:argv[{failure[0]}]:{failure[1]}"
    if before.frames[-1] == 0:
        return (), "owned-empty:no-current-images"
    choices = tuple(str(i) for i in range(before.frames[-1]) if str(i).startswith(prefix))
    if not choices:
        return (), "owned-empty:prefix-miss"
    budget = SearchBudget() if budget is None else budget
    if len(choices) > budget.intents:
        return (), f"owned-opaque:budget:intents:{budget.intents}"
    retained_bytes = sum(len(word.encode()) for i, word in enumerate(argv) if i != active)
    choices = tuple(value for value in choices if retained_bytes + len(value) <= 4096)
    if not choices:
        return (), "owned-refused:argv[0]:budget"
    # All admitted indices have the same effect in the count-only model.
    replayed = (*argv[:active], choices[0], *argv[active + 1:])
    _, failure = _fold_image_argv(replayed, active - 1, len(replayed), before)
    if failure is not None:
        return (), f"owned-refused:argv[{failure[0]}]:{failure[1]}"
    return choices, "owned"


def image_delete_edits(nu, source, point):
    """Lift a count-proved index into a literal, forced-external magick call."""
    raw = source.encode()
    if not source.startswith("^magick ") or not 0 <= point <= len(raw) <= 4096:
        return (), "unowned"
    nodes = nu.ast(source)
    if not nodes or (nodes[0]["shape"], nodes[0]["content"]) != ("shape_external", "magick"):
        return (), "unowned"
    tail = next((i for i, node in enumerate(nodes[1:], 1) if node["shape"] != "shape_externalarg"), len(nodes))
    if not covered_external_args(raw, nodes, 0, tail):
        return (), "owned-opaque:argv-coverage"
    argv, active = [], None
    for i, node in enumerate(nodes[1:tail]):
        start, end = (node["span"][key] for key in ("start", "end"))
        atom = raw[start:end]
        if atom in (b"'('", b"')'"):
            argv.append(atom[1:-1].decode())
        elif re.fullmatch(rb"[A-Za-z0-9:+-]+", atom):
            argv.append(atom.decode())
            if start <= point <= end:
                active = (i, start, end)
        else:
            return (), "owned-opaque:nonliteral-argv"
    if active is None:
        return (), "unowned"
    index, start, end = active
    values, status = image_delete_choices(argv, index, raw[start:point].decode())
    candidates = []
    for value in values:
        replacement = raw[:start] + value.encode() + raw[end:]
        if len(replacement) <= 4096:
            candidates.append((value, replacement.decode(), len(replacement) + 1))

    edits = []

    def verify(value, edited, post):
        if (retained_shapes_match(nodes, post, index + 1, len(value) - (end - start))
                and post[index + 1]["content"] == value
                and covered_external_args(edited.encode(), post, 0, tail)):
            edits.append(edited)

    last_arg_end = nodes[tail - 1]["span"]["end"]
    suffix = raw[last_arg_end:]
    # A generic downstream stage might introduce parse-time state or carry
    # syntax into the next line. Batch only the adapter's fixed inert tails.
    batchable = b"\n" not in raw and b"\r" not in raw and re.fullmatch(rb"[ \t]*(?:\|[ \t]*lines[ \t]*)?", suffix)
    if not batchable:
        for value, edited, _ in candidates:
            verify(value, edited, nu.ast(edited))
    else:
        # Each independent candidate still gets a real AST; account for the
        # separators when packing chunks into the oracle's 16 KiB batch limit.
        chunk, size = [], 0

        def verify_batch(batch):
            if batch:
                try:
                    reparsed = nu.ast_lines(edited for _, edited in batch)
                except ValueError:
                    # A batch boundary that the parser cannot prove does not
                    # supply an edit witness for any candidate in that batch.
                    return
                for value, edited in batch:
                    verify(value, edited, reparsed[edited])

        for value, edited, width in candidates:
            if size + width > 16384:
                verify_batch(chunk)
                chunk, size = [], 0
            chunk.append((value, edited))
            size += width
        verify_batch(chunk)
    return tuple(edits), "owned-opaque:outer-reparse-rejected" if values and not edits else status


@dataclass(frozen=True)
class Slice:
    world: str
    namespace: tuple[str, ...]
    fields: frozenset[str]
    closed: bool


@dataclass(frozen=True)
class Proof:
    # Depends on the exact selected slice, including the absence of one.
    key: tuple[str, tuple[str, ...]]
    used_slice: Slice | None
    prefix: str
    values: tuple[str, ...]
    outcome: str

    def valid_against(self, inventory):
        return inventory.get(self.key) == self.used_slice

    def why(self):
        world, resource = self.key
        return (f"owner=field-selector key={world}:{'/'.join(resource)} "
                f"prefix={self.prefix!r} result={self.outcome} "
                f"values={','.join(self.values) or '-'} fallback=none")


def select_fields(inventory, call_events, resource, prefix):
    # Context reads resolve from the whole call. Images.step, in contrast,
    # reads at the event and must not replay the suffix into its local answer.
    world = next((value for tag, value in reversed(call_events) if tag == "context"), "default")
    key = (world, resource)
    leaf = inventory.get(key)
    if leaf is not None and (leaf.world, leaf.namespace) != key:
        return Proof(key, leaf, prefix, (), "identity-mismatch")
    values = tuple(sorted(name for name in leaf.fields if name.startswith(prefix))) if leaf else ()
    outcome = "supported" if values else "absent" if leaf and leaf.closed else "unknown"
    return Proof(key, leaf, prefix, values, outcome)


class SemanticLaws(unittest.TestCase):
    def test_image_delete_lifts_current_group_index_through_nu_ast(self):
        binary = shutil.which("nu")
        self.assertIsNotNone(binary, "Nushell is required for the AST oracle")
        left = "^magick xc:white '(' xc:red xc:blue -delete "
        right = " ')' -delete 1 | lines"
        source, refused = left + "9" + right, left + "9" + right.replace("-delete 1", "-delete 2")
        expected = tuple(left + index + right for index in ("0", "1"))
        other, *other_edits = (text.replace("| lines", "| table") for text in (source, *expected))
        shapes = NuParser(binary).ast_lines((source, refused, *expected, other, *other_edits))
        batches, isolated = [], []

        class Oracle:
            def ast(self, text):
                isolated.append(text)
                return shapes[text]

            def ast_lines(self, candidates):
                batch = tuple(candidates)
                batches.append(batch)
                return {text: shapes[text] for text in batch}

        self.assertEqual(image_delete_edits(Oracle(), source, len(left)), (expected, "owned"))
        self.assertEqual(image_delete_edits(Oracle(), refused, len(left)),
                         ((), "owned-refused:argv[8]:delete-index-out-of-range"))
        self.assertEqual(image_delete_edits(Oracle(), other, len(left)), (tuple(other_edits), "owned"))
        self.assertEqual(batches, [expected])
        self.assertEqual(isolated, [source, refused, other, *other_edits])

    def test_schema_lookup_refuses_slice_from_another_context_or_version(self):
        resource = ("demo.example", "v1", "shirts")
        beta = ("demo.example", "v1beta1", "shirts")
        key = ("demo", resource)
        for foreign in (Slice("other", resource, frozenset({"spec.color"}), True),
                        Slice("demo", beta, frozenset({"spec.hue"}), True)):
            with self.subTest(foreign=foreign):
                proof = select_fields({key: foreign}, (("context", "demo"),), resource, "spec.")
                self.assertEqual((proof.outcome, proof.values), ("identity-mismatch", ()))
                self.assertIn("result=identity-mismatch values=- fallback=none", proof.why())

    def test_scope_policy_is_itself_a_saved_setting(self):
        state = replay((("color", "red"), ("push-settings", None), ("open", None),
                        ("scope", True), ("color", "blue"), ("close", None)))
        self.assertEqual(state, Images(color="red"))

    def test_image_delete_uses_inner_count_and_checks_retained_deletion(self):
        argv = ("xc:white", "(", "xc:red", "xc:blue", "-delete", "", ")")
        self.assertEqual(image_delete_choices(argv, 5, ""), (("0", "1"), "owned"))
        self.assertEqual(image_delete_choices(argv, 5, "1"), (("1",), "owned"))
        self.assertEqual(image_delete_choices(argv, 5, "2"), ((), "owned-empty:prefix-miss"))
        self.assertEqual(image_delete_choices(("xc:white", "(", "-delete", "", ")"), 3, ""),
                         ((), "owned-empty:no-current-images"))
        # Returning to the parent keeps its image plus the remaining child.
        self.assertEqual(image_delete_choices((*argv, "-delete", "1"), 5, ""), (("0", "1"), "owned"))
        self.assertEqual(image_delete_choices((*argv, "-delete", "2"), 5, ""),
                         ((), "owned-refused:argv[8]:delete-index-out-of-range"))
        before, _ = image_argv_prefix(argv, 4)
        for retained in ((), ("-delete", "1"), ("-delete", "2")):
            for value in ("0", "1"):
                edited = (*argv[:5], value, *argv[6:], *retained)
                self.assertEqual(_fold_image_argv(edited, 4, len(edited), before),
                                 image_argv_prefix(edited, len(edited)))

    def test_image_delete_grouped_replay_agrees_with_independent_candidate_checks(self):
        # Check the optimization's premise: index choice cannot change any
        # state or failure in this count-only language, even after a close.
        for count in range(1, 12):
            before = ("xc:white", "-respect-parentheses", "(", *("xc:red",) * count, "-delete")
            for suffix in ((")",), ("-fill", "blue", ")"), (")", "-delete", str(count)),
                           (")", "-delete", str(count - 1)), (")", "unknown.png")):
                with self.subTest(count=count, suffix=suffix):
                    expected = []
                    for value in map(str, range(count)):
                        candidate = (*before, value, *suffix)
                        state, _ = image_argv_prefix(candidate, len(candidate))
                        if state is not None:
                            expected.append(value)
                    offered, _ = image_delete_choices((*before, "", *suffix), len(before), "")
                    self.assertEqual(offered, tuple(expected))

    def test_image_delete_intent_cap_withholds_broad_results_without_hiding_narrow_ones(self):
        argv = (*("xc:white",) * 65, "-delete", "")
        active = len(argv) - 1
        self.assertEqual(image_delete_choices(argv, active, ""), ((), "owned-opaque:budget:intents:64"))
        self.assertEqual(image_delete_choices(argv, active, "64"), (("64",), "owned"))

    def test_image_delete_checks_each_candidate_byte_width(self):
        before = (*("xc:white",) * 11, "-delete")
        suffix = "xc:" + "a" * (4095 - sum(map(len, before)) - len("xc:"))
        argv = (*before, "", suffix)
        self.assertEqual(image_delete_choices(argv, len(before), "1"), (("1",), "owned"))
        self.assertEqual(image_delete_choices(argv, len(before), "10"), ((), "owned-refused:argv[0]:budget"))

    @unittest.skipUnless(shutil.which("magick"), "ImageMagick 7 oracle unavailable")
    def test_imagemagick_counts_images_after_a_completed_delete(self):
        # Only fixed, in-memory images; info: prints metadata to stdout.
        argv = ("xc:white", "(", "xc:red", "xc:blue", "-delete", "", ")", "-delete", "1")
        choices, status = image_delete_choices(argv, 5, "")
        self.assertEqual((choices, status), (("0", "1"), "owned"))
        for choice in choices:
            with self.subTest(choice=choice):
                edited = (*argv[:5], choice, *argv[6:])
                state, failure = image_argv_prefix(edited, len(edited))
                self.assertIsNone(failure)
                self.assertEqual(state.frames, (1,))
                observed = subprocess.run(
                    ["magick", "-size", "1x1", *edited, "-format", "%n", "info:"],
                    check=True, capture_output=True, text=True, timeout=10,
                )
                self.assertEqual(observed.stdout.strip(), str(state.frames[-1]))

    def test_nested_image_argv_tracks_settings_separately_from_frames(self):
        # Inner close observes respect-parentheses=off, so its saved settings
        # remain on the stack. Outer close observes on and pops that top entry.
        argv = ("-fill", "red", "-respect-parentheses", "xc:white", "(", "-fill", "blue",
                "xc:white", "(", "-fill", "green", "xc:white", "+respect-parentheses", ")",
                "-respect-parentheses", ")", "unproved.png")
        inside, failure = image_argv_prefix(argv, 14)
        self.assertIsNone(failure)
        self.assertEqual((inside.frames, inside.color, inside.saved_settings),
                         ((1, 2), "green", (("red", True), ("blue", True))))
        outside, failure = image_argv_prefix(argv, 16)
        self.assertIsNone(failure)
        self.assertEqual((outside.frames, outside.color, outside.saved_settings),
                         ((3,), "blue", (("red", True),)))
        self.assertEqual(image_argv_prefix(argv, len(argv)), (None, (16, "unproved-token")))
        self.assertEqual(image_argv_prefix(argv, 6), (None, (5, "unproved-fill")))

    @unittest.skipUnless(shutil.which("magick"), "ImageMagick 7 oracle unavailable")
    def test_imagemagick_draw_observes_close_time_settings(self):
        binary = shutil.which("magick")
        prefix = (("color", "red"), ("scope", True), ("open", None), ("color", "blue"))
        for switch, events in (((), ()), (("+respect-parentheses",), (("scope", False),))):
            with self.subTest(switch=switch):
                state = replay((*prefix, *events, ("close", None), ("known-image", None)))
                observed = subprocess.run(
                    [binary, "-size", "1x1", "xc:white", "-fill", "red", "-respect-parentheses", "(",
                     "xc:white", "-fill", "blue", *switch, ")", "-delete", "1", "-draw", "point 0,0",
                     "-depth", "8", "txt:-"],
                    check=True, capture_output=True, text=True, timeout=10,
                ).stdout
                colors = {"red": (255, 0, 0), "blue": (0, 0, 255)}
                match = re.search(r"^0,0:\s+\((\d+),(\d+),(\d+)\)", observed, re.MULTILINE)
                self.assertIsNotNone(match, observed)
                self.assertEqual(tuple(map(int, match.groups())), colors[state.color])

    def test_checkpoint_matches_cold_replay_and_suffix_cannot_rewrite_the_past(self):
        prefix = (("color", "red"), ("scope", True), ("known-image", None), ("open", None),
                  ("color", "blue"), ("known-image", None))
        checkpoint = replay(prefix)
        self.assertEqual(checkpoint.color, "blue")
        self.assertEqual(checkpoint.frames, (1, 1))
        ordinary = (("close", None),)
        escape = (("scope", False), ("close", None))
        for suffix in (ordinary, escape):
            self.assertEqual(replay(suffix, checkpoint), replay((*prefix, *suffix)))
        self.assertEqual(replay(ordinary, checkpoint).color, "red")
        self.assertEqual(replay(escape, checkpoint).color, "blue")
        self.assertEqual(replay(escape, checkpoint).frames, (2,))
        self.assertEqual(checkpoint.color, "blue")

    def test_suffix_world_and_version_change_the_same_selector_site(self):
        v1 = ("demo.example", "v1", "shirts")
        beta = ("demo.example", "v1beta1", "shirts")
        inventory = {("fixture", v1): Slice("fixture", v1, frozenset({"spec.color"}), True),
                     ("fixture", beta): Slice("fixture", beta, frozenset({"spec.hue"}), True)}
        call_events = (("field-selector", "spec."), ("context", "fixture"))
        color = select_fields(inventory, call_events, v1, "spec.")
        self.assertEqual(color.values, ("spec.color",))
        self.assertEqual(select_fields(inventory, call_events, beta, "spec.").values, ("spec.hue",))
        missing = select_fields(inventory, (*call_events, ("context", "foreign")), v1, "spec.")
        self.assertEqual(missing.why(), "owner=field-selector key=foreign:demo.example/v1/shirts "
                         "prefix='spec.' result=unknown values=- fallback=none")

    def test_negative_requires_closed_scope_and_invalidates_on_a_relevant_addition(self):
        resource = ("demo.example", "v1", "shirts")
        key = ("fixture", resource)
        leaf = Slice("fixture", resource, frozenset({"spec.color"}), True)
        events = (("context", "fixture"),)
        old = select_fields({key: leaf}, events, resource, "spec.h")
        self.assertEqual(old.outcome, "absent")
        self.assertEqual(select_fields({key: replace(leaf, closed=False)}, events, resource, "spec.h").outcome,
                         "unknown")
        unrelated = {key: leaf, ("foreign", resource): replace(leaf, world="foreign")}
        self.assertTrue(old.valid_against(unrelated))
        new = {key: replace(leaf, fields=leaf.fields | {"spec.hue"})}
        self.assertFalse(old.valid_against(new))
        self.assertEqual(select_fields(new, events, resource, "spec.h").values, ("spec.hue",))


if __name__ == "__main__":
    unittest.main(verbosity=2)
