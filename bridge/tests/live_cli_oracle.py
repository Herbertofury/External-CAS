# SPDX-License-Identifier: GPL-3.0-or-later
"""Drive the actual native CLI against a local simulated game thread."""
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from live_fixture import open_fixture


def verify(executable, profile):
    services, session = open_fixture(profile)
    sim = services.sim

    def cli(command, *arguments, ok=True):
        with subprocess.Popen(
                [executable, command, '--profile', str(profile), '--session', session.nonce] + list(arguments),
                stdout=subprocess.PIPE, stderr=subprocess.PIPE) as process:
            # The fixture's game thread remains this main thread.
            deadline = time.monotonic() + 8
            while process.poll() is None and time.monotonic() < deadline:
                session._tick(1)
                time.sleep(.01)
            if process.poll() is None:
                process.kill()
                raise ValueError('Native CLI fixture exceeded its deadline')
            stdout, stderr = process.communicate()
            if ok:
                assert process.returncode == 0, stderr
                return json.loads(stdout)
            assert process.returncode != 0, stdout
            return stderr.decode('utf-8')

    try:
        selection = cli('selection')
        assert selection['identity']['sim_id'] == 7
        assert selection['session']['zone_id'] == 17
        assert not selection['capabilities']['real_game_qualified']
        assert 'differs' in cli('snapshot', '--sim-id', '8', ok=False)
        before = cli('snapshot', '--sim-id', '7')
        assert before['selection'] == selection
        assert bytes(before['snapshot']['fields']['outfits']) == b'raw-unknown-outfits'
        assert 'Partial' in before['snapshot']['coverage']
        prepared = cli('prepare-tone', '--direction', 'increase', '--sim-id', '7')
        assert prepared['outcome']['state'] == 'Prepared'
        plan = prepared['outcome']['plan']
        assert plan['before_shift'] == .125
        assert plan['after_shift'] == .1875
        review = ('--review', prepared['review'])
        assert 'Arm this review' in cli('apply-tone', *review, ok=False)
        session.trial.arm(prepared['review'])
        assert cli('tone-status', *review)['outcome']['state'] == 'Armed'
        applied = cli('apply-tone', *review)
        assert applied['outcome']['state'] == 'Applied'
        assert cli('apply-tone', *review) == applied
        assert sim.refreshes == 1
        after = cli('snapshot', '--sim-id', '7')['snapshot']
        assert after['revision'] == plan['expected_after_revision']
        changed = [name for name in after['fields'] if after['fields'][name] != before['snapshot']['fields'][name]]
        assert changed == ['skin_tone_val_shift']
        rolled_back = cli('rollback-tone', *review)
        assert rolled_back['outcome']['state'] == 'RolledBack'
        assert cli('rollback-tone', *review) == rolled_back
        assert sim.refreshes == 2
        assert cli('snapshot')['snapshot'] == before['snapshot']
        services.zone = None
        session._tick(1)
        session.relay.worker.join(2)
        assert 'No paired Live relay' in cli('selection', ok=False)
    finally:
        session.stop()
        session.relay.worker.join(2)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory(dir=os.environ.get('EXTERNAL_CAS_TEST_SCRATCH')) as temporary:
        verify(sys.argv[1], Path(temporary))
