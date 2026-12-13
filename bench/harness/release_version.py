"""Decide from a release version whether its workers need a canary."""
import re
import sys


def requires_worker_canary(version):
    if re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version) is None:
        raise ValueError('Release version must be X.Y.Z')
    return tuple(map(int, version.split('.'))) >= (0, 18, 0)


if __name__ == '__main__':
    if len(sys.argv) != 2:
        raise SystemExit('usage: release_version.py X.Y.Z')
    print(int(requires_worker_canary(sys.argv[1])))
