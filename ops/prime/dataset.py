"""Build a thin Verifiers package from an immutable Harbor release."""

import io
import re
import shutil
import tempfile
import zipfile
from pathlib import Path

from common import READ_BYTES_MAX, command, download, harbor


def check_wheel(data, digest):
    with zipfile.ZipFile(io.BytesIO(data)) as wheel:
        info = wheel.getinfo("machine_trading/__init__.py")
        if info.file_size > READ_BYTES_MAX:
            raise ValueError("Package module exceeds 32 MiB")
        source = wheel.read(info).decode()
    if set(re.findall(r"sha256:[a-f0-9]{64}", source)) != {digest}:
        raise ValueError("Existing Prime version references another Harbor digest")


def lookup(api, slug, release):
    from prime_cli.core.client import NotFoundError

    try:
        result = api.get(f"/environmentshub/{slug}/@{release}")
    except NotFoundError:
        return None
    return result.get("data", result)


def publish(api, slug, release, team, source_version=None):
    upstream = harbor(slug, source_version or release)
    digest = upstream["content_hash"]
    existing = lookup(api, slug, release)
    if existing is not None:
        check_wheel(download(existing["wheel_url"]), digest)
        return existing
    with tempfile.TemporaryDirectory(prefix="mtx-prime-") as directory:
        destination = Path(directory) / "package"
        shutil.copytree(
            "bench/prime",
            destination,
            ignore=shutil.ignore_patterns("__pycache__", ".prime", ".venv"),
        )
        module = destination / "machine_trading/__init__.py"
        source = re.sub(r"sha256:[a-f0-9]{64}", digest, module.read_text())
        source = source.replace("solana-foundation/machine-trading@", f"{slug}@")
        source = re.sub(r"    # The digest identifies.*\n", "", source)
        module.write_text(source)
        project = destination / "pyproject.toml"
        project.write_text(
            re.sub(
                r'^version = ".*"$',
                f'version = "{release}"',
                project.read_text(),
                flags=re.MULTILINE,
            )
        )
        (destination / "README.md").write_text(
            f"# Machine trading {release}\n\n"
            f"Public Harbor dataset `{slug}@{digest}`.\n\n"
            "Reuses the original tasks, images, scoring and isolated verifier. "
            "Provide MTX_EVAL_SEED only to the evaluator. "
            "Runs may use your own inference and Docker infrastructure.\n\n"
            "This package reuses Harbor tasks. Hosted runtime score and sandbox "
            "parity have not yet been established; initial hosted runs are "
            "integration checks, not official benchmark results.\n"
        )
        command(
            "prime",
            "env",
            "push",
            "--path",
            str(destination),
            "--team",
            team,
            "--visibility",
            "PUBLIC",
            "--runtime",
            "v1",
            "--plain",
        )
    result = lookup(api, slug, release)
    assert result is not None
    check_wheel(download(result["wheel_url"]), digest)
    return result
