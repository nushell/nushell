"""Runnable author workshop for the standalone completion subset.

This uses Nu only as an AST oracle. The spec is inert text and the sample
command never runs. See `completion-author-workshop.md` for the contract.
"""

from __future__ import annotations

import argparse
from ast import literal_eval
from dataclasses import asdict, replace
from functools import lru_cache
import json
from pathlib import Path
import re
import shutil
from subprocess import TimeoutExpired
import sys

from grammar import Exhausted, SearchBudget
from probe import NuParser, covered_external_args, retained_shapes_match
from registration import Compiler, GrammarDomain, LookupDomain, OpaqueDomain, Slot, SpecError

BARE_WORD = re.compile(rb"[A-Za-z0-9_.-]+\Z")
CURSOR_EXAMPLE = re.compile(
    r'''@example "(?P<label>[^"\n]+)" --for \[(?P<slot>--[A-Za-z][A-Za-z0-9-]*)\] '''
    r'''--complete (?P<before>'[^'\n]+'|"[^"\n]+") (?P<after>'[^'\n]+'|"[^"\n]+")'''
)


def load_inventories(path):
    with path.open("rb") as stream:
        raw = stream.read(65_537)
    if len(raw) > 65_536:
        raise ValueError("lookup inventory exceeds 65536 bytes")
    relations = json.loads(raw)
    if not isinstance(relations, dict) or len(relations) > 16:
        raise ValueError("expected at most 16 named lookup relations")

    def word(value):
        return isinstance(value, str) and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}", value)

    for name, relation in relations.items():
        if not word(name) or not isinstance(relation, dict) or set(relation) != {"revision", "keys", "rows"}:
            raise ValueError(f"invalid lookup relation {name!r}")
        revision, keys, rows = (relation[field] for field in ("revision", "keys", "rows"))
        if (not word(revision) or not isinstance(keys, list) or not 1 <= len(keys) <= 8
                or not all(word(key) for key in keys) or len(keys) != len(set(keys))
                or not isinstance(rows, list) or len(rows) > 256):
            raise ValueError(f"invalid schema or row limit for {name}")
        index = {}
        for row in rows:
            if not isinstance(row, dict) or set(row) != {"key", "values"}:
                raise ValueError(f"invalid row for {name}")
            key, values = row["key"], row["values"]
            if (not isinstance(key, list) or len(key) != len(keys) or not all(word(part) for part in key)
                    or not isinstance(values, list) or len(values) > 64 or not all(word(value) for value in values)
                    or tuple(key) in index):
                raise ValueError(f"invalid or duplicate lookup row for {name}")
            index[tuple(key)] = tuple(values)
        relation["rows"] = index
    return relations


def lookup_values(spec, binding, raw, nodes, active, inventories):
    """Read retained scalar slots across the whole argv, treating the active atom as a hole."""
    domain = binding.domain
    relation = (inventories or {}).get(domain.relation)
    if relation is None:
        return (), f"owned-opaque relation={domain.relation} reason=missing-inventory"
    roles = dict(domain.inputs)
    if set(relation["keys"]) != roles.keys():
        return (), f"owned-opaque relation={domain.relation} reason=misbound-inputs"

    aliases = {name: slot for slot in spec.signature if slot.kind == "option"
               for name in (slot.name, slot.short) if name}
    positionals = [slot for slot in spec.signature if slot.kind != "option"]
    relevant = set(roles.values())
    retained = {}
    waiting, positional, options_open = None, 0, True

    def opaque(reason):
        return (), f"owned-opaque relation={domain.relation} reason={reason}"

    for index in range(len(spec.target), len(nodes)):
        span = nodes[index]["span"]
        token = raw[span["start"]:span["end"]]
        if waiting is not None:
            slot, waiting = waiting, None
        elif index != active and options_open and token == b"--":
            options_open = False
            continue
        elif options_open and token.startswith(b"-") and token != b"-":
            spelling, equals, token = token.partition(b"=")
            slot = aliases.get(spelling.decode())
            if slot is None or (equals and (not spelling.startswith(b"--") or slot.arity != 1)):
                return opaque("unproved-option")
            if not equals:
                if slot.arity:
                    waiting = slot
                continue
        else:
            if positional >= len(positionals):
                return opaque("unproved-positional")
            slot = positionals[positional]
            if slot.kind != "rest":
                positional += 1
        if index == active:
            if slot.name != binding.key[-1]:
                return opaque("unproved-hole")
            continue
        if token.startswith(b"'") and token.endswith(b"'"):
            token = token[1:-1]
        if not BARE_WORD.fullmatch(token):
            return opaque(f"unproved-value:{slot.name}")
        # Repetition policy varies by CLI. The fixture rejects multiple values
        # instead of adopting an implicit first- or last-wins policy.
        if slot.name in relevant:
            if slot.name in retained:
                return opaque(f"ambiguous-input:{slot.name}")
            retained[slot.name] = (token.decode("ascii"), span)
    if waiting is not None:
        return opaque(f"missing-operand:{waiting.name}")
    for role, name in domain.inputs:
        if name not in retained:
            return (), f"owned-missing relation={domain.relation} input={role} slot={name}"

    key = tuple(retained[roles[role]][0] for role in relation["keys"])
    facts = []
    for role in relation["keys"]:
        value, span = retained[roles[role]]
        facts.append(f"{role}={value}@{span['start']}..{span['end']}")
    values = relation["rows"].get(key)
    if values is None:
        return opaque("unindexed-key")
    status = "known" if values else "owned-empty"
    return values, f"{status} relation={domain.relation}@{relation['revision']} " + " ".join(facts)


def routed_site(specs, source, cursor, nu, paths, *, shapes=None, inventories=None):
    """Route an active bare word in an external call, or choose a committed subcommand."""
    raw = source.encode()
    if not 0 <= cursor <= len(raw) or (cursor < len(raw) and raw[cursor] & 0xC0 == 0x80):
        return None, []
    if shapes is None:
        shapes = nu.ast(source)
    prefix = []
    for node in shapes:
        if node["shape"] == ("shape_external" if not prefix else "shape_externalarg"):
            prefix.append(node)
        else:
            break
    words = [node["content"] for node in prefix]
    family = [spec for spec in specs if words and spec.target[0] == words[0]]
    active = next((i for i, node in enumerate(prefix[1:], 1)
                   if node["span"]["start"] <= cursor <= node["span"]["end"]), None)
    if active is None or not family:
        return None, []
    if not covered_external_args(raw, shapes, 0, len(prefix)):
        return None, ["owned-opaque: argv contains unaccounted source"]
    node = prefix[active]
    start, end = (node["span"][k] for k in ("start", "end"))
    typed = raw[start:cursor].decode()

    def verified(offers):
        for word in sorted(set(offers)):
            if not word.startswith(typed) or not BARE_WORD.fullmatch(word.encode()):
                continue
            edited = (raw[:start] + word.encode() + raw[end:]).decode()
            reparsed = nu.ast(edited)
            if (retained_shapes_match(shapes, reparsed, active, len(word.encode()) - (end - start))
                    and reparsed[active]["content"] == word
                    and covered_external_args(edited.encode(), reparsed, 0, len(prefix))):
                yield f"offer={word} edited={edited!r}"

    # Do not treat the active token as a committed route edge. This prototype
    # only offers a selector when remaining arguments cannot depend on it yet.
    selectors = [spec.target[active] for spec in family if len(spec.target) > active
                 and spec.target[:active] == tuple(words[:active])]
    dispatch = []
    if any(selector.startswith(typed) for selector in selectors) and BARE_WORD.fullmatch(raw[start:end]):
        if active == len(words) - 1:
            offers = list(verified(selectors))
            if offers:
                dispatch = [f"owner={'/'.join(words[:active])}/dispatch range={start}..{end}", *offers]
        else:
            dispatch = ["owned-dispatch: retained arguments need a committed selector"]
    committed = [spec for spec in family if len(spec.target) <= active
                 and spec.target == tuple(words[:len(spec.target)])]
    spec = max(committed, key=lambda item: len(item.target), default=None)
    if spec is None or not BARE_WORD.fullmatch(raw[start:end]):
        return spec, dispatch

    options = {name: slot for slot in spec.signature if slot.kind == "option"
               for name in (slot.name, slot.short) if name}
    positionals = [slot for slot in spec.signature if slot.kind != "option"]
    index, positional, recognize_options = len(spec.target), 0, True
    while index < active:
        token = words[index]
        if recognize_options and token == "--":
            recognize_options = False
        elif recognize_options and token.startswith("-") and token != "-":
            name, equals, _ = token.partition("=")
            option = options.get(name)
            if option is None or (equals and (option.arity != 1 or not name.startswith("--"))):
                return spec, [*dispatch, f"owned-opaque: option {name!r} has no proved binding"]
            if not equals:
                index += option.arity
                if index == active:
                    return spec, dispatch  # The active atom belongs to a flag's value.
        else:
            positional += 1
        index += 1
    if recognize_options and typed.startswith("-"):
        return spec, dispatch
    slot = positionals[positional] if positional < len(positionals) else (
        positionals[-1] if positionals and positionals[-1].kind == "rest" else None)
    if slot is None:
        return spec, dispatch
    binding = next((item for item in spec.bindings if item.key == (*spec.target, slot.name)), None)
    if binding is None:
        return spec, dispatch
    domain = binding.domain
    if domain == "fallback":
        return spec, [*dispatch, f"owner={'/'.join(binding.key)} delegation=legacy-local (not invoked)"]
    proof = []
    if isinstance(domain, LookupDomain):
        offers, witness = lookup_values(spec, binding, raw, prefix, active, inventories)
        proof.append(witness)
    else:
        offers = paths if domain == "path" else domain if isinstance(domain, tuple) else ()
    # If an enum value or file has the exact spelling of a selector, accepting
    # it here changes command ownership. Offer it through dispatch only.
    positional_offers = (word for word in offers if word not in selectors)
    return spec, [*dispatch, f"owner={'/'.join(binding.key)}/positional range={start}..{end}", *proof,
                  *verified(positional_offers)]


def report(spec, marked, nu, paths=(), *, inventories=None):
    left, right = marked.split("⌶")
    text = left + right
    cursor = len(left.encode())
    shapes = nu.ast(text)
    spec, routed = routed_site(spec if isinstance(spec, tuple) else (spec,), text, cursor, nu, paths,
                               shapes=shapes, inventories=inventories)
    if routed or spec is None:
        return routed or ["no supported fixture site"]
    rejected, notes = {}, []
    edits = spec.flag_edits(nu, text, cursor, rejected=rejected, notes=notes, shapes=shapes)
    if edits or rejected or notes:
        return [*notes, *rejected.values(), *(f"offer={name} edited={edited!r}" for name, edited in edits.items())]
    return attached_values(spec, text, cursor, nu, shapes=shapes, inventories=inventories)


def attached_values(spec, source, cursor, nu, *, edits=None, shapes=None, inventories=None):
    """Bare `--long=value` and separate alias values on a committed route."""
    if shapes is None:
        shapes = nu.ast(source)
    if not shapes or shapes[0]["shape"] != "shape_external":
        return ["no supported fixture site"]
    raw = source.encode()
    tail = next((i for i, node in enumerate(shapes[1:], 1) if node["shape"] != "shape_externalarg"), len(shapes))
    dispatch_end = len(spec.target)
    if (dispatch_end >= tail
            or tuple(node["content"] for node in shapes[:dispatch_end]) != spec.target):
        return ["no supported fixture site"]
    if not covered_external_args(raw, shapes, 0, tail):
        return ["owned-opaque: argv contains unaccounted source"]
    options = {name: slot for slot in spec.signature if slot.kind == "option"
               for name in (slot.name, slot.short) if name}
    waiting = None
    for i, node in enumerate(shapes[dispatch_end:tail], dispatch_end):
        start, end = (node["span"][key] for key in ("start", "end"))
        token = raw[start:end]
        option, cut, rendered_option = waiting, start, ""
        waiting = None
        if option is not None:
            if not (BARE_WORD.fullmatch(token) or token.startswith(b"'") and token.endswith(b"'")):
                break
        elif token.startswith(b"-") and token != b"-":
            spelling, equals, operand = token.partition(b"=")
            flag = options.get(spelling.decode())
            if flag is None or (equals and (flag.arity != 1 or not spelling.startswith(b"--")
                                          or (operand and not BARE_WORD.fullmatch(operand)))):
                break  # Includes the option terminator and unknown arity.
            if equals:
                option = flag
                cut = start + len(spelling) + 1
                rendered_option = flag.name + "="
            elif flag.arity == 1:
                waiting = flag
        elif not BARE_WORD.fullmatch(token):
            break
        if not start <= cursor <= end:
            continue
        if option is None:
            break
        if cursor < cut:
            break
        binding = next((item for item in spec.bindings if item.key == (*spec.target, option.name)), None)
        if not binding:
            break
        if isinstance(binding.domain, OpaqueDomain):
            return [f"owner={'/'.join(binding.key)}/value result=owned-opaque "
                    f"domain={binding.domain.name} reason=unsupported-evaluator"]
        edit_start, edit_end, kind = cut, end, "value"
        domain = binding.domain
        grammar_domain = domain.grammar if isinstance(domain, LookupDomain) else domain
        witness = []
        if isinstance(grammar_domain, GrammarDomain):
            if rendered_option or not re.fullmatch(rb"'[A-Za-z0-9_.()=*\[\]{}-]+'", token):
                return [f"owner={'/'.join(binding.key)}/value result=opaque: expected a static quoted expression"]
            pool = None
            if isinstance(domain, LookupDomain):
                pool, evidence = lookup_values(spec, binding, raw, shapes[:tail], i, inventories)
                witness.append(evidence)
                if not pool:
                    return [f"owner={'/'.join(binding.key)}/{grammar_domain.role}", *witness]
            body = token[1:-1].decode("ascii")
            column = cursor - start - 1
            atom = r"[A-Za-z0-9_.-]+" if grammar_domain.dotted_words else r"[A-Za-z0-9_-]+"
            active = next((m for m in re.finditer(atom, body)
                           if m.start() <= column <= m.end()), None)
            if active is None:
                return [f"owner={'/'.join(binding.key)}/value result=opaque: no active atom"]
            left, right = body[:active.start()], body[active.end():]
            budget = SearchBudget()
            try:
                budget.enter(grammar_domain.grammar.name, len(body))
                grammar = grammar_domain.grammar
                words = []
                typed = body[active.start():column]
                candidates = grammar.iter_at_hole(left, typed, right, budget) if pool is None else pool
                for word in candidates:
                    budget.spend()
                    if word.startswith(typed) and grammar.capture_candidate(left, word, right, grammar_domain.role, budget) is not None:
                        if len(words) >= budget.intents:
                            raise Exhausted(f"intents:{budget.intents}")
                        words.append(word)
            except Exhausted as error:
                return [f"owner={'/'.join(binding.key)}/value result=owned-opaque reason=budget limit={error}"]
            edit_start, edit_end = start + 1 + active.start(), start + 1 + active.end()
            kind = grammar_domain.role
        elif isinstance(binding.domain, tuple) and BARE_WORD.fullmatch(token[cut-start:]):
            prefix = raw[cut:cursor].decode("ascii")
            words = [word for word in binding.domain if word.startswith(prefix)]
        elif isinstance(binding.domain, tuple) and rendered_option and cut == end:
            words = list(binding.domain)
        else:
            break
        lines = [f"owner={'/'.join(binding.key)}/{kind} range={edit_start}..{edit_end}", *witness]
        if isinstance(grammar_domain, GrammarDomain) and not words:
            return [*lines, f"result=owned-empty grammar={grammar_domain.grammar.name} reason=no-proved-capture"]
        for word in words:
            replacement = word.encode()
            edited = (raw[:edit_start] + replacement + raw[edit_end:]).decode()
            expected = (raw[start:edit_start] + replacement + raw[edit_end:end]).decode()
            reparsed = nu.ast(edited)
            if (retained_shapes_match(shapes, reparsed, i, len(replacement) - (edit_end - edit_start))
                    and reparsed[i]["content"] == expected
                    and covered_external_args(edited.encode(), reparsed, 0, tail)):
                lines.append(f"offer={word} edited={edited!r}")
                if edits is not None:
                    edits.append((binding.key, edited, edit_start + len(replacement)))
        if isinstance(grammar_domain, GrammarDomain) and len(lines) == 1 + len(witness):
            lines.append(f"result=owned-opaque grammar={grammar_domain.grammar.name} reason=outer-reparse-rejected")
        return lines
    return ["no supported fixture site"]


def location(source, offset):
    prefix = source.encode()[:offset].decode()
    return prefix.count("\n") + 1, len(prefix.rsplit("\n", 1)[-1]) + 1


def load(text, *, grammars=None):
    try:
        return Compiler(text, grammars=grammars).compile()
    except SpecError as error:
        line, col = location(text, error.offset)
        raise ValueError(f"spec:{line}:{col}: {error}") from error


def load_family(text, *, grammars=None):
    specs = tuple(load(part, grammars=grammars) for part in re.split(r"\n(?=export complete\b)", text.strip()))
    if len(specs) != len({spec.target for spec in specs}):
        raise ValueError("duplicate command route")
    return specs[0] if len(specs) == 1 else specs


def inspect_registration(spec):
    """Describe mounted domains without serializing the compiler's automaton."""
    def describe(domain):
        if isinstance(domain, GrammarDomain):
            return {"grammar": domain.grammar.name, "capture": domain.role}
        if isinstance(domain, LookupDomain):
            result = {"relation": domain.relation, "inputs": dict(domain.inputs)}
            if domain.grammar is not None:
                result["within"] = describe(domain.grammar)
            return result
        return asdict(domain) if isinstance(domain, OpaqueDomain) else domain

    result = asdict(replace(spec, bindings=()))
    result["bindings"] = [{"key": b.key, "domain": describe(b.domain)} for b in spec.bindings]
    return result


def split_cursor_examples(text):
    """Extract inert annotations without shifting the declaration's line numbers."""
    lines = text.splitlines()
    spec_lines, cases = [], []
    for number, line in enumerate(lines, 1):
        if line.lstrip().startswith("@example"):
            match = CURSOR_EXAMPLE.fullmatch(line.strip())
            if match is None:
                raise ValueError(f"example:{number}: expected one literal --complete example with --for [--flag]")
            cases.append((number, match))
            spec_lines.append("")
        else:
            spec_lines.append(line)
    return "\n".join(spec_lines), cases


def check_cursor_examples(text, nu, *, load_spec=load, batch=False):
    """Check inert examples against the registrations produced by a loader."""
    declaration, cases = split_cursor_examples(text)
    if not cases:
        raise ValueError("cursor examples need one standalone spec and at least one @example")
    specs = load_spec(declaration)

    def positioned(marked, number):
        marked = marked[1:-1]
        if marked.count("⌶") != 1:
            raise ValueError(f"example:{number}: expected exactly one cursor in each string")
        left, right = marked.split("⌶")
        return left + right, len(left.encode())

    positioned_cases = [(number, case, positioned(case["before"], number), positioned(case["after"], number))
                        for number, case in cases]
    if batch:
        originals = nu.ast_lines(source for _, _, before, after in positioned_cases for source, _ in (before, after))
        oracle = nu

        class ExampleOracle:
            def ast(self, source):
                return originals[source] if source in originals else oracle.ast(source)

        nu = ExampleOracle()
    for number, case, (line, cursor), (expected, final_cursor) in positioned_cases:
        shapes = None
        if isinstance(specs, tuple):
            shapes = nu.ast(line)
            spec, _ = routed_site(specs, line, cursor, nu, (), shapes=shapes)
        else:
            spec = specs
        slot = (*spec.target, case["slot"]) if spec is not None else None
        if spec is None or not any(binding.key == slot and isinstance(binding.domain, (tuple, GrammarDomain))
                                   for binding in spec.bindings):
            raise ValueError(f"example:{number}: unknown or unsupported option value {case['slot']}")
        edits = []
        attached_values(spec, line, cursor, nu, edits=edits, shapes=shapes)
        if (slot, expected, final_cursor) not in edits:
            matching_cursors = sorted({point for key, edited, point in edits if key == slot and edited == expected})
            if matching_cursors:
                offered = ", ".join(map(str, matching_cursors))
                reason = f"edit matches for {case['slot']}; expected cursor byte {final_cursor}, offered {offered}"
            else:
                reason = f"expected edited text not offered for {case['slot']}"
            raise ValueError(f"example:{number}: {case['label']}: {reason}")
    return len(cases)


def lower_native_fixture(text, signature):
    """Consume the field inventory exported by the same parser that binds it."""
    version, command, *fields = signature.strip().split("\t")
    if version != "signature-v1" or not fields or len(fields) != len(set(fields)):
        raise ValueError("invalid native signature inventory")
    shape = tuple(Slot(field, None, "native-field", 1) for field in fields)
    spec = Compiler(text).compile((("native", command), shape))
    if len(spec.bindings) != 1 or spec.conflicts or spec.rules:
        raise ValueError("the native fixture needs one field and no constraints")
    binding = spec.bindings[0]
    if not isinstance(binding.domain, tuple):
        raise ValueError("the native fixture expects a word list")
    # v1 fixture contract: literal ASCII keys and values, separated by tabs.
    return "\t".join(("native-v1", *binding.key, *binding.domain))


def check_guide(path, nu):
    text = path.read_text(encoding="utf-8")
    examples = re.findall(r"```completion-spec\n(.*?)\n```\s*```completion-case\n(.*?)\n```", text, re.S)
    if len(examples) != text.count("```completion-spec\n") or not examples:
        raise ValueError("every spec needs a case")
    sources = []
    for _, sample in examples:
        marked, _, output = sample.partition("\n")
        sources.append(marked.replace("⌶", ""))
        for line in output.splitlines():
            if line.startswith("offer=") and " edited=" in line:
                sources.append(literal_eval(line.split(" edited=", 1)[1]))
    for line in text.splitlines():
        if match := CURSOR_EXAMPLE.fullmatch(line):
            sources.extend(match[key][1:-1].replace("⌶", "") for key in ("before", "after"))
    batch = nu.ast_lines(sources)
    parse_extra = lru_cache(maxsize=128)(nu.ast)

    class GuideOracle:
        @staticmethod
        def ast(source):
            # Unexpected offers still reparse and are compared to the golden output.
            return batch[source] if source in batch else parse_extra(source)

    nu = GuideOracle()
    count = 0
    for source, sample in examples:
        marked, _, output = sample.partition("\n")
        actual = "\n".join(report(load_family(source), marked, nu, ("analysis.txt", "notes.txt")))
        if actual != output:
            raise ValueError(f"{marked}\nexpected:\n{output}\nactual:\n{actual}")
        count += 1
    invalid = re.findall(r"```completion-invalid\n(.*?)\n```\s*```completion-error\n(.*?)\n```", text, re.S)
    for source, expected in invalid:
        try:
            load(source)
        except ValueError as error:
            if str(error) != expected:
                raise ValueError(f"expected {expected}; got {error}") from error
        else:
            raise ValueError("invalid spec compiled")
        count += 1
    annotations = re.findall(r"```completion-annotations\n(.*?)\n```", text, re.S)
    for sample in annotations:
        count += check_cursor_examples(sample, nu)
    rejected_annotations = re.findall(r"```completion-annotations-invalid\n(.*?)\n```\s*"
                                      r"```completion-error\n(.*?)\n```", text, re.S)
    if len(rejected_annotations) != text.count("```completion-annotations-invalid\n"):
        raise ValueError("every invalid annotation needs an expected error")
    for sample, expected in rejected_annotations:
        try:
            check_cursor_examples(sample, nu)
        except ValueError as error:
            if str(error) != expected:
                raise ValueError(f"expected {expected}; got {error}") from error
        else:
            raise ValueError("invalid annotation passed")
        count += 1
    if location("é\nλx", len("é\nλ".encode())) != (2, 2):
        raise ValueError("location must use byte offsets and Unicode columns")
    print(f"{count} workshop examples match executed output")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("check-guide", "check-examples", "inspect", "why", "diff", "publish",
                                           "lower-native-fixture"))
    parser.add_argument("file", type=Path)
    parser.add_argument("cursor_case", nargs="?")
    parser.add_argument("--release", help="select a pinned vendor release for a generated pack")
    parser.add_argument("--from-release", help="select the baseline release for diff")
    parser.add_argument("--active", type=Path, help="explicit output inventory for publish")
    parser.add_argument("--inventory", type=Path, help="explicit offline JSON relation inventory for why")
    args = parser.parse_args()
    try:
        generated = None
        if (args.action == "publish") != (args.active is not None):
            raise ValueError("publish needs --active PATH; other actions never write an inventory")
        if (args.action == "diff") != (args.from_release is not None):
            raise ValueError("diff needs --from-release RELEASE; other actions do not compare releases")
        if args.action in {"inspect", "why", "check-examples", "diff", "publish"}:
            text = args.file.read_text(encoding="utf-8")
            declaration, _ = split_cursor_examples(text)
            if re.match(r"\s*export complete\s+\[[^\]\n]+\]\s+from\b", declaration):
                import generated_spec as generated

                if len(text.encode()) > 8192:
                    raise ValueError("generated declaration and examples exceed 8192 bytes")
                release = args.release or generated.RELEASES[-1]
                if release not in generated.RELEASES:
                    raise ValueError(f"unknown pinned release {release!r}; choose {', '.join(generated.RELEASES)}")
        if args.release is not None and generated is None:
            raise ValueError("--release requires a generated pack")
        if args.inventory is not None and (args.action != "why" or generated is not None):
            raise ValueError("--inventory requires why with a standalone pack")
        if args.action == "diff":
            if generated is None:
                raise ValueError("diff requires a generated pack")
            print(generated.compare_declaration(declaration, str(args.file), args.from_release, release))
        elif args.action == "publish":
            if generated is None:
                raise ValueError("publish requires a generated pack")
            if args.active.resolve() == args.file.resolve():
                raise ValueError("--active must not point to the authoring file")
            generated.refresh_declaration(args.active, text, str(args.file), release)
            print(f"Published jj@{release} to {args.active}")
        elif args.action == "lower-native-fixture":
            if not args.cursor_case:
                raise ValueError("lower-native-fixture needs a parsed signature inventory path")
            print(lower_native_fixture(args.file.read_text(encoding="utf-8"),
                                       Path(args.cursor_case).read_text(encoding="utf-8")))
        elif args.action == "inspect":
            if generated is not None:
                view = generated.checked_inventory(declaration, str(args.file), release)
            else:
                spec = load_family(declaration)
                view = [inspect_registration(item) for item in spec] if isinstance(spec, tuple) else inspect_registration(spec)
            print(json.dumps(view, indent=2))
        else:
            nu = shutil.which("nu")
            if not nu:
                raise ValueError(f"{args.action} requires nu on PATH (check with nu --version); inspect needs only Python")
            if args.action == "check-guide":
                check_guide(args.file, NuParser(nu))
            elif args.action == "check-examples":
                if generated is not None:
                    _, count = generated.validate_examples(text, str(args.file), release)
                    print(f"{count} cursor examples match validated edits against jj@{release}")
                else:
                    count = check_cursor_examples(text, NuParser(nu), batch=True)
                    print(f"{count} cursor examples match validated edits")
            else:
                if not args.cursor_case or args.cursor_case.count("⌶") != 1:
                    raise ValueError("why needs one ⌶ cursor marker")
                if generated is not None:
                    inventory = generated.checked_inventory(declaration, str(args.file), release)
                    lines = report(generated.lower_routes(inventory), args.cursor_case, NuParser(nu))
                    print(f"inventory=jj@{release}", *lines, sep="\n")
                else:
                    inventories = load_inventories(args.inventory) if args.inventory else None
                    print("\n".join(report(load_family(declaration), args.cursor_case, NuParser(nu),
                                           ("analysis.txt", "notes.txt"), inventories=inventories)))
    except TimeoutExpired:
        print("Nushell AST validation timed out; no result was produced or inventory published", file=sys.stderr)
        return 1
    except (ValueError, OSError) as error:
        print(error, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
