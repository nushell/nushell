"""Compile inert `from … with` declarations over the pinned JJ artifact catalog."""

import argparse
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
from pathlib import Path
import re
import shutil
from subprocess import TimeoutExpired
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from author import check_cursor_examples, inspect_registration, load, main as author_main, report, split_cursor_examples
from grammar import SearchBudget
from probe import NuParser
from registration import Binding, Compiler, OpaqueDomain, Registration, Slot, revset_domain
from vendor import OVERLAY_DOMAINS, RELEASES, import_signatures, pinned_source, publish, release_diff


HEADER = re.compile(r'export complete \[jj\] from "(jj\.generated\.json)" with \{')
PATCH = re.compile(r'\[([a-z0-9-]+(?: [a-z0-9-]+)*) (--[a-z0-9-]+)\]: (jj\.[a-z-]+)')
WHERE = re.compile(r'where \[([a-z0-9-]+(?: [a-z0-9-]+)*)\] (\{[^{}]+\})')


def compile_declaration(text, origin):
    """Return a catalog key and typed patches; do not open author-specified files."""
    lines = [(number, line.strip()) for number, line in enumerate(text.splitlines(), 1) if line.strip()]
    if len(text.encode()) > 8192 or len(lines) < 3 or lines[-1][1] != "}":
        raise ValueError(f"{origin}: expected a bounded generated declaration")
    header_line, header_text = lines[0]
    header = HEADER.fullmatch(header_text)
    if not header:
        raise ValueError(f"{origin}:{header_line}: expected the pinned jj.generated.json catalog entry")
    overlays, constraints = [], {}
    for number, line in lines[1:-1]:
        if rule := WHERE.fullmatch(line):
            target = ("jj", *rule[1].split())
            if target in constraints:
                raise ValueError(f"{origin}:{number}: repeated where block for {' '.join(target)}")
            constraints[target] = (number, rule[2])
            continue
        match = PATCH.fullmatch(line)
        if not match:
            raise ValueError(f"{origin}:{number}: expected [route --canonical-flag]: jj.domain")
        route, flag, domain = match.groups()
        # This author slice admits only string-value domains from the JJ catalog.
        overlays.append({"key": ["jj", *route.split(), flag], "expect": ["option", "string", 1],
                          "domain": domain, "source_line": number})
    return header[1], overlays, constraints


def validate_examples(text, origin, release, nu=None):
    """Return the same staged inventory that the examples checked."""
    if len(text.encode()) > 8192:
        raise ValueError("generated declaration and examples exceed 8192 bytes")
    batch = nu is None
    if nu is None:
        binary = shutil.which("nu")
        if binary is None:
            raise ValueError("validating cursor examples requires nu on PATH (check with nu --version)")
        nu = NuParser(binary)
    inventory = None

    def stage(declaration):
        nonlocal inventory
        inventory = checked_inventory(declaration, origin, release)
        return lower_routes(inventory)

    count = check_cursor_examples(text, nu, load_spec=stage, batch=batch)
    return inventory, count


def refresh_declaration(active, text, origin, release, *, nu=None):
    if any(line.strip().startswith("@example") for line in text.splitlines()):
        inventory, _ = validate_examples(text, origin, release, nu)
    else:
        inventory = checked_inventory(text, origin, release)
    publish(active, inventory)


def checked_inventory(text, origin, release):
    _, overlays, constraints = compile_declaration(text, origin)
    source, vendor_origin = pinned_source(release)
    inventory = import_signatures(source, vendor_origin, overlays, origin, release=release)
    if constraints:
        routes = {route.target: route for route in lower_routes(inventory)}
        for target, (line, body) in constraints.items():
            label = f"{origin}:{line} [{' '.join(target)}]"
            if target not in routes:
                raise ValueError(f"{label}: missing generated route")
            try:
                result = Compiler(f"@complete where {body}").compile((target, routes[target].signature))
            except ValueError as error:
                raise ValueError(f"{label}: {error}") from error
            for row in inventory["routes"]:
                if tuple(row["route"]) == target:
                    row["conflicts"], row["rules"] = result.conflicts, result.rules
                    break
    return inventory


def compare_declaration(text, origin, from_release, to_release):
    """Compare two effective signature inventories without running examples or publishing."""
    inventories = []
    for release in (from_release, to_release):
        if release not in RELEASES:
            raise ValueError(f"unknown pinned release {release!r}; choose {', '.join(RELEASES)}")
        try:
            inventories.append(checked_inventory(text, origin, release))
        except ValueError as error:
            raise ValueError(f"jj@{release}: {error}") from error
    return release_diff(*inventories)


def lower_routes(inventory):
    """Lower checked inventory, not author text, into the ordinary option router."""
    routes = []
    for row in inventory["routes"]:
        target = tuple(row["route"])
        slots, bindings = [], []
        for item in row["options"]:
            (alias,) = item["aliases"] or (None,)
            name = item["name"]
            slots.append(Slot(name, alias, "option", item["arity"]))
            if item["domain"] == "jj.revset":
                bindings.append(Binding((*target, name), revset_domain()))
            elif item["domain"] in OVERLAY_DOMAINS:
                bindings.append(Binding((*target, name), OpaqueDomain(item["domain"])))
        for item in row["positionals"]:
            kind = "rest" if item["rest"] else "optional" if item["optional"] else "positional"
            slots.append(Slot(item["name"], None, kind, 1))
        routes.append(Registration(target, tuple(slots), tuple(bindings),
                                   tuple(tuple(group) for group in row.get("conflicts", ())),
                                   tuple((kind, tuple(group)) for kind, group in row.get("rules", ()))))
    return tuple(routes)


EXAMPLE = '''export complete [jj] from "jj.generated.json" with {
  [diff --from]: jj.revset
}'''
WITH_RULE = EXAMPLE.replace("\n}", "\n  where [diff] { excludes --stat --summary }\n}")


class GeneratedAuthoring(unittest.TestCase):
    def test_compare_checks_patches_against_both_pins(self):
        self.assertIn("Option rows: 2334 → 2406 (+72, -0, 0 arity/type changes)",
                      compare_declaration(WITH_RULE, "pack.nu", *RELEASES))
        new_only = EXAMPLE.replace("[diff --from]: jj.revset", "[run --sparse-patterns]: jj.sparse-patterns")
        for releases in (RELEASES, RELEASES[::-1]):
            with self.assertRaisesRegex(ValueError, r"jj@0\.45\.0: pack.nu:2 .*missing canonical option"):
                compare_declaration(new_only, "pack.nu", *releases)

    def test_author_publish_requires_explicit_output_and_preserves_previous_inventory(self):
        with TemporaryDirectory() as directory:
            spec = Path(directory) / "pack.spec"
            active = Path(directory) / "active.json"
            spec.write_text(WITH_RULE, encoding="utf-8")

            def run(*args):
                output, errors = StringIO(), StringIO()
                with patch("sys.argv", ["author.py", *args]), redirect_stdout(output), redirect_stderr(errors):
                    status = author_main()
                return status, output.getvalue(), errors.getvalue()

            self.assertEqual(run("publish", str(spec))[0], 1)
            self.assertFalse(active.exists())
            self.assertEqual(run("inspect", str(spec), "--active", str(active))[0], 1)
            self.assertFalse(active.exists())
            self.assertEqual(run("publish", str(spec), "--active", str(spec))[0], 1)
            self.assertEqual(spec.read_text(encoding="utf-8"), WITH_RULE)
            args = ("publish", str(spec), "--active", str(active), "--release", RELEASES[0])
            status, output, errors = run(*args)
            self.assertEqual(status, 0, errors)
            self.assertIn(f"Published jj@{RELEASES[0]}", output)
            before = active.read_bytes()
            spec.write_text(WITH_RULE.replace("--summary", "--not-real"), encoding="utf-8")
            status, output, errors = run(*args)
            self.assertEqual((status, output), (1, ""))
            self.assertIn("unknown canonical option --not-real", errors)
            self.assertEqual(active.read_bytes(), before)

    def test_author_inspect_reads_an_annotated_generated_pack_without_nu(self):
        annotated = ('@example "Finish the bookmark" --for [--from] '
                     '--complete "^jj diff --from \'ancestors(mainte⌶)\'" '
                     '"^jj diff --from \'ancestors(maintenance⌶)\'"\n' + WITH_RULE)
        with TemporaryDirectory() as directory:
            spec = Path(directory) / "pack.spec"
            spec.write_text(annotated, encoding="utf-8")
            args = ["author.py", "inspect", str(spec), "--release", RELEASES[0]]
            output = StringIO()
            with patch("sys.argv", args), redirect_stdout(output):
                self.assertEqual(author_main(), 0)
            view = json.loads(output.getvalue())
            self.assertEqual(view["release"], RELEASES[0])
            diff = next(row for row in view["routes"] if row["route"] == ["jj", "diff"])
            self.assertEqual(diff["rules"], [["excludes", ["--stat", "--summary"]]])
            errors = StringIO()
            with patch("sys.argv", [*args[:-1], "unreleased"]), redirect_stderr(errors):
                self.assertEqual(author_main(), 1)
            self.assertIn("unknown pinned release 'unreleased'", errors.getvalue())

    def test_patch_diagnostic_points_to_source_line_after_where_block(self):
        text = '''export complete [jj] from "jj.generated.json" with {
  where [diff] { excludes --stat --summary }
  [run --sparse-patterns]: jj.sparse-patterns
}'''
        with self.assertRaisesRegex(ValueError, r"pack.nu:3 \[jj run --sparse-patterns\].*base route at .*:\d+"):
            checked_inventory(text, "pack.nu", RELEASES[0])
        annotated = ('@example "Check the slot" --for [--sparse-patterns] '
                     '--complete "^jj run --sparse-patterns=s⌶" "^jj run --sparse-patterns=src⌶"\n\n' + text)
        declaration, cases = split_cursor_examples(annotated)
        self.assertEqual(len(cases), 1)
        with self.assertRaisesRegex(ValueError, r"pack.nu:5 \[jj run --sparse-patterns\].*base route at .*:\d+"):
            checked_inventory(declaration, "pack.nu", RELEASES[0])
        duplicate = WITH_RULE.replace("\n}", "\n  [diff --from]: jj.revset\n}")
        with self.assertRaisesRegex(ValueError, r"pack.nu:4 .*duplicate overlay; first at pack.nu:2 .*; base .*:\d+"):
            checked_inventory(duplicate, "pack.nu", RELEASES[-1])

    def test_lowered_unimplemented_domain_retains_ownership(self):
        text = EXAMPLE.replace("[diff --from]: jj.revset", "[run --sparse-patterns]: jj.sparse-patterns")
        routes = lower_routes(checked_inventory(text, "pack.nu", RELEASES[-1]))
        source = "^jj run --sparse-patterns=src"
        words = tuple(re.finditer(r"\S+", source))

        class Oracle:
            def ast(self, actual):
                if actual != source:
                    raise AssertionError("an unsupported domain must not propose an edit")
                return [{"shape": "shape_external" if i == 0 else "shape_externalarg",
                         "content": word[0].lstrip("^"),
                         "span": {"start": word.start() + (i == 0), "end": word.end()}}
                        for i, word in enumerate(words)]

        self.assertEqual(report(routes, source + "⌶", Oracle()), [
            "owner=jj/run/--sparse-patterns/value result=owned-opaque "
            "domain=jj.sparse-patterns reason=unsupported-evaluator",
        ])

    def test_pinned_patch_routes_into_a_tagged_grammar_and_replays_the_edit(self):
        binary = shutil.which("nu")
        self.assertIsNotNone(binary, "Nushell is required for the AST oracle")
        baseline = import_signatures(*pinned_source(RELEASES[-1]))
        old = lower_routes(checked_inventory(EXAMPLE, "pack.nu", RELEASES[0]))
        new = lower_routes(checked_inventory(EXAMPLE, "pack.nu", RELEASES[-1]))
        marked = "^jj diff --from 'ancestors(mainte⌶)' --to main | lines"
        wrong = marked.replace("--from", "--to", 1)
        invalid = marked.replace("mainte⌶)", "mainte⌶))")
        original = marked.replace("⌶", "")
        edited = marked.replace("mainte⌶", "maintenance")
        switch = "^jj diff --from 'ancestors(maintenance)' -s --st⌶ | lines"
        switch_edit = switch.replace("--st⌶", "--stat")
        broad = marked.replace("mainte⌶", "mai⌶")
        shapes = NuParser(binary).ast_lines((original, edited, wrong.replace("⌶", ""), invalid.replace("⌶", ""),
                                            broad.replace("⌶", ""),
                                            switch.replace("⌶", ""), switch_edit))

        class Oracle:
            ast = staticmethod(shapes.__getitem__)

        start = original.index("mainte")
        handwritten = load("export complete [jj diff] [--from(-f): jj.revset --to: text]")
        generated = next(route for route in new if route.target == ("jj", "diff"))
        self.assertIs(handwritten.bindings[0].domain, generated.bindings[0].domain)
        self.assertEqual(report(handwritten, marked, Oracle()), report(new, marked, Oracle()))
        self.assertEqual(report(handwritten, invalid, Oracle()), report(new, invalid, Oracle()))
        self.assertEqual(inspect_registration(handwritten)["bindings"][0]["domain"],
                         {"grammar": "jj.revset", "capture": "bookmark.ref"})
        with patch("author.SearchBudget", return_value=SearchBudget(intents=1)):
            self.assertEqual(report(new, broad, Oracle()), [
                "owner=jj/diff/--from/value result=owned-opaque reason=budget limit=intents:1",
            ])
        for routes in (old, new):
            self.assertEqual(report(routes, marked, Oracle()), [
                f"owner=jj/diff/--from/bookmark.ref range={start}..{start + 6}",
                f"offer=maintenance edited={edited!r}",
            ])
            self.assertFalse(any(line.startswith("offer=") for line in report(routes, wrong, Oracle())))
            self.assertEqual(report(routes, invalid, Oracle()), [
                f"owner=jj/diff/--from/bookmark.ref range={start}..{start + 6}",
                "result=owned-empty grammar=jj.revset reason=no-proved-capture",
            ])
            annotated = (f'@example "Finish the bookmark" --for [--from] --complete "{marked}" '
                         f'"{edited.replace("maintenance", "maintenance⌶")}"\n{EXAMPLE}')
            self.assertEqual(check_cursor_examples(annotated, Oracle(), load_spec=lambda _: routes), 1)
            with self.assertRaisesRegex(ValueError, rf"edit matches for --from; expected cursor byte {start + 5}, offered {start + 11}"):
                check_cursor_examples(annotated.replace("maintenance⌶", "maint⌶enance"), Oracle(),
                                      load_spec=lambda _: routes)
        with TemporaryDirectory() as directory:
            active = Path(directory) / "active.json"
            refresh_declaration(active, annotated, "pack.nu", RELEASES[0], nu=Oracle())
            before = active.read_bytes()
            with self.assertRaisesRegex(ValueError, "edit matches for --from; expected cursor byte"):
                refresh_declaration(active, annotated.replace("maintenance⌶", "maint⌶enance"),
                                    "pack.nu", RELEASES[-1], nu=Oracle())
            self.assertEqual(active.read_bytes(), before)
            refresh_declaration(active, annotated, "pack.nu", RELEASES[-1], nu=Oracle())
            self.assertEqual(json.loads(active.read_bytes())["release"], RELEASES[-1])
        class MovedPipeline(Oracle):
            def ast(self, text):
                nodes = super().ast(text)
                if text != edited:
                    return nodes
                return [*nodes[:-1], {**nodes[-1], "span": {k: v + 1 for k, v in nodes[-1]["span"].items()}}]

        self.assertEqual(report(new, marked, MovedPipeline()), [
            f"owner=jj/diff/--from/bookmark.ref range={start}..{start + 6}",
            "result=owned-opaque grammar=jj.revset reason=outer-reparse-rejected",
        ])
        self.assertFalse(any(line.startswith("offer=") for line in report(lower_routes(baseline), marked, Oracle())))
        for release in RELEASES:
            constrained = lower_routes(checked_inventory(WITH_RULE, "pack.nu", release))
            self.assertEqual(report(constrained, marked, Oracle()), report(new, marked, Oracle()))
            (reason,) = report(constrained, switch, Oracle())
            self.assertIn("blocked=--stat rule=excludes(--stat,--summary) retained=-s@", reason)
        self.assertEqual(report(new, switch, Oracle()), [f"offer=--stat edited={switch_edit!r}"])

    def test_invalid_rule_leaves_published_grammar_patch_unchanged(self):
        with TemporaryDirectory() as directory:
            active = Path(directory) / "active.json"
            refresh_declaration(active, WITH_RULE, "pack.nu", RELEASES[-1])
            before = active.read_bytes()
            diff = next(row for row in json.loads(before)["routes"] if row["route"] == ["jj", "diff"])
            self.assertEqual(diff["rules"], [["excludes", ["--stat", "--summary"]]])
            invalid = WITH_RULE.replace("--summary", "--not-real")
            with self.assertRaisesRegex(ValueError, r"pack.nu:3 \[jj diff\].*unknown canonical option --not-real"):
                refresh_declaration(active, invalid, "pack.nu", RELEASES[-1])
            self.assertEqual(active.read_bytes(), before)

    def test_real_release_change_does_not_publish_an_invalid_patch(self):
        next_release = EXAMPLE.replace("[diff --from]: jj.revset", "[run --sparse-patterns]: jj.sparse-patterns")
        with TemporaryDirectory() as directory:
            active = Path(directory) / "active.json"
            refresh_declaration(active, next_release, "pack.nu", RELEASES[-1])
            current = active.read_bytes()
            self.assertIn(b'"domain": "jj.sparse-patterns"', current)
            with self.assertRaisesRegex(ValueError, r"pack.nu.*jj run --sparse-patterns.*missing canonical option"):
                refresh_declaration(active, next_release, "pack.nu", RELEASES[0])
            self.assertEqual(active.read_bytes(), current)
            refresh_declaration(active, EXAMPLE, "pack.nu", RELEASES[0])
            self.assertIn(b'"domain": "jj.revset"', active.read_bytes())

    def test_rejects_path_and_noncanonical_patches(self):
        for text in (EXAMPLE.replace("jj.generated.json", "../jj.generated.json"), EXAMPLE.replace("--from", "-f")):
            with self.subTest(text=text), self.assertRaisesRegex(ValueError, "pack.nu:"):
                compile_declaration(text, "pack.nu")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("spec", nargs="?", type=Path)
    parser.add_argument("--release", choices=RELEASES, default=RELEASES[-1])
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--active", type=Path, help="publish the checked inventory")
    mode.add_argument("--why", metavar="LINE", help="preview a line containing one ⌶ without publishing")
    mode.add_argument("--check-examples", action="store_true", help="validate literal cursor examples without publishing")
    args = parser.parse_args()
    if args.spec is None and args.active is None and args.why is None and not args.check_examples:
        unittest.main(argv=[__file__])
        return
    if args.spec is None or (args.active is None and args.why is None and not args.check_examples):
        parser.error("provide a spec and --active PATH, --why LINE, or --check-examples")
    try:
        with args.spec.open("rb") as stream:
            text = stream.read(8193).decode("utf-8")
        if args.active is not None:
            refresh_declaration(args.active, text, str(args.spec), args.release)
            return
        if args.check_examples:
            _, count = validate_examples(text, str(args.spec), args.release)
            print(f"{count} cursor examples match validated edits against jj@{args.release}")
            return
        if args.why.count("⌶") != 1:
            raise ValueError("--why needs one ⌶ cursor marker")
        if len(text.encode()) > 8192:
            raise ValueError("generated declaration and examples exceed 8192 bytes")
        declaration, _ = split_cursor_examples(text)
        inventory = checked_inventory(declaration, str(args.spec), args.release)
        binary = shutil.which("nu")
        if binary is None:
            raise ValueError("--why requires nu on PATH (check with nu --version)")
        lines = report(lower_routes(inventory), args.why, NuParser(binary))
        print(f"inventory=jj@{inventory['release']}", *lines, sep="\n")
    except TimeoutExpired:
        parser.exit(2, "Nushell AST validation timed out; no result was produced or inventory published\n")
    except (ValueError, OSError) as error:
        parser.exit(2, f"{error}\n")


if __name__ == "__main__":
    main()
