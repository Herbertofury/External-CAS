# SPDX-License-Identifier: GPL-3.0-or-later
"""Explicitly started Live session, using the game's real-time alarm scheduler."""
import os
import re
from pathlib import Path

from .game_thread import GameThreadBridge
from .profile_relay import ProfileRelay, read_bytes
from .sims4_read_adapter import ADAPTER_BUILD, Sims4ReadAdapter, UnsupportedGameState, integer
from .tone_trial import ToneTrial


def installed_build(profile):
    raw = read_bytes(Path(profile) / 'GameVersion.txt', 256)
    encoding = 'utf-16' if raw.startswith((b'\xff\xfe', b'\xfe\xff')) else 'utf-8-sig'
    version = raw.decode(encoding).strip()
    if not re.fullmatch(r'[0-9]+(?:\.[0-9]+){3}', version):
        raise UnsupportedGameState('Installed GameVersion.txt is unavailable or unrecognized')
    return version


class LiveSession:
    def __init__(self, profile, services, alarms, clock, trial_configuration=None):
        self.services = services
        self.zone = services.current_zone()
        self.alarms = alarms
        self.alarm = None
        self.adapter = Sims4ReadAdapter(services, installed_build(profile), os.urandom(16))
        self.check_runtime()
        identity = self.adapter.selected()
        if identity is None:
            raise UnsupportedGameState('Select a Sim in Live mode before starting the relay')
        self.adapter.runtime_session = {
            'nonce': list(self.adapter.session_nonce),
            'game_build': self.adapter.game_build,
            'adapter_build': ADAPTER_BUILD,
            'save': identity['save'],
            'zone_id': integer(services.current_zone_id(), 'zone ID'),
        }
        self.trial = None
        if trial_configuration is not None:
            self.trial = ToneTrial(self.adapter, self.check_runtime, *trial_configuration)
        self.bridge = GameThreadBridge(self.adapter, max_pending=1, check_runtime=self.check_runtime,
                                       trial=self.trial)
        self.relay = ProfileRelay(profile, self.adapter.session_nonce, self.bridge)
        self.adapter.attach_selection(self._observe)
        try:
            self.alarm = alarms.add_alarm_real_time(
                self, clock.interval_in_real_seconds(.125), self._tick, repeating=True)
            if self.alarm is None:
                raise UnsupportedGameState('Game did not schedule the Live relay')
            self.relay.start()
        except Exception:
            self.stop()
            raise

    @property
    def nonce(self):
        return self.adapter.session_nonce.hex()

    def check_runtime(self):
        self.adapter._thread()
        zone = self.services.current_zone()
        if zone is None or self.zone is not zone:
            raise UnsupportedGameState('Live zone changed; stop the old session and pair again')
        if zone.is_zone_running is not True or zone.is_in_build_buy is not False:
            raise UnsupportedGameState('Return to the running Live household')
        session = self.adapter.runtime_session
        if session is not None and self.services.current_zone_id() != session['zone_id']:
            raise UnsupportedGameState('Live zone identity changed; pair again')

    def _observe(self, _message):
        # The adapter owns the selection sequence. Polls read the authoritative
        # Sim on this thread. No unsolicited snapshots or file writes.
        pass

    def _tick(self, _handle):
        if self.relay.stopped.is_set() or self.services.current_zone() is not self.zone:
            self.stop()
        else:
            self.bridge.pump(max_requests=1)

    def stop(self):
        self.relay.stopped.set()
        handle, self.alarm = self.alarm, None
        if handle is not None:
            self.alarms.cancel_alarm(handle)
        self.adapter.detach()
