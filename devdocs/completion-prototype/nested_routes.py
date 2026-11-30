"""Project a bounded static shell fragment into the ordinary option-value router."""

from __future__ import annotations

from dataclasses import dataclass
import re
import shlex
import shutil
import unittest

from author import attached_values, inspect_registration, load_family, report, routed_site
from grammar import compile_grammar
from probe import NuParser, retained_shapes_match
from quote_lens import FIXTURE_WORLD, resolve_world, unpack
from registration import GrammarDomain
from request import Inbox


# Identity-mapped fragment. Shell quotes are allowed around static arguments.
# Shell expansions, separators, escapes and redirects need different witnesses.
SCRIPT = re.compile(r"[A-Za-z0-9_.-]+(?: (?:[A-Za-z0-9_.=-]+|'[A-Za-z0-9_.()=*\[\]{}-]+'))+")


@dataclass(frozen=True)
class NestedEdit:
    slot: tuple[str, ...]
    edited: str
    cursor: int


@dataclass(frozen=True)
class Catalog:
    registrations: tuple
    inventories: dict | None = None


@dataclass(frozen=True)
class ProjectionResult:
    status: str
    edits: tuple[NestedEdit, ...] = ()
    trace: tuple[str, ...] = ()


def ssh_value_edits(nu, source, point, worlds, catalogs):
    """A trusted host mounts registrations per admitted world. Packs supply no grants."""
    raw = source.encode()
    if len(raw) > 4096 or not source.startswith("^ssh "):
        return ProjectionResult("unowned")
    outer = nu.ast(source)
    if not outer or (outer[0]["shape"], outer[0]["content"]) != ("shape_external", "ssh"):
        return ProjectionResult("unowned")
    args = unpack(outer, raw)
    if args is None or len(args) != 2:
        return ProjectionResult("owned-opaque", trace=("unsupported SSH arguments",))
    (destination, _, _), (atom, start, end) = args
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*", destination):
        return ProjectionResult("owned-opaque", trace=("unsupported destination",))
    if not (atom.startswith('"') and atom.endswith('"') and start < point < end):
        return ProjectionResult("owned-opaque", trace=("unsupported SSH envelope",))
    body = atom[1:-1]
    if len(body) > 1024 or not SCRIPT.fullmatch(body):
        return ProjectionResult("owned-opaque", trace=("unproved shell fragment",))
    world, status = resolve_world(worlds, destination)
    if world is None:
        return ProjectionResult("owned-opaque", trace=(status,))
    catalog = catalogs.get(world)
    if catalog is None:
        return ProjectionResult("owned-opaque", trace=("missing world catalog",))
    child = "^" + body
    child_point = point - start  # Swap the ASCII opening quote for the virtual caret.
    shapes = nu.ast(child)
    spec, dispatch = routed_site(catalog.registrations, child, child_point, nu, (), shapes=shapes)
    if spec is None:
        return ProjectionResult("owned-opaque", trace=("no registered child route", *dispatch))
    child_edits = []
    diagnostics = attached_values(spec, child, child_point, nu, edits=child_edits, shapes=shapes,
                                  inventories=catalog.inventories)
    trace = [f"child span origin=root byte {start}; opening quote projects to virtual caret"]
    trace.extend(f"child {line}" for line in diagnostics if not line.startswith("offer="))
    edits = []
    old_argv = shlex.split(body)
    for slot, replacement, child_cursor in child_edits:
        new_body = replacement[1:]
        if not SCRIPT.fullmatch(new_body):
            trace.append(f"lift refused {'/'.join(slot)}: unsupported shell bytes")
            continue
        new_argv = shlex.split(new_body)
        if len(old_argv) != len(new_argv) or sum(a != b for a, b in zip(old_argv, new_argv)) > 1:
            trace.append(f"lift refused {'/'.join(slot)}: retained shell argv changed")
            continue
        edited = (raw[:start + 1] + new_body.encode() + raw[end - 1:]).decode()
        post = nu.ast(edited)
        if not retained_shapes_match(outer, post, 2, len(new_body) - len(body)):
            trace.append(f"lift refused {'/'.join(slot)}: retained outer AST changed")
            continue
        post_args = unpack(post, edited.encode())
        if not post_args or [arg[0] for arg in post_args] != [destination, '"' + new_body + '"']:
            trace.append(f"lift refused {'/'.join(slot)}: outer argv did not round-trip")
            continue
        edits.append(NestedEdit(slot, edited, start + child_cursor))
    if edits:
        return ProjectionResult("owned", tuple(edits), tuple(trace))
    return ProjectionResult("owned-no-edit", trace=tuple(trace))


class NestedRoutes(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not (nu := shutil.which("nu")):
            raise RuntimeError("nested edit checks require nu on PATH")
        cls.nu = NuParser(nu)
        grammar = compile_grammar('''syntax history.revset over chars {
root = "ancestors" "(" bookmark ")"
bookmark = ref:("stable" | "staging")
}''')
        cls.specs = load_family('''export complete [jj diff] [--from: history.revset --to: text]
export complete [hg log] [--rev(-r): history.revset --limit: text]''',
                                grammars={"history.revset": GrammarDomain(grammar, "bookmark.ref")})

    def project(self, marked, worlds=None):
        source = marked.replace("⌶", "")
        point = len(marked.split("⌶", 1)[0].encode())
        return ssh_value_edits(self.nu, source, point,
                               {"web": FIXTURE_WORLD} if worlds is None else worlds,
                               {FIXTURE_WORLD: Catalog(self.specs)})

    def test_two_registered_commands_use_the_same_host_projection(self):
        for command, slot in [
            ("jj diff --from 'ancestors(sta⌶junk)' --to stable", ("jj", "diff", "--from")),
            ("hg log -r 'ancestors(sta⌶junk)' --limit 3", ("hg", "log", "--rev")),
        ]:
            with self.subTest(slot=slot):
                marked = f'^ssh web "{command}" | ^local café'
                result = self.project(marked)
                self.assertEqual(result.status, "owned")
                expected = []
                for candidate in ("stable", "staging"):
                    edited = marked.replace("sta⌶junk", candidate)
                    cursor = len(edited[:edited.index(candidate) + len(candidate)].encode())
                    expected.append(NestedEdit(slot, edited, cursor))
                self.assertCountEqual(result.edits, expected)

    def test_no_child_query_for_unresolved_world_or_opaque_shell(self):
        sample = '''^ssh web "hg log -r 'ancestors(sta⌶)' --limit 3"'''
        self.assertEqual(self.project(sample, {}), ProjectionResult("owned-opaque", trace=("unresolved-world",)))
        self.assertEqual(self.project(sample.replace(" --limit 3", " $(runtime)")),
                         ProjectionResult("owned-opaque", trace=("unproved shell fragment",)))

    def test_offer_requires_the_same_request_and_a_fresh_projection_on_accept(self):
        marked = '''^ssh web "hg log -r 'ancestors(stab⌶)' --limit 3"'''
        inbox = Inbox()

        def revalidate(edit):
            return edit if edit in self.project(marked).edits else None

        inbox.start(1, 1, FIXTURE_WORLD)
        deliver = inbox.dispatch(lambda edit, _: revalidate(edit))
        self.assertTrue(deliver(self.project(marked).edits[0]))
        self.assertEqual(inbox.receive_one(), "current")
        offer, = inbox.offers()
        accepted = inbox.accept(offer, 1, 1, FIXTURE_WORLD, revalidate)
        self.assertIsNotNone(accepted)
        self.assertIn("ancestors(stable)", accepted.edited)

        def catalog_withdrawn(edit):
            return edit if edit in self.project(marked, {}).edits else None

        self.assertIsNone(inbox.accept(offer, 1, 1, FIXTURE_WORLD, catalog_withdrawn))
        inbox.start(2, 1, FIXTURE_WORLD)
        self.assertIsNone(inbox.accept(offer, 2, 1, FIXTURE_WORLD, revalidate))

    def test_suffix_selected_lookup_constrains_a_grammar_locally_and_in_ssh(self):
        grammar = compile_grammar('''syntax kube.jsonpath over chars {
root = "jsonpath={.items[*].spec." property "}"
property = field:ascii-identifier
}''')
        spec = load_family('''export complete [kubectl get] [
  kind: text --context: text
  --output(-o): lookup kube.properties [context: --context kind: kind] within kube.jsonpath
]''', grammars={"kube.jsonpath": GrammarDomain(grammar, "property.field", dotted_words=False)})
        self.assertEqual(inspect_registration(spec)["bindings"][-1]["domain"]["within"],
                         {"grammar": "kube.jsonpath", "capture": "property.field"})
        inventory = {"kube.properties": {"revision": "fixture-1", "keys": ["context", "kind"],
                     "rows": {("demo", "shirts"): ("replicas", "replication-policy"),
                              ("qa", "shirts"): ("replacement",)}}}
        body = "kubectl get shirts -o 'jsonpath={.items[*].spec.repl⌶ace}' --context demo"
        local = report(spec, "^" + body + " | lines", self.nu, inventories=inventory)
        self.assertIn("context=demo@", local[1])
        local_edited = "^" + body.replace("repl⌶ace", "replicas") + " | lines"
        self.assertEqual(local[2:], [f"offer=replicas edited={local_edited!r}"])

        def nested(context):
            marked = f'^ssh web "{body.replace("demo", context)}" | lines'
            point = len(marked.split("⌶")[0].encode())
            return marked, ssh_value_edits(self.nu, marked.replace("⌶", ""), point,
                                           {"web": FIXTURE_WORLD}, {FIXTURE_WORLD: Catalog((spec,), inventory)})

        for context, name in (("demo", "replicas"), ("qa", "replacement")):
            marked, result = nested(context)
            self.assertEqual(result.status, "owned")
            self.assertIn(f"context={context}@", "\n".join(result.trace))
            edited = marked.replace("repl⌶ace", name)
            cursor = len(edited[:edited.index(name) + len(name)].encode())
            self.assertEqual(result.edits, (NestedEdit(("kubectl", "get", "--output"), edited, cursor),))
        _, foreign = nested("foreign")
        self.assertFalse(foreign.edits)
        self.assertEqual(foreign.status, "owned-no-edit")
        self.assertIn("child owned-opaque relation=kube.properties reason=unindexed-key", foreign.trace)


if __name__ == "__main__":
    unittest.main(verbosity=2)
