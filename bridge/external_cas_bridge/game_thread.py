# SPDX-License-Identifier: GPL-3.0-or-later
"""Bounded dispatch from transport workers to the game's simulation thread."""
import json
import queue
import time

from .protocol import canonical
from .sims4_read_adapter import UnsupportedGameState


def exact_bytes(value, size):
    return (type(value) is list and len(value) == size
            and all(type(n) is int and 0 <= n <= 255 for n in value))


def refusal(reason, operation_id=None):
    return {'kind': 'Refused', 'body': {'operation_id': operation_id, 'reason': str(reason)[:1024]}}


class GameThreadBridge:
    _NO_BODY = ('Disconnect', 'ReadSelection')
    _SNAPSHOT = ('SnapshotRequest', 'SelectedSnapshotRequest')
    _OPERATION = ('OperationStatus', 'Apply', 'Rollback', 'ReadbackRequest')

    def __init__(self, adapter, max_pending=16, max_message_bytes=8 * 1024 * 1024,
                 check_runtime=None, trial=None):
        if max_pending < 1 or max_message_bytes < 1:
            raise ValueError('Explicit positive queue bounds')
        self.adapter = adapter
        self.inbox, self.outbox = queue.Queue(max_pending), queue.Queue(max_pending)
        self.max_message_bytes = max_message_bytes
        self.paused = self.disconnected = False
        self.check_runtime = check_runtime
        self.trial = trial

    def enqueue(self, message, expires_unix_ms=None):
        if not isinstance(message, dict) or set(message) - {'kind', 'body'}:
            raise ValueError('Unsupported typed bridge request')
        kind = message.get('kind')
        body = message.get('body')
        if kind in self._NO_BODY:
            if 'body' in message:
                raise ValueError('This request has no body')
        elif not isinstance(body, dict):
            raise ValueError('Typed request body required')
        elif kind == 'Pause':
            if set(body) != {'reason'} or not isinstance(body['reason'], str) or len(body['reason']) > 1024:
                raise ValueError('Bounded pause reason required')
        elif kind in self._SNAPSHOT:
            expected = {'ticket'} if kind == 'SnapshotRequest' else {'ticket', 'selection_sequence'}
            if set(body) != expected or not isinstance(body.get('ticket'), dict):
                raise ValueError('Exact snapshot ticket required')
        elif kind in self._OPERATION:
            if not exact_bytes(body.get('operation_id'), 16):
                raise ValueError('Exact operation identity required')
        elif self.trial is None or kind not in self.trial.request_kinds:
            raise ValueError('Unsupported typed bridge request')
        raw = canonical(message)
        if len(raw) > self.max_message_bytes:
            raise ValueError('Bridge request extent')
        self.inbox.put_nowait((json.loads(raw.decode('utf-8')), expires_unix_ms))

    def pump(self, max_requests=2, budget_ms=2.0):
        self.adapter._thread()
        start = time.monotonic()
        done = 0
        # Time limits starting another request; native getters cannot be interrupted.
        while (done < max_requests and (time.monotonic() - start) * 1000 < budget_ms
               and not self.outbox.full()):
            try:
                request, expires = self.inbox.get_nowait()
            except queue.Empty:
                break
            body = request.get('body', {})
            try:
                if expires is not None and time.time() * 1000 >= expires:
                    raise UnsupportedGameState('Request expired before game-thread dispatch')
                response = self._dispatch(request['kind'], body, expires)
                if len(canonical(response)) > self.max_message_bytes:
                    raise UnsupportedGameState('Response exceeds the wire budget; no partial result emitted')
            except Exception as error:
                response = refusal(error, body.get('operation_id'))
            self.outbox.put_nowait(response)
            done += 1
        return done

    def _dispatch(self, kind, body, expires):
        if kind == 'Disconnect':
            self.adapter.detach()
            self.disconnected = True
            return {'kind': 'Disconnect'}
        if kind == 'Pause':
            self.paused = True
            return {'kind': 'Pause', 'body': {'reason': body['reason']}}
        if self.disconnected or self.paused:
            raise UnsupportedGameState('Adapter is paused/disconnected')
        if self.check_runtime is not None:
            self.check_runtime()
        if kind == 'ReadSelection':
            return {'kind': 'SelectionState', 'body': self.adapter.selection_state()}
        if kind in self._SNAPSHOT or kind == 'ReadbackRequest':
            return self._snapshot(kind, body)
        if self.trial is not None and kind in self.trial.request_kinds:
            return self.trial.dispatch(kind, body, expires)
        raise UnsupportedGameState('No real-game-qualified write/rollback or operation ledger; no mutation performed')

    def _snapshot(self, kind, body):
        ticket = body if kind == 'ReadbackRequest' else body['ticket']
        nonce = ticket.get('session_nonce')
        if not exact_bytes(nonce, 16):
            raise UnsupportedGameState('Exact 16-byte session nonce required')
        if bytes(nonce) != self.adapter.session_nonce:
            raise UnsupportedGameState('Snapshot ticket belongs to another game process/session')
        if kind == 'SelectedSnapshotRequest':
            sequence = body['selection_sequence']
            state = self.adapter.selection_state()
            if (type(sequence) is not int or state['sequence'] != sequence
                    or canonical(state['identity']) != canonical(ticket['identity'])):
                raise UnsupportedGameState('Live selection changed before the snapshot; select the Sim and retry')
        snapshot = self.adapter.snapshot(ticket['identity'])
        if kind == 'ReadbackRequest':
            return {'kind': 'Readback', 'body': {'operation_id': body['operation_id'],
                    'session_nonce': nonce, 'snapshot': snapshot}}
        return {'kind': 'Snapshot', 'body': {'ticket': ticket, 'snapshot': snapshot, 'origin_operation': None}}
