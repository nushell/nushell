"""Bounded request state. Workers supply data; the editor owns publication."""

from collections import deque
from concurrent.futures import ThreadPoolExecutor
from threading import Event, Lock
import unittest

from grammar import Exhausted, SearchBudget


class Request:
    def __init__(self, revision, policy, budget=None, *, max_pending=64):
        self.snapshot = revision, policy
        self.budget = SearchBudget() if budget is None else budget
        self.owner = None
        self.sealed = False
        self.pending = {}
        self.max_pending = max_pending
        self.reported_saturation = False
        self.proved = []
        self.trace = []

    def run(self, analyze):
        """Charge shared work, but restore depth when a sibling branch returns."""
        if self.sealed:
            return None
        depth, frame = self.budget.frames, self.budget.frame
        try:
            return analyze(self.budget)
        except Exhausted as error:
            self.owner = self.budget.frame
            self.trace.append(f"owner={self.owner} result=owned(opaque: budget) limit={error} fallback=none")
            self.seal()
        finally:
            self.budget.frames, self.budget.frame = depth, frame

    def seal(self):
        self.sealed = True
        self.pending.clear()

    def admit(self, validate):
        """A provider can return data to its ticket, not publish edits directly."""
        if len(self.pending) >= self.max_pending:
            if not self.reported_saturation:
                self.trace.append(f"provider=deferred reason=pending-limit limit={self.max_pending}")
                self.reported_saturation = True
            return None

        def issue(budget):
            budget.spend()
            ticket = object()
            self.pending[ticket] = validate
            return ticket

        return self.run(issue)

    def receive(self, ticket, revision, policy, data):
        if self.sealed:
            self.trace.append("provider=discarded reason=request-sealed")
            return
        if (revision, policy) != self.snapshot:
            self.trace.append("provider=discarded reason=snapshot-mismatch")
            return
        validate = self.pending.pop(ticket, None)
        if validate is not None:
            def prove(budget):
                budget.spend()
                intent = validate(data, budget)
                if intent is not None:
                    if len(self.proved) >= budget.intents:
                        raise Exhausted(f"intents:{budget.intents}")
                    self.proved.append(intent)

            self.run(prove)


class Inbox:
    """Editor-thread coordinator. Only the returned delivery callback is thread-safe."""

    def __init__(self, *, max_pending=64):
        self._replies = deque()
        self._current = None
        self._lock = Lock()
        self._max_pending = max_pending

    def start(self, revision, policy, world, *, scope=0):
        with self._lock:
            if self._current is not None:
                self._current[1].seal()
            old_replies, self._replies = self._replies, deque()
            self._current = ((revision, policy, world, scope),
                             Request(revision, policy, max_pending=self._max_pending))
        old_replies.clear()

    def dispatch(self, validate):
        context, request = self._current
        ticket = request.admit(validate)
        if ticket is None:
            return None

        delivered = False

        def deliver(data):
            # A ticket owns one result, not a stream. Reject duplicates before
            # they consume editor queue space, even from racing workers.
            nonlocal delivered
            with self._lock:
                if delivered or self._current != (context, request):
                    return False
                self._replies.append((ticket, data))
                delivered = True
                return True

        return deliver

    def receive_one(self):
        with self._lock:
            if not self._replies:
                return "empty"
            ticket, data = self._replies.popleft()
            context, request = self._current
        request.receive(ticket, *context[:2], data)
        return "current"

    def offers(self):
        _, request = self._current
        return tuple((request, intent) for intent in request.proved)

    def accept(self, offer, revision, policy, world, revalidate, *, scope=0):
        context, request = self._current
        origin, intent = offer
        if context != (revision, policy, world, scope) or origin is not request or not any(
                candidate is intent for candidate in request.proved):
            return None
        return revalidate(intent)


class InFlight(unittest.TestCase):
    def test_pending_limit_defers_without_sealing_or_growing_trace(self):
        request = Request(1, 1, max_pending=1)

        def verify(value, _):
            return value

        first = request.admit(verify)
        self.assertIsNotNone(first)
        for _ in range(10):
            self.assertIsNone(request.admit(verify))
        self.assertFalse(request.sealed)
        self.assertEqual(request.trace, ["provider=deferred reason=pending-limit limit=1"])
        request.receive(first, 1, 1, "valid")
        self.assertEqual(request.proved, ["valid"])
        self.assertIsNotNone(request.admit(verify))

    def test_rotation_frees_queue_capacity_and_rejects_old_delivery(self):
        inbox = Inbox(max_pending=2)
        inbox.start(1, 1, "local")
        stale = lambda *_: self.fail("an old reply reached validation")
        self.assertTrue(inbox.dispatch(stale)("already queued"))
        old_worker = inbox.dispatch(stale)
        self.assertIsNone(inbox.dispatch(stale))
        inbox.start(2, 1, "local")
        self.assertFalse(old_worker("delayed"))
        self.assertTrue(inbox.dispatch(lambda data, _: data)("fresh"))
        self.assertEqual(inbox.receive_one(), "current")
        self.assertEqual(inbox.receive_one(), "empty")
        self.assertEqual([value for _, value in inbox.offers()], ["fresh"])

    def test_worker_ticket_enqueues_at_most_one_result(self):
        inbox = Inbox()
        inbox.start(1, 1, "local")
        validated = []

        def verify(data, _):
            validated.append(data)
            return data

        deliver = inbox.dispatch(verify)
        with ThreadPoolExecutor(max_workers=2) as workers:
            results = tuple(workers.map(deliver, ["first", "second"]))
        self.assertEqual(results.count(True), 1)
        self.assertEqual(inbox.receive_one(), "current")
        self.assertEqual(inbox.receive_one(), "empty")
        self.assertEqual(len(validated), 1)
        self.assertFalse(deliver("late duplicate"))

    def test_scope_round_trip_rejects_reply_and_intent_for_restored_decl(self):
        inbox = Inbox()
        context = (7, 1, "local")
        original = ("module-a", "publish", "target.format")
        inbox.start(*context, scope=10)
        inbox.dispatch(lambda data, _: data)(original)
        self.assertEqual(inbox.receive_one(), "current")
        (old,) = inbox.offers()
        deliver = inbox.dispatch(lambda *_: self.fail("validated reply from hidden scope"))

        inbox.start(*context, scope=11)  # Same name, other declaration.
        inbox.start(*context, scope=12)  # Original declaration visible again.
        self.assertFalse(deliver(original))
        self.assertEqual(inbox.receive_one(), "empty")
        self.assertEqual(inbox.offers(), ())
        self.assertIsNone(inbox.accept(old, *context, lambda _: self.fail("accepted old edit"), scope=12))
        inbox.dispatch(lambda data, _: data)(original)
        self.assertEqual(inbox.receive_one(), "current")
        (fresh,) = inbox.offers()
        self.assertIsNone(inbox.accept(fresh, *context, lambda _: self.fail("accepted wrong scope"), scope=10))
        self.assertEqual(inbox.accept(fresh, *context, lambda data: data, scope=12), original)

    def test_editor_rejects_in_flight_reply_and_stale_intent_after_rotation(self):
        for next_context in ((8, 1, "remote"), (7, 2, "remote"), (7, 1, "local"), (7, 1, "remote")):
            with self.subTest(next_context=next_context):
                inbox = Inbox()
                inbox.start(7, 1, "remote")

                def verify(data, budget):
                    budget.spend()
                    return data

                inbox.dispatch(verify)("old proved")
                self.assertEqual(inbox.receive_one(), "current")
                (old_offer,) = inbox.offers()

                def stale_validator(data, budget):
                    self.fail("the superseded reply reached validation")

                deliver_old = inbox.dispatch(stale_validator)
                started, release = Event(), Event()

                def worker():
                    started.set()
                    if not release.wait(10):
                        raise TimeoutError("editor did not release provider")
                    return deliver_old("old delayed")

                with ThreadPoolExecutor(max_workers=1) as workers:
                    job = workers.submit(worker)
                    try:
                        self.assertTrue(started.wait(10))
                        inbox.start(*next_context)
                        inbox.dispatch(verify)("current proved")
                        self.assertEqual(inbox.receive_one(), "current")
                        self.assertFalse(job.done())
                    finally:
                        release.set()
                    self.assertFalse(job.result(timeout=10))

                self.assertEqual(inbox.receive_one(), "empty")
                (current_offer,) = inbox.offers()
                self.assertIsNone(inbox.accept(old_offer, *next_context, lambda _: self.fail("validated stale edit")))
                self.assertEqual(inbox.accept(current_offer, *next_context, str), "current proved")


if __name__ == "__main__":
    unittest.main(verbosity=2)
