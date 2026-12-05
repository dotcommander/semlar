#!/usr/bin/env python3
"""Release acceptance for the local embedding server, using only Python's stdlib.

Run after building both binaries. All servers and registrations use temporary
configuration and model links. The harness never changes the supplied assets.
"""
import argparse
import base64
import concurrent.futures
import contextlib
import hashlib
import http.client
import json
import math
import os
import random
from pathlib import Path
import socket
import statistics
import struct
import subprocess
import tempfile
import time
import urllib.error
import urllib.request

MODELS = {"potion-base-32M": 512, "potion-code-16M-v2": 256,
          "potion-retrieval-32M": 512}
ASSETS = ("config.json", "tokenizer.json", "model.safetensors")
LOAD_MARKER = "Loading embedding model "
TRUNCATION_HEADER = "x-semlar-truncated-indices"


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def request(url, route, payload=None, timeout=180):
    data = None if payload is None else json.dumps(payload).encode()
    req = urllib.request.Request(url + route, data=data,
                                 headers={"Content-Type": "application/json"})
    try:
        response = urllib.request.urlopen(req, timeout=timeout)
    except urllib.error.HTTPError as error:
        response = error
    with response:
        body = response.read()
        headers = dict((key.lower(), value) for key, value in response.headers.items())
        content_type = headers.get("content-type", "")
        decoded = json.loads(body) if "json" in content_type else body
        return response.code, headers, decoded


def ok(url, route, payload=None):
    status, headers, body = request(url, route, payload)
    require(status == 200, f"{route} returned {status}: {str(body)[:500]}")
    return headers, body


def vector_bytes(rows):
    return b"".join(struct.pack("<f", number) for row in rows for number in row)


def unused_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def environment(root, model="potion-base-32M", directory=None):
    env = dict(os.environ)
    for key in ("SEMLAR_MODEL_DIR", "DATABASE_URL", "SEMLAR_DATABASE_URL",
                "SEMLAR_MODEL", "SERVER_HOST", "SERVER_PORT"):
        env.pop(key, None)
    env.update({"XDG_DATA_HOME": str(root / "data"),
                "XDG_CONFIG_HOME": str(root / "config"),
                "SEMLAR_CONFIG": str(root / "config.toml"),
                "SEMLAR_MODEL": model,
                "SEMLAR_DATABASE_URL": "postgres://invalid:invalid@127.0.0.1:1/invalid",
                "DATABASE_URL": "postgres://invalid:invalid@127.0.0.1:1/invalid",
                "NO_COLOR": "1"})
    if directory is not None:
        env["SEMLAR_MODEL_DIR"] = str(directory)
    return env


def link_assets(source, destination):
    destination.mkdir(parents=True, exist_ok=True)
    for asset in ASSETS:
        target = destination / asset
        if target.is_symlink() or target.exists():
            target.unlink()
        target.symlink_to((source / asset).resolve())


def prepare_models(root, sources):
    destination = root / "data/sem-rs/models"
    destination.mkdir(parents=True, exist_ok=True)
    for model in MODELS:
        require(all((sources / model / asset).is_file() for asset in ASSETS),
                f"Missing required fixture assets for {model} in {sources}")
        link_assets(sources / model, destination / model)


class Server:
    def __init__(self, binary, root, env, preload=False):
        self.binary = binary
        self.root = root
        self.env = env
        self.port = unused_port()
        self.url = f"http://127.0.0.1:{self.port}"
        self.log_path = root / f"server-{self.port}.log"
        self.log = self.log_path.open("w+")
        command = [str(binary), "--no-interaction", "serve", "--host", "127.0.0.1",
                   "--port", str(self.port)]
        if preload:
            command.append("--preload")
        self.process = subprocess.Popen(command, cwd=root, env=env,
                                        stdout=self.log, stderr=subprocess.STDOUT)

    def wait(self):
        deadline = time.monotonic() + 180
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                raise AssertionError(f"Server exited {self.process.returncode}: {self.logs()[-3000:]}")
            try:
                status, _, _ = request(self.url, "/health", timeout=1)
                if status == 200:
                    return self
            except (OSError, urllib.error.URLError, TimeoutError):
                pass
            time.sleep(0.05)
        raise AssertionError(f"Server failed to listen: {self.logs()[-3000:]}")

    def logs(self):
        self.log.flush()
        return self.log_path.read_text(errors="replace")

    def loads(self, model=None):
        marker = LOAD_MARKER + model if model else LOAD_MARKER
        return sum(marker in line for line in self.logs().splitlines())

    def rss_kib(self):
        return int(subprocess.check_output(["ps", "-o", "rss=", "-p", str(self.process.pid)],
                                           text=True).strip())

    def close(self):
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=10)
        self.log.close()

    def __enter__(self):
        return self.wait()

    def __exit__(self, *_):
        self.close()


@contextlib.contextmanager
def server(binary, root, sources, **kwargs):
    root.mkdir(parents=True, exist_ok=True)
    prepare_models(root, sources)
    running = Server(binary, root, environment(root), **kwargs)
    try:
        yield running.wait()
    finally:
        running.close()


def truncation(headers):
    require(TRUNCATION_HEADER in headers, "Missing truncation response header")
    return json.loads(headers[TRUNCATION_HEADER])


def discovery(binary, root, sources, candidate):
    with server(binary, root, sources) as running:
        before = running.rss_kib()
        headers, listed = ok(running.url, "/v1/models")
        after = running.rss_kib()
        require(listed["object"] == "list", "OpenAI model list shape changed")
        require({item["id"] for item in listed["data"]} == set(MODELS), "Installed model discovery mismatch")
        if candidate:
            require(running.loads() == 0, "Model discovery loaded an encoder")
            _, health = ok(running.url, "/health")
            require(health["load_state"] in ("empty", "unloaded"), f"Discovery warmed model: {health}")
        return {"rss_before_kib": before, "rss_after_kib": after,
                "rss_increase_kib": after - before, "observed_load_log_lines": running.loads() if candidate else None}


def corpus():
    return ["A small embedding request.", "Crème brûlée, 東京, λ, 👩🏽‍💻 and café.",
            "hello " * 254, "hello " * 255, "hello " * 256, "hello " * 257,
            "hello " * 512, "hello " * 513, "hello " * 2048,
            "antidisestablishmentarianism " * 650,
            "東京🌍 café\n" * 600]


def compare_models(old, new):
    texts = corpus()
    results = {}
    for name, dimension in MODELS.items():
        payload = {"model": name, "texts": texts, "format": "f32le"}
        _, previous = ok(old.url, "/api/embed", payload)
        headers, current = ok(new.url, "/api/embed", payload)
        require(previous == current, f"Pinned vector bytes changed for {name}")
        require(len(current) == len(texts) * dimension * 4, f"Packed shape changed for {name}")
        require(headers.get("x-semlar-model-identity"), f"No identity for {name}")
        truncated = truncation(headers)
        require(0 not in truncated and 1 not in truncated, f"Short text reported truncated for {name}")
        require(8 in truncated, f"Long text truncation missing for {name}")
        if name == "potion-base-32M":
            require(all(index not in truncated for index in (0, 1, 2)), "Base model truncated before its content limit")
            require(all(index in truncated for index in (3, 4, 5, 6, 7, 8)), "Base model truncation boundary mismatch")
        if name == "potion-code-16M-v2":
            require(all(index not in truncated for index in (0, 1, 2, 3, 4)), "Code model truncated before its content limit")
            require(all(index in truncated for index in (5, 6, 7, 8)), "Code model truncation boundary mismatch")
        sdk = {"model": name, "input": texts, "encoding_format": "base64"}
        _, prior_sdk = ok(old.url, "/v1/embeddings", sdk)
        sdk_headers, next_sdk = ok(new.url, "/v1/embeddings", sdk)
        require(prior_sdk == next_sdk, f"OpenAI body or usage changed for {name}")
        require(b"".join(base64.b64decode(item["embedding"]) for item in next_sdk["data"]) == current,
                f"OpenAI base64 vector ordering changed for {name}")
        require(truncation(sdk_headers) == truncated, f"SDK truncation differs for {name}")
        _, native = ok(new.url, "/api/embed", {"model": name, "texts": texts})
        require(vector_bytes(native["embeddings"]) == current, f"Native JSON vector bytes differ for {name}")
        require(native["truncated_indices"] == truncated, f"Native truncation differs for {name}")
        _, query = ok(new.url, "/api/embed", {"model": name, "texts": texts, "kind": "query", "format": "f32le"})
        require(query == current, f"Pinned role symmetry changed for {name}")
        results[name] = {"inputs": len(texts), "dimensions": dimension,
                         "identical_packed_bytes": True, "identical_openai_body_and_usage": True,
                         "truncated_indices": truncated, "usage": next_sdk["usage"]}
    return results


def chunk_checks(running, large=True):
    text = "  # Café 東京\n\nFirst paragraph has exact source bytes.\n\nSecond paragraph λ.\n  "
    result = {}
    for model in MODELS:
        headers, body = ok(running.url, "/api/chunk", {"model": model, "text": text, "max_tokens": 12})
        require(body["model"] == model, "Chunk model routing mismatch")
        require(headers.get("x-semlar-model-identity"), "Chunk identity header missing")
        require(body["chunks"], "Chunk fixture produced no passages")
        for chunk in body["chunks"]:
            expected = text.encode()[chunk["start_byte"]:chunk["end_byte"]].decode()
            require(chunk["text"] == expected, "Chunk source byte offsets changed")
            require(chunk["tokens"] <= 12, "Chunk exceeded token limit")
        result[model] = len(body["chunks"])
    require(request(running.url, "/api/chunk", {"model": "unknown-model", "text": text})[0] == 422,
            "Unknown chunk model must return 422")
    if large:
        status, _, _ = request(running.url, "/api/chunk",
                               {"text": "a\n\n" * 110000, "max_tokens": 1}, timeout=240)
        require(status == 413, f"Chunk response limit returned {status}, expected 413")
    return result


def readiness_and_concurrency(binary, root, sources):
    with server(binary, root / "concurrent", sources) as running:
        jobs = [("/ready", None)] * 4
        for model in MODELS:
            jobs += [("/api/embed", {"model": model, "texts": ["concurrent first request"]})] * 6
        with concurrent.futures.ThreadPoolExecutor(max_workers=len(jobs)) as pool:
            results = list(pool.map(lambda item: request(running.url, *item), jobs))
        require(all(result[0] == 200 for result in results), "Concurrent initial request failed")
        loads = {model: running.loads(model) for model in MODELS}
        require(all(count == 1 for count in loads.values()), f"Initial requests did not share loads: {loads}")
        headers, ready = ok(running.url, "/ready")
        require(headers.get("x-semlar-model-identity"), "Ready model identity missing")
        _, health = ok(running.url, "/health")
        require(health["load_state"] == "ready", "Health failed to report ready model")
    broken_root = root / "broken"
    broken_root.mkdir()
    prepare_models(broken_root, sources)
    directory = broken_root / "broken-model"
    directory.mkdir()
    env = environment(broken_root, directory=directory)
    running = Server(binary, broken_root, env)
    try:
        running.wait()
        ok(running.url, "/health")
        require(request(running.url, "/ready")[0] == 503, "Missing assets must fail readiness")
        require(request(running.url, "/api/chunk", {"text": "missing model"})[0] == 503,
                "Missing chunk model must return 503")
        link_assets(sources / "potion-base-32M", directory)
        weights = directory / "model.safetensors"
        weights.unlink()
        weights.write_bytes(b"invalid safetensors")
        require(request(running.url, "/ready")[0] == 503, "Corrupt assets must fail readiness")
        ok(running.url, "/health")
        link_assets(sources / "potion-base-32M", directory)
        ok(running.url, "/ready")
        ok(running.url, "/api/chunk", {"text": "repaired model"})
    finally:
        running.close()
    empty = root / "preload-missing"
    empty.mkdir()
    env = environment(empty, directory=empty / "missing")
    failure = Server(binary, empty, env, preload=True)
    try:
        code = failure.process.wait(timeout=180)
        require(code != 0, "Preload accepted missing assets")
        require("model" in failure.logs().lower(), "Preload failure lacks actionable model error")
    finally:
        failure.close()
    with server(binary, root / "preload-ok", sources, preload=True) as running:
        ok(running.url, "/ready")
        require(running.loads("potion-base-32M") == 1, "Preload and readiness loaded twice")
    empty_server = root / "empty-discovery"
    empty_server.mkdir()
    missing = Server(binary, empty_server, environment(empty_server))
    try:
        missing.wait()
        _, listed = ok(missing.url, "/v1/models")
        require(listed == {"object": "list", "data": []}, "Empty model list shape changed")
        require(missing.loads() == 0, "Empty discovery started a model load")
    finally:
        missing.close()
    return {"concurrent_loads": loads, "missing_corrupt_repair": True,
            "preload_missing_exit": code, "preload_success": True, "empty_discovery": True}


def benchmark_inputs(directory):
    samples = []
    if directory.is_dir():
        for path in sorted(directory.rglob("*")):
            if path.suffix not in (".rs", ".go", ".ts", ".php", ".md"):
                continue
            lines = path.read_text().splitlines(keepends=True)
            for offset in range(0, len(lines), 17):
                block = "".join(lines[offset:offset + 24]).strip()
                if block and all(char.isprintable() or char in "\n\r\t" for char in block):
                    samples.append(block)
        samples = list(dict.fromkeys(samples))
        random.Random(20261202).shuffle(samples)
    require(len(samples) >= 256,
            f"Frozen benchmark corpus has {len(samples)} usable samples in {directory}; require 256")
    inputs = samples[:256]
    digest = hashlib.sha256(json.dumps(inputs, ensure_ascii=False).encode()).hexdigest()
    return inputs, {"directory": str(directory), "seed": 20261202,
                    "samples": len(inputs), "inputs_sha256": digest,
                    "sampling": "24-line blocks at 17-line strides, unique, seeded shuffle"}


def benchmark(running, repeats, inputs):
    results = {}
    connection = http.client.HTTPConnection("127.0.0.1", running.port, timeout=180)
    try:
        for model in ("potion-base-32M", "potion-code-16M-v2"):
            for batch in (1, 256):
                payload = json.dumps({"model": model, "texts": inputs[:batch],
                                      "kind": "document", "format": "f32le"}).encode()
                times = []
                digest = None
                for iteration in range(repeats + 3):
                    start = time.perf_counter()
                    connection.request("POST", "/api/embed", payload,
                                       {"Content-Type": "application/json", "Accept": "*/*"})
                    response = connection.getresponse()
                    body = response.read()
                    elapsed = (time.perf_counter() - start) * 1000
                    require(response.status == 200, f"Benchmark returned {response.status}: {body[:200]}")
                    current_digest = hashlib.sha256(body).hexdigest()
                    require(digest is None or digest == current_digest, "Warm packed output changed between requests")
                    digest = current_digest
                    if iteration >= 3:
                        times.append(elapsed)
                results[f"{model}/{batch}"] = {"median_ms": statistics.median(times), "samples": len(times),
                                               "min_ms": min(times), "max_ms": max(times),
                                               "vectors_sha256": digest, "samples_ms": times}
    finally:
        connection.close()
    return results


def custom_roles(binary, root, sources):
    root.mkdir()
    prepare_models(root, sources)
    env = environment(root)
    source = sources / "potion-code-16M-v2"
    command = [str(binary), "--no-interaction", "model", "register", "acceptance-custom",
               "--source", str(source), "--query-prefix", "query: ", "--document-prefix", "passage: "]
    registered = subprocess.run(command, env=env, cwd=root, text=True, capture_output=True, timeout=180)
    require(registered.returncode == 0, f"Custom registration failed: {registered.stderr}")
    running = Server(binary, root, env)
    try:
        running.wait()
        _, listed = ok(running.url, "/v1/models")
        require("acceptance-custom" in {item["id"] for item in listed["data"]}, "Custom model absent from discovery")
        text = "A custom model role example."
        vectors = {}
        for role, prefix in (("query", "query: "), ("document", "passage: ")):
            headers, custom = ok(running.url, "/api/embed", {"model": "acceptance-custom", "texts": [text],
                                                                   "kind": role, "format": "f32le"})
            _, expected = ok(running.url, "/api/embed", {"model": "potion-code-16M-v2", "texts": [prefix + text],
                                                         "format": "f32le"})
            require(custom == expected, f"Custom {role} prefix was not applied")
            vectors[role] = custom
        require(vectors["query"] != vectors["document"], "Custom role fixture did not distinguish prefixes")
        _, sdk = ok(running.url, "/v1/embeddings", {"model": "acceptance-custom", "input": text,
                                                    "encoding_format": "base64"})
        require(base64.b64decode(sdk["data"][0]["embedding"]) == vectors["document"], "OpenAI must apply document prefix")
        _, ranked = ok(running.url, "/api/rank", {"model": "acceptance-custom", "query": text, "texts": [text, "unrelated"]})
        require(ranked["model"] == "acceptance-custom", "Custom rank routing mismatch")
        _, documents = ok(running.url, "/api/embed", {"model": "acceptance-custom", "kind": "document",
                                                       "texts": [text, "unrelated"]})
        query_values = struct.unpack("<256f", vectors["query"])
        expected_scores = [sum(query * document for query, document in zip(query_values, row))
                           for row in documents["embeddings"]]
        for item in ranked["results"]:
            require(math.isclose(item["score"], expected_scores[item["index"]], rel_tol=1e-6, abs_tol=1e-7),
                    "Rank did not apply query and document roles to corresponding inputs")
        headers, chunks = ok(running.url, "/api/chunk", {"model": "acceptance-custom", "text": text})
        require(chunks["model"] == "acceptance-custom" and headers.get("x-semlar-model-identity"), "Custom chunk routing mismatch")
    finally:
        running.close()
    return {"query_and_document_prefix_bytes": True, "openai_document_role": True,
            "custom_discovery_rank_chunk": True}


def smoke(binary, root, sources):
    with server(binary, root, sources, preload=True) as running:
        _, listed = ok(running.url, "/v1/models")
        ok(running.url, "/ready")
        chunk_checks(running, large=False)
        _, sdk = ok(running.url, "/v1/embeddings", {"input": "Installed CLI smoke test"})
        _, rank = ok(running.url, "/api/rank", {"query": "local embedding", "texts": ["local embedding", "other"]})
        require(sdk["data"] and rank["results"], "Installed embedding or ranking smoke returned empty results")
        return {"binary": str(binary), "preload": True, "models": [item["id"] for item in listed["data"]],
                "readiness_chunk_openai_rank": True}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--models", type=Path, default=Path.home() / ".local/share/sem-rs/models")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--benchmark-repeats", type=int, default=15)
    parser.add_argument("--benchmark-corpus", type=Path,
                        default=Path(__file__).resolve().parents[1] / ".work/benchmark/frozen/corpus")
    parser.add_argument("--smoke", action="store_true", help="Only verify the installed binary's HTTP entry points")
    args = parser.parse_args()
    require(args.benchmark_repeats > 0, "Benchmark repeats must be positive")
    candidate = args.candidate.absolute()
    sources = args.models.absolute()
    report = {"candidate": str(candidate), "baseline": str(args.baseline),
              "database": "unreachable loopback port 1", "services_activated": [],
              "evidence_limits": ["HTTP behavior cannot establish tokenizer invocation count; use focused encoder tests.",
                                  "Installer failure/interruption/concurrency and platform template validation require separate checks."]}
    try:
        with tempfile.TemporaryDirectory(prefix="semlar-http-acceptance-") as temporary:
            root = Path(temporary)
            if args.smoke:
                report["smoke"] = smoke(candidate, root / "smoke", sources)
            else:
                require(args.baseline is not None, "--baseline is required unless --smoke is selected")
                baseline = args.baseline.absolute()
                inputs, report["benchmark_corpus"] = benchmark_inputs(args.benchmark_corpus.absolute())
                report["candidate_discovery"] = discovery(candidate, root / "new-discovery", sources, True)
                report["baseline_discovery"] = discovery(baseline, root / "old-discovery", sources, False)
                report["readiness"] = readiness_and_concurrency(candidate, root, sources)
                with server(baseline, root / "old", sources) as old, server(candidate, root / "new", sources) as new:
                    report["compatibility"] = compare_models(old, new)
                    report["chunk"] = chunk_checks(new)
                    _, rank = ok(new.url, "/api/rank", {"query": "embedding", "texts": ["embedding", "another"]})
                    require(len(rank["results"]) == 2, "Rank lost inputs")
                    report["baseline_benchmark"] = benchmark(old, args.benchmark_repeats, inputs)
                    report["candidate_benchmark"] = benchmark(new, args.benchmark_repeats, inputs)
                for key, measurement in report["baseline_benchmark"].items():
                    require(measurement["vectors_sha256"] == report["candidate_benchmark"][key]["vectors_sha256"],
                            f"Frozen benchmark packed vectors changed for {key}")
                report["custom_roles"] = custom_roles(candidate, root / "custom", sources)
            report["status"] = "passed"
    except Exception as error:
        report["status"] = "failed"
        report["failure"] = str(error)
        raise
    finally:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(report, indent=2) + "\n")
        print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
