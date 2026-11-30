"""Strict authoring subset, not a Nushell parser or runtime extension.

The experiment asks whether handwritten declarations, attached deltas, and
vendor-shaped inventories share canonical slot keys and constraints. It never
executes supplied syntax. Run this file to compile the test cases.
"""

from __future__ import annotations

from dataclasses import dataclass
from functools import lru_cache
from itertools import combinations
import re
import shutil
import unittest

from grammar import Grammar, compile_grammar
from probe import NuParser, covered_external_args, retained_shapes_match


@dataclass(frozen=True)
class Slot:
    name: str
    short: str | None
    kind: str
    arity: int


@dataclass(frozen=True)
class GrammarDomain:
    grammar: Grammar
    role: str
    dotted_words: bool = True


@lru_cache(maxsize=1)
def revset_domain():
    """Shared inert grammar fixture; it never reads a repository."""
    return GrammarDomain(compile_grammar('''syntax jj.revset over chars {
root = "ancestors" "(" bookmark ")"
bookmark = ref:("main" | "maintenance" | "release")
}'''), "bookmark.ref")


@dataclass(frozen=True)
class OpaqueDomain:
    """A checked binding with no evaluator in this prototype."""

    name: str


@dataclass(frozen=True)
class LookupDomain:
    relation: str
    inputs: tuple[tuple[str, str], ...]
    grammar: GrammarDomain | None = None


@dataclass(frozen=True)
class Binding:
    key: tuple[str, ...]
    domain: str | tuple[str, ...] | GrammarDomain | OpaqueDomain | LookupDomain


@dataclass(frozen=True)
class Registration:
    # Route/DeclId resolution is done by the caller in this experiment.
    target: tuple[str, ...]
    signature: tuple[Slot, ...]
    bindings: tuple[Binding, ...]
    conflicts: tuple[tuple[str, ...], ...]
    rules: tuple[tuple[str, tuple[str, ...]], ...] = ()

    def outcomes(self, proved_spellings, *, individual=False):
        """Separate hard violations, end obligations and ordered selections."""
        canonical = {spelling: slot.name for slot in self.signature
                     for spelling in (slot.name, slot.short) if spelling is not None}
        sequence = [canonical[x] for x in proved_spellings if x in canonical]
        present = set(sequence)
        hard = set()

        def record(kind, group, hits, pairs):
            if individual:
                hard.update((kind, group, pair) for pair in pairs)
            else:
                hard.add((kind, hits))

        for group in self.conflicts:
            hits = tuple(x for x in group if x in present)
            if len(hits) > 1:
                record("at-most-one", group, hits, combinations(hits, 2))
        missing, selected = [], []
        for kind, group in self.rules:
            hits = tuple(x for x in group if x in present)
            if kind == "excludes" and len(hits) == 2:
                record(kind, group, hits, (hits,))
            elif kind == "exactly-one":
                if not hits:
                    missing.append((kind, group))
                elif len(hits) > 1:
                    record(kind, group, hits, combinations(hits, 2))
            elif kind == "requires" and group[0] in present and group[1] not in present:
                missing.append((kind, group if individual else (group[1],)))
            elif kind == "overrides" and hits:
                selected.append((group, next(x for x in reversed(sequence) if x in hits)))
            elif kind == "terminal" and hits:
                combined = tuple(sorted(present - set(hits)))
                if combined:
                    record(kind, group, (*hits, *combined), ((hits[0], x) for x in combined))
        return frozenset(hard), tuple(missing), tuple(selected)

    def conflicting(self, proved_spellings):
        return self.outcomes(proved_spellings)[0]

    def flag_edits(self, nu, source, cursor, *, rejected=None, notes=None, shapes=None):
        """Enumerate ordinary flag edits for one simple external call shape.

        The probe edits switches only, but accounts for retained operands and
        declared positionals. Unknown ownership declines instead of guessing.
        """
        if shapes is None:
            shapes = nu.ast(source)
        matches = []
        for i, node in enumerate(shapes):
            start, end = (node["span"][k] for k in ("start", "end"))
            if node["shape"] == "shape_externalarg" and start <= cursor <= end:
                matches.append((i, start, end))
        if len(matches) != 1:
            return {}
        index, start, end = matches[0]
        head, tail = index, index + 1
        while head > 0 and shapes[head]["shape"] == "shape_externalarg":
            head -= 1
        while tail < len(shapes) and shapes[tail]["shape"] == "shape_externalarg":
            tail += 1
        if shapes[head]["shape"] != "shape_external":
            return {}
        dispatch_end = head + len(self.target)
        if index < dispatch_end or tuple(n["content"] for n in shapes[head:dispatch_end]) != self.target:
            return {}
        aliases = {spelling: slot for slot in self.signature if slot.kind == "option"
                   for spelling in (slot.name, slot.short) if spelling is not None}
        raw = source.encode()
        if not covered_external_args(raw, shapes, head, tail):
            return {}
        try:
            prefix = raw[start:cursor].decode()
            left, right = raw[:start].decode(), raw[end:].decode()
        except UnicodeDecodeError:
            return {}
        if not prefix.startswith("--") or not re.fullmatch(r"--[A-Za-z0-9-]*", raw[start:end].decode()):
            return {}
        before, retained = [], []
        waiting, options_open = False, True
        positionals = [slot for slot in self.signature if slot.kind != "option"]
        position = 0
        for i, node in enumerate(shapes[dispatch_end:tail], dispatch_end):
            span = node["span"]
            token = raw[span["start"]:span["end"]].decode()
            if waiting:
                if i == index or not re.fullmatch(r"[A-Za-z0-9_.=-]+|'[A-Za-z0-9_.()-]+'", token):
                    return {}
                waiting = False
                continue
            if not re.fullmatch(r"[A-Za-z0-9_.=-]+", token):
                return {}
            if i != index:
                if options_open and token == "--":
                    options_open = False
                    continue
                if not options_open or token == "-" or not token.startswith("-"):
                    if position == len(positionals):
                        return {}
                    if positionals[position].kind != "rest":
                        position += 1
                    continue
            spelling, equals, value = token.partition("=")
            slot = aliases.get(spelling)
            if i == index:
                if not options_open or (slot is not None and slot.arity != 0):
                    return {}  # Replacing a value-taking name could orphan its operand.
                active = len(before)
                before.append(spelling)
                continue
            if slot is None or (equals and (slot.arity != 1 or not spelling.startswith("--") or not value)):
                return {}
            before.append(spelling)
            retained.append((slot, token, span))
            waiting = slot.arity == 1 and not equals
        if waiting:
            return {}
        # An unrecognized active prefix has no committed presence. A complete
        # flag under the cursor does, even when the cursor is inside its name.
        hard_before, missing_before, _ = self.outcomes(before, individual=True)
        missing_before = set(missing_before)
        if notes is not None:
            for rule, group in sorted(self.conflicting(before)):
                notes.append(f"existing-violation={rule}({','.join(group)}) edits=non-worsening-only")
        edits = []
        for name, slot in aliases.items():
            if slot.arity != 0 or name != slot.name or not name.startswith(prefix):
                continue
            hard_after, missing_after, selected = self.outcomes(
                before[:active] + [name] + before[active + 1:], individual=True)
            introduced = hard_after - hard_before
            if introduced:
                if rejected is not None:
                    rule, _, group = sorted(introduced)[0]
                    witnesses = [f"{token}@{span['start']}..{span['end']}"
                                 for retained_slot, token, span in retained if retained_slot.name in group]
                    rejected[name] = (f"owner={'/'.join(self.target)}/option-name "
                                      f"blocked={name} rule={rule}(" + ",".join(group)
                                      + ") retained=" + ",".join(witnesses))
                continue
            edited = left + name + right
            post_shapes = nu.ast(edited)
            if (retained_shapes_match(shapes, post_shapes, index, len(name.encode()) - (end - start))
                    and post_shapes[index]["content"] == name
                    and covered_external_args(edited.encode(), post_shapes, head, tail)):
                missing_after = set(missing_after)
                removed = {(rule, pair) for rule, _, pair in hard_before - hard_after}
                discharged = missing_before - missing_after
                repair = bool(removed or discharged) and missing_after <= missing_before
                edits.append((name, edited, repair, removed, discharged, missing_after - missing_before, selected))
        edits.sort(key=lambda edit: (not edit[2], edit[0]))
        if notes is not None:
            for name, _, repair, removed, discharged, pending, selected in edits:
                for rule, group in sorted(removed | discharged):
                    effect = "repairs" if repair else "resolves-with-new-obligation"
                    notes.append(f"candidate={name} {effect}={rule}({','.join(group)})")
                for rule, group in sorted(pending):
                    notes.append(f"candidate={name} pending={rule}({','.join(group)})")
                for group, winner in selected:
                    notes.append(f"candidate={name} overrides({','.join(group)}) selected={winner}")
        return {name: edited for name, edited, *_ in edits}


class SpecError(ValueError):
    def __init__(self, code, offset, detail):
        super().__init__(f"{code} at byte {offset}: {detail}")
        self.code = code
        self.offset = offset


TOKEN = re.compile(r"\s+|\.\.\.|[\[\]{}():?]|[-A-Za-z0-9_.]+")
NAME = re.compile(r"[A-Za-z][A-Za-z0-9_.-]*\Z")
OPTION = re.compile(r"(?:--[A-Za-z][A-Za-z0-9-]*|-[A-Za-z0-9])\Z")
DOMAINS = {"text", "path", "fallback"}


class Compiler:
    def __init__(self, source, *, grammars=None):
        if len(source) > 4096:
            raise SpecError("CPL001", 0, "registration exceeds the experiment budget")
        self.tokens = []
        offset = 0
        while offset < len(source):
            match = TOKEN.match(source, offset)
            if not match:
                if source.startswith("@complete", offset) and offset == 0:
                    self.tokens.append(("@complete", 0))
                    offset = len("@complete")
                    continue
                raise SpecError("CPL001", len(source[:offset].encode()), "unsupported token")
            if not match[0].isspace():
                self.tokens.append((match[0], len(source[:offset].encode())))
            offset = match.end()
        self.tokens.append((None, len(source.encode())))
        self.i = 0
        self.grammars = grammars or {}

    def peek(self):
        return self.tokens[self.i][0]

    def take(self, expected=None, predicate=None):
        value, location = self.tokens[self.i]
        if value is None or (expected is not None and value != expected) or (
                predicate is not None and not predicate(value)):
            raise SpecError("CPL001", location, f"expected {expected or 'a name'}")
        self.i += 1
        return value

    def consume(self, value):
        if self.peek() == value:
            self.take(value)
            return True
        return False

    def list(self, parse_item):
        self.take("[")
        out = []
        while not self.consume("]"):
            out.append(parse_item())
        return tuple(out)

    def domain(self):
        name = self.take(predicate=NAME.fullmatch)
        if name == "words":
            return self.list(lambda: self.take(predicate=NAME.fullmatch))
        if name == "lookup":
            relation = self.take(predicate=NAME.fullmatch)

            def input_binding():
                role = self.take(predicate=NAME.fullmatch)
                self.take(":")
                slot = self.take(predicate=lambda token: NAME.fullmatch(token) or OPTION.fullmatch(token))
                return role, slot

            inputs = self.list(input_binding)
            grammar = None
            if self.consume("within"):
                grammar_name = self.take(predicate=NAME.fullmatch)
                grammar = revset_domain() if grammar_name == "jj.revset" else self.grammars.get(grammar_name)
                if not isinstance(grammar, GrammarDomain):
                    raise SpecError("CPL004", self.tokens[self.i - 1][1], f"unknown grammar {grammar_name}")
            return LookupDomain(relation, inputs, grammar)
        if name in DOMAINS:
            return name
        if name == "jj.revset":
            return revset_domain()
        if name in self.grammars:
            return self.grammars[name]
        raise SpecError("CPL001", self.tokens[self.i - 1][1], f"unknown domain {name}")

    def compile(self, attached=None):
        if attached is None:
            self.take("export")
            self.take("complete")
            target = self.list(lambda: self.take(predicate=NAME.fullmatch))
            if not target:
                raise SpecError("CPL001", self.tokens[self.i - 1][1], "empty route")
            slots = {}
        else:
            self.take("@complete")
            target, signature = attached
            slots = {s.name: s for s in signature}
        bindings = {}

        def param():
            location = self.tokens[self.i][1]
            rest = self.consume("...")
            name = self.take(predicate=lambda s: NAME.fullmatch(s) or OPTION.fullmatch(s))
            option = bool(OPTION.fullmatch(name))
            short = None
            if self.consume("("):
                short = self.take(predicate=lambda s: re.fullmatch(r"-[A-Za-z0-9]", s))
                self.take(")")
            optional = self.consume("?")
            has_domain = self.consume(":")
            if attached is not None:
                if short or optional or rest or not has_domain:
                    raise SpecError("CPL004", location, "an attachment binds an existing value slot")
                if name not in slots or slots[name].arity != 1:
                    raise SpecError("CPL004", location, f"no value slot {' '.join(target)} {name}")
            else:
                if (option and (rest or optional)) or (not option and (short or not has_domain)):
                    raise SpecError("CPL004", location, f"invalid shape on {name}")
                occupied = {x for s in slots.values() for x in (s.name, s.short) if x}
                if name in occupied or (short and (short == name or short in occupied)):
                    raise SpecError("CPL004", location, f"duplicate spelling {short or name}")
                if not option and any(s.kind == "rest" for s in slots.values()):
                    raise SpecError("CPL004", location, f"{name} cannot follow a rest positional")
                kind = "option" if option else "rest" if rest else "optional" if optional else "required"
                slots[name] = Slot(name, short, kind, int(has_domain))
            if has_domain:
                if name in bindings:
                    raise SpecError("CPL004", location, f"duplicate domain for {name}")
                domain = self.domain()
                if isinstance(domain, GrammarDomain) and slots[name].kind != "option":
                    raise SpecError("CPL004", location, "the grammar fixture requires an option value")
                bindings[name] = Binding((*target, name), domain)

        if attached is None or self.peek() == "[":
            self.list(param)
        for binding in bindings.values():
            domain = binding.domain
            if not isinstance(domain, LookupDomain):
                continue
            owner = binding.key[-1]
            roles = {role for role, _ in domain.inputs}
            if (attached is not None or (slots[owner].kind == "option") != (domain.grammar is not None)
                    or not 1 <= len(roles) == len(domain.inputs) <= 8):
                raise SpecError("CPL004", 0, f"invalid lookup inputs for {owner}")
            for role, source in domain.inputs:
                slot = slots.get(source)
                if source == owner or slot is None or slot.arity != 1 or slot.kind == "rest":
                    raise SpecError("CPL004", 0, f"lookup {domain.relation}.{role} requires a different canonical scalar slot: {source}")
        groups, rules = [], []
        if self.consume("where"):
            self.take("{")
            while not self.consume("}"):
                location = self.tokens[self.i][1]
                kind = self.take(predicate=lambda s: s in {"at-most-one", "exactly-one", "requires",
                                                           "excludes", "overrides", "terminal"})
                def option():
                    point = self.tokens[self.i][1]
                    spelling = self.take(predicate=OPTION.fullmatch)
                    if spelling not in slots:
                        canonical = next((slot.name for slot in slots.values() if slot.short == spelling), None)
                        hint = f"; use canonical {canonical}" if canonical else ""
                        raise SpecError("CPL006", point, f"unknown canonical option {spelling}{hint}")
                    return spelling
                if kind in {"requires", "excludes", "terminal"}:
                    group = (option(),) if kind == "terminal" else (option(), option())
                else:
                    group = self.list(option)
                if len(group) < (1 if kind == "terminal" else 2) or len(group) != len(set(group)):
                    raise SpecError("CPL006", location, "group requires distinct canonical option keys")
                if kind == "at-most-one":
                    groups.append(tuple(sorted(group)))
                else:
                    rules.append((kind, group if kind == "requires" else tuple(sorted(group))))
        if self.peek() is not None:
            raise SpecError("CPL001", self.tokens[self.i][1], "unexpected trailing syntax")
        return Registration(target, tuple(slots.values()), tuple(bindings.values()), tuple(groups), tuple(rules))


class RegistrationTests(unittest.TestCase):
    def test_named_grammar_domain_requires_an_option_value(self):
        spec = Compiler("export complete [jj diff] [--from(-f): jj.revset]").compile()
        self.assertIs(spec.bindings[0].domain, revset_domain())
        with self.assertRaisesRegex(SpecError, "grammar fixture requires an option value"):
            Compiler("export complete [jj diff] [revision: jj.revset]").compile()

    def fixture_oracle(self, sources):
        binary = shutil.which("nu")
        self.assertIsNotNone(binary, "Nushell is required for the AST oracle")
        shapes = NuParser(binary).ast_lines(sources)

        class FixtureOracle:
            ast = staticmethod(shapes.__getitem__)

        return FixtureOracle()

    def test_authoring_refuses_reparse_with_moved_pipeline_sibling(self):
        from author import load, report

        class Oracle:
            def __init__(self, original, *, shift=0):
                self.original = original
                self.shift = shift

            def ast(self, source):
                words = list(re.finditer(r"\S+", source))
                return [
                    {"shape": shape, "content": word[0].lstrip("^"),
                     "span": {"start": word.start() + (i == 0) + shift, "end": word.end() + shift}}
                    for i, (word, shape) in enumerate(zip(words, ("shape_external", "shape_externalarg",
                                                                  "shape_pipe", "shape_internalcall")))
                    for shift in [self.shift if i == 3 and source != self.original else 0]
                ]

        spec = load("export complete [demo] [file: words [notes] --json --format: words [yaml]]")
        for marked in ("^demo n⌶ | lines", "^demo --j⌶ | lines", "^demo --format=ya⌶ | lines"):
            with self.subTest(marked=marked):
                original = marked.replace("⌶", "")
                self.assertTrue(any(line.startswith("offer=") for line in report(spec, marked, Oracle(original))))
                self.assertFalse(any(line.startswith("offer=") for line in report(spec, marked, Oracle(original, shift=1))))

    def test_authoring_refuses_unaccounted_source_in_shape_stream(self):
        from author import attached_values, load, report

        class OmittedSpread:
            def ast(self, source):
                # Keep the active word but omit the invalid trailing spread.
                active = source.split()[1]
                return [
                    {"shape": "shape_external", "content": "demo", "span": {"start": 1, "end": 5}},
                    {"shape": "shape_externalarg", "content": active,
                     "span": {"start": 6, "end": 6 + len(active)}},
                ]

        nu = OmittedSpread()
        spec = load("export complete [demo] [file: words [notes] --json --format: words [yaml]]")
        reason = ["owned-opaque: argv contains unaccounted source"]
        for token in ("n", "--j", "--format=ya"):
            with self.subTest(token=token):
                self.assertEqual(report(spec, f"^demo {token}⌶ ...$args", nu), reason)
        self.assertEqual(spec.flag_edits(nu, "^demo --j ...$args", 9), {})
        self.assertEqual(attached_values(spec, "^demo --format=ya ...$args", 17, nu), reason)

    def test_flag_rules_use_retained_value_options_not_their_operand_spelling(self):
        spec = Compiler("export complete [demo] [--profile(-p): text --json --brief] "
                        "where { excludes --json --profile }").compile()
        cases = ((" --profile=night", "--profile=night"), (" -p --json", "-p"))
        nu = self.fixture_oracle(["^demo -p --j", *(prefix + suffix for suffix, _ in cases
                                                  for prefix in ("^demo --", "^demo --brief"))])
        for suffix, token in cases:
            with self.subTest(suffix=suffix):
                left = "^demo --"
                rejected = {}
                edits = spec.flag_edits(nu, left + suffix, len(left), rejected=rejected)
                self.assertEqual(edits, {"--brief": "^demo --brief" + suffix})
                self.assertIn(f"retained={token}@", rejected["--json"])
        left = "^demo -p --j"
        self.assertEqual(spec.flag_edits(nu, left, len(left)), {})

    def test_switch_edits_count_retained_positionals_but_not_flag_like_values(self):
        spec = Compiler("export complete [demo] [file: text --profile(-p): text --json --brief] "
                        "where { excludes --json --brief }").compile()
        cases = (
            ("^demo notes --j⌶", "^demo notes --json"),
            ("^demo --j⌶ -- --brief", "^demo --json -- --brief"),
            ("^demo -- --j⌶", None),
            ("^demo -p --brief --j⌶ notes", "^demo -p --brief --json notes"),
            ("^demo -p -- --j⌶ notes", "^demo -p -- --json notes"),
            ("^demo -p --j⌶ notes", None),
        )
        nu = self.fixture_oracle(text for marked, edit in cases
                                 for text in (marked.replace("⌶", ""), edit) if text is not None)
        for marked, edit in cases:
            with self.subTest(marked=marked):
                left, right = marked.split("⌶")
                self.assertEqual(spec.flag_edits(nu, left + right, len(left.encode())),
                                 {} if edit is None else {"--json": edit})

    def test_presence_rules_distinguish_hard_obligations_and_order(self):
        compiled = Compiler("export complete [fixture] [--a(-a) --b --c --track --no-track --version] "
                            "where { exactly-one [--a --b] requires --a --c "
                            "excludes --b --c overrides [--track --no-track] terminal --version }").compile()
        hard, missing, selected = compiled.outcomes(["-a", "--track", "--no-track"])
        self.assertFalse(hard)
        self.assertEqual(missing, (("requires", ("--c",)),))
        self.assertEqual(selected, ((("--no-track", "--track"), "--no-track"),))
        self.assertEqual(compiled.outcomes(["--track", "--no-track", "--track"])[2][0][1], "--track")
        self.assertEqual(compiled.outcomes([])[1], (("exactly-one", ("--a", "--b")),))
        self.assertIn(("exactly-one", ("--a", "--b")), compiled.conflicting(["-a", "--b"]))
        self.assertIn(("excludes", ("--b", "--c")), compiled.conflicting(["--c", "--b"]))
        self.assertIn(("terminal", ("--version", "--a")), compiled.conflicting(["-a", "--version"]))
    def test_metadata_and_signature_delta_choose_the_same_key(self):
        full = Compiler("export complete [bat] [...files: path --language(-l): words [rust python nu]]").compile()
        delta = Compiler("@complete [--language: words [rust python nu]]").compile((full.target, full.signature))
        self.assertEqual(full.signature, delta.signature)
        self.assertEqual(full.bindings[1:], delta.bindings)
        self.assertEqual(delta.bindings[0].key, ("bat", "--language"))
        self.assertEqual(delta.bindings[0].domain, ("rust", "python", "nu"))

    def test_group_requires_a_canonical_key_and_counts_alias_occurrences_once(self):
        full = Compiler("export complete [fixture paint] [--json(-j) --yaml(-y) --quiet(-q)] "
                        "where { at-most-one [--json --yaml] }").compile()
        self.assertFalse(full.conflicting(["--json", "-j", "--quiet"]))
        self.assertTrue(full.conflicting(["--json", "-y"]))
        self.assertFalse(full.conflicting(["--j", "-y"]))
        self.assertFalse(full.conflicting(["--quiet", "-y"]))
        with self.assertRaisesRegex(SpecError, "CPL006"):
            Compiler("export complete [fixture paint] [--json(-j) --yaml(-y)] "
                     "where { at-most-one [-j --yaml] }").compile()
        delta = Compiler("@complete where { at-most-one [--json --yaml] }").compile(
            (full.target, full.signature))
        self.assertEqual(full, delta)

    def test_native_field_is_a_binding_not_a_runtime_type(self):
        signature = (Slot("target.format", None, "native-field", 1),)
        native = (("native", "publish"), signature)
        compiled = Compiler("@complete [target.format: words [json yaml]]").compile(native)
        self.assertIs(compiled.signature[0], signature[0])
        self.assertEqual(compiled.bindings[0].key, ("native", "publish", "target.format"))
        with self.assertRaisesRegex(SpecError, "CPL004 at byte 11"):
            Compiler("@complete [target.missing: words [json yaml]]").compile(native)

    def test_empty_native_word_list_lowers_to_an_owned_field(self):
        from author import lower_native_fixture

        signature = "signature-v1\tpublish\ttarget.format\ttarget.name"
        self.assertEqual(lower_native_fixture("@complete [target.format: words []]", signature),
                         "native-v1\tnative\tpublish\ttarget.format")

    def test_real_nu_ast_replay_sees_a_conflict_to_the_right(self):
        compiled = Compiler("export complete [fixture paint] [--json(-j) --yaml(-y) --quiet(-q)] "
                            "where { at-most-one [--json --yaml] }").compile()
        cases = (
            ("^fixture paint --j", {"--json": "^fixture paint --json"}),
            ("^fixture paint --j -y | lines", {}),
            ("^fixture paint --q -y | lines", {"--quiet": "^fixture paint --quiet -y | lines"}),
            ("^fixture paint --q --unknown -y", {}),
        )
        nu = self.fixture_oracle(text for source, edits in cases for text in (source, *edits.values()))
        for source, edits in cases:
            with self.subTest(source=source):
                self.assertEqual(compiled.flag_edits(nu, source, len("^fixture paint --j")), edits)

    def test_why_reports_the_rule_and_the_retained_alias_span(self):
        nu = shutil.which("nu")
        if not nu:
            self.fail("Nushell is required: `--ide-ast` is part of the test")
        prefix = "^fixture paint --j"
        compiled = Compiler("export complete [fixture paint] [--json(-j) --yaml(-y)] "
                            "where { at-most-one [--json --yaml] }").compile()
        reasons = {}
        self.assertEqual(compiled.flag_edits(NuParser(nu), prefix + " -y", len(prefix), rejected=reasons), {})
        self.assertEqual(reasons, {"--json": "owner=fixture/paint/option-name blocked=--json "
                                   "rule=at-most-one(--json,--yaml) retained=-y@19..21"})

    def test_partial_repair_of_three_way_conflict_keeps_only_old_pairs(self):
        compiled = Compiler("export complete [fixture] [--a --b --c --z] "
                            "where { at-most-one [--a --b --c] }").compile()
        source = "^fixture --a --b --c | lines"
        nu = self.fixture_oracle(f"^fixture --{word} --b --c | lines" for word in "abcz")
        edits = compiled.flag_edits(nu, source, len("^fixture --"))
        self.assertEqual(list(edits), ["--b", "--c", "--z", "--a"])
        self.assertEqual(edits["--z"], "^fixture --z --b --c | lines")

    def test_replacing_one_requirement_with_another_is_not_a_repair(self):
        compiled = Compiler("export complete [fixture] [--a --b --c --z] "
                            "where { requires --a --c requires --b --c }").compile()
        notes = []
        nu = self.fixture_oracle(f"^fixture --{word}" for word in "abcz")
        edits = compiled.flag_edits(nu, "^fixture --a", len("^fixture --"), notes=notes)
        self.assertEqual(list(edits), ["--c", "--z", "--a", "--b"])
        self.assertIn("candidate=--b resolves-with-new-obligation=requires(--a,--c)", notes)
        self.assertIn("candidate=--b pending=requires(--b,--c)", notes)


if __name__ == "__main__":
    unittest.main(verbosity=2)
