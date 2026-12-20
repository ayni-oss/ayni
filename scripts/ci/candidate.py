#!/usr/bin/env python3
"""Verify the same-daemon executor before exposing its digest to BuildKit."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def command(*args: str) -> str:
    return subprocess.check_output(args, text=True).strip()


def inspect_executor(identity: str, metadata: dict) -> None:
    data = json.loads(command("docker", "image", "inspect", identity))[0]
    labels = data["Config"].get("Labels", {})
    required = {
        "org.opencontainers.image.revision": metadata["source"],
        "org.opencontainers.image.version": metadata["version"],
        "dev.ayni.executor.lock-schema": metadata["lock_schema"],
        "dev.ayni.executor.recipe": metadata["recipe"],
    }
    if (
        data["Id"] != metadata["image_id"]
        or f'{data["Os"]}/{data["Architecture"]}' != metadata["platform"]
        or any(labels.get(key) != value for key, value in required.items())
    ):
        raise ValueError("executor image metadata mismatch")
    digest = command(
        "docker",
        "run",
        "--rm",
        "--entrypoint",
        "sha256sum",
        identity,
        "/usr/local/bin/ayni",
    ).split()[0]
    version = command(
        "docker", "run", "--rm", "--entrypoint", "/usr/local/bin/ayni", identity, "--version"
    )
    if digest != metadata["files"]["ayni"] or version != f'ayni {metadata["version"]}':
        raise ValueError("host candidate and container executor differ")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--directory", type=Path, required=True)
    parser.add_argument("--source", required=True)
    parser.add_argument("--platform", required=True)
    parser.add_argument("--run-id", required=True)
    parser.add_argument("--image", default="ayni-candidate:checkout")
    args = parser.parse_args()
    directory = args.directory.resolve()
    if not re.fullmatch(r"[a-f0-9]{40}", args.source) or args.source != command("git", "rev-parse", "HEAD"):
        raise ValueError("candidate source mismatch")
    if args.run_id != os.environ["GITHUB_RUN_ID"] or args.platform not in ("linux/amd64", "linux/arm64"):
        raise ValueError("candidate run or platform mismatch")
    image = json.loads(command("docker", "image", "inspect", args.image))[0]
    identity = image["Id"]
    if not re.fullmatch("sha256:[a-f0-9]{64}", identity):
        raise ValueError("invalid executor image ID")
    cli = directory / "ayni"
    if not cli.is_file() or cli.is_symlink():
        raise ValueError("missing candidate")
    metadata = {
        "source": args.source, "run_id": args.run_id, "platform": args.platform, "image_id": identity,
        "version": command(str(cli), "--version").removeprefix("ayni "),
        "lock_schema": json.loads(Path(".ayni.lock").read_bytes())["schema_version"],
        "recipe": json.loads(Path(".ayni.lock").read_bytes())["recipe_version"],
        "files": {"ayni": sha256(cli)},
    }
    inspect_executor(identity, metadata)
    destination = "localhost:5000/ayni-candidate:checkout"
    subprocess.run(["docker", "tag", identity, destination], check=True)
    subprocess.run(["docker", "push", destination], check=True)
    published = json.loads(command("docker", "image", "inspect", destination))[0]
    matches = [item for item in published["RepoDigests"]
               if re.fullmatch(r"localhost:5000/ayni-candidate@sha256:[0-9a-f]{64}", item)]
    if published["Id"] != identity or len(matches) != 1:
        raise ValueError("local registry returned a different or ambiguous executor")
    metadata["executor"] = matches[0]
    (directory / "candidate.json").write_text(json.dumps(metadata, indent=2) + "\n")


if __name__ == "__main__":
    main()
