"""Durable progress is evidence, never permission to skip remote revalidation."""
import json
import os
import tempfile
import time
from enum import StrEnum
from pathlib import Path


class State(StrEnum):
    RUNNING = 'running'
    VERIFIED = 'verified'
    FAILED = 'failed'


REQUIRED_STAGES = frozenset(('source', 'harbor', 'hugging_face', 'prime', 'pages'))


class Receipt:
    def __init__(self, path, fingerprint):
        self.path = Path(path)
        self.value = {'schema': 1, 'fingerprint': fingerprint, 'state': State.RUNNING, 'stages': {}}
        self.save()

    def stage(self, name, operation):
        assert name in REQUIRED_STAGES
        assert name not in self.value['stages']
        self.value['stages'][name] = {'state': State.RUNNING}
        self.save()
        try:
            evidence = operation()
        except Exception as error:
            # Exception messages can contain authenticated URLs or credentials.
            self.value['stages'][name] = {'state': State.FAILED, 'error_type': type(error).__name__}
            self.value['state'] = State.FAILED
            self.save()
            raise
        self.value['stages'][name] = {'state': State.VERIFIED, 'evidence': evidence}
        self.save()
        print(f'{name}: verified', flush=True)

    def complete(self):
        assert set(self.value['stages']) == REQUIRED_STAGES
        assert all(s['state'] == State.VERIFIED for s in self.value['stages'].values())
        self.value['state'] = State.VERIFIED
        self.save()

    def save(self):
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self.value['checked_at'] = time.time()
        raw = (json.dumps(self.value, indent=2) + '\n').encode()
        assert len(raw) < 1024 * 1024
        descriptor, temporary = tempfile.mkstemp(dir=self.path.parent, prefix='.receipt-')
        try:
            with os.fdopen(descriptor, 'wb') as stream:
                stream.write(raw)
                stream.flush()
                os.fsync(stream.fileno())
            os.replace(temporary, self.path)
            descriptor = os.open(self.path.parent, os.O_RDONLY)
            try:
                os.fsync(descriptor)
            finally:
                os.close(descriptor)
        finally:
            if os.path.exists(temporary):
                os.unlink(temporary)
        assert self.path.read_bytes() == raw
