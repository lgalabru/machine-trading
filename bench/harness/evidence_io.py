"""Bounded atomic evidence writes shared by benchmark control stages."""
import json
import os
from pathlib import Path
import tempfile

# Covers a full long-agent trajectory while refusing accidental binary artifacts.
JSON_BYTES_MAX = 64 << 20


def read_json(path):
    with Path(path).open('rb') as source:
        data = source.read(JSON_BYTES_MAX + 1)
    if len(data) > JSON_BYTES_MAX:
        raise ValueError('evidence JSON exceeds size bound')
    return json.loads(data)


def write_json(path, value):
    path = Path(path)
    data = json.dumps(value, indent=2, allow_nan=False) + '\n'
    if len(data.encode()) > JSON_BYTES_MAX:
        raise ValueError('evidence JSON exceeds size bound')
    assert path.parent.is_dir()
    staged = None
    try:
        with tempfile.NamedTemporaryFile(mode='w', dir=path.parent, delete=False) as output:
            staged = Path(output.name)
            output.write(data)
            output.flush()
            os.fsync(output.fileno())
        staged.replace(path)
        directory = os.open(path.parent, os.O_RDONLY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        assert read_json(path) == value
    finally:
        if staged is not None:
            staged.unlink(missing_ok=True)
