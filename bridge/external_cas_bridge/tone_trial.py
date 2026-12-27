# SPDX-License-Identifier: GPL-3.0-or-later
"""One reviewed skin-tone-shift trial for a disposable standalone Live session."""
import hashlib
import inspect
import math
import os
import struct
import time

from .game_thread import exact_bytes
from .protocol import canonical
from .sims4_read_adapter import UnsupportedGameState


FIELD = 'skin_tone_val_shift'
STEP = 1 / 16
ARM_SECONDS = 90
ESSENTIAL_FIELDS = frozenset((FIELD, 'skin_tone', 'outfits', 'current_outfit', 'physique',
                              'facial_attributes', 'genetic_data', 'occult_types', 'current_occult_types'))


def _stop(reason):
    raise UnsupportedGameState(reason)


def _bits(value):
    return struct.pack('>d', value).hex()


def _revision(snapshot):
    return list(hashlib.sha256(canonical([
        snapshot['identity'], snapshot['fields'], snapshot['coverage'],
    ])).digest())


class ToneTrial:
    request_kinds = frozenset(('TrialTonePrepare', 'TrialToneApply', 'TrialToneStatus', 'TrialToneRollback'))

    def __init__(self, adapter, check_runtime, standalone, human_value, human_species):
        self.adapter = adapter
        self.check_runtime = check_runtime
        self.standalone = standalone
        self.human_value = human_value
        self.human_species = human_species
        self.plan = None
        self.state = None
        self.armed_until = None
        self.last_revision = None
        self.detail = None
        self.checked_sim = None
        self.checked_actor = None

    def dispatch(self, kind, body, expires):
        if kind == 'TrialTonePrepare':
            self._prepare(body)
        else:
            if set(body) != {'review_sha256'}:
                _stop('Supply the exact reviewed tone trial digest')
            self._review(body['review_sha256'])
            if kind == 'TrialToneApply':
                self._apply(expires)
            elif kind == 'TrialToneRollback':
                self._rollback(expires)
            elif self.state == 'Armed' and time.monotonic() >= self.armed_until:
                self.state, self.armed_until = 'Prepared', None
        return self._outcome()

    def arm(self, review):
        self._review(list(bytes.fromhex(review)))
        if self.state != 'Prepared':
            _stop('Only a newly prepared tone trial can be armed')
        self._check_preimage(self.plan['base_revision'])
        self.state = 'Armed'
        self.armed_until = time.monotonic() + ARM_SECONDS

    def _prepare(self, body):
        if self.plan is not None:
            _stop('This paired session already has a tone trial; query its status or pair again')
        if (set(body) != {'identity', 'selection_sequence', 'base_revision', 'direction'}
                or not exact_bytes(body['base_revision'], 32)
                or body['direction'] not in ('Increase', 'Decrease')):
            _stop('An exact selection, observed base revision and direction are required')
        sim, snapshot = self._capture(body['identity'], body['selection_sequence'])
        if snapshot['revision'] != body['base_revision']:
            _stop('Live appearance changed since the desktop snapshot')
        shift = sim.skin_tone_val_shift
        if type(shift) is not float or not math.isfinite(shift):
            _stop('Native skin tone shift is unavailable')
        step = STEP if body['direction'] == 'Increase' else -STEP
        after = struct.unpack('>f', struct.pack('>f', shift + step))[0]
        if not -1 <= shift <= 1 or not -1 <= after <= 1 or shift == after:
            _stop('Skin tone shift falls outside the disposable trial range')
        fields = snapshot['fields'].copy()
        fields[FIELD] = list(canonical(after))
        expected = _revision(dict(snapshot, fields=fields))
        plan = {
            'operation_id': list(os.urandom(16)),
            'session': self.adapter.runtime_session,
            'identity': snapshot['identity'],
            'selection_sequence': body['selection_sequence'],
            'field': FIELD,
            'direction': body['direction'],
            'before_shift': shift,
            'after_shift': after,
            'base_revision': snapshot['revision'],
            'expected_after_revision': expected,
        }
        review = [plan[key] for key in ('operation_id', 'session', 'identity', 'selection_sequence',
                                      'field', 'direction', 'base_revision', 'expected_after_revision')]
        review += [_bits(shift), _bits(after)]
        plan['review_sha256'] = list(hashlib.sha256(canonical(review)).digest())
        self.plan = plan
        self.checked_sim = sim
        self.checked_actor = sim.get_sim_instance()
        self.state = 'Prepared'

    def _review(self, review):
        if not exact_bytes(review, 32) or self.plan is None or review != self.plan['review_sha256']:
            _stop('Tone trial review does not belong to this paired game session')

    def _capture(self, identity, sequence):
        self.check_runtime()
        if not self.standalone():
            _stop('Apex owns Live appearance changes in this session; the External CAS relay is read-only')
        state = self.adapter.selection_state()
        if (type(sequence) is not int or sequence != state['sequence']
                or canonical(identity) != canonical(state['identity'])):
            _stop('Live selection changed; the reviewed target is stale')
        if identity is None or identity.get('form') is not None:
            _stop('Tone trials require an exact human Sim')
        services = self.adapter.services
        sim = services.active_sim_info()
        household = services.active_household()
        if (sim is None or household is None or household.id != identity['household_id']
                or services.sim_info_manager().get(identity['sim_id']) is not sim
                or self.adapter.identity(sim) != identity):
            _stop('Active Live household or exact Sim owner changed')
        actor = sim.get_sim_instance()
        tracker = sim.occult_tracker
        forms = getattr(tracker, '_sim_info_map', None)
        if (actor is None or actor.sim_info is not sim or sim.species != self.human_species
                or sim.occult_types != self.human_value or sim.current_occult_types != self.human_value
                or not isinstance(forms, dict) or set(forms) - {self.human_value}):
            _stop('Tone trial requires an instantiated, human-only Sim without an occult form')
        active_clock = services.game_clock_service()
        if active_clock is None or int(active_clock.clock_speed) != 0:
            _stop('Pause Live before reviewing or applying the disposable tone trial')
        static_field = inspect.getattr_static(sim, FIELD)
        if (not inspect.isdatadescriptor(static_field)
                or isinstance(static_field, property) and static_field.fset is None
                or not callable(sim.resend_physical_attributes)):
            _stop('Native tone setter or Live refresh is unavailable')
        snapshot = self.adapter.snapshot(identity)
        if (not ESSENTIAL_FIELDS.issubset(snapshot['fields'])
                or not snapshot['fields']['outfits'] or sim.skin_tone == 0):
            _stop('Native appearance, outfit or skin tone readback is incomplete')
        return sim, snapshot

    def _check_preimage(self, revision):
        sim, snapshot = self._capture(self.plan['identity'], self.plan['selection_sequence'])
        if (sim is not self.checked_sim or sim.get_sim_instance() is not self.checked_actor
                or snapshot['revision'] != revision):
            _stop('Live appearance or native Sim owner changed since review')
        return sim

    def _apply(self, expires):
        if self.state in ('Applied', 'Rejected', 'RolledBack', 'RecoveryRequired'):
            return
        if self.state != 'Armed' or time.monotonic() >= self.armed_until:
            self.state, self.armed_until = 'Prepared', None
            _stop('Arm this review in the disposable game session before applying')
        self.state, self.armed_until = 'Prepared', None
        sim = self._check_preimage(self.plan['base_revision'])
        self._check_deadline(expires)
        self._mutate(sim, self.plan['after_shift'], self.plan['expected_after_revision'], 'Applied')

    def _rollback(self, expires):
        if self.state == 'RolledBack':
            return
        if self.state != 'Applied':
            _stop('Only an applied, exact tone trial can be rolled back')
        sim = self._check_preimage(self.plan['expected_after_revision'])
        self._check_deadline(expires)
        self._mutate(sim, self.plan['before_shift'], self.plan['base_revision'], 'RolledBack')

    @staticmethod
    def _check_deadline(expires):
        if type(expires) is not int or time.time() * 1000 >= expires:
            _stop('Tone trial expired before the native write')

    def _mutate(self, sim, shift, expected, success):
        self.state = 'RecoveryRequired'
        self.last_revision = None
        self.detail = None
        try:
            sim.skin_tone_val_shift = shift
            sim.resend_physical_attributes()
            self._check_preimage(expected)
            self.last_revision = expected
            self.state = success
        except Exception as error:
            self.detail = str(error)[:512]
            self._restore_after_failure(sim, shift)

    def _restore_after_failure(self, sim, attempted_shift):
        try:
            current, _snapshot = self._capture(self.plan['identity'], self.plan['selection_sequence'])
            if current is not sim or sim.get_sim_instance() is not self.checked_actor:
                _stop('Native Sim owner changed during tone verification')
            original = self.plan['before_shift']
            if _bits(sim.skin_tone_val_shift) == _bits(attempted_shift) or (
                    _bits(sim.skin_tone_val_shift) == _bits(original)):
                sim.skin_tone_val_shift = original
                sim.resend_physical_attributes()
            else:
                _stop('Tone value diverged during native setter; restore was refused')
            self._check_preimage(self.plan['base_revision'])
            self.last_revision = self.plan['base_revision']
            self.state = 'Rejected'
        except Exception as error:
            self.detail = (self.detail + '; restoration verification failed: ' + str(error))[:1024]

    def _outcome(self):
        return {'kind': 'TrialToneOutcome', 'body': {'plan': self.plan, 'state': self.state,
                'observed_revision': self.last_revision, 'detail': self.detail}}
