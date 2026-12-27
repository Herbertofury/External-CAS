# SPDX-License-Identifier: GPL-3.0-or-later
"""Explicit local-profile exchange. This module never calls a game API."""
import os
import queue
import re
import stat
import threading
import time
from pathlib import Path

from .game_thread import refusal
from .protocol import canonical, strict_json


VERSION = 1
PROFILE_FOLDER = 'ExternalCAS-Live'
REQUEST_BYTES = 64 * 1024
MAX_DEADLINE_MS = 15_000
REQUEST_NAME = re.compile(r'([0-9a-f]{32})\.request\.json\Z')
READ_KINDS = frozenset(('ReadSelection', 'SelectedSnapshotRequest'))


def checked_path(path, directory):
    """Reject aliases on the existing path before using the profile namespace."""
    path = Path(os.path.abspath(str(path)))
    if os.name == 'nt' and (not path.drive or path.drive.startswith('\\')):
        raise ValueError('The Live relay requires a local drive profile')
    for item in reversed(path.parents):
        _check_info(item.lstat(), directory=True)
    _check_info(path.lstat(), directory=directory)
    return path


def _check_info(info, directory):
    if (not (stat.S_ISDIR(info.st_mode) if directory else stat.S_ISREG(info.st_mode))
            or getattr(info, 'st_file_attributes', 0) & 0x400
            or (not directory and info.st_nlink != 1)):
        raise ValueError('The Live relay requires ordinary, unlinked files and directories')


def read_bytes(path, limit):
    path = checked_path(path, directory=False)
    with open(path, 'rb') as stream:
        _check_info(os.fstat(stream.fileno()), directory=False)
        data = stream.read(limit + 1)
    if len(data) > limit:
        raise ValueError('Live relay file exceeds its byte limit')
    return data


def publish_json(path, data, limit):
    raw = canonical(data)
    if len(raw) > limit:
        raise ValueError('Live relay response exceeds its byte limit')
    temporary = path.with_suffix('.part')
    with temporary.open('xb') as stream:
        try:
            stream.write(raw)
            stream.flush()
        except Exception:
            stream.close()
            temporary.unlink()
            raise
    try:
        if path.exists():
            raise FileExistsError(str(path))
        temporary.rename(path)
    finally:
        if temporary.exists():
            temporary.unlink()


class ProfileRelay:
    def __init__(self, profile, nonce, bridge):
        self.profile = checked_path(profile, directory=True)
        self.nonce = nonce
        self.bridge = bridge
        self.stopped = threading.Event()
        self.worker = threading.Thread(target=self._work, name='ExternalCAS profile relay', daemon=True)
        self.error = None
        self.directory = None

    def start(self):
        self.worker.start()

    def _work(self):
        try:
            root = self.profile / PROFILE_FOLDER
            root.mkdir(mode=0o700, exist_ok=True)
            directory = checked_path(root, directory=True) / self.nonce.hex()
            directory.mkdir(mode=0o700)
            self.directory = directory
            publish_json(self.directory / 'session.json',
                         {'protocol': VERSION, 'session_nonce': list(self.nonce)}, REQUEST_BYTES)
            while not self.stopped.is_set():
                if not self._serve_one():
                    self.stopped.wait(.125)
        except Exception as error:
            self.error = str(error)[:512]
            self.stopped.set()
        finally:
            if self.directory is not None:
                try:
                    checked_path(self.directory, directory=True)
                    (self.directory / 'session.json').unlink()
                    self.directory.rmdir()  # Only an empty directory owned by this session.
                except (OSError, ValueError):
                    pass

    def _serve_one(self):
        checked_path(self.directory, directory=True)
        with os.scandir(str(self.directory)) as entries:
            for index, entry in enumerate(entries):
                if index >= 128:
                    raise ValueError('Live relay directory contains too many files; stop and pair again')
                match = REQUEST_NAME.fullmatch(entry.name)
                if not match:
                    continue
                if self._serve(entry.name, match.group(1)):
                    return True
        return False

    def _serve(self, filename, request_id):
        request_path = self.directory / filename
        claimed = self.directory / (request_id + '.running.json')
        try:
            checked_path(request_path, directory=False)
            if claimed.exists():
                return False
            request_path.rename(claimed)
        except (FileNotFoundError, ValueError):
            return False
        try:
            try:
                request = strict_json(read_bytes(claimed, REQUEST_BYTES))
                expires = request.get('expires_unix_ms')
                now = int(time.time() * 1000)
                if (set(request) != {'protocol', 'session_nonce', 'request_id', 'expires_unix_ms', 'message'}
                        or type(request['protocol']) is not int or request['protocol'] != VERSION
                        or request['request_id'] != request_id
                        or canonical(request['session_nonce']) != canonical(list(self.nonce))
                        or type(expires) is not int or not now < expires <= now + MAX_DEADLINE_MS):
                    raise ValueError('Malformed, expired, or unrelated Live request')
                kind = request['message'].get('kind')
                trial = self.bridge.trial
                if kind not in READ_KINDS and (trial is None or kind not in trial.request_kinds):
                    raise ValueError('Local Live relay requires an exact selection-bound request')
                self.bridge.enqueue(request['message'], expires)
                reply = self._wait_for_game()
            except (OSError, ValueError, TypeError, AttributeError, RecursionError, queue.Full) as error:
                reply = refusal(error)
            if reply is not None:
                publish_json(self.directory / (request_id + '.response.json'),
                             {'protocol': VERSION, 'session_nonce': list(self.nonce),
                              'request_id': request_id, 'message': reply}, self.bridge.max_message_bytes + 1024)
        finally:
            checked_path(self.directory, directory=True)
            claimed.unlink()
        return True

    def _wait_for_game(self):
        # An expired request still has one game-thread response. Keep the
        # queue aligned until it arrives or the whole game session is closed.
        while not self.stopped.is_set():
            try:
                return self.bridge.outbox.get(timeout=.125)
            except queue.Empty:
                pass
        return None
