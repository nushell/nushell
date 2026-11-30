"""Executable edit-contract experiment, not the proposed Nushell parser.

Run `python3 devdocs/completion-prototype/probe.py`. Only fixed test buffers go
through Nushell's public `--ide-ast` parser; none of their commands are evaluated.
The inner oracle covers an intentionally narrow fragment of Vim's substitute.
"""

from __future__ import annotations

from dataclasses import dataclass
import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest


@dataclass(frozen=True)
class Atom:
    char: str
    start: int  # Outer UTF-8 byte offset, end is exclusive.
    end: int


@dataclass(frozen=True)
class Meaning:
    owner: str
    role: str
    value: str


@dataclass(frozen=True)
class Verdict:
    reason: str
    edited: str | None = None


def covered_external_args(raw, shapes, head, stop):
    """Prove a contiguous argv view through a pipe or the end of the buffer.

    The public shape stream can omit failed expressions. A missing shape is
    not evidence that the source contains only whitespace.
    """
    if not 0 <= head < stop <= len(shapes):
        return False
    command = shapes[head]
    first, previous = command["span"]["start"], command["span"]["end"]
    if command["shape"] != "shape_external" or not 0 <= first < previous <= len(raw):
        return False
    for node in shapes[head + 1:stop]:
        first, end = node["span"]["start"], node["span"]["end"]
        if not previous <= first < end <= len(raw) or raw[previous:first].strip(b" \t"):
            return False
        previous = end
    if stop == len(shapes):
        return not raw[previous:].strip(b" \t\n\r")
    following = shapes[stop]
    first = following["span"]["start"]
    return (following["shape"] == "shape_pipe" and previous <= first < len(raw)
            and following["span"]["end"] == first + 1
            and raw[first:first + 1] == b"|" and not raw[previous:first].strip(b" \t"))


def retained_shapes_match(before, after, active, delta):
    """Require the same AST roles and exact translated byte spans after one edit."""
    if len(before) != len(after) or not 0 <= active < len(before):
        return False
    for i, (old, new) in enumerate(zip(before, after)):
        first, last = old["span"]["start"], old["span"]["end"]
        if old["shape"] != new["shape"] or (i != active and old["content"] != new["content"]):
            return False
        expected = (first + (delta if i > active else 0), last + (delta if i >= active else 0))
        if (new["span"]["start"], new["span"]["end"]) != expected:
            return False
    return True


class NuParser:
    """Cold parser calls serve as an outer-boundary oracle, not a hot-path model."""

    def __init__(self, nu, *, max_source_bytes=4096, timeout_seconds=20):
        self.nu = nu
        self.max_source_bytes = max_source_bytes
        self.timeout_seconds = timeout_seconds

    def ast(self, source):
        if len(source.encode()) > self.max_source_bytes:
            raise ValueError("fixture input exceeds the probe budget")
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "fixture.nu"
            path.write_text(source, encoding="utf-8")
            reply = subprocess.run(
                [self.nu, "-n", "--ide-ast", str(path)],
                cwd=directory, capture_output=True, text=True, timeout=self.timeout_seconds, check=True,
            )
            return json.loads(reply.stdout)

    def ast_lines(self, sources):
        """Parse independent single-line external fixtures together, retaining byte spans."""
        sources = tuple(dict.fromkeys(sources))
        if not sources or any(not line.startswith("^") or "\n" in line or "\r" in line for line in sources):
            raise ValueError("AST batch requires independent external command fixtures")
        batch = "\n".join(sources)
        shapes = NuParser(self.nu, max_source_bytes=16384, timeout_seconds=90).ast(batch)
        result, base, index = {}, 0, 0
        for line in sources:
            end = base + len(line.encode())
            nodes = []
            while index < len(shapes) and shapes[index]["span"]["start"] < end:
                shape = shapes[index]
                first, last = shape["span"]["start"], shape["span"]["end"]
                if not base <= first < last <= end:
                    raise ValueError("AST shape crosses a fixture line")
                nodes.append({**shape, "span": {"start": first - base, "end": last - base}})
                index += 1
            if not nodes or nodes[0]["shape"] != "shape_external":
                raise ValueError(f"AST batch did not preserve external command {line!r}")
            result[line] = nodes
            base = end + 1
        if index != len(shapes):
            raise ValueError("unassigned AST shapes in batch")
        return result

    def quoted(self, source, position):
        """Use actual Nu spans; support one literal single-quoted external word only."""
        raw = source.encode()
        ast = self.ast(source)
        matches = []
        for i, node in enumerate(ast):
            start, end = (node["span"][s] for s in ("start", "end"))
            if node["shape"] != "shape_externalarg" or not start < position < end:
                continue
            # One fixture binding: external vim, a value immediately after -c.
            # Check the AST call head and require contiguous external arguments.
            if i < 2 or ast[i - 1]["content"] != "-c":
                continue
            head = i - 1
            while head > 0 and ast[head]["shape"] == "shape_externalarg":
                head -= 1
            if (ast[head]["shape"], ast[head]["content"]) != ("shape_external", "vim"):
                continue
            stop = i + 1
            while stop < len(ast) and ast[stop]["shape"] == "shape_externalarg":
                stop += 1
            if not covered_external_args(raw, ast, head, stop):
                continue
            word = raw[start:end]
            if not (word.startswith(b"'") and word.endswith(b"'") and word.count(b"'") == 2):
                continue
            atoms = tuple(to_atoms(word[1:-1].decode(), start + 1))
            boundary = {atom.start: j for j, atom in enumerate(atoms)} | {end - 1: len(atoms)}
            if position in boundary:
                matches.append((atoms, boundary[position], i, ast))
        return matches[0] if len(matches) == 1 else None


def to_atoms(text, offset=0):
    for char in text:
        end = offset + len(char.encode())
        yield Atom(char, offset, end)
        offset = end


def field(text, pos, delimiter):
    """Find an unescaped closer in the supported fixture alphabet. Never run regex."""
    while pos < len(text):
        if text[pos] == delimiter:
            return pos
        pos += 2 if text[pos] == "\\" else 1
    return len(text)


def inner(text):
    """Assign stable semantic roles to all input characters in a narrow fragment.

    Supports a direct substitution or a one-child `g`, literal patterns with
    basic escaped group delimiters, and a single `p` suffix. Returns None for an
    unsupported program. Not a validator for arbitrary Vim or ed scripts.
    """
    marks = []

    def mark(role, start, end, owner="substitute"):
        marks.extend(Meaning(owner, role, c) for c in text[start:end])

    pos = 0
    if text.startswith("g") and len(text) >= 2 and text[1] in "#/!@":
        stop = field(text, 2, text[1])
        if stop == len(text):
            return None
        mark("head", 0, 2, "global")
        mark("pattern", 2, stop, "global")
        mark("closer", stop, stop + 1, "global")
        pos = stop + 1
    if text[pos:pos + 1] != "s" or pos + 1 >= len(text) or text[pos + 1] not in "#/!@":
        return None
    delimiter = text[pos + 1]
    opener = pos + 2
    middle = field(text, opener, delimiter)
    if middle == len(text):
        return None
    mark("head", pos, opener)
    mark("pattern", opener, middle)
    mark("closer", middle, middle + 1)
    end = field(text, middle + 1, delimiter)
    mark("replacement", middle + 1, end)
    if end < len(text):
        mark("closer", end, end + 1)
        suffix = text[end + 1:]
        if suffix not in ("", "p", "|p"):
            return None
        mark("command" if suffix == "|p" else "flags", end + 1, len(text),
             "command-suffix" if suffix == "|p" else "substitute")
    return marks, text[opener:middle], range(middle + 1, end + 1)


def captures(pattern):
    """Deliberately deny unmodeled regex constructs instead of inventing a group."""
    left, opened, closed = 0, 0, 0
    for token in re.findall(r"\\.|.", pattern):
        if token == r"\(":
            opened += 1
            left += 1
        elif token == r"\)":
            closed += 1
            left -= 1
            if left < 0:
                return ()
        elif token not in (r"\\",) and (len(token) != 1 or token in "[]"):
            return ()
    return range(1, min(closed, 9) + 1) if left == 0 and opened == closed else ()


def replacement_group_choices(child, cursor, parsed):
    _, pattern, replacement = parsed
    left = child[replacement.start:cursor]
    escape_count = len(left) - len(left.rstrip("\\"))
    if cursor not in replacement or escape_count % 2 != 1:
        return ()
    # Inserting before a retained digit would change the existing escape,
    # even if both parses see the same replacement field. A group change
    # would need an explicit replacement of that entire escape instead.
    if cursor < replacement.stop - 1 and child[cursor] in "0123456789":
        return ()
    return tuple(str(i) for i in captures(pattern))


def retained_substitute_roles(original, edited, cursor, inserted_length):
    """Check a projected insertion without letting it reinterpret the suffix."""
    roles = edited[0]
    return original[0] == roles[:cursor] + roles[cursor + inserted_length:]


def decide(nu, source, point, insert, *, group=False, input_mode=False):
    """One proposed ordinary insertion, checked against the exact cold parse."""
    if input_mode:
        return Verdict("owned-input-text")
    if not insert or len(insert) > 8 or any(c in insert for c in "'\n\r"):
        return Verdict("outside-supported-edit")
    view = nu.quoted(source, point)
    if not view:
        return Verdict("no-editable-view")
    atoms, cursor, owner, original_shapes = view
    child = "".join(atom.char for atom in atoms)
    baseline = inner(child)
    if not baseline:
        return Verdict("unsupported-child")
    if group and insert not in replacement_group_choices(child, cursor, baseline):
        return Verdict("missing-group-proof")
    raw = source.encode()
    insertion = insert.encode()
    edited = (raw[:point] + insertion + raw[point:]).decode()
    verified = nu.quoted(edited, point + len(insertion))
    if (not verified or verified[2] != owner
            or not retained_shapes_match(original_shapes, verified[3], owner, len(insertion))):
        return Verdict("outer-owner-changed")
    actual = "".join(atom.char for atom in verified[0])
    if actual != child[:cursor] + insert + child[cursor:]:
        return Verdict("not-an-inverse")
    post = inner(actual)
    if not post:
        return Verdict("unsupported-post-edit")
    if not retained_substitute_roles(baseline, post, cursor, len(insert)):
        return Verdict("retained-role-changed")
    return Verdict("accepted", edited)


class ContractTests(unittest.TestCase):
    def test_argv_coverage_requires_a_bounded_head_and_exact_pipe(self):
        def node(shape, start, end):
            return {"shape": shape, "span": {"start": start, "end": end}}

        raw = b"^cmd x | lines"
        head = node("shape_external", 1, 4)
        arg = node("shape_externalarg", 5, 6)
        pipe = node("shape_pipe", 7, 8)
        self.assertTrue(covered_external_args(raw, [head, arg, pipe], 0, 2))
        self.assertFalse(covered_external_args(raw, [head, arg, node("shape_pipe", 7, 9)], 0, 2))
        self.assertFalse(covered_external_args(raw, [node("shape_external", -1, 4), arg, pipe], 0, 2))
        self.assertFalse(covered_external_args(raw, [head, pipe], 0, 1))
        self.assertFalse(covered_external_args(raw, [], 0, 1))

    def test_retained_shapes_require_roles_and_translated_spans(self):
        def node(shape, content, start, end):
            return {"shape": shape, "content": content, "span": {"start": start, "end": end}}

        before = [node("shape_external", "cmd", 1, 4), node("shape_externalarg", "x", 5, 6),
                  node("shape_pipe", "|", 7, 8), node("shape_internalcall", "lines", 9, 14)]
        after = [before[0], node("shape_externalarg", "xyz", 5, 8),
                 node("shape_pipe", "|", 9, 10), node("shape_internalcall", "lines", 11, 16)]
        self.assertTrue(retained_shapes_match(before, after, 1, 2))
        after[-1] = node("shape_internalcall", "lines", 12, 17)
        self.assertFalse(retained_shapes_match(before, after, 1, 2))

    def setUp(self):
        nu = shutil.which("nu")
        if not nu:
            self.fail("Nushell is required: `--ide-ast` is part of the test")
        self.nu = NuParser(nu)

    def check(self, marked, insert, **options):
        left, right = marked.split("⌶")
        return decide(self.nu, left + right, len(left.encode()), insert, **options)

    def batch(self, *sources):
        shapes = self.nu.ast_lines(source.replace("⌶", "") for source in sources)

        class FixtureOracle(NuParser):
            ast = staticmethod(shapes.__getitem__)

        self.nu = FixtureOracle(self.nu.nu)

    def test_vim_omission_canary(self):
        original = "^vim -c 'g#row#s@@new⌶|p' | lines"
        self.batch(original, original.replace("⌶", "@"))
        self.assertEqual(self.check(original, "@").reason, "retained-role-changed")

    def test_group_meaning_and_outer_suffix(self):
        original = r"^vim -c 'g@^TODO@s#\(TODO\) \(.*\)#\⌶ [\1]#p' | lines"
        missing = original.replace(r"\(.*\)", ".*")
        foreign_group = original.replace("^TODO", r"\(TODO\)")
        self.batch(original, original.replace("⌶", "2"), missing, foreign_group)
        self.assertEqual(self.check(original, "2", group=True),
                         Verdict("accepted", original.replace("⌶", "2")))
        self.assertEqual(self.check(missing, "2", group=True).reason,
                         "missing-group-proof")
        self.assertEqual(self.check(foreign_group, "3", group=True).reason,
                         "missing-group-proof")

        oracle = self.nu
        edited = original.replace("⌶", "2")

        class ShiftedSuffix(NuParser):
            def ast(self, source):
                nodes = oracle.ast(source)
                if source != edited:
                    return nodes
                sibling = nodes[-1]
                moved = {**sibling, "span": {key: value + 1 for key, value in sibling["span"].items()}}
                return [*nodes[:-1], moved]

        self.nu = ShiftedSuffix(oracle.nu)
        self.assertEqual(self.check(original, "2", group=True).reason, "outer-owner-changed")

    def test_explicit_input_mode_owns_text(self):
        original = r"^vim -c 's#\(x\)#\⌶#p'"
        self.assertEqual(self.check(original, "1", group=True, input_mode=True).reason,
                         "owned-input-text")

    def test_utf8_and_opaque_interpolation(self):
        original = r"^vim -c 's#\(café\)#\⌶ #p' | lines"
        dynamic = '^vim -c $"s#(1 + 2)#a⌶#p"'
        self.batch(original, original.replace("⌶", "1"), dynamic)
        self.assertEqual(self.check(original, "1", group=True),
                         Verdict("accepted", original.replace("⌶", "1")))
        self.assertEqual(self.check(dynamic, "b").reason, "no-editable-view")
        source = original.replace("⌶", "")
        split_scalar = source.encode().index("é".encode()) + 1
        self.assertEqual(decide(self.nu, source, split_scalar, "x").reason, "no-editable-view")

    def test_group_insertion_cannot_unescape_retained_closer(self):
        original, escaped = r"^vim -c 's#\(x\)#\⌶#p'", r"^vim -c 's#\(x\)#\\⌶ #p'"
        self.batch(original, original.replace("⌶", "1"), escaped)
        self.assertEqual(self.check(original, "1", group=True).reason,
                         "retained-role-changed")
        self.assertEqual(self.check(escaped, "1", group=True).reason,
                         "missing-group-proof")

    def test_group_insertion_cannot_steal_the_role_of_a_retained_digit(self):
        cases = [(digit, rf"^vim -c 's#\(x\)#\⌶{digit} #p'") for digit in "0123456789"]
        self.batch(*(source for _, source in cases))
        for digit, source in cases:
            with self.subTest(digit=digit):
                self.assertEqual(self.check(source, "1", group=True).reason, "missing-group-proof")

    def test_unmodeled_encoding_is_refused(self):
        self.assertEqual(self.check("^vim -c 's#x#b⌶#p'", "'").reason,
                         "outside-supported-edit")

    def test_attachment_requires_a_matching_call_and_slot(self):
        sources = ("^print -c 's#x#b⌶#p'", "^vim -u 's#x#b⌶#p'", "^vim -c | ^print -c 's#x#b⌶#p'")
        self.batch(*sources)
        for source in sources:
            with self.subTest(source=source):
                self.assertEqual(self.check(source, "c").reason, "no-editable-view")


if __name__ == "__main__":
    unittest.main(verbosity=2)
