"""What the adapter counts on in Hermes itself, checked against a real Hermes: run with that
Hermes's own Python and ``HERMES_AGENT=/path/to/hermes-agent``. Skipped without one (as in
this repository's CI), since the other tests stand Hermes in and so cannot tell when it
changes. Nothing is started: no gateway, no agent, no socket."""

import os
import sys
import unittest
from pathlib import Path

HERMES = os.environ.get("HERMES_AGENT", "")
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
if HERMES:
    sys.path.insert(0, HERMES)


@unittest.skipUnless(HERMES, "set HERMES_AGENT to a Hermes checkout")
class HermesContractTests(unittest.TestCase):
    def setUp(self):
        from gateway.platforms.base import MessageEvent

        from goblin_link import adapter

        self.adapter = object.__new__(adapter.GoblinLinkAdapter)
        self.event = MessageEvent(text="tidy up", message_id="u-1")

    def test_hermes_tells_this_adapter_of_a_message_it_held_back(self):
        # Without this a message sent to a busy Hermes is run and never said to be over.
        from gateway.run_turn_followup_ack import _followup_processing_hooks_apply

        self.assertTrue(_followup_processing_hooks_apply(self.adapter, self.event))

    def test_a_held_message_keeps_its_id(self):
        # Hermes runs a copy of a message it held back; the id is how its turn is found again.
        from gateway.session_envelope import _EVENT_FIELDS

        self.assertIn("message_id", _EVENT_FIELDS)

    def test_a_message_is_unmarked_until_hermes_takes_it(self):
        from gateway.platforms.base import BasePlatformAdapter

        self.assertIs(self.event._gateway_accepted, False)
        self.assertTrue(callable(BasePlatformAdapter._shared_runtime_owns_input))
        self.assertTrue(callable(BasePlatformAdapter.on_processing_start))


if __name__ == "__main__":
    unittest.main()
