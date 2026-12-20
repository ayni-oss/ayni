"""Checks that must precede the managed quality gate."""
import hashlib
import json
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch

import candidate

check = runpy.run_path(str(Path(__file__).with_name("check-lock-inputs.py")))["check"]


class InputTests(unittest.TestCase):
    def test_changed_manifest_or_lock_fails_early(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            inputs = [".ayni.toml", "Cargo.toml", "Cargo.lock"]
            digest = "sha256:" + hashlib.sha256(b"").hexdigest()
            lock = {"repository": {"contract_digest": digest}, "targets": [{
                "dependency_locks": [{"path": p, "digest": digest} for p in inputs[1:]], "runtimes": []
            }]}
            for name in inputs:
                (root / name).touch()
            (root / ".ayni.lock").write_text(json.dumps(lock))
            check(root)
            for name in inputs:
                (root / name).write_bytes(b"edited")
                with self.assertRaisesRegex(ValueError, name):
                    check(root)
                (root / name).write_bytes(b"")
            lock["targets"].clear()
            (root / ".ayni.lock").write_text(json.dumps(lock))
            with self.assertRaisesRegex(ValueError, "Cargo.lock"):
                check(root)

    def test_executor_checks_immutable_id_labels_platform_and_cli(self):
        info = {"image_id": "id", "source": "src", "version": "1", "lock_schema": "0.9.0",
                "recipe": "2", "platform": "linux/amd64", "files": {"ayni": "hash"}}
        image = {"Id": "id", "Os": "linux", "Architecture": "amd64", "Config": {"Labels": {
            "org.opencontainers.image.revision": "src", "org.opencontainers.image.version": "1",
            "dev.ayni.executor.lock-schema": "0.9.0", "dev.ayni.executor.recipe": "2"}}}
        def verify(metadata):
            with patch.object(candidate, "command", side_effect=[json.dumps([image]), "hash", "ayni 1"]):
                candidate.inspect_executor("id", metadata)
        verify(info)
        for key in info:
            with self.subTest(key=key), self.assertRaises(ValueError):
                verify({**info, key: {"ayni": "wrong"} if key == "files" else "wrong"})
