# SPDX-License-Identifier: GPL-3.0-or-later
"""Sims script-mod entry point. Import only registers the explicit commands."""
import alarms
import clock
import services
import sims4.paths
import sys
from sims4.commands import CheatOutput, Command, CommandType

from external_cas_bridge.live_session import LiveSession

_session = None


def _standalone():
    return not any(name == 'td1_occult_hybrid_apex' or name.endswith('.td1_occult_hybrid_apex')
                   for name in tuple(sys.modules))


def _trial_configuration():
    try:
        from sims.occult.occult_enums import OccultType
        from sims.sim_info_types import Species
    except ImportError:
        return None
    return (_standalone, OccultType.HUMAN, Species.HUMAN)


def _running():
    return (_session is not None and _session.alarm is not None
            and not _session.relay.stopped.is_set() and services.current_zone() is _session.zone)


@Command('externalcas.link.start', command_type=CommandType.Live)
def link_start(_connection=None):
    global _session
    output = CheatOutput(_connection)
    if _session is not None:
        if _running():
            output('External CAS Live is already paired. Session ' + _session.nonce)
            return True
        _session.stop()
        _session = None
    try:
        _session = LiveSession(sims4.paths.USER_DATA_ROOT, services, alarms, clock, _trial_configuration())
    except Exception as error:
        output('External CAS Live refused: ' + str(error)[:512])
        return False
    output('External CAS Live session ' + _session.nonce)
    return True


@Command('externalcas.link.status', command_type=CommandType.Live)
def link_status(_connection=None):
    output = CheatOutput(_connection)
    if _session is None:
        output('External CAS Live is stopped.')
    elif _session.relay.error is not None:
        output('External CAS Live relay stopped: ' + _session.relay.error)
    elif not _running():
        output('External CAS Live session ended. Pair again from Live mode.')
    else:
        output('External CAS Live session ' + _session.nonce)
    return True


@Command('externalcas.link.arm', command_type=CommandType.Live)
def link_arm(review: str = '', disposable: str = '', _connection=None):
    output = CheatOutput(_connection)
    if not _running() or _session.trial is None:
        output('External CAS tone trial is unavailable. Start a standalone Live session first.')
        return False
    if disposable != 'disposable':
        output('Use externalcas.link.arm REVIEW disposable only in a disposable save.')
        return False
    try:
        _session.trial.arm(review)
    except Exception as error:
        output('External CAS tone trial refused: ' + str(error)[:512])
        return False
    output('Reviewed tone trial armed for 90 seconds.')
    return True


@Command('externalcas.link.stop', command_type=CommandType.Live)
def link_stop(_connection=None):
    global _session
    if _session is not None:
        _session.stop()
        _session = None
    CheatOutput(_connection)('External CAS Live is stopped.')
    return True
