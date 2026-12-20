#!/usr/bin/env python3
"""Fast path for this workspace. The candidate must still validate the complete lock."""
import hashlib
import json
from pathlib import Path


def check(root: Path):
    lock = json.loads((root / ".ayni.lock").read_bytes())
    inputs = {".ayni.toml": lock["repository"]["contract_digest"]}
    for target in lock["targets"]:
        for dependency in target["dependency_locks"]:
            inputs[dependency["path"]] = dependency["digest"]
        for runtime in target["runtimes"]:
            source = runtime["source"]
            if "digest" in source:
                inputs[source["path"]] = source["digest"]
    if "Cargo.lock" not in inputs:
        raise ValueError("the managed lock must include Cargo.lock")
    for name, digest in sorted(inputs.items()):
        path = (root / name).resolve(strict=True)
        if not path.is_relative_to(root) or not path.is_file():
            raise ValueError("invalid input in .ayni.lock")
        if "sha256:" + hashlib.sha256(path.read_bytes()).hexdigest() != digest:
            raise ValueError(f"{name} changed. Refresh .ayni.lock with the checkout CLI.")


if __name__ == "__main__":
    try:
        check(Path.cwd())
    except (ValueError, KeyError, OSError, TypeError) as exc:
        raise SystemExit(f"Managed lock check failed: {exc}")
