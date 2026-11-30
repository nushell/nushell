"""Bounded, parse-only SSH path edit lens for the documented quoting examples."""

from dataclasses import dataclass, replace
from ipaddress import ip_address
import re
import shlex
import shutil
import unittest

from domain_plan import bind_captures
from probe import NuParser, covered_external_args, retained_shapes_match


BARE = re.compile(r"[\w./-]+", re.ASCII)
PATH_ATOM = re.compile(r"[\w./-]+")
PATH = re.compile(r'[\w./ |"-]+')
SHELL_ATOM = r'''(?:[\w./-]|\\[ |"])+'''


def path_fragments(encoded, start):
    """Decode one static POSIX word, retaining the source span of each atom."""
    if not re.fullmatch(SHELL_ATOM, encoded):
        return ()
    fragments = []
    for atom in re.finditer(r"\\[ |\"]|[\w./-]", encoded):
        text = atom[0]
        end = start + len(text.encode())
        fragments.append((text[-1], start, end))
        start = end
    return tuple(fragments)


def unpack(nodes, data):
    stop = next((i for i, node in enumerate(nodes[1:], 1) if node["shape"] != "shape_externalarg"), len(nodes))
    if not covered_external_args(data, nodes, 0, stop):
        return None
    spans = [(node["span"]["start"], node["span"]["end"]) for node in nodes[1:stop]]
    return [(data[first:end].decode(), first, end) for first, end in spans]


def bind(nu, source, cursor):
    if not source.startswith("^ssh "):
        return None
    shapes = nu.ast(source)
    if not shapes or (shapes[0]["shape"], shapes[0]["content"]) != ("shape_external", "ssh"):
        return None
    raw = source.encode()

    args = unpack(shapes, raw)
    if not args or not BARE.fullmatch(args[0][0]) or args[0][0].startswith("-"):
        return None
    tail = args[1:]
    retained = ""
    if len(tail) == 1:
        atom, base, _ = tail[0]
        match = re.fullmatch(rf"'cat ({SHELL_ATOM})( --number)?'", atom)
        if not match:
            return None
        start, end = (base + len(atom[:n].encode()) for n in match.span(1))
        suffix = ["--number"] if match[2] else []
        outer_index = 2
        style = "script"
    elif len(tail) == 2 and (first := re.fullmatch(r'''"cat '([\w./-]+)"''', tail[0][0])):
        atom, base, _ = tail[1]
        second = re.fullmatch(r'''"([\w./ -]+)'( --number)?"''', atom)
        if not second or first[1].startswith("-"):
            return None
        start, end = (base + len(atom[:n].encode()) for n in second.span(1))
        retained = first[1] + " "
        suffix = ["--number"] if second[2] else []
        outer_index, style = 3, "joined-script"
    elif len(tail) in (2, 3) and tail[0][0] == "cat" and (
            len(tail) == 2 or tail[2][0] == "--number"):
        atom, start, end = tail[1]
        if re.fullmatch(rf"'{SHELL_ATOM}'", atom):
            style = "quoted-argument"
            start, end = start + 1, end - 1
            # A cursor returned by the first completion sits after the quote.
            if cursor == end + 1:
                cursor = end
        elif PATH_ATOM.fullmatch(atom):
            style = "bare"
        else:
            return None
        suffix = ["--number"] if len(tail) == 3 else []
        outer_index = 3
    else:
        return None
    if raw[start:start + 1] == b"-" or not start <= cursor <= end:
        return None
    text = raw[start:end].decode()
    if style == "joined-script":
        # The remote quote is already open. Spaces in the second argument are
        # literal, while the separator between arguments has no source span.
        fragments = []
        offset = start
        for char in text:
            finish = offset + len(char.encode())
            fragments.append((char, offset, finish))
            offset = finish
        fragments = tuple(fragments)
    else:
        fragments = path_fragments(text, start)
    if not fragments or cursor not in {start, *(last for _, _, last in fragments)}:
        return None
    prefix = retained + "".join(char for char, _, last in fragments if last <= cursor)
    return shapes, args, (start, end), outer_index, style, suffix, fragments, prefix, retained


def lift(nu, source, bound, candidate, *, proof=None):
    shapes, args, (start, end), outer_index, style, suffix, fragments, prefix, retained = bound
    if (not PATH.fullmatch(candidate) or candidate.startswith("-") or len(candidate.encode()) > 128
            or not candidate.startswith(prefix)):
        return None

    raw = source.encode()
    joined_capture = None
    if style == "joined-script":
        kinds = ("word", "join", "word")
        last = args[1][2] - 1
        retained_span = (last - len(retained[:-1].encode()), last)
        bound_path = bind_captures(
            (("cat.path", 0, 3),), (retained[:-1], " ", raw[start:end].decode()), kinds,
            (retained_span, None, (start, end)), (("path", "cat.path", kinds),),
        )
        if bound_path is None:
            return None
        joined_capture = bound_path["path"]
        replacement = candidate[len(retained):]
        if not re.fullmatch(r"[\w./ -]+", replacement):
            return None
    else:
        child = "".join(char if PATH_ATOM.fullmatch(char) else "\\" + char for char in candidate)
        replacement = "'" + child + "'" if style == "bare" and child != candidate else child
    edited = (raw[:start] + replacement.encode() + raw[end:]).decode()
    actual = nu.ast(edited)
    atom_start = shapes[outer_index]["span"]["start"]
    atom_end = shapes[outer_index]["span"]["end"]
    expected_atom = (raw[atom_start:start] + replacement.encode() + raw[end:atom_end]).decode()
    delta = len(replacement.encode()) - (end - start)
    if (not retained_shapes_match(shapes, actual, outer_index, delta)
            or actual[outer_index]["content"] != expected_atom):
        return None
    # SSH joins tail argv with spaces; decode both views without running either.
    actual_args = unpack(actual, edited.encode())
    if actual_args is None or len(actual_args) != len(args):
        return None
    envelopes = ("'", '"') if style == "joined-script" else ("'",)
    decoded = [atom[1:-1] if atom[:1] in envelopes and atom[-1:] == atom[:1] else atom
               for atom, _, _ in actual_args[1:]]
    if shlex.split(" ".join(decoded)) != ["cat", candidate, *suffix]:
        return None
    if proof is not None:
        proof.update(capture="cat.path", value=retained + "".join(char for char, _, _ in fragments),
                     fragments=fragments, prefix=prefix)
        if joined_capture is not None:
            proof.update(synthetic_join=True, retained_span=joined_capture.fragments[0],
                         capture_origins=joined_capture.fragments)
    return edited, start + len(replacement.encode()) + int(style == "quoted-argument")


def lens(nu, source, cursor, candidate, *, proof=None):
    """Return edited source and byte cursor, or refuse an unproved projection."""
    if not PATH.fullmatch(candidate) or candidate.startswith("-") or len(candidate.encode()) > 128:
        return None
    bound = bind(nu, source, cursor)
    return None if bound is None else lift(nu, source, bound, candidate, proof=proof)


@dataclass(frozen=True)
class SshWorld:
    """An offline endpoint pin paired with normalized effective-route evidence."""

    host: str
    user: str
    port: int
    routing_snapshot: str
    address: str = ""
    host_key_sha256: str = ""  # Hex digest from a trusted pin, not a network lookup.


def effective_route(text):
    """Read a closed evidence excerpt, not ssh_config or arbitrary ssh -G output."""
    keys = {"hostname", "user", "port", "proxycommand", "proxyjump"}
    if not isinstance(text, str) or not 0 < len(text) <= 2048 or not text.isascii():
        return None
    rows = {}
    for line in text.splitlines():
        key, sep, value = line.partition(" ")
        if not sep or key not in keys or key in rows or not value:
            return None
        rows[key] = value
    if rows.keys() != keys or any(rows[key] != "none" for key in ("proxycommand", "proxyjump")):
        return None
    if not BARE.fullmatch(rows["hostname"]) or not re.fullmatch(r"[A-Za-z0-9_.-]+", rows["user"]):
        return None
    if not re.fullmatch(r"[1-9][0-9]{0,4}", rows["port"]) or int(rows["port"]) > 65535:
        return None
    return rows


def resolve_world(worlds, destination):
    """Admit only a direct route with independent address and server-key pins."""
    world = worlds.get(destination)
    if world == "denied":
        return None, "denied"
    if (not isinstance(world, SshWorld)
            or not re.fullmatch(r"[0-9a-f]{64}", world.host_key_sha256)):
        return None, "unresolved-world"
    route = effective_route(world.routing_snapshot)
    if route is None or (route["hostname"], route["user"], int(route["port"])) != (world.host, world.user, world.port):
        return None, "unresolved-world"
    try:
        address = ip_address(world.address)
    except ValueError:
        return None, "unresolved-world"
    return replace(world, address=str(address)), "known"


FIXTURE_ROUTE = "hostname staging.example.invalid\nuser reader\nport 22\nproxycommand none\nproxyjump none"
FIXTURE_WORLD = SshWorld("staging.example.invalid", "reader", 22, FIXTURE_ROUTE, "192.0.2.10", "a" * 64)


@dataclass(frozen=True)
class PathIntent:
    source: str
    cursor: int
    candidate: str
    world: SshWorld
    facts: tuple[str, ...]
    revision: int
    grant_generation: int
    edit: tuple[str, int]


def offer_paths(nu, source, cursor, revision, inventories, *, worlds, grant_generation):
    """Use only the already-bound SSH world's authorized offline inventory."""
    bound = bind(nu, source, cursor)
    if bound is None:
        return (), "opaque"
    world, status = resolve_world(worlds, bound[1][0][0])
    if world is None:
        return (), status
    facts = inventories.get(world)
    if facts is None or facts == "denied":
        return (), "denied" if facts == "denied" else "unknown"
    if not isinstance(facts, tuple) or len(facts) > 64 or not all(isinstance(item, str) for item in facts):
        return (), "opaque"
    intents = []
    for candidate in sorted(set(facts)):
        edit = lift(nu, source, bound, candidate)
        if edit is not None:
            intents.append(PathIntent(source, cursor, candidate, world, facts, revision, grant_generation, edit))
    return tuple(intents), "known"


def accept_path(nu, intent, source, revision, inventories, *, worlds, grant_generation):
    if (source, revision, grant_generation) != (intent.source, intent.revision, intent.grant_generation):
        return None
    bound = bind(nu, source, intent.cursor)
    if bound is None or resolve_world(worlds, bound[1][0][0])[0] != intent.world:
        return None
    if inventories.get(intent.world) != intent.facts or intent.candidate not in intent.facts:
        return None
    edit = lift(nu, source, bound, intent.candidate)
    return edit if edit == intent.edit else None


class QuoteLensTests(unittest.TestCase):
    def test_utf8_projection_uses_bytes_and_refuses_split_cursor(self):
        from functools import partial

        offer = partial(offer_paths, grant_generation=1)
        accept = partial(accept_path, grant_generation=1)
        original = "^ssh web 'cat café --number'"
        edited = "^ssh web 'cat café\\ notes.txt --number'"

        class FixedSpans:
            def ast(self, source):
                assert source in (original, edited)
                parts = (("ssh", 1), ("web", 5), (source[9:], 9))
                return [{"shape": "shape_external" if i == 0 else "shape_externalarg",
                         "content": value, "span": {"start": start, "end": start + len(value.encode())}}
                        for i, (value, start) in enumerate(parts)]

        self.assertEqual(lens(FixedSpans(), original, 19, "café notes.txt"), (edited, 30))
        self.assertIsNone(lens(FixedSpans(), original, 18, "café notes.txt"))
        world = FIXTURE_WORLD
        worlds = {"web": world}
        facts = {world: ("café notes.txt",), ("local", "web"): ("café local.txt",)}
        (intent,), status = offer(FixedSpans(), original, 19, 1, facts, worlds=worlds)
        self.assertEqual((status, intent.candidate), ("known", "café notes.txt"))
        self.assertEqual(intent.edit, (edited, 30))
        self.assertEqual(accept(FixedSpans(), intent, original, 1, facts, worlds=worlds), (edited, 30))
        self.assertIsNone(accept(FixedSpans(), intent, original, 2, facts, worlds=worlds))
        self.assertEqual(offer(FixedSpans(), original, 19, 1, {**facts, world: "denied"}, worlds=worlds, grant_generation=2),
                         ((), "denied"))

        # Same source, revision, alias, and candidate; a different endpoint
        # (or route to that endpoint) must not reuse the old authorization.
        prod_route = FIXTURE_ROUTE.replace("staging", "prod").replace("reader", "deploy")
        for resolved in (replace(world, host="prod.example.invalid", user="deploy", routing_snapshot=prod_route),
                         replace(world, address="192.0.2.11"),
                         replace(world, host_key_sha256="b" * 64)):
            with self.subTest(resolved=resolved):
                rebound = {"web": resolved}
                self.assertEqual(offer(FixedSpans(), original, 19, 1, facts, worlds=rebound), ((), "unknown"))
                same_facts = {**facts, resolved: intent.facts}
                self.assertIsNone(accept(FixedSpans(), intent, original, 1, same_facts, worlds=rebound))
        self.assertEqual(offer(FixedSpans(), original, 19, 1, facts, worlds={}), ((), "unresolved-world"))
        for unproved in (replace(world, routing_snapshot=FIXTURE_ROUTE.replace("proxycommand none", "proxycommand some-proxy")),
                         replace(world, routing_snapshot=FIXTURE_ROUTE.replace("proxyjump none", "proxyjump bastion")),
                         replace(world, routing_snapshot=FIXTURE_ROUTE + "\nproxyjump none"),
                         replace(world, routing_snapshot=FIXTURE_ROUTE.replace("\nproxyjump none", "")),
                         replace(world, user="other"), replace(world, address="staging.example.invalid"),
                         replace(world, host_key_sha256="")):
            with self.subTest(unproved=unproved):
                rebound = {"web": unproved}
                same_facts = {**facts, unproved: intent.facts}
                self.assertEqual(offer(FixedSpans(), original, 19, 1, same_facts, worlds=rebound),
                                 ((), "unresolved-world"))
                self.assertIsNone(accept(FixedSpans(), intent, original, 1, same_facts, worlds=rebound))

        class ChangedShape(FixedSpans):
            def ast(self, source):
                shapes = super().ast(source)
                if source == edited:
                    shapes[-1]["shape"] = "shape_garbage"
                return shapes

        self.assertEqual(offer(ChangedShape(), original, 19, 1, facts, worlds=worlds), ((), "known"))
        self.assertIsNone(accept(ChangedShape(), intent, original, 1, facts, worlds=worlds))

        # Revocation above advanced to 2. Restoring identical endpoint and
        # inventory bytes under a new grant must not revive the old intent.
        self.assertIsNone(accept(FixedSpans(), intent, original, 1, facts, worlds=worlds, grant_generation=3))
        (restored,), status = offer(FixedSpans(), original, 19, 1, facts, worlds=worlds, grant_generation=3)
        self.assertEqual((status, restored.candidate), ("known", intent.candidate))
        self.assertEqual(accept(FixedSpans(), restored, original, 1, facts, worlds=worlds, grant_generation=3),
                         (edited, 30))

    def test_rejects_uncovered_source_even_if_shape_stream_omits_it(self):
        class SparseOracle:
            def ast(self, _):
                return [{"shape": "shape_external" if i == 0 else "shape_externalarg",
                         "content": word, "span": {"start": start, "end": start + len(word)}}
                        for i, (word, start) in enumerate((("ssh", 1), ("web", 5), ("cat", 9), ("my", 13)))]

        self.assertIsNone(lens(SparseOracle(), "^ssh web cat my ...$args", 15, "my notes.txt"))

    def test_introduces_shell_escapes_and_when_needed_nushell_quotes(self):
        from functools import partial

        offer = partial(offer_paths, grant_generation=1)
        accept = partial(accept_path, grant_generation=1)
        binary = shutil.which("nu")
        self.assertIsNotNone(binary, "Nushell AST oracle required")
        cases = (
            ("^ssh web 'cat my⌶ --number' | lines", "my notes.txt", "^ssh web 'cat my\\ notes.txt⌶ --number' | lines"),
            ("^ssh web cat my⌶ --number | lines", "my notes.txt", "^ssh web cat 'my\\ notes.txt'⌶ --number | lines"),
            ("^ssh web cat my⌶ | lines", 'my|"notes', "^ssh web cat 'my\\|\\\"notes'⌶ | lines"),
            ("^ssh web 'cat café⌶ --number' | lines", "café notes.txt", "^ssh web 'cat café\\ notes.txt⌶ --number' | lines"),
            ("^ssh web 'cat my\\ no⌶ --number' | lines", "my notes.txt", "^ssh web 'cat my\\ notes.txt⌶ --number' | lines"),
        )
        # These independent, read-only lines share one parser invocation. Slice
        # the actual byte spans back into per-line views, not split shell words.
        dynamic = "^ssh web cat my ...$args"
        sources = [text.replace("⌶", "") for before, _, after in cases for text in (before, after)]
        extended = "^ssh web cat 'my\\ notes.txt.bak' --number | lines"
        across_join = '''^ssh web "cat 'my" "notes' --number" | lines'''
        joined_edit = across_join.replace("notes'", "notes archive.txt'")
        sources.extend((extended, dynamic, across_join, joined_edit))
        per_line = NuParser(binary).ast_lines(sources)

        class BatchedOracle:
            def ast(self, source):
                return per_line[source]

        nu = BatchedOracle()
        for before, candidate, after in cases:
            with self.subTest(source=before):
                left, right = before.split("⌶")
                expected, suffix = after.split("⌶")
                proof = {}
                self.assertEqual(lens(nu, left + right, len(left.encode()), candidate, proof=proof),
                                 (expected + suffix, len(expected.encode())))
                self.assertEqual(lens(nu, expected + suffix, len(expected.encode()), candidate),
                                 (expected + suffix, len(expected.encode())))
                if "my\\ no" in before:
                    self.assertEqual(proof["prefix"], "my no")
                    (space,) = [(a, b) for char, a, b in proof["fragments"] if char == " "]
                    self.assertEqual((left + right).encode()[slice(*space)], b"\\ ")
                    self.assertIsNone(lens(nu, left + right, space[0] + 1, candidate))
                    source, cursor = left + right, len(left.encode())
                    world = FIXTURE_WORLD
                    worlds = {"web": world}
                    inventory = {world: (candidate, "my other.txt"), ("local", "web"): ("my notes-local.txt",)}
                    (intent,), status = offer(nu, source, cursor, 4, inventory, worlds=worlds)
                    self.assertEqual((status, intent.candidate), ("known", candidate))
                    self.assertEqual(accept(nu, intent, source, 4, inventory, worlds=worlds),
                                     (expected + suffix, len(expected.encode())))
                    self.assertIsNone(accept(nu, intent, source, 5, inventory, worlds=worlds))
                    self.assertIsNone(accept(nu, intent, source, 4, {**inventory, world: "denied"}, worlds=worlds))
                    self.assertEqual(offer(nu, source, cursor, 4, {("local", "web"): (candidate,)}, worlds=worlds),
                                     ((), "unknown"))
                    self.assertEqual(offer(nu, source, cursor, 4, {**inventory, world: "denied"}, worlds=worlds),
                                     ((), "denied"))
                if "café" in before:
                    self.assertIsNone(lens(nu, left + right, len(left.encode()) - 1, candidate))

        self.assertIsNone(lens(nu, "^ssh web cat my", 15, "my'notes"))
        self.assertIsNone(lens(nu, dynamic, 15, "my notes.txt"))
        # The child sees one path. Only its second fragment is writable.
        joined_args = unpack(nu.ast(across_join), across_join.encode())
        self.assertEqual(shlex.split(" ".join(atom[1:-1] for atom, _, _ in joined_args[1:])),
                         ["cat", "my notes", "--number"])
        world = FIXTURE_WORLD
        point = across_join.index("notes") + len("notes")
        proof = {}
        expected = (joined_edit, point + len(" archive.txt"))
        self.assertEqual(lens(nu, across_join, point, "my notes archive.txt", proof=proof), expected)
        self.assertEqual((proof["value"], proof["prefix"], proof["synthetic_join"]), ("my notes", "my notes", True))
        self.assertEqual(across_join.encode()[slice(*proof["retained_span"])], b"my")
        self.assertEqual(proof["capture_origins"], (proof["retained_span"], None, (point - 5, point)))
        self.assertIsNone(lens(nu, across_join, point, "my-notes archive.txt"))
        self.assertIsNone(lens(nu, across_join, across_join.index("my") + 1, "my notes archive.txt"))
        inventory = {world: ("my notes archive.txt", "my-notes archive.txt")}
        (intent,), status = offer(nu, across_join, point, 1, inventory, worlds={"web": world})
        self.assertEqual(status, "known")
        self.assertEqual(accept(nu, intent, across_join, 1, inventory, worlds={"web": world}), expected)
        first = "^ssh web cat 'my\\ notes.txt' --number | lines"
        after_quote = len("^ssh web cat 'my\\ notes.txt'".encode())
        self.assertEqual(lens(nu, first, after_quote, "my notes.txt.bak"), (extended, after_quote + 4))


if __name__ == "__main__":
    unittest.main(verbosity=2)
