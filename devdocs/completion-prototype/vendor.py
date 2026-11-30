#!/usr/bin/env python3
"""Offline JJ 0.45/0.46 signature importer and release diff.

See vendor-jj-releases.json for the digest-verified upstream release archives.
The bundled gzip files contain unmodified stdout. The 0.46 help fixture is a separate
view captured with `LC_ALL=C COLUMNS=100 NO_COLOR=1 jj --color never ROUTE -h`.
Build, refresh and check never run JJ or source Nushell code.
"""

import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
import re
import sys
import tempfile

HERE = Path(__file__).resolve().parent
MANIFEST = HERE / "vendor-jj-releases.json"
OVERLAYS = HERE / "vendor-jj-overlays.json"
NEW_OVERLAYS = HERE / "vendor-jj-0.46.0-overlays.json"
HELP = HERE / "vendor-jj-0.46.0-help.json"
RELEASES = ("0.45.0", "0.46.0")
MAX_SOURCE = 512 * 1024
ROUTE = re.compile(r'  export extern (jj|"jj(?: [a-z0-9-]+)+") \[')
HELPER = re.compile(r'  def "([^"]+)" \[\] \{')
SLOT = re.compile(
    r'    (?:(?P<option>--?[a-zA-Z0-9-]+)(?:\((?P<alias>-[a-zA-Z0-9])\))?'
    r'|(?P<repeat>\.\.\.)?(?P<pos>[a-zA-Z0-9_]+)(?P<optional>\?)?)'
    r'(?:: (?P<type>string|path|directory)(?:@"(?P<helper>[^"]+)")?)?'
    r' *(?:# (?P<description>.*))?'
)
DOMAIN = {"string": "text", "path": "path", "directory": "directory"}
OVERLAY_DOMAINS = {"jj.revset", "jj.sparse-patterns"}


def load_source(path):
    open_source = gzip.open if path.suffix == ".gz" else Path.open
    with open_source(path, "rb") as stream:
        data = stream.read(MAX_SOURCE + 1)
    if len(data) > MAX_SOURCE:
        raise ValueError(f"{path}: signature input exceeds {MAX_SOURCE} bytes")
    return data.decode("utf-8")


def pinned_source(release):
    pin = json.loads(MANIFEST.read_text())["releases"][release]
    path = HERE / pin["fixture"]
    source = load_source(path)
    digest = hashlib.sha256(source.encode()).hexdigest()
    if digest != pin["stdout_sha256"]:
        raise ValueError(f"{path}: JJ {release} stdout digest mismatch: {digest}")
    return source, path.name


def normalized_bytes(inventory):
    return (json.dumps(inventory, ensure_ascii=False, indent=2, sort_keys=True) + "\n").encode()


def import_signatures(source, origin, overlays=(), overlay_origin="overlay", *, release=None):
    """Stage a new registry. Origins are side data so reorder preserves canonical bytes."""
    routes, helpers, references, origins = {}, set(), set(), {}
    lines = iter(enumerate(source.splitlines(), 1))
    description = None

    def fail(line, message):
        raise ValueError(f"{origin}:{line}: {message}")

    if next(lines, None) != (1, "module completions {"):
        fail(1, "expected the JJ completion module")
    for line, text in lines:
        if not text:
            description = None
            continue
        if text == "}":
            break
        if text.startswith("  # "):
            description = text[4:]
            continue
        helper = HELPER.fullmatch(text)
        if helper:
            name = helper[1]
            if name in helpers:
                fail(line, f"duplicate helper {name}")
            helpers.add(name)
            # Inert opaque evidence. The pinned generator indents body lines by four.
            for body_line, body in lines:
                if body == "  }":
                    break
                if not body.startswith("    "):
                    fail(body_line, "unexpected helper body")
            else:
                fail(line, f"unterminated helper {name}")
            description = None
            continue

        header = ROUTE.fullmatch(text)
        if not header:
            fail(line, "unsupported line in generated module")
        route = tuple(header[1].strip('"').split())
        if route in routes:
            fail(line, f"duplicate route {' '.join(route)}")
        entry = {"route": route, "options": [], "positionals": []}
        if description is not None:
            entry["description"] = description
        routes[route] = entry
        origins[route] = line
        description = None
        spellings, positions = set(), set()
        for slot_line, slot_text in lines:
            if slot_text == "  ]":
                break
            match = SLOT.fullmatch(slot_text)
            if not match:
                fail(slot_line, "unsupported signature row")
            row = match.groupdict()
            shape, alias, helper = row["type"], row["alias"], row["helper"]
            name = row["option"] or row["pos"]
            option = row["option"] is not None
            slot = {"name": name, "type": shape, "domain": DOMAIN.get(shape)}
            if row["description"]:
                slot["description"] = row["description"]
            if helper:
                references.add(helper)
                slot.update(domain="text", opaque_helper=helper)
            if option:
                for spelling in [name, alias] if alias else [name]:
                    if spelling in spellings:
                        fail(slot_line, f"duplicate spelling {spelling} on {' '.join(route)}")
                    spellings.add(spelling)
                slot.update(arity=int(shape is not None), aliases=[alias] if alias else [])
                entry["options"].append(slot)
            else:
                if not shape or name in positions:
                    fail(slot_line, f"untyped or duplicate positional {name}")
                positions.add(name)
                slot.update(optional=bool(row["optional"]), rest=bool(row["repeat"]))
                entry["positionals"].append(slot)
            origins[route + (name,)] = slot_line
        else:
            fail(line, f"unterminated signature {' '.join(route)}")
        entry["options"].sort(key=lambda slot: slot["name"])
    else:
        fail(1, "unterminated module")
    if [text for _, text in lines if text] != ["export use completions *"]:
        fail(1, "unexpected module tail")
    if references - helpers:
        fail(1, f"undeclared helpers: {', '.join(sorted(references - helpers))}")
    if ("jj",) not in routes:
        fail(1, "missing root signature")

    apply_overlays(routes, origins, origin, overlays, overlay_origin, OVERLAY_DOMAINS)
    inventory = {
        "schema": 1,
        "vendor": "jj",
        "dialect": "jj-nushell-signature-v1",
        "ignored_helpers": sorted(helpers),
        "routes": [routes[route] for route in sorted(routes)],
    }
    if release is not None:
        inventory["release"] = release
    return inventory


def apply_overlays(routes, origins, origin, overlays, overlay_origin, domains):
    """Patch a staged canonical inventory after checking exact slot shapes."""
    applied = {}
    for index, patch in enumerate(overlays, 1):
        key = tuple(patch["key"])
        route, name = key[:-1], key[-1]
        label = " ".join(key)
        location = patch.get("source_line", f"row {index}")
        at = f"{overlay_origin}:{location} [{label}]"
        entry = routes.get(route, {})
        slot = next((row for row in entry.get("options", ()) if row["name"] == name), None)
        base = f"{origin}:{origins.get(key, origins.get(route, 1))}"
        actual = ["option", slot["type"], slot["arity"]] if slot is not None else None
        if key in applied:
            raise ValueError(f"{at}: duplicate overlay; first at {applied[key]}; base {base}")
        if actual != patch["expect"] or slot is None or slot["arity"] == 0:
            observed = "missing canonical option" if actual is None else repr(actual)
            anchor = "route" if route in routes else "module"
            site = f"base {base}" if slot is not None else f"base {anchor} at {base}"
            hint = "Remove the patch for this release or select a release-specific overlay."
            raise ValueError(f"{at}: expected {patch['expect']!r}; found {observed}; {site}. {hint}")
        if patch["domain"] not in domains:
            raise ValueError(f"{at}: unknown prototype domain {patch['domain']!r}")
        slot["domain"] = patch["domain"]
        applied[key] = at


def refresh(active, source, origin, overlays, overlay_origin=OVERLAYS.name, *, release=None):
    """Validate and serialize before switching the on-disk snapshot."""
    publish(active, import_signatures(source, origin, overlays, overlay_origin, release=release))


def publish(active, inventory):
    """Replace the active snapshot only after the importer and overlays succeed."""
    staged = normalized_bytes(inventory)
    with tempfile.NamedTemporaryFile(dir=active.parent, delete=False) as temporary:
        pending = Path(temporary.name)
        try:
            temporary.write(staged)
            temporary.close()
            os.replace(pending, active)
        finally:
            pending.unlink(missing_ok=True)


def independent_help(inventory):
    """Cross-check every printed option and short alias on the bundled help routes."""
    samples = json.loads(HELP.read_text())
    routes = {" ".join(entry["route"][1:]): entry for entry in inventory["routes"]}
    option_row = re.compile(r"^ {2}(?:-([A-Za-z0-9]), | {4})?(--[a-z0-9-]+)(?: <([^>]+)>)?(?:  |$)")
    long_alias = re.compile(r"\[alias: (--[a-z0-9-]+)\]")
    positional = re.compile(r"^ {2}(?:<[^>\n]+>|\[[^\]\n]+\])(\.\.\.)?  ", re.M)
    checked = 0
    for route, help_text in samples.items():
        entry = routes[route]
        options = {slot["name"]: slot for slot in entry["options"]}
        for line in help_text.splitlines():
            match = option_row.match(line)
            if not match:
                continue
            short, name, value = match.groups()
            slot = options[name]
            assert slot["arity"] == int(value is not None), (route, name)
            assert slot["aliases"] == (["-" + short] if short else []), (route, name)
            if alias := long_alias.search(line):
                assert options[alias[1]]["arity"] == slot["arity"], (route, alias[1])
            checked += 1
        printed_positions = [bool(match[1]) for match in positional.finditer(help_text)]
        assert printed_positions == [slot["rest"] for slot in entry["positionals"]], route
    root_commands = samples[""].split("\nCommands:\n", 1)[1].split("\n\n", 1)[0]
    for line in root_commands.splitlines():
        assert line.split()[0] in routes, line
    return len(samples), checked, len(root_commands.splitlines())


def option_rows(inventory):
    return {(*entry["route"], slot["name"]): slot
            for entry in inventory["routes"] for slot in entry["options"]}


def release_diff(old, new):
    """Report semantic-key changes. A new route's rows are counted under the route."""
    before, after = ({tuple(entry["route"]): entry for entry in inv["routes"]}
                     for inv in (old, new))
    a, b = map(option_rows, (old, new))
    added_routes, removed_routes = after.keys() - before.keys(), before.keys() - after.keys()
    added, removed = b.keys() - a.keys(), a.keys() - b.keys()
    shapes = {key for key in a.keys() & b.keys()
              if (a[key]["type"], a[key]["arity"]) != (b[key]["type"], b[key]["arity"])}
    lines = [
        f'JJ {old["release"]} → {new["release"]}',
        f"Routes: {len(before)} → {len(after)} (+{len(added_routes)}, -{len(removed_routes)})",
        f"Option rows: {len(a)} → {len(b)} (+{len(added)}, -{len(removed)}, "
        f"{len(shapes)} arity/type changes)",
    ]
    for marker, keys, entries in (("+", added_routes, after), ("-", removed_routes, before)):
        for route in sorted(keys):
            entry = entries[route]
            lines.append(f'{marker} route [{" ".join(route)}] '
                         f'({len(entry["options"])} option rows, {len(entry["positionals"])} positionals)')
    for marker, keys, slots, other_routes in (("+", added, b, before), ("-", removed, a, after)):
        for key in sorted(keys):
            if key[:-1] in other_routes:
                shape = "switch" if slots[key]["arity"] == 0 else slots[key]["type"]
                lines.append(f'{marker} option [{" ".join(key)}] ({shape})')
    for key in sorted(a.keys() & b.keys()):
        fields = [field for field in sorted(a[key].keys() | b[key].keys())
                  if a[key].get(field) != b[key].get(field)]
        if fields:
            lines.append(f'~ option [{" ".join(key)}] changed {", ".join(fields)}')
    for route in sorted(before.keys() & after.keys()):
        if before[route].get("description") != after[route].get("description"):
            lines.append(f'~ route [{" ".join(route)}] changed description')
        if before[route]["positionals"] != after[route]["positionals"]:
            lines.append(f'~ route [{" ".join(route)}] changed positional signature')
    return "\n".join(lines)


def check_releases(old, new, portable):
    old_base, new_base = (import_signatures(*pin, release=release)
                          for pin, release in zip((old, new), RELEASES))
    report = release_diff(old_base, new_base)
    assert "Routes: 148 → 152 (+4, -0)" in report
    assert "Option rows: 2334 → 2406 (+72, -0, 0 arity/type changes)" in report
    key = ("jj", "run", "--sparse-patterns")
    assert "+ option [jj run --sparse-patterns] (string)" in report
    print(report)

    new_only = json.loads(NEW_OVERLAYS.read_text())
    assert new_only[:-1] == portable and tuple(new_only[-1]["key"]) == key
    with tempfile.TemporaryDirectory() as directory:
        active = Path(directory) / "active.json"
        refresh(active, *old, portable, release=RELEASES[0])
        old_bytes = active.read_bytes()
        refresh(active, *new, portable, release=RELEASES[1])
        before = json.loads(old_bytes)
        after = json.loads(active.read_bytes())
        assert after["release"] == RELEASES[1]
        previous, current = map(option_rows, (before, after))
        for patch in portable:
            slot = tuple(patch["key"])
            assert previous[slot]["domain"] == current[slot]["domain"] == patch["domain"]
        print("Forward refresh retained the four portable overlay bindings.")
        refresh(active, *new, new_only, NEW_OVERLAYS.name, release=RELEASES[1])
        new_bytes = active.read_bytes()
        effective = option_rows(json.loads(new_bytes))
        assert effective[key]["domain"] == "jj.sparse-patterns"
        try:
            refresh(active, *old, new_only, NEW_OVERLAYS.name, release=RELEASES[0])
        except ValueError as error:
            assert "missing canonical option" in str(error)
            assert old[1] in str(error) and NEW_OVERLAYS.name in str(error)
            print(f"Rollback rejected: {error}")
        else:
            raise AssertionError("rollback accepted a 0.46-only overlay on 0.45")
        assert active.read_bytes() == new_bytes
        assert list(active.parent.iterdir()) == [active]
        refresh(active, *old, portable, release=RELEASES[0])
        assert active.read_bytes() == old_bytes
        print(f"Rollback repaired with {OVERLAYS.name}: restored the exact 0.45 snapshot.")


def check():
    old, new = map(pinned_source, RELEASES)
    source, origin = new
    overlays = json.loads(OVERLAYS.read_text())
    check_releases(old, new, overlays)
    base = import_signatures(source, origin)
    patched = import_signatures(source, origin, overlays, OVERLAYS.name)

    # Independent raw accounting, plus another vendor output checked below.
    raw_blocks = re.findall(r"^  export extern ([^\n]+) \[\n(.*?)^  \]", source, re.M | re.S)
    entries = patched["routes"]
    assert len(entries) == len(raw_blocks) == 152
    assert sum(len(r["options"]) + len(r["positionals"]) for r in entries) == sum(
        len(body.splitlines()) for _, body in raw_blocks
    ) == 2506
    assert len(patched["ignored_helpers"]) == source.count('\n  def "') == 164
    help_routes, help_flags, root_routes = independent_help(base)
    assert (help_routes, help_flags, root_routes) == (5, 93, 47)

    before, after = option_rows(base), option_rows(patched)
    assert before.keys() == after.keys()
    assert {key for key in before if before[key] != after[key]} == {tuple(p["key"]) for p in overlays}
    assert [before[tuple(p["key"])]["domain"] for p in overlays] == ["text"] * len(overlays)
    assert [after[tuple(p["key"])]["domain"] for p in overlays] == ["jj.revset"] * len(overlays)

    # Reverse route blocks and options. Positions within a route keep their order.
    blocks = re.findall(r"(?:  # [^\n]*\n)?  export extern [^\n]+\n.*?^  \]", source, re.M | re.S)
    helper_module = re.sub(r"(?:  # [^\n]*\n)?  export extern [^\n]+\n.*?^  \]", "", source, flags=re.M | re.S)
    reordered = []
    for block in reversed(blocks):
        lines = block.splitlines()
        start = 2 if lines[0].startswith("  # ") else 1
        options = [line for line in lines[start:-1] if line.startswith("    -")]
        positions = [line for line in lines[start:-1] if not line.startswith("    -")]
        reordered.append("\n".join(lines[:start] + options[::-1] + positions + lines[-1:]))
    reordered_source = helper_module.replace("\n}\n", "\n" + "\n\n".join(reordered) + "\n}\n")
    effective = normalized_bytes(patched)
    assert normalized_bytes(import_signatures(reordered_source, "reordered", overlays)) == effective
    inert = source.replace(
        '    [ "always" "never" "debug" "auto" ]',
        '    ^this-helper-must-never-run',
        1,
    )
    assert inert != source
    assert normalized_bytes(import_signatures(inert, "inert-helper", overlays)) == effective

    # Controlled refresh variants of real rows, not additional vendor releases.
    diff_slots = dict(raw_blocks)['"jj diff"']
    assert source.count(diff_slots) == 1
    original = next(line for line in diff_slots.splitlines() if line.startswith("    --from(-f): "))

    def mutate_diff(replacement):
        return source.replace(diff_slots, diff_slots.replace(original + "\n", replacement))

    missing = mutate_diff("")
    switch = mutate_diff("    --from(-f) # Controlled switch shape\n")
    duplicate = mutate_diff(original + "\n" + original + "\n")
    replacement = original + "\n    --fixture-refresh: string # Controlled fixture addition"
    addition = mutate_diff(replacement + "\n")
    with tempfile.TemporaryDirectory() as directory:
        active = Path(directory) / "active.json"

        def expect_failed_refresh(variant, message, previous):
            try:
                refresh(active, variant, "controlled-mutation.nu", overlays)
            except ValueError as error:
                assert message in str(error), str(error)
                print(f"Rejected refresh: {error}")
            else:
                raise AssertionError("invalid refresh succeeded")
            assert (active.read_bytes() if active.exists() else None) == previous
            assert list(active.parent.iterdir()) == ([active] if previous is not None else [])

        expect_failed_refresh(missing, "missing canonical option", None)
        refresh(active, source, origin, overlays)
        assert active.read_bytes() == effective
        expect_failed_refresh(missing, "missing canonical option", effective)
        expect_failed_refresh(switch, "found ['option', None, 0]", effective)
        expect_failed_refresh(duplicate, "duplicate spelling --from", effective)
        refresh(active, addition, "controlled-addition.nu", overlays)
        changed = option_rows(json.loads(active.read_bytes()))
        assert changed.keys() - after.keys() == {("jj", "diff", "--fixture-refresh")}
        assert {key: changed[key] for key in after} == after
        repaired = [patch for patch in overlays if patch["key"] != ["jj", "diff", "--from"]]
        refresh(active, switch, "controlled-switch.nu", repaired)
        changed = option_rows(json.loads(active.read_bytes()))
        assert changed[("jj", "diff", "--from")]["arity"] == 0
        assert {key: changed[key] for key in after if key != ("jj", "diff", "--from")} == {
            key: slot for key, slot in after.items() if key != ("jj", "diff", "--from")
        }

    slots = [slot for entry in entries for slot in entry["options"] + entry["positionals"]]
    print(f"{len(entries)} routes, {len(after)} options, {len(slots) - len(after)} positionals, "
          f"{sum(len(slot.get('aliases', ())) for slot in slots)} short aliases")
    print(f"{len(patched['ignored_helpers'])} ignored helper definitions, "
          f"{sum('opaque_helper' in slot for slot in slots)} opaque slot attachments")
    print(f"Help cross-check: {root_routes} visible root commands, {help_flags} option rows "
          f"on {help_routes} routes, plus positional/rest shapes")
    print(f"Reordered build matches {len(effective)} bytes; SHA-256 {hashlib.sha256(effective).hexdigest()}")
    print("Atomic refresh checks passed.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("normalize", "refresh", "diff", "check"))
    source_args = parser.add_mutually_exclusive_group()
    source_args.add_argument("--source", type=Path, help="unverified custom capture")
    source_args.add_argument("--release", choices=RELEASES, help="verified capture (default: 0.46.0)")
    parser.add_argument("--overlay", type=Path, default=OVERLAYS)
    parser.add_argument("--active", type=Path)
    args = parser.parse_args()
    try:
        if args.action == "check":
            check()
            return
        if args.action == "diff":
            old, new = (import_signatures(*pinned_source(version), release=version)
                        for version in RELEASES)
            print(release_diff(old, new))
            return
        release = None if args.source is not None else args.release or RELEASES[-1]
        if release is None:
            source, origin = load_source(args.source), str(args.source)
        else:
            source, origin = pinned_source(release)
        overlays = json.loads(args.overlay.read_text())
        inputs = source, origin, overlays, str(args.overlay)
        if args.action == "refresh":
            if args.active is None:
                parser.error("refresh requires --active")
            refresh(args.active, *inputs, release=release)
        else:
            inventory = import_signatures(*inputs, release=release)
            sys.stdout.buffer.write(normalized_bytes(inventory))
    except (OSError, ValueError, TypeError, KeyError, IndexError) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
