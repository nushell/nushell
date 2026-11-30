"""Offline vertical slice: manifest -> parsed child site -> proof -> validated edit.

Only inert, fixture-sized adapters are installed. No SSH, kubectl, shell,
GStreamer plug-ins, or user-provided executable adapters are invoked. The Nu AST
oracle parses source but does not run it. This is not the proposed Nu DSL parser.
"""

from __future__ import annotations

from dataclasses import dataclass, replace
import json
from pathlib import Path
import re
import shutil
import subprocess
import unittest

from argv_phase import FFMPEG_MAP, classify, route_exact_argv
from domain_plan import bind_captures, compile_plan, evaluate
from facts import Slice, select_fields
from grammar import Exhausted, SearchBudget, compile_grammar
from modes import LABEL, map_labels
from probe import NuParser, covered_external_args, retained_shapes_match
from quote_lens import resolve_world
from request import Request

SHIRT = ("demo.example", "v1", "shirts")
SHIRT_BETA = ("demo.example", "v1beta1", "shirts")
ATOM = r"[A-Za-z0-9_.-]+"
SELECTOR = re.compile(r"(?P<key>[a-zA-Z0-9_.-]*)(?:==|!=|=)[a-zA-Z0-9_.-]*\Z")
CAPS = re.compile(r"video/x-raw,format=(?P<value>[A-Z0-9]*)\Z")
GST_SLOT = ("gst-launch-1.0", "caps.format")
GST_LINK = compile_grammar(Path(__file__).with_name("gst-link.grammar").read_text(encoding="utf-8"))
CONNECT_SLOT = ("fixture-connect", "caps.format")
CONNECT_LINK = compile_grammar(Path(__file__).with_name("fixture-connect.grammar").read_text(encoding="utf-8"))
# Engine-owned descriptors: a plan cannot name or install another parser.
LINKS = {
    GST_SLOT: (GST_LINK, {GST_SLOT[0], "-q", "!"}, "root.upstream", "root.downstream", "root.caps"),
    CONNECT_SLOT: (CONNECT_LINK, {CONNECT_SLOT[0], "from", "using"}, "root.sender", "root.receiver", "root.format"),
}
LINK_COMMANDS = {slot[0]: slot for slot in LINKS}
LOCAL_GST_WORLD = ("local",)  # Not a spelling a remote destination can select.
STATIC_SHELL_WORD = re.compile(r'''[A-Za-z0-9_./=,:!-]+|"[^"\\$`\n]*"''')
STATIC_BARE_ARG = re.compile(r"[A-Za-z0-9_./=,:-]+")
ADAPTERS = {("kubectl", "get", "--field-selector"): "selector",
            ("ssh", "tail"): "posix-gst", **dict.fromkeys(LINKS, "gst-caps"),
            ("ffmpeg", "-map"): "filter-label"}


@dataclass(frozen=True)
class Site:
    route: tuple[str, ...]
    world: str | tuple[str, ...]
    role: str
    start: int
    end: int
    prefix: str
    lookup: tuple[str, ...]
    shape_index: int
    routing: tuple[str, ...] = ()
    capture_spans: tuple[tuple[str, int, int], ...] = ()


@dataclass(frozen=True)
class Intent:
    value: str
    site: Site
    revision: int
    policy: int
    dependencies: tuple
    original: str
    point: int


@dataclass(frozen=True)
class PinnedCaps:
    """Host-supplied route evidence and endpoint-keyed pad facts."""

    worlds: dict
    inventory: dict
    grant_generation: int


@dataclass(frozen=True)
class Pack:
    route: tuple[str, ...]
    adapter: str
    grammar: object = None
    capture: str | None = None
    unique: bool = False
    closers: tuple[str, ...] = ()
    plan: tuple | None = None


def compile_packs(rows, mounts=()):
    """The pack only binds a known typed view to a canonical slot."""
    packs = {}
    mounted = []
    for mount in mounts:
        if not isinstance(mount, dict) or set(mount) != {"slot", "plan"}:
            raise ValueError("unknown or malformed domain mount")
        slot = next((key for key in LINKS if mount["slot"] == list(key)), None)
        if slot is None:
            raise ValueError("unknown or malformed domain mount")
        mounted.append({**mount, "adapter": ADAPTERS[slot]})
    for row in (*rows, *mounted):
        if not isinstance(row, dict) or not {"slot", "adapter"} <= set(row) or not isinstance(row["slot"], list):
            raise ValueError("pack needs a slot list and adapter")
        if not all(isinstance(x, str) for x in row["slot"]):
            raise ValueError("slot segments must be strings")
        key = tuple(row["slot"])
        regular = row["adapter"] == "regular"
        valid_regular = (len(key) >= 2 and all(re.fullmatch(ATOM, word) for word in key[:-1])
                         and re.fullmatch(r"(?:--[A-Za-z][A-Za-z0-9-]*|-[A-Za-z0-9])", key[-1]))
        if key in packs or (regular and (not valid_regular or key in ADAPTERS)) or (
                not regular and (key not in ADAPTERS or ADAPTERS[key] != row["adapter"])):
            raise ValueError(f"unknown slot/adapter pairing or duplicate: {key}")
        expected = {"slot", "adapter", "grammar"} if row["adapter"] == "regular" else {"slot", "adapter"}
        if regular and "capture" in row:
            expected.add("capture")
        if regular and "constraint" in row:
            expected.add("constraint")
        if regular and "recover-closers" in row:
            expected.add("recover-closers")
        if key in LINKS:
            expected.add("plan")
        if set(row) != expected:
            raise ValueError(f"unexpected or missing pack fields: {key}")
        grammar = compile_grammar(row["grammar"]) if "grammar" in row else None
        if grammar is not None and grammar.alphabet != "chars":
            raise ValueError("the quoted argument view needs a character grammar")
        capture = row.get("capture")
        if "capture" in row and not any(kind == "open" and role == capture for kind, role in grammar.tags.values()):
            raise ValueError("capture must name an authored rule and tag")
        if "constraint" in row and (capture is None or row["constraint"] != "distinct"):
            raise ValueError("distinct requires a named capture")
        closers = row.get("recover-closers", [])
        if "recover-closers" in row and (capture is None or "constraint" in row or not isinstance(closers, list)
                or not 1 <= len(closers) <= 3 or any(item not in (")", "]", "}") for item in closers)
                or len(set(closers)) != len(closers)):
            raise ValueError("EOF recovery needs a named capture and distinct supported closers")
        plan = compile_plan(row["plan"]) if key in LINKS else None
        packs[key] = Pack(key, row["adapter"], grammar, capture, "constraint" in row, tuple(sorted(closers)), plan)
    return packs


def call_at(nu, source, point, shapes=None):
    if shapes is None:
        shapes = nu.ast(source)
    for i, node in enumerate(shapes):
        if node["shape"] != "shape_externalarg" or not node["span"]["start"] < point <= node["span"]["end"]:
            continue
        lo, hi = i, i + 1
        while lo > 0 and shapes[lo]["shape"] == "shape_externalarg":
            lo -= 1
        while hi < len(shapes) and shapes[hi]["shape"] == "shape_externalarg":
            hi += 1
        if shapes[lo]["shape"] == "shape_external" and (
                point < node["span"]["end"] or shapes[lo]["content"] in LINK_COMMANDS) and (
                covered_external_args(source.encode(), shapes, lo, hi)):
            return lo, i, shapes[lo:hi], shapes
    return None


def child_argv(script, budget=None):
    """A static simple-command view, not shell execution or a general POSIX lexer."""
    words, spans = [], []
    pos = 0
    while pos < len(script):
        if budget is not None:
            budget.spend()
        if script[pos] in " \t":
            pos += 1
            continue
        match = STATIC_SHELL_WORD.match(script, pos)
        if not match or (match.end() < len(script) and script[match.end()] not in " \t"):
            return None
        quoted = match[0].startswith('"')
        start, end = pos + int(quoted), match.end() - int(quoted)
        words.append(script[start:end])
        spans.append((start, end))
        pos = match.end()
    return words, spans


def filter_map_site(words, active, budget=None):
    """One shared FFmpeg argv router for local calls and projected shell text."""
    if not words or words[0] != "ffmpeg" or not re.fullmatch(rf"\[(?:{LABEL})?\]", words[active] or ""):
        return None, None
    if budget is not None:
        budget.enter("ffmpeg-map-v2", sum(len(word.encode()) for word in words if word is not None))
    events, failure = route_exact_argv(words[1:], FFMPEG_MAP, budget)
    if failure is not None:
        i = failure.index + 1  # FFmpeg's executable is not part of the table.
        token = repr(words[i]) if i < len(words) and words[i] is not None else (
            "<end>" if i == len(words) else "<dynamic>")
        return None, (failure.phase, str(i), token, failure.role)
    labels = [event for event in events if event.role == "map-label"]
    target = next((event for event in labels if event.index + 1 == active), None)
    graphs = [words[event.index + 1] for event in events if event.role == "graph"]
    if target is None or len(graphs) != 1:
        return None, None
    retained = tuple(words[event.index + 1] for event in labels if event != target)
    return ((graphs[0], *retained), f"ffmpeg-map-v2:{target.phase}"), None


def link_site(slot, words, spans, point, world, shape_index, budget=None):
    """Bind one link; spans are the original bytes for the decoded atoms."""
    if not words or words[0] != slot[0] or len(words) not in (6, 7):
        return None
    # Classify whole atoms while retaining their original spans. No author regex runs.
    grammar, literals, upstream, downstream, field = LINKS[slot]
    tokens = tuple(word if word in literals and (i == 0 or word != slot[0]) else
                   "video-format" if CAPS.fullmatch(word) else
                   "element" if re.fullmatch(ATOM, word) and not word.startswith("-") else "opaque"
                   for i, word in enumerate(words))
    witness = grammar.captures(tokens, budget)
    if witness is None or len(witness) != 3:
        return None
    captures = bind_captures(witness, words, tokens, spans,
                             (("upstream", upstream, "element"), ("downstream", downstream, "element")))
    caps_sites = [(a, b) for name, a, b in witness if name == field]
    if (captures is None or any(capture.fragments[0] is None for capture in captures.values())
            or len(caps_sites) != 1 or caps_sites[0][1] != caps_sites[0][0] + 1):
        return None
    caps = caps_sites[0][0]
    match = CAPS.fullmatch(words[caps])
    if match is None:
        return None
    base, _ = spans[caps]
    first, last = match.span("value")
    if base + first <= point <= base + last:
        return Site(slot, world, "posix/gst/caps.format", base + first, base + last,
                    words[caps][first:point - base],
                     (captures["upstream"].value, captures["downstream"].value), shape_index,
                     capture_spans=tuple((name, *capture.fragments[0]) for name, capture in captures.items()))
    return None


def locate(nu, packs, source, point, shapes=None, budget=None):
    call = call_at(nu, source, point, shapes)
    if call is None:
        return None
    lo, index, args, _ = call
    raw = source.encode()
    word = args[index - lo]["span"]
    start, end = word["start"], word["end"]
    atom = raw[start:end]
    quoted = atom.startswith(b"'") and atom.endswith(b"'") and atom.count(b"'") == 2
    try:
        if quoted:
            start, end = start + 1, end - 1
        body = raw[start:end].decode()
        if not quoted and (args[0]["content"] not in LINK_COMMANDS or not CAPS.fullmatch(body)):
            return None
        if not start <= point <= end:
            return None
        cursor = len(raw[start:point].decode())
    except UnicodeDecodeError:
        return None
    words = [node["content"] for node in args]
    key = tuple(words[:index - lo])
    if words[0] == "ssh":
        if not any(route[0] == "ssh" for route in packs):
            return None
        if budget is not None:
            budget.enter("openssh-v1", args[-1]["span"]["end"] - args[0]["span"]["end"])
        # The fixture only proves static bare atoms and literal single quotes.
        argv = []
        for node in args[1:]:
            span = node["span"]
            atom = raw[span["start"]:span["end"]].decode()
            if atom.startswith("'") and atom.endswith("'") and atom.count("'") == 2:
                argv.append(atom[1:-1])
            else:
                argv.append(atom if re.fullmatch(ATOM, atom) else None)
        events = classify(argv, budget=budget)
        active = next((event for event in events if event.index == index - lo - 1
                       and event.role in {"option-value", "tail"}), None)
        if active is None:
            return None
        key = ("ssh", active.option if active.role == "option-value" else "tail")
    if key in packs and packs[key].adapter == "regular":
        pack = packs[key]
        for atom in re.finditer(r"\[[0-9a-fA-F:]+\]|[a-zA-Z]+" if pack.capture else r"[a-zA-Z]+", body):
            first, last = atom.span()
            if first <= cursor <= last:
                return Site(key, "local", "grammar.literal", start + len(body[:first].encode()),
                            start + len(body[:last].encode()), body[first:cursor],
                             (body[:first], body[last:]), index)
        if pack.capture:
            return Site(key, "local", "grammar.literal", point, point, "", (body[:cursor], body[cursor:]), index)
        return None
    selector_key = ("kubectl", "get", "--field-selector")
    if selector_key in packs:
        if words[:2] == ["kubectl", "get"] and index - lo == 4 and len(words) == 7 and (
                words[2] in ("shirts", "shirts-beta") and words[3] == "--field-selector"
                and words[5] == "--context" and re.fullmatch(ATOM, words[6])):
            base = 0
            selector = [SELECTOR.fullmatch(item) for item in body.split(",")]
            if any(match is None for match in selector):
                return None
            for match in selector:
                if base <= cursor <= base + len(match["key"]):
                    stop = base + len(match["key"])
                    return Site(selector_key, words[6], "selector.key", start + len(body[:base].encode()),
                                start + len(body[:stop].encode()), body[base:cursor],
                                SHIRT if words[2] == "shirts" else SHIRT_BETA, index)
                base += len(match[0]) + 1
    if words[0] == "ssh" and key in packs and active.role == "tail":
        # A known tail is still owned when no child parser can read it.
        destination = next(e for e in events if e.role == "destination")
        world = argv[destination.index]
        tails = [event for event in events if event.role == "tail"]
        child_key = ("ffmpeg", "-map")
        child = None
        if (child_key in packs or GST_SLOT in packs) and len(tails) == 1 and events[-1] == active:
            if budget is not None:
                budget.enter("static-shell", end - start)
            child = child_argv(body, budget)
        if child is not None:
            child_words, spans = child
            if GST_SLOT in packs:
                original = [(start + len(body[:a].encode()), start + len(body[:b].encode())) for a, b in spans]
                if (gst := link_site(GST_SLOT, child_words, original, point, world, index, budget)) is not None:
                    return gst
        if child is not None and child_key in packs:
            for child_index, (first, last) in enumerate(spans):
                if not first < cursor < last:
                    continue
                bound, failure = filter_map_site(child_words, child_index, budget)
                parent = (f"openssh-v1:{active.phase}", "static-shell")
                if failure:
                    return Site(child_key, world, "filtergraph.argv-opaque", start, end, "", failure, index, parent)
                if bound:
                    lookup, phase = bound
                    return Site(child_key, world, "filtergraph.map-label", start + len(body[:first + 1].encode()),
                                start + len(body[:last - 1].encode()), body[first + 1:cursor], lookup, index,
                                (*parent, phase))
        return Site(key, world, "ssh.tail-opaque", start, end, "", (active.phase,), index)
    if (slot := LINK_COMMANDS.get(words[0])) in packs:
        spans = [(node["span"]["start"], node["span"]["end"]) for node in args]
        logical = [raw[a:b].decode() for a, b in spans]
        logical[0] = words[0] if logical[0] in (words[0], "^" + words[0]) else logical[0]
        active_index = index - lo
        logical[active_index], spans[active_index] = body, (start, end)
        return link_site(slot, logical, spans, point, LOCAL_GST_WORLD, index, budget)
    if (key := ("ffmpeg", "-map")) in packs and words[0] == "ffmpeg":
        logical = ["ffmpeg"]
        for node in args[1:]:
            span = node["span"]
            atom = raw[span["start"]:span["end"]].decode()
            if atom.startswith("'") and atom.endswith("'") and atom.count("'") == 2:
                logical.append(atom[1:-1])
            else:
                logical.append(atom if re.fullmatch(STATIC_BARE_ARG, atom) else None)
        bound, failure = filter_map_site(logical, index - lo, budget)
        if failure:
            return Site(key, "local", "filtergraph.argv-opaque", start, end, "", failure, index)
        if bound and 1 <= cursor <= len(body) - 1:
            lookup, phase = bound
            return Site(key, "local", "filtergraph.map-label", start + 1, end - 1,
                        body[1:cursor], lookup, index, (phase,))
    return None


def choices(packs, site, fields, caps, budget=None, *, diagnostic=None):
    if site.route not in packs:
        return (), (), "pack-removed"
    if site.role == "ssh.tail-opaque":
        return (), (), f"owner=ssh.tail phase={site.lookup[0]} result=opaque fallback=none"
    if site.role == "filtergraph.argv-opaque":
        state, index, token, reason = site.lookup
        route = "/".join((*site.routing, f"ffmpeg-map-v2:{state}"))
        return (), (), f"owner=ffmpeg.argv route={route} argv[{index}]={token} result={reason} fallback=none"
    if site.role == "grammar.literal":
        pack = packs[site.route]
        grammar = pack.grammar
        before, after = site.lookup
        viable, witnessed = [], []
        budget = SearchBudget() if budget is None else budget
        if pack.closers:
            return recover_closer_choices(pack, before, site.prefix, after, budget)
        exhaustion = None
        try:
            projected = len((before + site.prefix + after).encode())
            budget.enter("regular-grammar", projected)
            for word in grammar.iter_at_hole(before, site.prefix, after, budget):
                if projected - len(site.prefix.encode()) + len(word.encode()) > budget.projected_bytes:
                    raise Exhausted(f"projected-bytes:{budget.projected_bytes}")
                if pack.capture is None:
                    if len(viable) == budget.intents:
                        raise Exhausted(f"intents:{budget.intents}")
                else:
                    row = grammar.capture_candidate(before, word, after, pack.capture, budget)
                    if row is not None:
                        if len(witnessed) == budget.intents:
                            raise Exhausted(f"intents:{budget.intents}")
                        witnessed.append(row)
                viable.append(word)
        except Exhausted as error:
            exhaustion = f"result=owned(opaque: budget) limit={error} fallback=none"

        if exhaustion is not None:
            # Distinct compares the retained captures across all viable
            # candidates: a truncated search cannot prove that agreement.
            values = tuple(row[0] for row in witnessed) if pack.capture else tuple(viable)
            if pack.unique:
                values = ()
            deps = (pack, tuple(witnessed)) if pack.capture else (grammar,)
            return values, deps, f"owner={site.role} grammar={grammar.name} {exhaustion}"
        if pack.capture is not None:
            witnessed = tuple(witnessed)
            allowed, blocked, existing = [], [], ()
            retained = {(ordinal, sequence[:ordinal - 1] + sequence[ordinal:])
                        for _, ordinal, sequence in witnessed}
            if pack.unique and len(retained) > 1:
                return (), (pack, witnessed), "owner=grammar.capture result=ambiguous-retained-captures fallback=none"
            for word, ordinal, sequence in witnessed:
                conflicts = tuple((prior, later) for later, item in enumerate(sequence, 1)
                                  for prior, previous in enumerate(sequence[:later - 1], 1)
                                  if item == previous) if pack.unique else ()
                existing = tuple(pair for pair in conflicts if ordinal not in pair)
                new = tuple(pair for pair in conflicts if ordinal in pair)
                if new:
                    blocked.extend(f"{word}:{pack.capture}[{prior}]={pack.capture}[{later}]" for prior, later in new)
                    continue
                allowed.append((word, ordinal))
            values = tuple(word for word, _ in allowed)
            owners = ",".join(f"{word}:{pack.capture}[{ordinal}]" for word, ordinal in allowed)
            trace = f"owner=grammar.capture grammar={grammar.name} witnesses={owners or '-'}"
            unresolved = sorted(set(viable) - {row[0] for row in witnessed})
            if unresolved:
                trace += " unproved-capture=" + ",".join(unresolved)
            if blocked:
                trace += " distinct-blocked=" + ",".join(blocked)
            if existing:
                trace += " retained-distinct-violations=" + ",".join(
                    f"{pack.capture}[{prior}]={pack.capture}[{later}]" for prior, later in existing)
            return values, (pack, witnessed), trace
        values = tuple(viable)
        return values, (grammar,), f"owner={site.role} grammar={grammar.name} result={'supported' if values else 'no-witness'}"
    if site.role == "selector.key":
        proof = select_fields(fields, (("context", site.world),), site.lookup, site.prefix)
        return proof.values, (proof.used_slice,), proof.why()
    if site.role == "filtergraph.map-label":
        graph, *retained = site.lookup
        if budget is not None:
            budget.enter("filtergraph", len(graph.encode()))
            budget.spend(len(retained) + 1)
        proof = map_labels(graph, retained)
        if proof is None:
            return (), (), "owner=filtergraph.map-label result=unproved-resource-state fallback=none"
        trace = (f"owner=filtergraph.map-label declared={','.join(proof.declared)} "
                 f"reserved={','.join(sorted(proof.reserved)) or '-'} route={'/'.join(site.routing)}")
        return proof.choices(site.prefix), (proof,), trace
    source, sink = site.lookup
    # A closed fixture row says which video/x-raw formats this directional
    # pad allows. Missing evidence is not permission to consult another world.
    plan = packs[site.route].plan
    world = "local" if site.world == LOCAL_GST_WORLD else f"ssh:{site.world}"
    inventory_world = site.world
    grant = ()
    if isinstance(caps, PinnedCaps):
        if site.world != LOCAL_GST_WORLD:
            inventory_world, status = resolve_world(caps.worlds, site.world)
            if inventory_world is None:
                if diagnostic is not None:
                    diagnostic.update(owner=site.role, world=world, reason=status, reads=[], fallback=False)
                return (), (), f"owner={site.role} world={world} result={status} reads= fallback=none"
            grant = (caps.grant_generation,)
        caps = caps.inventory
    steps = [] if diagnostic is not None else None
    status, values, deps = evaluate(plan, inventory_world, {"upstream": source, "downstream": sink}, caps, budget,
                                    proof=steps)
    formats = tuple(sorted(x for x in values if x.startswith(site.prefix))) if status == "known" else ()
    reason = {"unknown": "unknown-pad", "denied": "denied"}.get(
        status, "supported" if formats else "prefix-miss" if values else "no-intersection")
    reads = []
    for (_, direction, element), fact in sorted(dict(deps).items()):
        certainty = "missing" if fact is None else "denied" if fact == "denied" else "known"
        reads.append({"direction": direction, "element": element, "status": certainty})
    if diagnostic is not None:
        diagnostic.update(slot=list(site.route), owner=site.role, world=world,
                          captures={"upstream": source, "downstream": sink},
                          capture_spans={name: [start, end] for name, start, end in site.capture_spans},
                          status=status, reason=reason, reads=reads, steps=steps, fallback=False)
    read_trace = ",".join(f"{row['direction']}:{row['element']}:{row['status']}" for row in reads)
    trace = (f"owner={site.role} world={world} pads={source},{sink} result={reason} "
             f"reads={read_trace} fallback=none")
    return formats, (plan, deps, *grant), trace


def recover_closer_choices(pack, before, prefix, after, budget):
    """Prove a real capture with an optional read-only closer at projected EOF."""
    grammar = pack.grammar
    answers, traces = [], []
    try:
        budget.enter("regular-grammar", len((before + prefix + after).encode()))
        paths = {}
        for closer in ("", *pack.closers):
            for word in grammar.iter_at_hole(before, prefix, after + closer, budget):
                paths.setdefault(word, []).append(closer)
        for word, closers in sorted(paths.items()):
            # A complete real parse takes precedence over an invented closer.
            if "" in closers:
                closers = [""]
            real = before + word + after
            witnesses = []
            for closer in closers:
                if len((real + closer).encode()) > budget.projected_bytes:
                    raise Exhausted(f"projected-bytes:{budget.projected_bytes}")
                witness = grammar.captures(real + closer, budget)
                if witness is None or any(end > len(real) for _, _, end in witness):
                    break
                witnesses.append(witness)
            if (len(witnesses) != len(closers) or not witnesses or len(set(witnesses)) != 1
                    or (pack.capture, len(before), len(before) + len(word)) not in witnesses[0]):
                traces.append(f"unproved-capture={word} virtual-closers={''.join(closers) or '-'}")
                continue
            if len(answers) == budget.intents:
                raise Exhausted(f"intents:{budget.intents}")
            answers.append((word, tuple(closers), witnesses[0]))
            traces.append(f"proved-capture={word} virtual-closers={''.join(closers) or '-'}")
    except Exhausted as error:
        traces.append(f"result=owned(opaque: budget) limit={error} fallback=none")
    return tuple(row[0] for row in answers), (pack, tuple(answers)), " ".join(
        [f"owner=grammar.capture grammar={grammar.name}", *traces])


def offer(nu, packs, source, point, revision, policy, fields, caps, *, budget=None, diagnostic=None):
    shapes = nu.ast(source)
    return offer_at_ast(nu, packs, source, point, revision, policy, fields, caps, shapes,
                        budget=budget, diagnostic=diagnostic)


def offer_at_ast(nu, packs, source, point, revision, policy, fields, caps, shapes, *, budget=None, diagnostic=None):
    """Use AST spans from this exact source revision."""
    budget = SearchBudget() if budget is None else budget
    try:
        site = locate(nu, packs, source, point, shapes, budget)
        if site is None:
            return (), "unowned-fixture-site"
        values, dependencies, trace = choices(packs, site, fields, caps, budget, diagnostic=diagnostic)
    except Exhausted as error:
        return (), f"owner={budget.frame} result=owned(opaque: budget) limit={error} fallback=none"
    intents = (Intent(value, site, revision, policy, dependencies, source, point) for value in values)
    if "result=owned(opaque: budget)" in trace:
        return tuple(intent for intent in intents if lift(nu, packs, intent, source, shapes) is not None), trace
    return tuple(intents), trace


def accept(nu, packs, intent, source, revision, policy, fields, caps, *, budget=None):
    if (source, revision, policy) != (intent.original, intent.revision, intent.policy):
        return None
    budget = SearchBudget() if budget is None else budget
    depth, frame = budget.frames, budget.frame
    try:
        budget.spend()
        shapes = nu.ast(source)
        site = locate(nu, packs, source, intent.point, shapes, budget)
        if site is None or site != intent.site:
            return None
        values, dependencies, _ = choices(packs, site, fields, caps, budget)
        if dependencies != intent.dependencies or intent.value not in values:
            return None
        # These are sibling proofs: reset depth, but never refund work.
        budget.frames, budget.frame = depth, frame
        return lift(nu, packs, intent, source, shapes, fields=fields, caps=caps, budget=budget)
    except Exhausted:
        return None
    finally:
        budget.frames, budget.frame = depth, frame


def lift(nu, packs, intent, source, shapes=None, *, fields=None, caps=None, budget=None):
    """Apply a previously checked candidate only if its source projection is stable."""
    site = intent.site
    raw = source.encode()
    edited = (raw[:site.start] + intent.value.encode() + raw[site.end:]).decode()
    if budget is not None:
        budget.spend()
    edited_shapes = nu.ast(edited)
    post = locate(nu, packs, edited, site.start + len(intent.value.encode()), edited_shapes, budget)
    if post is None or post.world != site.world or post.route != site.route or post.role != site.role or (
            post.lookup, post.start, post.shape_index, post.routing) != (
            site.lookup, site.start, site.shape_index, site.routing):
        return None
    delta = len(intent.value.encode()) - (site.end - site.start)
    captures = []
    for name, start, end in site.capture_spans:
        if end <= site.start:
            captures.append((name, start, end))
        elif start >= site.end:
            captures.append((name, start + delta, end + delta))
        else:
            return None
    if post.capture_spans != tuple(captures):
        return None
    if site.role in {"filtergraph.map-label", "posix/gst/caps.format", "selector.key"}:
        # Reprove the completed capture in the reparsed child against the
        # current inventory or graph. Structural equality alone is not enough.
        if (site.role == "posix/gst/caps.format" and caps is None
                or site.role == "selector.key" and fields is None):
            return None
        values, dependencies, _ = choices(packs, post, fields or {}, caps or {}, budget)
        if post.prefix != intent.value or intent.value not in values or dependencies != intent.dependencies:
            return None
    original = nu.ast(source) if shapes is None else shapes
    return edited if retained_shapes_match(original, edited_shapes, site.shape_index, delta) else None


class VerticalSlice(unittest.TestCase):
    def test_ssh_pack_refuses_source_missing_from_the_shape_stream(self):
        before = "^ssh render 'gst-launch-1.0 videotestsrc ! video/x-raw,format=R ! videoconvert'"
        point = before.index("format=R") + len("format=R")
        baseline = self.nu.ast(before)
        (intent,), _ = offer_at_ast(self.nu, self.packs, before, point, 4, 1, self.fields, self.caps, baseline)
        self.assertEqual(intent.value, "RGBA")
        suffix = " ...$args"
        for tail in (suffix, suffix + " | lines"):
            with self.subTest(tail=tail):
                source = before + tail
                # Model the public shape stream omitting a failed spread.
                shapes = list(baseline)
                if "|" in tail:
                    pipe = source.index("|")
                    shapes.append({"shape": "shape_pipe", "content": "|", "span": {"start": pipe, "end": pipe + 1}})
                self.assertEqual(offer_at_ast(self.nu, self.packs, source, point, 4, 1, self.fields,
                                              self.caps, shapes)[0], ())

    def setUp(self):
        nu = shutil.which("nu")
        self.assertIsNotNone(nu, "Nushell is required for the outer AST oracle")
        # The outer oracle must admit a source whose projected frame is too large.
        self.nu = NuParser(nu, max_source_bytes=16384)
        self.rows = json.loads(Path(__file__).with_name("packs.json").read_text())
        self.mount = json.loads(Path(__file__).with_name("gst-domain.json").read_text())
        self.packs = compile_packs(self.rows, [self.mount])
        self.fields = {("demo", SHIRT): Slice("demo", SHIRT, frozenset({"spec.color"}), True),
                       ("demo", SHIRT_BETA): Slice("demo", SHIRT_BETA, frozenset({"spec.hue"}), True)}
        self.caps = {("render", "src", "videotestsrc"): frozenset({"RGB", "RGBA"}),
                     ("render", "sink", "videoconvert"): frozenset({"RGBA"}),
                     ("render", "sink", "fixture-rgb"): frozenset({"RGB"})}

    def ask(self, marked):
        left, right = marked.split("⌶")
        return offer(self.nu, self.packs, left + right, len(left.encode()), 4, 1, self.fields, self.caps)

    def batch_fixtures(self, *sources):
        shapes = self.nu.ast_lines(source.replace("⌶", "") for source in sources)

        class FixtureOracle:
            ast = staticmethod(shapes.__getitem__)

        self.nu = FixtureOracle()

    def apply(self, intent, revision=4, policy=1):
        return accept(self.nu, self.packs, intent, intent.original, revision, policy, self.fields, self.caps)

    def test_schema_is_selected_by_suffix_and_version(self):
        case = "^kubectl get shirts --field-selector 'spec.⌶=blue,metadata.name=x' --context demo | lines"
        edited = case.replace("spec.⌶", "spec.color")
        beta_case = case.replace("get shirts", "get shirts-beta")
        foreign = case.replace("context demo", "context foreign")
        self.batch_fixtures(case, edited, beta_case, beta_case.replace("spec.⌶", "spec.hue"), foreign)
        (intent,), trace = self.ask(case)
        self.assertIn("key=demo:demo.example/v1/shirts", trace)
        self.assertEqual(self.apply(intent), edited)
        (beta,), _ = self.ask(beta_case)
        self.assertEqual(beta.value, "spec.hue")
        none, trace = self.ask(foreign)
        self.assertEqual(none, ())
        self.assertIn("result=unknown", trace)

    def test_ssh_child_graph_reads_both_pads_and_preserves_nu_suffix(self):
        case = "^ssh render 'gst-launch-1.0 videotestsrc ! video/x-raw,format=R⌶ ! videoconvert' | lines"
        edited = case.replace("R⌶", "RGBA")
        rgb_case = case.replace("videoconvert", "fixture-rgb")
        foreign = case.replace("ssh render", "ssh foreign")
        self.batch_fixtures(case, edited, rgb_case, rgb_case.replace("R⌶", "RGB"), foreign)
        (intent,), trace = self.ask(case)
        self.assertIn("world=ssh:render", trace)
        self.assertEqual(intent.value, "RGBA")
        self.assertEqual(self.apply(intent), edited)
        (other,), _ = self.ask(rgb_case)
        self.assertEqual(other.value, "RGB")
        none, trace = self.ask(foreign)
        self.assertEqual(none, ())
        self.assertIn("unknown-pad", trace)
        self.assertNotIn("world=ssh:render", trace)

    def test_inventory_backed_edits_recompute_from_reparsed_child(self):
        fixtures = (
            ("^ssh render 'gst-launch-1.0 videotestsrc ! video/x-raw,format=R⌶ ! videoconvert' | lines",
             "R", "RGBA", "RGB"),
            ("^kubectl get shirts --field-selector 'spec.⌶=blue,metadata.name=x' --context demo | lines",
             "spec.", "spec.color", "spec.hue"),
        )
        shapes = self.nu.ast_lines(marked.replace(prefix + "⌶", value)
                                   for marked, prefix, valid, invalid in fixtures
                                   for value in (prefix, valid, invalid))

        class Oracle:
            ast = staticmethod(shapes.__getitem__)

        for marked, prefix, valid, invalid in fixtures:
            with self.subTest(value=valid):
                left, right = marked.split("⌶")
                source = left + right
                (intent,), _ = offer_at_ast(Oracle(), self.packs, source, len(left.encode()), 4, 1,
                                            self.fields, self.caps, shapes[source])
                self.assertEqual(intent.value, valid)
                expected = marked.replace(prefix + "⌶", valid)
                self.assertEqual(accept(Oracle(), self.packs, intent, source, 4, 1, self.fields, self.caps), expected)
                self.assertIsNone(accept(Oracle(), self.packs, replace(intent, point=0), source, 4, 1,
                                         self.fields, self.caps))
                self.assertIsNone(lift(Oracle(), self.packs, replace(intent, value=invalid), source,
                                       shapes[source], fields=self.fields, caps=self.caps))

    def test_nu_authored_plan_mounts_on_local_and_ssh_sites(self):
        authored = subprocess.run([shutil.which("nu"), "-n", str(Path(__file__).with_name("gst-domain.nu"))],
                                  check=True, capture_output=True, text=True, timeout=90)
        self.assertEqual(json.loads(authored.stdout), self.mount)
        self.caps[LOCAL_GST_WORLD, "src", "videotestsrc"] = frozenset({"RGB", "RGBA"})
        self.caps[LOCAL_GST_WORLD, "sink", "videoconvert"] = frozenset({"RGB"})
        local = "^gst-launch-1.0 videotestsrc ! 'video/x-raw,format=R⌶' ! videoconvert | lines"
        remote = "^ssh render 'gst-launch-1.0 videotestsrc ! video/x-raw,format=R⌶ ! videoconvert' | lines"
        local_edit_text, remote_edit_text = local.replace("R⌶", "RGB"), remote.replace("R⌶", "RGBA")
        other_sink = remote.replace("videoconvert", "fixture-rgb")
        wrong_world = remote.replace("ssh render", "ssh local")
        self.batch_fixtures(local, remote, local_edit_text, remote_edit_text, other_sink, wrong_world)
        (local_edit,), _ = self.ask(local)
        (remote_edit,), _ = self.ask(remote)
        self.assertEqual(local_edit.site.route, remote_edit.site.route)
        self.assertEqual(self.apply(local_edit), local_edit_text)
        self.assertEqual(self.apply(remote_edit), remote_edit_text)
        self.assertEqual(self.ask(other_sink)[0][0].value, "RGB")
        offers, trace = self.ask(wrong_world)
        self.assertEqual(offers, ())
        self.assertIn("world=ssh:local", trace)
        self.caps["render", "sink", "videoconvert"] = "denied"
        offers, trace = self.ask(remote)
        self.assertEqual(offers, ())
        self.assertIn("result=denied", trace)
        self.assertIsNone(self.apply(remote_edit))
        self.assertEqual(self.apply(local_edit), local_edit_text)

    def test_caps_plan_compiler_rejects_authority_and_unbound_capture(self):
        for plan in ({"op": "inventory", "name": "local:camera"},
                     {"op": "pad", "capture": "other", "direction": "src"},
                     {"op": "pad", "capture": "upstream", "direction": "src", "world": "local"},
                     {"op": "words", "values": ["RGBA"]}):
            with self.subTest(plan=plan), self.assertRaisesRegex(ValueError, "unsupported caps domain"):
                compile_packs(self.rows, [{**self.mount, "plan": plan}])

    def test_named_pad_captures_follow_the_link_grammar_not_argv_offsets(self):
        self.caps[LOCAL_GST_WORLD, "src", "videotestsrc"] = frozenset({"RGB", "RGBA"})
        self.caps[LOCAL_GST_WORLD, "sink", "videoconvert"] = frozenset({"RGB"})
        cases = (
            ("^gst-launch-1.0 -q videotestsrc ! 'video/x-raw,format=R⌶' ! videoconvert | lines", "RGB"),
            ("^ssh render 'gst-launch-1.0 -q videotestsrc ! video/x-raw,format=R⌶ ! videoconvert' | lines", "RGBA"),
        )
        self.batch_fixtures(*(source for line, expected in cases for source in (
            line, line.replace("R⌶", expected), line.replace("-q", "-unknown"),
        )))
        for line, expected in cases:
            with self.subTest(line=line):
                (intent,), _ = self.ask(line)
                self.assertEqual(intent.site.lookup, ("videotestsrc", "videoconvert"))
                self.assertEqual(self.apply(intent), line.replace("R⌶", expected))
                self.assertFalse(self.ask(line.replace("-q", "-unknown"))[0])

    def test_bare_local_caps_complete_at_end_without_adding_quotes(self):
        self.caps[LOCAL_GST_WORLD, "src", "videotestsrc"] = frozenset({"RGB"})
        self.caps[LOCAL_GST_WORLD, "sink", "videoconvert"] = frozenset({"RGB"})
        line = "^gst-launch-1.0 videotestsrc ! video/x-raw,format=⌶ ! videoconvert | lines"
        edited = line.replace("⌶", "RGB")
        dynamic = line.replace("=⌶", "=$format⌶")
        self.batch_fixtures(line, edited, dynamic)
        (intent,), _ = self.ask(line)
        self.assertEqual(intent.site.start, intent.site.end)
        self.assertEqual(self.apply(intent), edited)
        self.assertFalse(self.ask(dynamic)[0])

    def test_unchanged_plan_mounts_and_lifts_through_receiver_first_grammar(self):
        other = {**self.mount, "slot": list(CONNECT_SLOT)}
        self.packs = compile_packs(self.rows, [self.mount, other])
        self.assertEqual(self.packs[GST_SLOT].plan, self.packs[CONNECT_SLOT].plan)
        self.caps[LOCAL_GST_WORLD, "src", "camera"] = frozenset({"RGB", "RGBA"})
        key = LOCAL_GST_WORLD, "sink", "monitor"
        self.caps[key] = frozenset({"RGBA"})
        line = "^fixture-connect monitor from camera using video/x-raw,format=R⌶ | lines"
        edited = line.replace("R⌶", "RGBA")
        self.batch_fixtures(line, edited)
        (intent,), trace = self.ask(line)
        self.assertEqual(intent.site.route, CONNECT_SLOT)
        self.assertIn("pads=camera,monitor", trace)
        self.assertEqual(self.apply(intent), edited)
        for fact, reason in ((frozenset({"NV12"}), "no-intersection"), ("denied", "denied"), (None, "unknown-pad")):
            with self.subTest(reason=reason):
                self.caps[key] = fact
                intents, trace = self.ask(line)
                self.assertEqual(intents, ())
                self.assertIn(f"result={reason}", trace)
                self.assertIsNone(self.apply(intent))

    def test_author_changes_policy_without_editing_router_or_mount_json(self):
        script = Path(__file__).with_name("gst-domain.nu")
        local = "^gst-launch-1.0 videotestsrc ! 'video/x-raw,format=R⌶' ! videoconvert | lines"
        remote = "^ssh render 'gst-launch-1.0 videotestsrc ! video/x-raw,format=R⌶ ! videoconvert' | lines"
        self.batch_fixtures(local, remote, *(line.replace("R⌶", "RGB") for line in (local, remote)))
        for world in (LOCAL_GST_WORLD, "render"):
            self.caps[world, "src", "videotestsrc"] = frozenset({"RGB", "RGBA"})
            self.caps[world, "sink", "videoconvert"] = frozenset({"RGB", "RGBA"})
        old = tuple(self.ask(line)[0][1] for line in (local, remote))
        authored = subprocess.run([shutil.which("nu"), "-n", str(script), "RGB"],
                                  check=True, capture_output=True, text=True, timeout=90)
        self.packs = compile_packs(self.rows, [json.loads(authored.stdout)])
        for line, stale in zip((local, remote), old):
            (edit,), _ = self.ask(line)
            self.assertIsNone(self.apply(stale))
            self.assertEqual(self.apply(edit), line.replace("R⌶", "RGB"))

    def test_acceptance_rechecks_revision_policy_and_exact_inventory_slice(self):
        case = "^ssh render 'gst-launch-1.0 videotestsrc ! video/x-raw,format=R⌶ ! videoconvert'"
        self.batch_fixtures(case, case.replace("R⌶", "RGBA"))
        (intent,), _ = self.ask(case)
        self.assertIsNone(self.apply(intent, revision=5))
        self.assertIsNone(self.apply(intent, policy=2))
        self.caps["foreign", "sink", "videoconvert"] = frozenset({"RGB"})
        self.assertIsNotNone(self.apply(intent))
        self.caps["render", "sink", "videoconvert"] = frozenset({"RGB"})
        self.assertIsNone(self.apply(intent))

    def test_pinned_caps_rejects_alias_rebinding_even_with_identical_pad_facts(self):
        from quote_lens import FIXTURE_WORLD

        case = "^ssh render 'gst-launch-1.0 videotestsrc ! video/x-raw,format=R⌶ ! videoconvert' | lines"
        edited = case.replace("R⌶", "RGBA")
        self.batch_fixtures(case, edited)
        rebound = replace(FIXTURE_WORLD, address="192.0.2.20")
        facts = {(endpoint, direction, element): caps
                 for endpoint in (FIXTURE_WORLD, rebound)
                 for (_, direction, element), caps in self.caps.items()}
        self.caps = PinnedCaps({"render": FIXTURE_WORLD}, facts, grant_generation=1)
        (old,), _ = self.ask(case)
        self.assertEqual(self.apply(old), edited)
        self.caps = PinnedCaps({"render": rebound}, facts, grant_generation=1)
        (fresh,), _ = self.ask(case)
        self.assertEqual(fresh.value, old.value)
        self.assertIsNone(self.apply(old))
        self.assertEqual(self.apply(fresh), edited)
        class UnreadableInventory(dict):
            def get(self, *_):
                raise AssertionError("an unresolved or denied route must not read pad facts")

        for worlds, reason in (({}, "unresolved-world"), ({"render": "denied"}, "denied")):
            with self.subTest(reason=reason):
                self.caps = PinnedCaps(worlds, UnreadableInventory(facts), grant_generation=2)
                offers, trace = self.ask(case)
                self.assertFalse(offers)
                self.assertIn(f"result={reason} reads= fallback=none", trace)
                self.assertIsNone(self.apply(old))
        # Restoring the original endpoint and identical facts is not a
        # continuation of the former grant.
        self.caps = PinnedCaps({"render": FIXTURE_WORLD}, facts, grant_generation=3)
        self.assertIsNone(self.apply(old))
        (restored,), _ = self.ask(case)
        self.assertEqual(self.apply(restored), edited)

    def test_pack_cannot_attach_a_new_adapter_or_authority(self):
        for row in ({"slot": ["ssh", "tail"], "adapter": "subprocess"},
                    {"slot": ["ssh", "tail"], "adapter": "posix-gst", "network": True}):
            with self.assertRaises(ValueError):
                compile_packs([row])

    def test_unimporting_a_pack_does_not_change_the_ast_or_keep_its_intent(self):
        case = "^ssh render 'gst-launch-1.0 videotestsrc ! video/x-raw,format=R⌶ ! videoconvert'"
        (intent,), _ = self.ask(case)
        empty = compile_packs([])
        self.assertIsNone(accept(self.nu, empty, intent, intent.original, 4, 1, self.fields, self.caps))
        self.assertEqual(offer(self.nu, empty, intent.original, intent.site.start + 1, 4, 1,
                               self.fields, self.caps), ((), "unowned-fixture-site"))

    def test_child_syntax_outside_the_fixture_is_not_claimed_to_have_an_edit(self):
        selector = "^kubectl get shirts --field-selector 'spec.⌶=blue,bad suffix' --context demo"
        graph = "^ssh render 'gst-launch-1.0 videotestsrc ! video/x-raw,format=R⌶ ! videoconvert ; other'"
        self.batch_fixtures(selector, graph)
        for case in (selector, graph):
            with self.subTest(case=case):
                self.assertEqual(self.ask(case)[0], ())

    def test_authored_grammar_uses_the_retained_closer(self):
        original = "^fixture inspect --expr '(j⌶)' | lines"
        bracket = original.replace("j⌶)", "j⌶]")
        wrong = original.replace("j⌶)", "j⌶}")
        self.batch_fixtures(original, original.replace("j⌶", "json"), bracket,
                            bracket.replace("j⌶", "juice"), wrong)
        (intent,), trace = self.ask(original)
        self.assertIn("grammar=fixture.expr", trace)
        self.assertEqual(intent.value, "json")
        self.assertEqual(self.apply(intent), original.replace("j⌶", "json"))
        (other,), _ = self.ask(bracket)
        self.assertEqual(other.value, "juice")
        self.assertEqual(self.ask(wrong)[0], ())

    def test_new_command_is_registered_by_data_alone(self):
        self.packs = compile_packs([{
            "slot": ["new-command", "--choice"], "adapter": "regular",
            "grammar": 'syntax new.choice over chars { root = "(" ("red" | "blue") ")" }',
        }])
        source = "^new-command --choice '(bl⌶)' | lines"
        (intent,), trace = self.ask(source)
        self.assertIn("grammar=new.choice", trace)
        self.assertEqual(self.apply(intent), source.replace("bl⌶", "blue"))

    def test_ambiguous_nested_candidate_does_not_suppress_a_proved_sibling(self):
        self.packs = compile_packs([{
            "slot": ["fixture", "--devices"], "adapter": "regular",
            "grammar": 'syntax devices over chars {\n root = "west," '
                       '(device | alternate) ",west"\n'
                       ' device = name:("east" | "edge")\n'
                       ' alternate = other:"east"\n}',
            "capture": "device.name", "constraint": "distinct",
        }])
        source = "^fixture --devices 'west,e⌶,west' | lines"
        (intent,), trace = self.ask(source)
        self.assertIn("unproved-capture=east", trace)
        self.assertEqual(self.apply(intent), source.replace("e⌶", "edge"))

    def test_runtime_branch_exhaustion_keeps_only_the_already_proved_edit(self):
        # Both names pass the untagged recognizer. The high-fanout continuation
        # is reached only after reading `bet`, not while compiling the grammar.
        tail = " | ".join('"x"' for _ in range(33))
        row = {"slot": ["fixture", "--devices"], "adapter": "regular", "capture": "device.name",
               "grammar": 'syntax devices over chars {\n root = device ",x" | "bet" "," fanout\n'
                          f' device = name:"amber"\n fanout = {tail}\n}}'}
        self.packs = compile_packs([row])
        source = "^fixture --devices '⌶,x' | lines"
        (intent,), trace = self.ask(source)
        self.assertEqual(trace, "owner=grammar.literal grammar=devices result=owned(opaque: budget) "
                                "limit=live-interpretations:32 fallback=none")
        self.assertEqual(self.apply(intent), source.replace("⌶", "amber"))
        self.packs = compile_packs([{**row, "constraint": "distinct"}])
        self.assertEqual(self.ask(source), ((), trace))

    def test_runtime_intent_cap_does_not_return_the_unexamined_tail(self):
        words = tuple(f"a{first}{second}" for first in "abc" for second in "abcdefghijklmnopqrstuvwxyz")
        rules = " | ".join(f'"{word}"' for word in words)
        self.packs = compile_packs([{
            "slot": ["fixture", "--devices"], "adapter": "regular",
            "grammar": f"syntax devices over chars {{ root = {rules} }}",
        }])
        source = "^fixture --devices 'a⌶' | lines"
        original = source.replace("⌶", "")
        expected_edits = tuple(source.replace("a⌶", word) for word in words[:64])
        shapes = self.nu.ast_lines((original, *expected_edits))
        parsed = []

        class BoundedOracle:
            def ast(self, text):
                parsed.append(text)
                return shapes[text]

        self.nu = BoundedOracle()
        offers, trace = self.ask(source)
        self.assertIn("limit=intents:64 fallback=none", trace)
        self.assertEqual(tuple(intent.value for intent in offers), words[:64])
        self.assertEqual(parsed, [original, *expected_edits])

    def test_unfinished_argument_uses_virtual_closers_without_writing_them(self):
        row = {"slot": ["fixture", "--devices"], "adapter": "regular", "capture": "device.name",
               "recover-closers": [")", "]", "}"],
               "grammar": 'syntax nested over chars {\n root = "(" (device ",west)" | alternate ",west]" '
                          '| device ",west}")\n device = name:("east" | "edge")\n alternate = other:"east"\n}'}
        self.packs = compile_packs([row])
        source = "^fixture --devices '(e⌶,west' | lines"
        (intent,), trace = self.ask(source)
        self.assertIn("unproved-capture=east virtual-closers=)]}", trace)
        self.assertIn("proved-capture=edge virtual-closers=)}", trace)
        self.assertEqual(self.apply(intent), "^fixture --devices '(edge,west' | lines")

        explicit = source.replace("west'", "west)'")
        offers, trace = self.ask(explicit)
        self.assertEqual([intent.value for intent in offers], ["east", "edge"])
        self.assertNotIn("virtual-closers=)", trace)

        with self.assertRaisesRegex(ValueError, "EOF recovery"):
            compile_packs([{**row, "recover-closers": ["x"]}])

    def test_runtime_projected_byte_cap_is_not_a_character_cap(self):
        source = "^fixture inspect --expr '(j⌶" + "日" * 2800 + ")' | lines"
        self.assertEqual(self.ask(source), ((), "owner=grammar.literal grammar=fixture.expr "
                                             "result=owned(opaque: budget) limit=projected-bytes:8192 fallback=none"))

    def test_nested_router_and_resource_check_share_request_caps(self):
        left = '^ssh render \'ffmpeg -filter_complex "[0:v]split[out_main][out_copy]" -map "[out_'
        source = left + ']" -map "[out_main]"\' | lines'
        self.batch_fixtures(source, source.replace('-map "[out_]"', '-map "[out_copy]"'))
        shapes = self.nu.ast(source)

        def ask(budget):
            return offer_at_ast(self.nu, self.packs, source, len(left.encode()), 4, 1,
                                self.fields, self.caps, shapes, budget=budget)

        sufficient = SearchBudget(steps=1000, frames=4)
        (proved,), _ = ask(sufficient)
        self.assertEqual(proved.value, "out_copy")
        self.assertEqual(sufficient.frames, 0)
        for frames, owner in ((2, "ffmpeg-map-v2"), (3, "filtergraph")):
            self.assertEqual(ask(SearchBudget(frames=frames)), (
                (), f"owner={owner} result=owned(opaque: budget) limit=frame-depth fallback=none"))
        spent = 1000 - sufficient.steps
        self.assertEqual(ask(SearchBudget(steps=spent - 1)), (
            (), "owner=filtergraph result=owned(opaque: budget) limit=shared-steps fallback=none"))

    def test_nested_exhaustion_seals_late_provider_and_keeps_prior_edit(self):
        left = '^ssh render \'ffmpeg -filter_complex "[0:v]split[out_main][out_copy]" -map "[out_'
        source = left + ']"\' | lines'
        self.batch_fixtures(source, source.replace('-map "[out_]"', '-map "[out_copy]"'))
        shapes = self.nu.ast(source)
        point = len(left.encode())

        def validate(value, budget):
            site = locate(self.nu, self.packs, source, point, shapes, budget)
            values, dependencies, _ = choices(self.packs, site, self.fields, self.caps, budget)
            intent = Intent(value, site, 4, 1, dependencies, source, point)
            return intent if value in values and lift(self.nu, self.packs, intent, source, shapes) else None

        def late_validation(data, budget):
            self.fail("a sealed request must not inspect or validate late data")

        measure = SearchBudget(steps=1000)
        site = locate(self.nu, self.packs, source, point, shapes, measure)
        choices(self.packs, site, self.fields, self.caps, measure)
        early_cost = 1000 - measure.steps
        request = Request(4, 1, SearchBudget(steps=2 + 1 + early_cost + 16))
        early, late = request.admit(validate), request.admit(late_validation)
        request.receive(early, 3, 1, "out_copy")
        self.assertEqual(request.proved, [])
        request.receive(early, 4, 1, "out_copy")
        (proved,) = request.proved
        self.assertEqual(proved.value, "out_copy")

        # A dependent provider still needs a complete child-routing proof. Give
        # that branch only the steps it takes to reach, but not finish, FFmpeg.
        self.assertEqual(request.budget.steps, 16)
        request.run(lambda budget: locate(self.nu, self.packs, source, point, shapes, budget))
        self.assertTrue(request.sealed)
        self.assertIn("owner=ffmpeg-map-v2 result=owned(opaque: budget) limit=shared-steps fallback=none", request.trace)
        request.receive(late, 4, 1, "out_main")
        self.assertEqual(request.proved, [proved])
        self.assertEqual(request.trace[-1], "provider=discarded reason=request-sealed")

    def test_filtergraph_suffix_reserves_a_real_declared_label(self):
        source = "^ffmpeg -filter_complex '[0:v]split[out_main][out_copy]' -map '[out_⌶]' -map '[out_main]' | lines"
        duplicate = source.replace(" | lines", " -map '[out_main]' | lines")
        self.batch_fixtures(source, source.replace("out_⌶", "out_copy"), duplicate)
        (intent,), trace = self.ask(source)
        self.assertEqual(trace, "owner=filtergraph.map-label declared=out_main,out_copy reserved=out_main "
                         "route=ffmpeg-map-v2:map-value")
        self.assertEqual(intent.value, "out_copy")
        self.assertEqual(self.apply(intent), source.replace("out_⌶", "out_copy"))
        without_filter_pack = {key: pack for key, pack in self.packs.items() if key != ("ffmpeg", "-map")}
        self.assertIsNone(accept(self.nu, without_filter_pack, intent, intent.original, 4, 1,
                                 self.fields, self.caps))
        refused, trace = self.ask(duplicate)
        self.assertEqual(refused, ())
        self.assertIn("result=unproved-resource-state", trace)

    def test_same_filter_router_runs_inside_ssh_shell_view(self):
        source = '''^ssh render 'ffmpeg -filter_complex "[0:v]split[out_main][out_copy]" -map "[out_⌶]" -map "[out_main]"' | lines'''
        incomplete = (source.replace('-map "[out_main]"', '-map'),
                      source.replace('-map "[out_main]"', '-- "[out_main]"'))
        dynamic = tuple(source.replace('"[0:v]split[out_main][out_copy]"', tail) for tail in (
            '"$GRAPH"', '"`dynamic`"', '"[0:v]split[out_main][out_copy]" && unexpected',
        ))
        self.batch_fixtures(source, source.replace("out_⌶", "out_copy"), *incomplete, *dynamic)
        (intent,), trace = self.ask(source)
        self.assertEqual(intent.site.world, "render")
        self.assertEqual(intent.site.route, ("ffmpeg", "-map"))
        self.assertIn("reserved=out_main", trace)
        self.assertIn("route=openssh-v1:after-destination/static-shell/ffmpeg-map-v2:map-value", trace)
        self.assertEqual(self.apply(intent), source.replace("out_⌶", "out_copy"))
        all_packs = self.packs
        for route in (("ssh", "tail"), ("ffmpeg", "-map"), ("kubectl", "get", "--field-selector")):
            with self.subTest(removed=route):
                self.packs = {key: pack for key, pack in all_packs.items() if key != route}
                if route[0] == "kubectl":
                    self.assertEqual(self.ask(source)[0], (intent,))
                    self.assertEqual(self.apply(intent), source.replace("out_⌶", "out_copy"))
                else:
                    self.assertEqual(self.ask(source)[0], ())
                    self.assertIsNone(self.apply(intent))
        self.packs = all_packs
        for replaced in incomplete:
            self.assertEqual(self.ask(replaced)[0], ())
        for unsafe in dynamic:
            with self.subTest(unsafe=unsafe):
                self.assertEqual(self.ask(unsafe), (
                    (), "owner=ssh.tail phase=after-destination result=opaque fallback=none"))

    def test_ffmpeg_output_group_corpus_local_and_projected(self):
        graph = "[0:v]split[out_main][out_copy]"
        active, other = "[out_⌶]", "[out_main]"
        cases = (
            f'-map "{active}" -c copy out.mp4 -map "{other}" copy.mp4',
            f'-map "{active}" -c:v libx264 out.mp4 -map "{other}" copy.mp4',
            f'-map "{active}" -b:v 500k out.mp4 -map "{other}" copy.mp4',
            f'-map "{active}" -metadata "title=Preview" out.mp4 -map "{other}" copy.mp4',
            f'-map "{active}" -pix_fmt yuv420p out.mp4 -map "{other}" copy.mp4',
            f'-map "{active}" -threads 1 out.mp4 -map "{other}" copy.mp4',
            f'-map "{active}" -f matroska ./out.mkv -map "{other}" ./copy.mkv',
            f'-map "{other}" out.mp4 -map "{active}" b.mp4',
            f'-map "{other}" -c:v libx264 out.mp4 -map "{active}" -b:v 1M b.mp4',
            f'-map "{active}" -map "{other}" -metadata "title=Pair" /tmp/pair.mkv',
            f'-map "{other}" first.mp4 -map "{active}" -f null -',
            f'-map "{active}" -c copy - -map "{other}" second.mp4',
        )
        fixtures = []
        for tail in cases:
            command = f'ffmpeg -filter_complex "{graph}" {tail}'
            fixtures.extend(("^" + command.replace('"', "'") + " | lines", f"^ssh render '{command}' | lines"))
        shapes = self.nu.ast_lines(text for marked in fixtures
                                   for text in (marked.replace("⌶", ""), marked.replace("out_⌶", "out_copy")))

        class CorpusOracle:
            ast = staticmethod(shapes.__getitem__)

        self.nu = CorpusOracle()
        for source in fixtures:
            with self.subTest(source=source):
                (intent,), trace = self.ask(source)
                self.assertEqual(intent.value, "out_copy")
                self.assertIn("reserved=out_main", trace)
                self.assertEqual(self.apply(intent), source.replace("out_⌶", "out_copy"))

    def test_ffmpeg_post_edit_graph_proof_rejects_retained_suffix_reservation(self):
        marked = ('^ssh render \'ffmpeg -filter_complex "[0:v]split[out_main][out_copy]" '
                  '-map "[out_⌶]" first.mp4 -map "[out_main]" second.mp4\' | lines')
        left, right = marked.split("⌶")
        source = left + right
        good = marked.replace("out_⌶", "out_copy")
        duplicate = marked.replace("out_⌶", "out_main")
        shapes = self.nu.ast_lines((source, good, duplicate))

        class Oracle:
            ast = staticmethod(shapes.__getitem__)

        (intent,), trace = offer_at_ast(Oracle(), self.packs, source, len(left.encode()), 4, 1,
                                        self.fields, self.caps, shapes[source])
        self.assertIn("reserved=out_main", trace)
        self.assertEqual(lift(Oracle(), self.packs, intent, source, shapes[source]), good)
        measured = SearchBudget(steps=1000, frames=4)
        self.assertEqual(accept(Oracle(), self.packs, intent, source, 4, 1, self.fields, self.caps,
                                budget=measured), good)
        needed = 1000 - measured.steps
        self.assertEqual(measured.frames, 4)
        self.assertIsNone(accept(Oracle(), self.packs, intent, source, 4, 1, self.fields, self.caps,
                                 budget=SearchBudget(steps=needed - 1, frames=4)))
        # Both replacements have valid source/argv structure. The duplicated
        # label must fail in the post-edit resource check itself.
        post = locate(Oracle(), self.packs, duplicate, len(left.encode()) + len("main"), shapes[duplicate])
        self.assertEqual((post.role, post.lookup), (intent.site.role, intent.site.lookup))
        self.assertEqual(post.prefix, "out_main")
        self.assertTrue(retained_shapes_match(shapes[source], shapes[duplicate], intent.site.shape_index, 4))
        self.assertIsNone(lift(Oracle(), self.packs, replace(intent, value="out_main"), source, shapes[source]))

    def test_ffmpeg_opaque_suffix_reports_argv_state_and_token(self):
        command = 'ffmpeg -filter_complex "[0:v]split[out_main][out_copy]" -map "[out_⌶]"'
        cases = (
            ("-unknown operand", "after-map argv[5]='-unknown' result=unrecognized-token"),
            ("-c", "output-option-value argv[6]=<end> result=incomplete-argv"),
            ("out.mp4 -unknown", "between-outputs argv[6]='-unknown' result=unrecognized-token"),
        )
        self.batch_fixtures(*(f"^ssh render '{command} {tail}' | lines" for tail, _ in cases))
        for tail, expected in cases:
            with self.subTest(tail=tail):
                offers, trace = self.ask(f"^ssh render '{command} {tail}' | lines")
                self.assertFalse(offers)
                self.assertIn("route=openssh-v1:after-destination/static-shell/ffmpeg-map-v2:" + expected, trace)

    @unittest.skipUnless(shutil.which("ffmpeg"), "FFmpeg vendor oracle is not installed")
    def test_ffmpeg_stdout_edit_runs_under_local_null_muxer(self):
        source = ('^ssh render \'ffmpeg -filter_complex "[0:v]split[out_main][out_copy]" '
                  '-map "[out_main]" -f null first.mp4 -map "[out_⌶]" -f null -\' | lines')
        (intent,), _ = self.ask(source)
        edited = self.apply(intent)
        self.assertEqual(edited, source.replace("out_⌶", "out_copy"))
        argv, _ = child_argv(edited.split("'")[1])
        args = ["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i", "color=size=16x16:duration=0.04"]
        result = subprocess.run([argv[0], *args, *argv[1:]], capture_output=True, timeout=15)
        self.assertEqual((result.returncode, result.stdout), (0, b""), result.stderr)

    def test_ffmpeg_map_empty_label_keeps_delimiters(self):
        source = "^ffmpeg -filter_complex '[0:v]split[out_main][out_copy]' -map '[⌶]' -map '[out_main]' out.mkv"
        (edit,), _ = self.ask(source)
        self.assertEqual(edit.site.start, edit.site.end)
        self.assertEqual(self.apply(edit), source.replace("⌶", "out_copy"))

    def test_empty_jump_host_has_a_zero_width_original_span(self):
        sources = tuple(f"^ssh -J '{operand}' target | lines"
                        for operand in ("build,⌶", "user@⌶", "build,user@⌶:22,desk"))
        hosts = {"build", "desk", "east", "[2001:db8::1]"}
        self.batch_fixtures(*sources, *(source.replace("⌶", host) for source in sources for host in sorted(hosts)))
        for source in sources:
            with self.subTest(source=source):
                offers, trace = self.ask(source)
                self.assertEqual({intent.value for intent in offers}, hosts)
                self.assertIn("owner=grammar.capture", trace)
                for intent in offers:
                    self.assertEqual(intent.site.start, intent.site.end)
                    self.assertEqual(self.apply(intent), source.replace("⌶", intent.value))

    def test_jumplist_capture_authoring_edits_only_the_middle_host(self):
        source = "^ssh -J 'build,e⌶,desk' target | lines"
        self.batch_fixtures(source, source.replace("e⌶", "east"), source.replace(",desk", ",unknown"))
        (intent,), trace = self.ask(source)
        self.assertEqual(trace, "owner=grammar.capture grammar=jumplist witnesses=east:hop.host[2]")
        self.assertEqual(self.apply(intent), source.replace("e⌶", "east"))
        self.assertEqual(self.ask(source.replace(",desk", ",unknown"))[0], ())

    def test_jumplist_host_capture_preserves_user_port_and_ipv6(self):
        source = "^ssh -J 'build,user@ea⌶:2222,dev@[2001:db8::1]:22' target | lines"
        unclosed = source.replace("[2001:db8::1]", "[2001:db8::1")
        user = "^ssh -J 'us⌶@east:22' target"
        self.batch_fixtures(source, source.replace("ea⌶", "east"), unclosed, user)
        (intent,), trace = self.ask(source)
        self.assertIn("east:hop.host[2]", trace)
        self.assertEqual(self.apply(intent), source.replace("ea⌶", "east"))
        self.assertEqual(self.ask(unclosed)[0], ())
        self.assertEqual(self.ask(user)[0], ())

    def test_ssh_profile_controls_jump_grammar_after_destination(self):
        tail = "-J 'build,e⌶,desk'"
        case = f"^ssh web {tail}"
        (intent,), trace = self.ask(case)
        self.assertIn("east:hop.host[2]", trace)
        self.assertEqual(self.apply(intent), case.replace("e⌶", "east"))
        for prefix in ("^ssh -- web", "^ssh web --", "^ssh web command"):
            with self.subTest(prefix=prefix):
                self.assertEqual(self.ask(f"{prefix} {tail}"), (
                    (), "owner=ssh.tail phase=tail result=opaque fallback=none"))

    def test_authored_distinct_constraint_reads_the_retained_occurrences(self):
        # A separate synthetic tool. This is not a claim that repeated jump
        # hosts are universally forbidden by OpenSSH.
        self.packs = compile_packs([{
            "slot": ["fixture", "--devices"], "adapter": "regular",
            "grammar": 'syntax devices over chars {\n root = device ("," device)*\n'
                       ' device = name:("east" | "edge" | "west")\n}',
            "capture": "device.name", "constraint": "distinct",
        }])
        source = "^fixture --devices 'west,e⌶,east' | lines"
        (intent,), trace = self.ask(source)
        self.assertEqual(intent.value, "edge")
        self.assertIn("distinct-blocked=east:device.name[2]=device.name[3]", trace)
        self.assertEqual(self.apply(intent), source.replace("e⌶", "edge"))
        self.assertEqual(tuple(item.value for item in self.ask(source.replace(",east", ""))[0]),
                         ("east", "edge"))
        broken = source.replace(",east'", ",east,west'")
        (repair,), trace = self.ask(broken)
        self.assertIn("retained-distinct-violations=device.name[1]=device.name[4]", trace)
        self.assertIn("distinct-blocked=east:device.name[2]=device.name[3]", trace)
        self.assertEqual(self.apply(repair), broken.replace("e⌶", "edge"))


if __name__ == "__main__":
    unittest.main(verbosity=2)
