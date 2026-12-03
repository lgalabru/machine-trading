"""Reuse the published benchmark without copying tasks or grading logic."""

from typing import Literal

import verifiers.v1 as vf
from verifiers.v1.tasksets.harbor import HarborConfig, HarborTask, HarborTaskset


class MachineTradingConfig(HarborConfig):
    # The digest identifies Harbor revision 16, published as 0.14.0.
    dataset: Literal[
        "solana-foundation/machine-trading@sha256:68461c25b21373273de55460f4d8048cc5cd66eec336bfa665ae6c618c22b49a"
    ] = "solana-foundation/machine-trading@sha256:68461c25b21373273de55460f4d8048cc5cd66eec336bfa665ae6c618c22b49a"
    ignore_timeouts: Literal[False] = False
    ignore_separate_verifier: Literal[False] = False
    ignore_dockerfile: Literal[False] = False
    require_image: Literal[True] = True


class MachineTradingTaskset(
    HarborTaskset, vf.Taskset[HarborTask, MachineTradingConfig]
):
    """Load immutable upstream tasks, retaining their isolated verification."""


__all__ = ["MachineTradingTaskset"]
