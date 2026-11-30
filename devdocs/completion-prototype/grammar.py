"""A bounded regular grammar compiler for the completion experiment.

Supports quoted literals, EBNF `|`, grouping, `?`, `*`, `+`, nonrecursive
named rules and tagged atoms. No tokenizer hooks or semantic actions.
"""

from __future__ import annotations

from collections import defaultdict
from dataclasses import dataclass
import json
import re
from string import ascii_letters, digits
from types import MappingProxyType
import unittest


HEADER = re.compile(r"\s*syntax\s+([a-zA-Z0-9_.-]+)\s+over\s+(chars|argv)\s*\{\s*(.*?)\s*}\s*\Z", re.S)
TOKEN = re.compile(r'\s+|"(?:[^"\\]|\\.)*"|[|()?*+:]|[a-zA-Z][a-zA-Z0-9_-]*')
RULE = re.compile(r"^[ \t]*([a-zA-Z][a-zA-Z0-9_-]*)[ \t]*=", re.M)
MAX_STATES = 512
MAX_INPUT = 4096
MAX_WITNESS_STEPS = 8192


class Exhausted(Exception):
    """A runtime limit, distinct from a negative or ambiguous proof."""


@dataclass
class SearchBudget:
    steps: int = 65536
    branches: int = 32
    intents: int = 64
    projected_bytes: int = 8192
    frames: int = 8
    frame: str = "outer"

    def enter(self, frame, projected):
        """Descend along this request's single active projection path."""
        self.frame = frame
        if self.frames == 0:
            raise Exhausted("frame-depth")
        self.frames -= 1
        if projected > self.projected_bytes:
            raise Exhausted(f"projected-bytes:{self.projected_bytes}")
        self.spend()

    def spend(self, work=1):
        self.steps -= work
        if self.steps < 0:
            raise Exhausted("shared-steps")


@dataclass(frozen=True)
class Grammar:
    name: str
    alphabet: str
    entry: int
    final: int
    edges: dict
    lexemes: tuple[str, ...]
    tags: dict

    def symbols(self, source):
        if self.alphabet == "chars" and isinstance(source, str):
            return tuple(source)
        if self.alphabet == "argv" and isinstance(source, tuple) and all(isinstance(w, str) for w in source):
            return source
        raise ValueError(f"expected {self.alphabet} input")

    def closure(self, states, budget=None):
        seen = set(states)
        stack = list(states)
        while stack:
            if budget is not None:
                budget.spend()
            for target in self.edges.get((stack.pop(), None), ()):
                if target not in seen:
                    seen.add(target)
                    stack.append(target)
        return frozenset(seen)

    def advance(self, states, symbols, budget=None):
        for symbol in symbols:
            if budget is not None:
                budget.spend(len(states) + 1)
            states = self.closure({n for state in states for n in self.edges.get((state, symbol), ())}, budget)
            if not states:
                break
        return states

    def accepts(self, source):
        tokens = self.symbols(source)
        return len(tokens) <= MAX_INPUT and self.final in self.advance(self.closure({self.entry}), tokens)

    def at_hole(self, before, typed, after):
        return tuple(self.iter_at_hole(before, typed, after))

    def iter_at_hole(self, before, typed, after, budget=None):
        """Remove the active atom. Keep the complete suffix, including punctuation."""
        left, right = self.symbols(before), self.symbols(after)
        if len(left) + len(right) + len(typed) > MAX_INPUT:
            if budget is not None:
                raise Exhausted(f"grammar-symbols:{MAX_INPUT}")
            return
        prefix = self.advance(self.closure({self.entry}, budget), left, budget)
        for word in self.lexemes:
            if budget is not None:
                budget.spend()
            if not word.startswith(typed):
                continue
            middle = self.symbols(word if self.alphabet == "chars" else (word,))
            if len(left) + len(middle) + len(right) > MAX_INPUT:
                if budget is not None:
                    raise Exhausted(f"grammar-symbols:{MAX_INPUT}")
                continue
            if self.final in self.advance(self.advance(prefix, middle, budget), right, budget):
                yield word

    def captures(self, source, budget=None):
        """One exact capture witness; ambiguous or over-budget input has no witness."""
        tokens = self.symbols(source)
        if len(tokens) > MAX_INPUT:
            return None
        frontier = [(self.entry, 0, (), ())]
        pending = set(frontier)
        visited, accepted = set(), set()
        steps = 0

        def enqueue(item):
            if item not in pending and item not in visited:
                if budget is not None and len(pending) >= budget.branches:
                    raise Exhausted(f"live-interpretations:{budget.branches}")
                frontier.append(item)
                pending.add(item)

        while frontier:
            steps += 1
            if steps > MAX_WITNESS_STEPS:
                if budget is not None:
                    raise Exhausted(f"capture-steps:{MAX_WITNESS_STEPS}")
                return None
            if budget is not None:
                budget.spend()
            item = frontier.pop()
            pending.remove(item)
            visited.add(item)
            state, pos, opened, closed = item
            if state == self.final and pos == len(tokens) and not opened:
                accepted.add(closed)
                if len(accepted) > 1:
                    return None
            if pos < len(tokens):
                for end in self.edges.get((state, tokens[pos]), ()):
                    enqueue((end, pos + 1, opened, closed))
            for end in self.edges.get((state, None), ()):
                tag = self.tags.get((state, end))
                if tag is None:
                    enqueue((end, pos, opened, closed))
                elif tag[0] == "open":
                    enqueue((end, pos, (*opened, (tag[1], pos)), closed))
                elif opened and opened[-1][0] == tag[1]:
                    enqueue((end, pos, opened[:-1], (*closed, (tag[1], opened[-1][1], pos))))
        return next(iter(accepted), None)

    def captured_at_hole(self, before, typed, after, role):
        """Return the replacement, capture ordinal and ordered values for that role."""
        for word in self.at_hole(before, typed, after):
            row = self.capture_candidate(before, word, after, role)
            if row is not None:
                yield row

    def capture_candidate(self, before, word, after, role, budget=None):
        left, right = self.symbols(before), self.symbols(after)
        middle = self.symbols(word if self.alphabet == "chars" else (word,))
        joined = (*left, *middle, *right)
        witness = self.captures("".join(joined) if self.alphabet == "chars" else joined, budget)
        if witness is None:
            return None
        matches = [(start, end) for key, start, end in witness if key == role]
        active = [ordinal for ordinal, span in enumerate(matches, 1)
                  if span == (len(left), len(left) + len(middle))]
        if len(active) == 1:
            values = tuple("".join(joined[start:end]) if self.alphabet == "chars"
                           else joined[start:end] for start, end in matches)
            return word, active[0], values
        return None


class Compiler:
    def __init__(self, rules, alphabet):
        self.tokens, self.active = (), ()
        self.at = self.count = 0
        self.rules = rules
        self.edges = defaultdict(set)
        self.tags = {}
        self.lexemes = set()
        self.alphabet = alphabet

    def rule(self, name, depth):
        if name in self.active or depth > 16:
            raise ValueError("recursive rule or nesting over budget")
        if name not in self.rules:
            raise ValueError(f"unknown rule {name}")
        tokens, at, active = self.tokens, self.at, self.active
        self.tokens, self.at, self.active = self.rules[name], 0, (*active, name)
        result = self.alternation(depth)
        if self.tokens[self.at] is not None:
            raise ValueError(f"unexpected trailing syntax in {name}")
        self.tokens, self.at, self.active = tokens, at, active
        return result

    def state(self):
        if self.count == MAX_STATES:
            raise ValueError("grammar exceeds state budget")
        self.count += 1
        return self.count

    def take(self, token):
        if self.tokens[self.at] == token:
            self.at += 1
            return True
        return False

    def link(self, start, end, symbol=None):
        self.edges[start, symbol].add(end)

    def alternation(self, depth):
        if depth > 16:
            raise ValueError("grammar exceeds nesting budget")
        start, end = self.state(), self.state()
        while True:
            a, b = self.sequence(depth)
            self.link(start, a)
            self.link(b, end)
            if not self.take("|"):
                return start, end

    def sequence(self, depth):
        start = end = self.state()
        while self.tokens[self.at] not in (None, ")", "|"):
            a, b = self.atom(depth)
            self.link(end, a)
            end = b
        if start == end:
            raise ValueError("empty alternative; use an explicit optional group")
        return start, end

    def atom(self, depth):
        capture = None
        if self.tokens[self.at + 1] == ":":
            name = self.tokens[self.at]
            if not name[0].isalpha():
                raise ValueError("expected a capture name")
            capture = f"{self.active[-1]}.{name}"
            self.at += 2
        if self.take("("):
            a, b = self.alternation(depth + 1)
            if not self.take(")"):
                raise ValueError("expected closing group")
        else:
            token = self.tokens[self.at]
            if not token:
                raise ValueError("expected quoted literal or rule name")
            self.at += 1
            if token.startswith('"'):
                literal = json.loads(token)
                if not literal:
                    raise ValueError("empty literals are not supported")
                self.lexemes.add(literal)
                a = b = self.state()
                for symbol in literal if self.alphabet == "chars" else (literal,):
                    target = self.state()
                    self.link(b, target, symbol)
                    b = target
            elif token == "ascii-identifier" and token not in self.rules and self.alphabet == "chars":
                # A lexical class validates external candidates. It contributes no
                # candidate strings of its own to the finite enumerator.
                a, b = self.state(), self.state()
                for symbol in ascii_letters + "_":
                    self.link(a, b, symbol)
                for symbol in ascii_letters + digits + "_":
                    self.link(b, b, symbol)
            else:
                a, b = self.rule(token, depth + 1)
        if capture is not None:
            start, end = self.state(), self.state()
            self.link(start, a)
            self.link(b, end)
            self.tags[start, a] = ("open", capture)
            self.tags[b, end] = ("close", capture)
            a, b = start, end
        op = self.tokens[self.at]
        if op in ("?", "*", "+"):
            self.at += 1
            start, end = self.state(), self.state()
            self.link(start, a)
            self.link(b, end)
            if op != "+":
                self.link(start, end)
            if op != "?":
                self.link(b, a)
            return start, end
        return a, b


def compile_grammar(source):
    if not isinstance(source, str) or len(source) > MAX_INPUT or not (match := HEADER.fullmatch(source)):
        raise ValueError("expected a bounded `syntax NAME over chars|argv { root = ... }` declaration")
    name, alphabet, body = match.groups()
    heads = list(RULE.finditer(body))
    if not heads or body[:heads[0].start()].strip():
        raise ValueError("expected a named grammar rule")
    rules = {}
    for i, head in enumerate(heads):
        name_of_rule = head[1]
        if name_of_rule in rules:
            raise ValueError(f"duplicate rule {name_of_rule}")
        text = body[head.end():heads[i + 1].start() if i + 1 < len(heads) else len(body)]
        tokens = TOKEN.findall(text)
        if "".join(tokens) != text:
            raise ValueError(f"unsupported grammar token in {name_of_rule}")
        rules[name_of_rule] = [*(token for token in tokens if not token.isspace()), None, None]
    builder = Compiler(rules, alphabet)
    entry, final = builder.rule("root", 0)
    return Grammar(name, alphabet, entry, final,
                   MappingProxyType({k: frozenset(v) for k, v in builder.edges.items()}),
                   tuple(sorted(builder.lexemes)), MappingProxyType(builder.tags))


class GrammarTests(unittest.TestCase):
    def test_right_hand_context_filters_same_prefix_literals(self):
        grammar = compile_grammar('syntax fixture over chars { root = "(" ("json" ")" | "juice" "]") }')
        self.assertEqual(grammar.at_hole("(", "j", ")"), ("json",))
        self.assertEqual(grammar.at_hole("(", "j", "]"), ("juice",))
        self.assertEqual(grammar.at_hole("(", "j", "}"), ())

    def test_argv_uses_whole_words_not_just_spelling(self):
        grammar = compile_grammar('syntax fixture over argv { root = ("-name" "a b")+ "-print"? }')
        self.assertEqual(grammar.at_hole(("-name",), "a", ("-print",)), ("a b",))
        self.assertFalse(grammar.accepts(("-name", "a", "b")))
        self.assertTrue(grammar.accepts(("-name", "a b", "-name", "a b")))

    def test_bounds_and_nondeterministic_nullable_loops(self):
        loop = compile_grammar('syntax fixture over chars { root = ("a"?)* "b" }')
        self.assertTrue(loop.accepts("ab"))
        self.assertFalse(loop.accepts("a"))
        with self.assertRaisesRegex(ValueError, "budget"):
            compile_grammar('syntax fixture over chars { root = "' + "a" * 1024 + '" }')

    def test_named_capture_keeps_the_middle_occurrence_distinct(self):
        grammar = compile_grammar('''syntax jumplist over chars {
            root = hop ("," hop)*
            hop = host:("build" | "east" | "desk")
        }''')
        self.assertEqual(grammar.captures("build,east,desk"),
                         (("hop.host", 0, 5), ("hop.host", 6, 10), ("hop.host", 11, 15)))
        self.assertEqual(list(grammar.captured_at_hole("build,", "e", ",desk", "hop.host")),
                         [("east", 2, ("build", "east", "desk"))])
        self.assertEqual(list(grammar.captured_at_hole("build,", "e", ",unknown", "hop.host")), [])

    def test_ambiguous_tags_and_recursive_rules_do_not_claim_a_capture(self):
        ambiguous = compile_grammar('syntax fixture over chars { root = left:"a" | right:"a" }')
        self.assertTrue(ambiguous.accepts("a"))
        self.assertIsNone(ambiguous.captures("a"))
        self.assertEqual(list(ambiguous.captured_at_hole("", "", "", "root.left")), [])
        with self.assertRaisesRegex(ValueError, "recursive"):
            compile_grammar('syntax fixture over chars { root = root "a" }')


if __name__ == "__main__":
    unittest.main(verbosity=2)
