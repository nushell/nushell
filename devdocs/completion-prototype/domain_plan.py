"""Sealed evaluator for the authored GStreamer caps plan."""

from __future__ import annotations

from dataclasses import dataclass
import re


@dataclass(frozen=True)
class Capture:
    value: str | tuple[str, ...]
    fragments: tuple[tuple[int, int] | None, ...]


def bind_captures(witness, atoms, token_types, origins, bindings):
    """Map grammar capture names to domain inputs using declared types.

    Each binding is (input name, grammar capture, expected type[, cardinality]).
    Default cardinality is "one"; "optional" returns None when absent, and
    "many" returns an ordered tuple. Expected type is a single lexical type
    or a tuple of lexical types. The projection supplies types and original
    byte spans in source order; None marks a synthetic fragment, not an
    editable byte range. Overlapping or backwards spans are unproved.
    """
    if not len(atoms) == len(token_types) == len(origins):
        return None
    previous_end = 0
    for origin in origins:
        if origin is None:
            continue
        start, end = origin
        if not previous_end <= start < end:
            return None
        previous_end = end
    result = {}
    for name, capture, expected, *policy in bindings:
        if name in result:
            return None
        cardinality = policy[0] if policy else "one"
        if len(policy) > 1 or cardinality not in ("one", "optional", "many"):
            return None
        spans = sorted((start, end) for tag, start, end in witness if tag == capture)
        if len(spans) != len(set(spans)) or (cardinality == "one" and len(spans) != 1) or (
                cardinality == "optional" and len(spans) > 1):
            return None
        occurrences = []
        pattern = (expected,) if isinstance(expected, str) else expected
        for start, end in spans:
            if not 0 <= start < end <= len(atoms) or tuple(token_types[start:end]) != pattern:
                return None
            value = atoms[start] if isinstance(expected, str) else tuple(atoms[start:end])
            occurrences.append(Capture(value, tuple(origins[start:end])))
        result[name] = tuple(occurrences) if cardinality == "many" else occurrences[0] if occurrences else None
    return result


def compile_plan(plan):
    def pads(node):
        op, *args = node
        if op == "pad":
            return {tuple(args)}
        return pads(args[0]) | pads(args[1]) if op == "meet" else set()

    compiled = compile_node(plan, 8)
    if pads(compiled) != {("upstream", "src"), ("downstream", "sink")}:
        raise ValueError("unsupported caps domain: both pad dependencies are required")
    return compiled


def compile_node(plan, depth):
    if depth <= 0 or not isinstance(plan, dict):
        raise ValueError("invalid domain node or depth")
    op = plan.get("op")
    if op == "meet" and set(plan) == {"op", "left", "right"}:
        return op, compile_node(plan["left"], depth - 1), compile_node(plan["right"], depth - 1)
    if op == "pad" and set(plan) == {"op", "capture", "direction"}:
        capture, direction = plan["capture"], plan["direction"]
        if (capture, direction) in (("upstream", "src"), ("downstream", "sink")):
            return op, capture, direction
    if op == "words" and set(plan) == {"op", "values"}:
        values = plan["values"]
        if isinstance(values, list) and len(values) <= 64 and all(
                isinstance(value, str) and re.fullmatch(r"[A-Z0-9]{1,16}", value) for value in values):
            return op, frozenset(values)
    raise ValueError("unsupported caps domain node")


def evaluate(plan, world, captures, inventory, budget=None, *, proof=None):
    if budget is not None:
        budget.spend()
    op, *args = plan

    def result(status, values, deps, **details):
        if proof is not None:
            proof.append({"op": op, "status": status, "values": sorted(values), **details})
        return status, values, deps

    if op == "words":
        return result("known", args[0], ())
    if op == "pad":
        capture, direction = args
        if capture not in captures:
            return result("unknown", frozenset(), (), capture=capture, direction=direction)
        key = world, direction, captures[capture]
        value = inventory.get(key)
        status = "denied" if value == "denied" else "unknown" if value is None else "known"
        return result(status, value if status == "known" else frozenset(), ((key, value),),
                      capture=capture, direction=direction)
    a, left, da = evaluate(args[0], world, captures, inventory, budget, proof=proof)
    left_index = len(proof) - 1 if proof is not None else None
    b, right, db = evaluate(args[1], world, captures, inventory, budget, proof=proof)
    right_index = len(proof) - 1 if proof is not None else None
    status = "denied" if "denied" in (a, b) else "unknown" if "unknown" in (a, b) else "known"
    return result(status, left & right, da + db, inputs=[left_index, right_index])
