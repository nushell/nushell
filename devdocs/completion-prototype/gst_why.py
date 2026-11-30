"""Read-only author tool for the mounted GStreamer completion fixture."""

import argparse
import json
from pathlib import Path
import re
import shutil
import subprocess

from packs import LOCAL_GST_WORLD, accept, compile_packs, offer
from probe import NuParser


def read_json(path):
    with path.open("rb") as stream:
        data = stream.read(65537)
    if len(data) > 65536:
        raise ValueError(f"{path}: input exceeds 64 KiB")
    return json.loads(data)


def read_inventory(rows):
    if not isinstance(rows, list) or len(rows) > 128:
        raise ValueError("expected at most 128 inventory rows")
    result = {}
    for row in rows:
        if not isinstance(row, dict) or set(row) != {"world", "direction", "element", "formats"}:
            raise ValueError("expected world, direction, element, and formats")
        world, direction, element, formats = (row[k] for k in ("world", "direction", "element", "formats"))
        if not isinstance(world, str) or not re.fullmatch(r"(?:local|ssh:[A-Za-z0-9_.-]+)", world):
            raise ValueError("expected local or ssh:HOST world")
        if direction not in ("src", "sink") or not isinstance(element, str) or not re.fullmatch(r"[A-Za-z0-9_.-]+", element):
            raise ValueError("expected src or sink and a literal element name")
        key = LOCAL_GST_WORLD if world == "local" else world[4:], direction, element
        if key in result:
            raise ValueError(f"duplicate inventory row: {world}/{direction}/{element}")
        if formats == "denied":
            result[key] = "denied"
        elif isinstance(formats, list) and len(formats) <= 64 and all(
            isinstance(value, str) and re.fullmatch(r"[A-Z0-9]{1,16}", value) for value in formats
        ):
            result[key] = frozenset(formats)
        else:
            raise ValueError("expected denied or a list of at most 64 format names")
    return result


def explain(nu, mount, rows, marked):
    if marked.count("⌶") != 1:
        raise ValueError("expected one ⌶ cursor marker")
    left, right = marked.split("⌶")
    source, point = left + right, len(left.encode())
    packs = compile_packs([{"slot": ["ssh", "tail"], "adapter": "posix-gst"}], [mount])
    caps = read_inventory(rows)
    diagnostic = {}
    intents, trace = offer(nu, packs, source, point, 1, 1, {}, caps, diagnostic=diagnostic)
    edits = []
    for intent in intents:
        validated = accept(nu, packs, intent, source, 1, 1, {}, caps)
        if validated is not None:
            edits.append({"value": intent.value, "edited": validated, "span": [intent.site.start, intent.site.end]})
    return {"trace": trace, "evidence": diagnostic or None, "edits": edits, "withheld": len(intents) - len(edits)}


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("mount", type=Path)
    cli.add_argument("inventory", type=Path)
    cli.add_argument("line", help="literal command line containing ⌶")
    args = cli.parse_args()
    try:
        nu = shutil.which("nu")
        if nu is None:
            raise ValueError("Nushell is required for the AST oracle")
        print(json.dumps(explain(NuParser(nu), read_json(args.mount), read_json(args.inventory), args.line)))
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        cli.exit(2, f"{error}\n")


if __name__ == "__main__":
    main()
