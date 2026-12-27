# SPDX-License-Identifier: GPL-3.0-or-later
"""Build the opt-in script mod with the game's Python 3.7 bytecode."""
import argparse
import hashlib
import importlib.util
import marshal
import struct
import sys
import zipfile
from pathlib import Path


ROOT = Path(__file__).resolve().parent
SOURCES = (
    'external_cas_live_commands.py',
    'external_cas_bridge/__init__.py',
    'external_cas_bridge/game_thread.py',
    'external_cas_bridge/live_session.py',
    'external_cas_bridge/profile_relay.py',
    'external_cas_bridge/protocol.py',
    'external_cas_bridge/sims4_read_adapter.py',
    'external_cas_bridge/tone_trial.py',
)


def build(output):
    if sys.version_info[:2] != (3, 7):
        raise ValueError('Use the Sims 4-compatible Python 3.7 compiler')
    if output.suffix != '.ts4script':
        raise ValueError('Output filename must end in .ts4script')
    with output.open('xb') as stream, zipfile.ZipFile(stream, 'w') as archive:
        for name in SOURCES:
            source = (ROOT / name).read_bytes()
            code = compile(source, name, 'exec', dont_inherit=True)
            header = importlib.util.MAGIC_NUMBER + struct.pack('<III', 0, 0, len(source))
            archive.writestr(zipfile.ZipInfo(name + 'c'), header + marshal.dumps(code),
                             compress_type=zipfile.ZIP_DEFLATED)
    return hashlib.sha256(output.read_bytes()).hexdigest()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', type=Path)
    args = parser.parse_args()
    print(build(args.output))
