#!/usr/bin/env python3
"""Read and validate the pinned JavaScript CPU oracle revision from scripts/oracle-lock.json."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_LOCK = ROOT / "scripts" / "oracle-lock.json"
DEFAULT_CONTRACT = ROOT / "scripts" / "upstream-param-contract.json"
EXPECTED_REPOSITORY = "noisefactorllc/noisemaker-for-cpu"
HEX_SHA = re.compile(r"^[0-9a-f]{40}$")


def load_oracle_lock(
    lock_path: Path = DEFAULT_LOCK,
    contract_path: Path | None = DEFAULT_CONTRACT,
) -> dict[str, str]:
    """Load and validate the pinned CPU oracle lock file."""
    try:
        data = json.loads(lock_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise ValueError(f"failed to read oracle lock {lock_path}: {error}") from error

    if not isinstance(data, dict):
        raise ValueError("oracle lock must be a JSON object")

    repository = data.get("repository")
    if repository != EXPECTED_REPOSITORY:
        raise ValueError(
            f"oracle lock repository must be {EXPECTED_REPOSITORY!r}, got {repository!r}"
        )

    revision = data.get("revision")
    if not isinstance(revision, str) or not HEX_SHA.fullmatch(revision):
        raise ValueError(f"oracle lock revision must be a 40-char lowercase hex SHA, got {revision!r}")

    upstream_revision = data.get("upstream_revision")
    if not isinstance(upstream_revision, str) or not HEX_SHA.fullmatch(upstream_revision):
        raise ValueError(
            f"oracle lock upstream_revision must be a 40-char lowercase hex SHA, got {upstream_revision!r}"
        )

    if contract_path is not None:
        try:
            contract = json.loads(contract_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as error:
            raise ValueError(f"failed to read parameter contract {contract_path}: {error}") from error
        contract_revision = contract.get("revision") if isinstance(contract, dict) else None
        if upstream_revision != contract_revision:
            raise ValueError(
                f"oracle lock upstream_revision {upstream_revision!r} does not match "
                f"{contract_path.name} revision {contract_revision!r}"
            )

    return {
        "repository": repository,
        "revision": revision,
        "upstream_revision": upstream_revision,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lock", type=Path, default=DEFAULT_LOCK)
    parser.add_argument("--contract", type=Path, default=DEFAULT_CONTRACT)
    parser.add_argument(
        "--github-output",
        action="store_true",
        help="write revision=<sha> to the GITHUB_OUTPUT file",
    )
    args = parser.parse_args(argv)

    try:
        lock = load_oracle_lock(args.lock, args.contract)
    except ValueError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1

    if args.github_output:
        output_path = os.environ.get("GITHUB_OUTPUT")
        if not output_path:
            print("error: GITHUB_OUTPUT is not set", file=sys.stderr)
            return 1
        with Path(output_path).open("a", encoding="utf-8", newline="\n") as handle:
            handle.write(f"revision={lock['revision']}\n")
    else:
        print(lock["revision"])
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
