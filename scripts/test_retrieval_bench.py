#!/usr/bin/env python3
"""Focused fixture and citation checks for retrieval_bench.py."""
import json
import os
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import retrieval_bench as bench


class FrozenBenchmarkTests(unittest.TestCase):
    def test_subprocess_routing_is_isolated_from_ambient_settings(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            recording = directory / "recording.jsonl"
            binary = directory / "recording-semlar"
            binary.write_text("""#!/usr/bin/env python3
import json, os, pathlib, sys
settings = pathlib.Path(os.environ['SEMLAR_CONFIG'])
keys = ['DATABASE_URL', 'SEMLAR_DATABASE_URL', 'SEMLAR_CONFIG', 'SEMLAR_SCOPE',
        'SEMLAR_MODEL_DIR', 'SEMLAR_MODEL']
env = {key: os.environ[key] for key in keys if key in os.environ}
with open(os.environ['BENCH_RECORDING'], 'a') as output:
    output.write(json.dumps({'args': sys.argv[1:], 'env': env,
                             'config': settings.read_text()}) + '\\n')
if sys.argv[1] == 'search':
    for query in sys.stdin:
        print(json.dumps({'elapsed_us': 1, 'hits': []}))
else:
    print('{}')
""")
            binary.chmod(0o700)
            ambient = {
                "DATABASE_URL": "postgres://ambient-legacy/db",
                "SEMLAR_DATABASE_URL": "postgres://ambient-namespaced/db",
                "SEMLAR_CONFIG": str(directory / "ambient-config.toml"),
                "SEMLAR_SCOPE": "nearest", "SEMLAR_MODEL_DIR": "/ambient/model",
                "BENCH_RECORDING": str(recording),
            }
            manifest = {"roots": {"fixture": "."}, "questions": [
                {"id": "fixture", "query": "fixture", "acceptable": []}
            ]}
            for model_root in [None, directory / "models"]:
                recording.unlink(missing_ok=True)
                args = SimpleNamespace(binary=binary, baseline_binary=None,
                                       database_url="postgres://selected/db", model_root=model_root,
                                       warmup_rounds=1, rounds=1)
                with patch.dict(os.environ, ambient), patch("builtins.print"):
                    bench.measure(args, manifest, {}, directory, "laravel")
                rows = [json.loads(line) for line in recording.read_text().splitlines()]
                self.assertEqual(len(rows), len(bench.MODELS) * (1 + len(bench.MODES)))
                for row in rows:
                    env = row["env"]
                    self.assertEqual(env["DATABASE_URL"], args.database_url)
                    self.assertEqual(env["SEMLAR_DATABASE_URL"], args.database_url)
                    self.assertEqual(env["SEMLAR_SCOPE"], "all")
                    self.assertNotEqual(env["SEMLAR_CONFIG"], ambient["SEMLAR_CONFIG"])
                    self.assertEqual(row["config"], "")
                    if model_root:
                        self.assertEqual(env["SEMLAR_MODEL_DIR"], str(model_root / env["SEMLAR_MODEL"]))
                    else:
                        self.assertNotIn("SEMLAR_MODEL_DIR", env)

    def test_public_manifest_resolves_its_own_checkout(self):
        manifest_path = bench.ROOT / "fixtures/retrieval/public.json"
        manifest = bench.load_manifest(manifest_path)
        self.assertEqual(Path(manifest["roots"]["semlar"]), bench.ROOT)
        self.assertEqual(len(bench.frozen_sources(manifest)), 3)
        self.assertEqual(len(manifest["questions"]), 3)

    def test_absolute_roots_remain_supported(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            manifest_path = root / "manifest.json"
            manifest_path.write_text(json.dumps({"roots": {"legacy": str(root)}}))
            self.assertEqual(bench.load_manifest(manifest_path)["roots"]["legacy"], str(root.resolve()))

    def test_invalid_root_name_fails(self):
        with tempfile.TemporaryDirectory() as temporary:
            manifest_path = Path(temporary) / "manifest.json"
            manifest_path.write_text(json.dumps({"roots": {"../escape": "."}}))
            with self.assertRaisesRegex(RuntimeError, "invalid frozen root name"):
                bench.load_manifest(manifest_path)

    def test_changed_hash_fails_before_indexing(self):
        manifest = json.loads((bench.ROOT / "fixtures/retrieval/public.json").read_text())
        manifest["roots"]["semlar"] = str(bench.ROOT)
        manifest["files"][0]["sha256"] = "0" * 64
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            manifest_path = root / "manifest.json"
            manifest_path.write_text(json.dumps(manifest))
            arguments = ["retrieval_bench.py", "--manifest", str(manifest_path),
                         "--phase", "laravel", "--database-url", "postgres://unused",
                         "--out", str(root / "report.json")]
            with patch("sys.argv", arguments), patch.object(bench, "execute") as execute:
                with self.assertRaisesRegex(RuntimeError, "frozen source changed"):
                    bench.main()
                execute.assert_not_called()
            self.assertFalse((root / "report.json").exists())

    def test_changed_anchor_fails(self):
        manifest = bench.load_manifest(bench.ROOT / "fixtures/retrieval/public.json")
        manifest["questions"][0]["acceptable"][0]["text"] = "changed anchor"
        with self.assertRaisesRegex(RuntimeError, "frozen anchor changed"):
            bench.frozen_sources(manifest)

    def test_relative_citation_uses_reported_root_and_frozen_bytes(self):
        with tempfile.TemporaryDirectory() as temporary:
            corpus = Path(temporary)
            root = corpus / "semlar"
            hit = {"root": str(root), "path": "src/example.rs", "start_line": 2,
                   "end_line": 2, "text": "fn expected() {}"}
            sources = {"semlar/src/example.rs": b"// fixture\nfn expected() {}\n"}
            self.assertEqual(bench.citation_source(hit, corpus, sources),
                             ("semlar/src/example.rs", "semlar"))
            for invalid in ("fn stale() {}", ""):
                hit["text"] = invalid
                with self.assertRaisesRegex(RuntimeError, "citation text differs"):
                    bench.citation_source(hit, corpus, sources)

    def test_citation_cannot_escape_reported_root(self):
        with tempfile.TemporaryDirectory() as temporary:
            corpus = Path(temporary)
            hit = {"root": str(corpus / "semlar"), "path": "../other.rs",
                   "start_line": 1, "end_line": 1, "text": "outside"}
            with self.assertRaises(ValueError):
                bench.citation_source(hit, corpus, {"other.rs": b"outside"})


if __name__ == "__main__":
    unittest.main()
