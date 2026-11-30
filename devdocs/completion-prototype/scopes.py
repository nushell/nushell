"""Typed, priority-bounded name resolution with an independent SQLite oracle."""

from dataclasses import dataclass
import re
import shutil
import sqlite3
import unittest

from probe import NuParser, covered_external_args, retained_shapes_match


@dataclass(frozen=True)
class Definition:
    kind: str
    name: str
    relation: str
    declaration: tuple[int, int]


@dataclass(frozen=True)
class Scope:
    definitions: tuple[Definition, ...]
    closed: bool = True


@dataclass(frozen=True)
class Visibility:
    source: str
    target: str
    kind: str
    priority: int  # Lower values win; equal priorities are one tier.


def visible_levels(scopes, edges, source, kind):
    """Read direct, typed visibility edges; never infer transitive visibility."""
    tiers = {}
    for edge in edges:
        if (edge.source, edge.kind) == (source, kind):
            tiers.setdefault(edge.priority, set()).add(edge.target)
    levels = []
    for _, targets in sorted(tiers.items()):
        group = tuple(scopes.get(target, Scope((), False)) for target in sorted(targets))
        definitions = {item for scope in group for item in scope.definitions if item.kind == kind}
        levels.append(Scope(tuple(sorted(definitions, key=lambda item: (item.declaration, item.relation, item.name))),
                            all(scope.closed for scope in group)))
    return tuple(levels)


def resolve(levels, kind, name):
    """Levels are in declared priority order. Ties never use source order."""
    for scope in levels:
        if not scope.closed:
            return "unknown", ()
        hits = tuple(item for item in scope.definitions if item.kind == kind and item.name == name)
        if hits:
            return ("proved" if len(hits) == 1 else "ambiguous"), hits
    return "absent", ()


IDENT = r"[a-z][a-z0-9_]*"
QUERY = re.compile(rf"SELECT \(SELECT (?P<column>{IDENT}) FROM (?P<inner>{IDENT})"
                   rf"(?: CROSS JOIN (?P<peer>{IDENT}))?\) FROM (?P<outer>{IDENT})")
INVENTORY = {"inner_data": ("code",), "peer_data": ("code",), "outer_data": ("code", "color")}


def recognize(query):
    """Projection of one correlated scalar SELECT, not a general SQL parser."""
    match = QUERY.fullmatch(query)
    if match is None:
        return None

    def scope(groups):
        relations = tuple((match[group], match.span(group)) for group in groups if match[group])
        result = tuple(Definition("column", column, relation, span) for relation, span in relations
                       for column in INVENTORY.get(relation, ()))
        return Scope(result, all(relation in INVENTORY for relation, _ in relations))

    scopes = {group: scope((group,)) for group in ("inner", "peer", "outer") if match[group]}
    edges = tuple(Visibility("scalar-select", group, "column", int(group == "outer")) for group in scopes)
    return match, visible_levels(scopes, edges, "scalar-select", "column")


def offer(nu, source, point):
    nodes = nu.ast(source)
    if [(n["shape"], n["content"]) for n in nodes[:2]] != [
        ("shape_external", "sqlite3"), ("shape_externalarg", ":memory:")
    ] or len(nodes) < 3 or nodes[2]["shape"] != "shape_externalarg":
        return (), ()
    raw, span = source.encode(), nodes[2]["span"]
    if not covered_external_args(raw, nodes, 0, 3):
        return (), ()
    first, last = span["start"] + 1, span["end"] - 1
    query = raw[first:last].decode()
    if raw[first - 1:first] != b"'" or raw[last:last + 1] != b"'" or not (recognized := recognize(query)):
        return (), ()
    match, scopes = recognized
    lo, hi = match.span("column")
    if not first + lo <= point <= first + hi:
        return (), ()
    prefix = raw[first + lo:point].decode()
    names = sorted({item.name for scope in scopes for item in scope.definitions if item.name.startswith(prefix)})
    edits, trace = [], []
    for name in names:
        state, hits = resolve(scopes, "column", name)
        witnesses = tuple((item.relation, tuple(first + index for index in item.declaration)) for item in hits)
        if state != "proved":
            trace.append((name, state, witnesses))
            continue
        proposed = query[:lo] + name + query[hi:]
        edited = (raw[:first + lo] + name.encode() + raw[first + hi:]).decode()
        delta = len(name) - (hi - lo)
        post = nu.ast(edited)
        if (not retained_shapes_match(nodes, post, 2, delta)
                or post[2]["content"] != "'" + proposed + "'"
                or not covered_external_args(edited.encode(), post, 0, 3)):
            trace.append((name, "outer-reparse-rejected", witnesses))
            continue
        post_query = edited.encode()[first:last + delta].decode()
        replay = recognize(post_query)
        if replay is None or replay[0]["column"] != name:
            trace.append((name, "sql-reparse-rejected", witnesses))
            continue
        translated = tuple(Definition(item.kind, item.name, item.relation,
                                      tuple(index + delta for index in item.declaration)) for item in hits)
        if resolve(replay[1], "column", name) == ("proved", translated):
            edits.append(edited)
            trace.append((name, "proved", witnesses))
        else:
            trace.append((name, "binding-changed", witnesses))
    return tuple(edits), tuple(trace)


class ScopedResolution(unittest.TestCase):
    def test_typed_edge_priority_is_not_import_order(self):
        local = Definition("column", "code", "inner_data", (17, 27))
        outer = Definition("column", "code", "outer_data", (35, 45))
        scopes = {"local": Scope((local,)), "outer": Scope((outer,))}
        edges = (Visibility("site", "outer", "column", 10), Visibility("site", "local", "column", 0),
                 Visibility("site", "unindexed", "relation", 0), Visibility("local", "unindexed", "column", 0))

        def lookup(edges):
            return resolve(visible_levels(scopes, edges, "site", "column"), "column", "code")

        self.assertEqual(lookup(edges), ("proved", (local,)))
        self.assertEqual(lookup(reversed(edges)), ("proved", (local,)))
        self.assertEqual(lookup((*edges, Visibility("site", "outer", "column", 0))), ("ambiguous", (local, outer)))
        self.assertEqual(lookup((*edges, Visibility("site", "unindexed", "column", 0))), ("unknown", ()))

    def test_nearest_closed_scope_wins_and_incomplete_scope_does_not_delegate(self):
        inner = Definition("column", "code", "inner_data", (17, 27))
        outer = Definition("column", "code", "outer_data", (35, 45))
        self.assertEqual(resolve((Scope((inner,)), Scope((outer,))), "column", "code"), ("proved", (inner,)))
        self.assertEqual(resolve((Scope((), False), Scope((outer,))), "column", "code"), ("unknown", ()))
        self.assertEqual(resolve((Scope((outer, inner)),), "column", "code")[0], "ambiguous")
        self.assertEqual(resolve((Scope((outer, inner)),), "relation", "code"), ("absent", ()))

    def test_sqlite_confirms_shadowing_and_ambiguity_through_nu_ast(self):
        nu = shutil.which("nu")
        self.assertIsNotNone(nu, "Nushell AST oracle is required")
        sources = tuple(f"^sqlite3 :memory: 'SELECT (SELECT co FROM inner_data{join}) FROM outer_data' | lines"
                        for join in ("", " CROSS JOIN peer_data"))
        shapes = NuParser(nu).ast_lines((
            *sources, sources[0].replace("co FROM", "code FROM"),
            *(source.replace("co FROM", "color FROM") for source in sources),
        ))

        class Oracle:
            ast = staticmethod(shapes.__getitem__)

        parser = Oracle()
        db = sqlite3.connect(":memory:")
        self.addCleanup(db.close)
        db.executescript("CREATE TABLE outer_data(code, color); INSERT INTO outer_data VALUES (1, 'blue');"
                         "CREATE TABLE inner_data(code); INSERT INTO inner_data VALUES (2);"
                         "CREATE TABLE peer_data(code); INSERT INTO peer_data VALUES (3);")
        for source in sources:
            sql = source.split("'")[1]
            join = " CROSS JOIN " in sql
            point = source.index("co FROM") + 2
            edits, trace = offer(parser, source, point)
            self.assertEqual(trace[0][1], "ambiguous" if join else "proved")
            self.assertEqual([r for r, _ in trace[0][2]], ["inner_data", "peer_data"] if join else ["inner_data"])
            for _, _, witnesses in trace:
                self.assertTrue(all(source[a:b] == name for name, (a, b) in witnesses))
            self.assertEqual(tuple(db.execute(edit.split("'")[1]).fetchone()[0] for edit in edits),
                             ("blue",) if join else (2, "blue"))
            if join:
                with self.assertRaisesRegex(sqlite3.OperationalError, "ambiguous column name"):
                    db.execute(sql.replace("co FROM", "code FROM"))

        class ShiftedSuffix(Oracle):
            def ast(self, source):
                nodes = super().ast(source)
                if source in sources:
                    return nodes
                moved = {**nodes[-1], "span": {key: value + 1 for key, value in nodes[-1]["span"].items()}}
                return [*nodes[:-1], moved]

        source = sources[0]
        edits, trace = offer(ShiftedSuffix(), source, source.index("co FROM") + 2)
        self.assertEqual(edits, ())
        self.assertEqual([state for _, state, _ in trace], ["outer-reparse-rejected"] * 2)
        for _, _, witnesses in trace:
            self.assertTrue(all(source[a:b] == name for name, (a, b) in witnesses))

        class MissingSpread(Oracle):
            def ast(self, _):
                before = shapes[source]
                shifted = [{**node, "span": {key: value + len(" ...$args")
                                              for key, value in node["span"].items()}}
                           for node in before[3:]]
                return [*before[:3], *shifted]

        # A flattened AST may omit unknown argv; it must not justify an edit.
        unaccounted = source.replace(" | lines", " ...$args | lines")
        self.assertEqual(offer(MissingSpread(), unaccounted, source.index("co FROM") + 2), ((), ()))


if __name__ == "__main__":
    unittest.main(verbosity=2)
