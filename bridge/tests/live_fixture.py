# SPDX-License-Identifier: GPL-3.0-or-later
"""Disposable model of the narrow Sims API used by the Live relay."""
import time

from test_read_adapter import Sim, Values
from test_selection_initial_state import SelectionServices
from external_cas_bridge.live_session import LiveSession


class ActorSim(Sim):
    species = 1
    occult_types = 0
    current_occult_types = 0

    def __init__(self):
        self._tone = .125
        self.occult_tracker = Values(_sim_info_map={})
        self.actor = Values(sim_info=self)
        self.refreshes = 0
        self.outfit = (0, 0)
        self.fail_refresh_once = False
        self.change_outfit_on_refresh = False

    @property
    def skin_tone_val_shift(self):
        return self._tone

    @skin_tone_val_shift.setter
    def skin_tone_val_shift(self, value):
        self._tone = value

    def get_sim_instance(self):
        return self.actor

    def resend_physical_attributes(self):
        self.refreshes += 1
        if self.change_outfit_on_refresh:
            self.outfit = (1, 0)
        if self.fail_refresh_once:
            self.fail_refresh_once = False
            raise RuntimeError('fixture native refresh failed')

    def get_current_outfit(self):
        return self.outfit


class LiveServices(SelectionServices):
    def __init__(self):
        super().__init__()
        self.sim = ActorSim()
        self.zone = Values(world_id=8, is_zone_running=True, is_in_build_buy=False)
        self.apex = False
        self.clock = Values(clock_speed=0)

    def current_zone(self):
        return self.zone

    def current_zone_id(self):
        return 17

    def active_household(self):
        return Values(id=12)

    def game_clock_service(self):
        return self.clock

    def get(self, sim):
        return self.sim if self.sim is not None and sim == self.sim.sim_id else None


class FixtureAlarm:
    def add_alarm_real_time(self, owner, interval, callback, repeating=False):
        assert owner and interval > 0 and callable(callback) and repeating
        return 1

    def cancel_alarm(self, handle):
        assert handle == 1

    def interval_in_real_seconds(self, value):
        return value


def open_fixture(profile):
    (profile / 'GameVersion.txt').write_bytes('1.129.00.1030\r\n'.encode('utf-16'))
    services = LiveServices()
    alarm = FixtureAlarm()
    session = LiveSession(profile, services, alarm, alarm, (lambda: not services.apex, 0, 1))
    deadline = time.monotonic() + 3
    while (session.relay.directory is None or not (session.relay.directory / 'session.json').exists()):
        if time.monotonic() > deadline or session.relay.error:
            raise RuntimeError(session.relay.error or 'fixture relay startup timeout')
        time.sleep(.01)
    return services, session
