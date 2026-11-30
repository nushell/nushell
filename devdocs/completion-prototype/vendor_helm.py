"""Offline importer for selected, pinned Helm Cobra/pflag help declarations."""

from copy import deepcopy
from hashlib import sha256
import json
from pathlib import Path
import re
import shutil
from tempfile import TemporaryDirectory
import unittest

from vendor import apply_overlays, normalized_bytes, option_rows, publish
from probe import NuParser, covered_external_args, retained_shapes_match


SAMPLES = Path(__file__).with_name("vendor-helm-releases.json")
# Pin each evidence record independently of the editable JSON. A record
# includes the archive checksum, reported commit, and captured declarations.
RECORD_PINS = {
    "3.14.0": "4cd9e2bf0175b4fefdd010e5264407826f05a574238b47ed1725b26daee2d3c1",
    "3.15.1": "a19c141f6fd71546f98d1f522535cdf795bd1ab9f22a4fcb69b50057c12e5d3d",
}
DECLARATION = re.compile(r'  (?:    |(?P<alias>-[A-Za-z0-9]), )(?P<name>--[a-z0-9-]+)'
                         r'(?: (?P<type>[A-Za-z]+)(?:\[="(?P<default>[A-Za-z0-9-]+)"\])?)?')
OPTIONAL = "optional-attached"
OVERLAYS = ({"key": ["helm", "upgrade", "--dry-run"],
             "expect": ["option", "string", OPTIONAL], "domain": "helm.dry-run"},)


def verified_record(release, manifest=SAMPLES):
    if release not in RECORD_PINS:
        raise ValueError(f"{manifest}: no Helm evidence pin for {release}")
    record = json.loads(manifest.read_text(encoding="utf-8"))["releases"].get(release)
    canonical = json.dumps(record, sort_keys=True, separators=(",", ":")).encode()
    if sha256(canonical).hexdigest() != RECORD_PINS[release]:
        raise ValueError(f"{manifest}: Helm {release} evidence digest mismatch")
    return record


def refresh_release(active, release, manifest=SAMPLES):
    record = verified_record(release, manifest)
    publish(active, import_help(release, record["routes"]))


def import_help(release, samples, overlays=OVERLAYS):
    routes, origins = {}, {}
    for name, declarations in samples.items():
        route = ("helm", name)
        if name not in {"install", "upgrade"} or not declarations:
            raise ValueError(f"unsupported or empty Helm route: {name}")
        spellings, options = set(), []
        origins[route] = f"{name}.help:{declarations[0][0]}"
        for line, text in declarations:
            origin = f"{name}.help:{line}"
            match = DECLARATION.fullmatch(text)
            if match is None:
                raise ValueError(f"{origin}: unsupported pflag declaration")
            alias, flag, shape, default = match.groups()
            aliases = [alias] if alias else []
            if spellings.intersection((flag, *aliases)):
                raise ValueError(f"{origin}: duplicate option or alias {flag}")
            spellings.update((flag, *aliases))
            if default is not None and shape != "string":
                raise ValueError(f"{origin}: unsupported optional value shape {shape}")
            slot = {"name": flag, "aliases": aliases, "type": shape,
                    "domain": "text" if shape is not None else None,
                    "arity": OPTIONAL if default is not None else int(shape is not None)}
            if default is not None:
                slot["bare_value"] = default
            options.append(slot)
            origins[(*route, flag)] = origin
        routes[route] = {"route": route, "options": sorted(options, key=lambda row: row["name"]), "positionals": []}
    apply_overlays(routes, origins, f"Helm {release}", overlays, "helm-overlay", {"helm.dry-run"})
    return {"schema": 1, "vendor": "helm", "dialect": "cobra-pflag-help-excerpt-v1", "release": release,
            "ignored_helpers": [], "routes": [routes[key] for key in sorted(routes)]}


def bind_options(inventory, route, argv):
    """Prove ownership within the excerpt; unknown arity stops classification."""
    options = {spelling: row for key, row in option_rows(inventory).items() if key[:-1] == route
               for spelling in (row["name"], *row["aliases"])}
    bound, waiting, literal = [], None, False
    for index, token in enumerate(argv):
        if waiting is not None:
            bound.append((index, (*route, waiting), "value", token))
            waiting = None
        elif not literal and token == "--":
            literal = True
            bound.append((index, route, "delimiter", token))
        elif literal or not token.startswith("-") or token == "-":
            bound.append((index, route, "positional", token))
        else:
            spelling, equals, operand = token.partition("=")
            row = options.get(spelling)
            if row is None or (equals and row["arity"] == 0):
                bound.append((index, route, "opaque", token))
                break
            key = (*route, row["name"])
            bound.append((index, key, "option", token))
            if equals:
                bound.append((index, key, "value", operand))
            elif row["arity"] == 1:
                waiting = row["name"]
    if waiting is not None:
        bound.append((len(argv), (*route, waiting), "missing-value", ""))
    return tuple(bound)


def complete_dry_run(nu, inventory, source, point):
    """Exercise the imported optional-attached value slot through real Nu spans."""
    nodes = nu.ast(source)
    if not nodes or nodes[0]["shape"] != "shape_external" or nodes[0]["content"] != "helm":
        return ()
    args = []
    for node in nodes[1:]:
        if node["shape"] != "shape_externalarg":
            break
        args.append(node)
    if len(args) < 2:
        return ()
    route = ("helm", args[0]["content"])
    slot = (*route, "--dry-run")
    if option_rows(inventory).get(slot, {}).get("domain") != "helm.dry-run":
        return ()
    raw = source.encode()
    tail = 1 + len(args)
    if not covered_external_args(raw, nodes, 0, tail):
        return ()
    words = []
    for node in args[1:]:
        span = node["span"]
        word = raw[span["start"]:span["end"]].decode()
        if not re.fullmatch(r"[A-Za-z0-9_.=/-]+", word):
            return ()
        words.append(word)
    bindings = bind_options(inventory, route, words)
    if any(row[2] in {"opaque", "missing-value"} for row in bindings):
        return ()
    for index, key, role, _ in bindings:
        if key != slot or role != "value" or not words[index].startswith("--dry-run="):
            continue
        node = args[index + 1]
        start = node["span"]["start"] + len("--dry-run=")
        end = node["span"]["end"]
        if not start <= point <= end:
            continue
        prefix = raw[start:point].decode()
        edits = []
        for value in ("client", "server"):
            if not value.startswith(prefix):
                continue
            edited = (raw[:start] + value.encode() + raw[end:]).decode()
            post_words = [*words[:index], "--dry-run=" + value, *words[index + 1:]]
            post_bindings = bind_options(inventory, route, post_words)
            retained_roles = [row[:3] for row in bindings] == [row[:3] for row in post_bindings]
            if not retained_roles:
                continue
            post = nu.ast(edited)
            active = index + 2
            if (retained_shapes_match(nodes, post, active, len(value.encode()) - (end - start))
                    and post[active]["content"] == post_words[index]
                    and covered_external_args(edited.encode(), post, 0, tail)):
                edits.append(edited)
        return tuple(edits)
    return ()


class HelmTests(unittest.TestCase):
    def setUp(self):
        self.source = json.loads(SAMPLES.read_text())["releases"]
        self.old, self.new = "3.14.0", "3.15.1"

    def import_release(self, release):
        return import_help(release, verified_record(release)["routes"])

    def test_tampered_archive_pin_or_declarations_cannot_publish(self):
        with TemporaryDirectory() as directory:
            active = Path(directory) / "active.json"
            manifest = Path(directory) / SAMPLES.name
            refresh_release(active, self.old)
            original = active.read_bytes()
            for field in ("archive_sha256", "reported_commit", "routes"):
                with self.subTest(field=field):
                    changed = deepcopy(self.source)
                    record = changed[self.new]
                    if field == "routes":
                        record[field]["upgrade"][0][1] = "      --different"
                    else:
                        original_value = record[field]
                        record[field] = ("1" if original_value[0] == "0" else "0") + original_value[1:]
                    manifest.write_text(json.dumps({"releases": changed}), encoding="utf-8")
                    with self.assertRaisesRegex(ValueError, "Helm 3.15.1 evidence digest mismatch"):
                        refresh_release(active, self.new, manifest)
                    self.assertEqual(active.read_bytes(), original)
            refresh_release(active, self.new)
            self.assertEqual(active.read_bytes(), normalized_bytes(self.import_release(self.new)))

    def test_cross_release_diff_and_route_scoped_optional_value(self):
        old, new = map(option_rows, map(self.import_release, (self.old, self.new)))
        self.assertEqual(set(new) - set(old), {("helm", route, "--hide-secret") for route in ("install", "upgrade")})
        self.assertEqual(set(old) - set(new), set())
        self.assertTrue(all(old[key] == new[key] for key in old))
        for route in ("install", "upgrade"):
            self.assertEqual(new["helm", route, "--hide-secret"]["arity"], 0)
            dry_run = new["helm", route, "--dry-run"]
            self.assertEqual((dry_run["arity"], dry_run["bare_value"]), (OPTIONAL, "client"))
            self.assertEqual(dry_run["domain"], "helm.dry-run" if route == "upgrade" else "text")

    def test_optional_attached_does_not_consume_a_following_positional_or_switch(self):
        inventory = self.import_release(self.new)
        route = ("helm", "upgrade")
        self.assertEqual(bind_options(inventory, route, ["--dry-run", "server", "--hide-secret", "-f", "values.yaml"]), (
            (0, (*route, "--dry-run"), "option", "--dry-run"), (1, route, "positional", "server"),
            (2, (*route, "--hide-secret"), "option", "--hide-secret"),
            (3, (*route, "--values"), "option", "-f"), (4, (*route, "--values"), "value", "values.yaml")))
        self.assertEqual(bind_options(inventory, route, ["--dry-run=server"])[1],
                         (0, (*route, "--dry-run"), "value", "server"))
        self.assertEqual(bind_options(self.import_release(self.old), route, ["--hide-secret", "--dry-run"]),
                         ((0, route, "opaque", "--hide-secret"),))

    def test_atomic_refresh_rejects_arity_drift_and_rolls_back_exactly(self):
        old, new = map(self.import_release, (self.old, self.new))
        with TemporaryDirectory() as directory:
            active = Path(directory) / "active.json"
            publish(active, old)
            original = active.read_bytes()
            publish(active, new)
            self.assertEqual(active.read_bytes(), normalized_bytes(new))
            changed = deepcopy(self.source[self.new]["routes"])
            changed["upgrade"][1] = [52, "      --dry-run string"]
            with self.assertRaisesRegex(ValueError, r"optional-attached.*found.*string.*1.*upgrade.help:52"):
                publish(active, import_help(self.new, changed))
            self.assertEqual(active.read_bytes(), normalized_bytes(new))
            publish(active, old)
            self.assertEqual(active.read_bytes(), original)

    def test_imported_overlay_edits_only_an_attached_value(self):
        nu = shutil.which("nu")
        self.assertIsNotNone(nu, "Nushell AST oracle is required")
        source = "^helm upgrade demo ./chart --dry-run=se⌶ --hide-secret | lines"
        install = source.replace("upgrade", "install")
        separate = source.replace("--dry-run=", "--dry-run ")
        edited = source.replace("se⌶", "server")
        shapes = NuParser(nu).ast_lines(line.replace("⌶", "") for line in (source, install, separate, edited))

        class Oracle:
            ast = staticmethod(shapes.__getitem__)

        def ask(release, line, parser=Oracle()):
            left, right = line.split("⌶")
            return complete_dry_run(parser, self.import_release(release), left + right, len(left.encode()))

        self.assertEqual(ask(self.new, source), (edited,))
        self.assertEqual(ask(self.old, source), ())
        self.assertEqual(ask(self.new, install), ())
        self.assertEqual(ask(self.new, separate), ())

        class MovedPipeline(Oracle):
            def ast(self, text):
                nodes = super().ast(text)
                if text != edited:
                    return nodes
                return [*nodes[:-1], {**nodes[-1], "span": {k: v + 1 for k, v in nodes[-1]["span"].items()}}]

        self.assertEqual(ask(self.new, source, MovedPipeline()), ())


if __name__ == "__main__":
    unittest.main(verbosity=2)
