# SPDX-License-Identifier: GPL-3.0-or-later
import json
import os
import tempfile
import time
import unittest
from pathlib import Path

from live_fixture import open_fixture
from external_cas_bridge.protocol import canonical
from external_cas_bridge.sims4_read_adapter import UnsupportedGameState


class LiveTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(dir=os.environ.get('EXTERNAL_CAS_TEST_SCRATCH'))
        self.addCleanup(temporary.cleanup)
        self.services, self.session = open_fixture(Path(temporary.name))
        self.addCleanup(self._stop)
        self.ticket = self.session.adapter.selection_state()

    def _stop(self):
        self.session.stop()
        self.session.relay.worker.join(2)
        self.assertFalse(self.session.relay.worker.is_alive())
        self.assertEqual(self.services.client.listeners, [])

    def _dispatch(self, message, deadline=None):
        expires = deadline if deadline is not None else int(time.time() * 1000 + 2000)
        self.session.bridge.enqueue(message, expires)
        self.session.bridge.pump(budget_ms=100)
        return self.session.bridge.outbox.get_nowait()

    def _prepare(self):
        identity = self.ticket['identity']
        snapshot = self.session.adapter.snapshot(identity)
        return self._dispatch({'kind': 'TrialTonePrepare', 'body': {
            'identity': identity, 'selection_sequence': self.ticket['sequence'],
            'base_revision': snapshot['revision'], 'direction': 'Increase',
        }})

    def _arm(self):
        result = self._prepare()['body']
        plan = result['plan']
        self.assertEqual(result['state'], 'Prepared')
        self.session.trial.arm(bytes(plan['review_sha256']).hex())
        return plan

    def test_current_selection_cannot_be_replaced_by_switching_away_and_back(self):
        sim = self.services.sim
        self.services.sim = None
        self.services.client.listeners[0]()
        self.services.sim = sim
        self.services.client.listeners[0]()
        stale = self._dispatch({'kind': 'SelectedSnapshotRequest', 'body': {
            'selection_sequence': self.ticket['sequence'],
            'ticket': {'session_nonce': list(self.session.adapter.session_nonce),
                       'identity': self.ticket['identity'], 'navigation_epoch': 1, 'request_id': 1},
        }})
        self.assertEqual(stale['kind'], 'Refused')
        self.assertIn('selection changed', stale['body']['reason'])

    def test_expired_or_unarmed_trial_and_apex_trial_refuse_without_mutation(self):
        sim = self.services.sim
        self.services.apex = True
        self.assertEqual(self._prepare()['kind'], 'Refused')
        self.assertEqual(self._dispatch({'kind': 'ReadSelection'})['kind'], 'SelectionState')
        self.services.apex = False
        plan = self._prepare()['body']['plan']
        request = {'kind': 'TrialToneApply', 'body': {'review_sha256': plan['review_sha256']}}
        self.assertEqual(self._dispatch(request)['kind'], 'Refused')
        self.session.trial.arm(bytes(plan['review_sha256']).hex())
        self.assertEqual(self._dispatch(request, deadline=0)['kind'], 'Refused')
        self.assertEqual(sim.skin_tone_val_shift, .125)
        self.assertEqual(sim.refreshes, 0)

    def test_stale_apply_and_stale_rollback_refuse_without_mutation(self):
        sim = self.services.sim
        plan = self._arm()
        request = {'kind': 'TrialToneApply', 'body': {'review_sha256': plan['review_sha256']}}
        sim.outfit = (1, 0)
        self.assertEqual(self._dispatch(request)['kind'], 'Refused')
        self.assertEqual(sim.refreshes, 0)
        sim.outfit = (0, 0)
        self.session.trial.arm(bytes(plan['review_sha256']).hex())
        self.assertEqual(self._dispatch(request)['body']['state'], 'Applied')
        sim.outfit = (1, 0)
        request['kind'] = 'TrialToneRollback'
        self.assertEqual(self._dispatch(request)['kind'], 'Refused')
        self.assertEqual(sim.skin_tone_val_shift, .1875)
        self.assertEqual(sim.refreshes, 1)

    def test_native_refresh_failure_is_rolled_back_once_and_side_effect_is_not_overwritten(self):
        sim = self.services.sim
        plan = self._arm()
        request = {'kind': 'TrialToneApply', 'body': {'review_sha256': plan['review_sha256']}}
        sim.fail_refresh_once = True
        sim.change_outfit_on_refresh = True
        failed = self._dispatch(request)['body']
        self.assertEqual(failed['state'], 'RecoveryRequired')
        self.assertIsNone(failed['observed_revision'])
        self.assertEqual(sim.skin_tone_val_shift, .125)
        self.assertEqual(sim.outfit, (1, 0))
        self.assertEqual(sim.refreshes, 2)
        self.assertEqual(self._dispatch(request)['body'], failed)
        self.assertEqual(sim.refreshes, 2)

    def test_transport_refuses_request_from_another_session(self):
        self._assert_relay_refuses([0] * 16, {'kind': 'ReadSelection'}, 'unrelated Live request')

    def test_profile_relay_refuses_unselected_operation_reads(self):
        nonce = list(self.session.adapter.session_nonce)
        self._assert_relay_refuses(nonce, {'kind': 'ReadbackRequest', 'body': {
            'operation_id': [17] * 16, 'session_nonce': nonce, 'identity': self.ticket['identity'],
        }}, 'selection-bound request')

    def _assert_relay_refuses(self, nonce, message, reason):
        request_id = 'ab' * 16
        envelope = {'protocol': 1, 'session_nonce': nonce, 'request_id': request_id,
                    'expires_unix_ms': int(time.time() * 1000 + 2000), 'message': message}
        folder = self.session.relay.directory
        (folder / (request_id + '.request.json')).write_bytes(canonical(envelope))
        response = folder / (request_id + '.response.json')
        deadline = time.monotonic() + 3
        while not response.exists() and time.monotonic() < deadline:
            self.session._tick(1)
            time.sleep(.01)
        reply = json.loads(response.read_bytes())
        self.assertEqual(reply['message']['kind'], 'Refused')
        self.assertIn(reason, reply['message']['body']['reason'])
        self.assertTrue(self.session.bridge.inbox.empty())
        response.unlink()


if __name__ == '__main__':
    unittest.main()
