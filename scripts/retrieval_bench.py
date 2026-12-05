#!/usr/bin/env python3
"""Measure frozen retrieval questions with the current Semlar binary or a baseline."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import statistics
import tempfile
import time
import math


ROOT = Path(__file__).resolve().parents[1]
MODELS = ("potion-base-32M", "potion-code-16M-v2")
MODES = ("lexical", "semantic", "hybrid")
CITATION_FIELDS = ("handle", "root", "path", "start_line", "end_line", "text")


def execute(command, *, env=None, input_text=None):
    result = subprocess.run(
        [str(part) for part in command], input=input_text, text=True,
        capture_output=True, env=env, timeout=600,
    )
    if result.returncode:
        raise RuntimeError(f"{command!r} exited {result.returncode}\n{result.stderr[-4000:]}")
    return result.stdout


def load_manifest(path):
    manifest = json.loads(path.read_text())
    for name in manifest["roots"]:
        if not name or name in (".", "..") or "/" in name or "\\" in name:
            raise RuntimeError(f"invalid frozen root name: {name!r}")
    manifest["roots"] = {
        name: str((path.resolve().parent / root).resolve())
        for name, root in manifest["roots"].items()
    }
    return manifest


def frozen_sources(manifest):
    sources = {}
    for item in manifest["files"]:
        name, relative = item["path"].split("/", 1)
        if name not in manifest["roots"] or Path(relative).is_absolute() or ".." in Path(relative).parts:
            raise RuntimeError(f"invalid frozen source path: {item['path']}")
        source = Path(manifest["roots"][name]) / relative
        data = source.read_bytes()
        if hashlib.sha256(data).hexdigest() != item["sha256"]:
            raise RuntimeError(f"frozen source changed: {source}")
        if item["path"] in sources:
            raise RuntimeError(f"duplicate frozen source: {item['path']}")
        sources[item["path"]] = data
    for question in manifest["questions"]:
        if not question["acceptable"]:
            raise RuntimeError(f"question has no accepted source anchor: {question['id']}")
        for anchor in question["acceptable"]:
            if anchor["path"] not in sources:
                raise RuntimeError(f"anchor is outside frozen sources: {anchor['path']}")
            lines = sources[anchor["path"]].decode("utf-8").splitlines()
            line = anchor["line"]
            if not isinstance(line, int) or not 1 <= line <= len(lines):
                raise RuntimeError(f"invalid anchor line: {anchor['path']}:{line}")
            if "text" in anchor and lines[line - 1] != anchor["text"]:
                raise RuntimeError(f"frozen anchor changed: {anchor['path']}:{line}")
    return sources


def snapshot(sources, corpus):
    for relative, data in sources.items():
        target = corpus / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)


def score(question, hits):
    accepted = question["acceptable"]
    return {
        "file_hit_at_5": any(hit["path"] == anchor["path"] for hit in hits for anchor in accepted),
        "passage_hit_at_5": any(
            hit["path"] == anchor["path"]
            and hit["start_line"] <= anchor["line"] <= hit["end_line"]
            for hit in hits for anchor in accepted
        ),
    }


def latency_summary(microseconds):
    ordered = sorted(microseconds)
    return {
        "samples": len(ordered),
        "median_ms": statistics.median(ordered) / 1000,
        "p95_ms": ordered[math.ceil(len(ordered) * 0.95) - 1] / 1000,
    }


def citation_source(hit, corpus, sources):
    root = Path(hit["root"]).resolve()
    root.relative_to(corpus.resolve())
    path = (root / hit["path"]).resolve()
    path.relative_to(root)
    relative = str(path.relative_to(corpus.resolve()))
    if relative not in sources:
        raise RuntimeError(f"citation is outside frozen sources: {path}")
    lines = sources[relative].decode("utf-8").splitlines(keepends=True)
    start, end = hit["start_line"], hit["end_line"]
    if start < 1 or end < start or end > len(lines):
        raise RuntimeError(f"citation range is outside {path}: {start}-{end}")
    if not hit["text"] or hit["text"] not in "".join(lines[start - 1:end]):
        raise RuntimeError(f"citation text differs from {path}: {start}-{end}")
    return relative, str(root.relative_to(corpus.resolve()))


def check_citation(binary, common, env, hit, corpus, sources):
    evidence = json.loads(execute([binary, "get", hit["handle"], *common, "--json"], env=env))
    for field in CITATION_FIELDS:
        if evidence[field] != hit[field]:
            raise RuntimeError(f"citation {hit['handle']} differs in {field}")
    return citation_source(hit, corpus, sources)


def measure(args, manifest, sources, directory, phase):
    corpus = directory.resolve() / "corpus"
    snapshot(sources, corpus)
    roots = [corpus / name for name in manifest["roots"]]
    questions = manifest["questions"]
    queries = "".join(question["query"] + "\n" for question in questions)
    binary = args.baseline_binary if phase == "baseline" else args.binary
    binary = binary.resolve()
    engines = {}
    checked = {}
    config = tempfile.NamedTemporaryFile(prefix="benchmark-config-", suffix=".toml", dir=directory)
    for model in MODELS:
        env = dict(os.environ)
        env["SEMLAR_CONFIG"] = config.name
        env["SEMLAR_SCOPE"] = "all"
        env.pop("SEMLAR_MODEL_DIR", None)
        if phase == "baseline":
            common = ["--db", directory / f"{model}.sqlite", "--model", model]
        else:
            common = []
            env.update(DATABASE_URL=args.database_url,
                       SEMLAR_DATABASE_URL=args.database_url, SEMLAR_MODEL=model)
            if args.model_root:
                env["SEMLAR_MODEL_DIR"] = str(args.model_root / model)
        started = time.perf_counter()
        index = json.loads(execute([binary, "index", *roots, *common, "--json"], env=env))
        index_ms = (time.perf_counter() - started) * 1000
        for mode in MODES:
            command = [binary, "search", "--stdin", "--mode", mode, "--limit", "5", *common, "--json"]
            output = execute(command, env=env,
                             input_text=queries * (args.warmup_rounds + args.rounds))
            answers = [json.loads(line) for line in output.splitlines() if line.strip()]
            expected = len(questions) * (args.warmup_rounds + args.rounds)
            if len(answers) != expected:
                raise RuntimeError(f"expected {expected} answers, received {len(answers)}")
            measured = answers[len(questions) * args.warmup_rounds:]
            samples = [int(answer["elapsed_us"]) for answer in measured]
            # Check every measured ranking, including later rounds, against the frozen bytes.
            for answer in measured:
                if len(answer["hits"]) > 5:
                    raise RuntimeError("search exceeded its five-result limit")
                for hit in answer["hits"]:
                    key = (model, hit["handle"])
                    identity = tuple(hit[field] for field in CITATION_FIELDS)
                    if key not in checked:
                        relative, root = check_citation(binary, common, env, hit, corpus, sources)
                        checked[key] = identity
                    else:
                        if checked[key] != identity:
                            raise RuntimeError(f"citation {hit['handle']} differs from its reopened evidence")
                        relative, root = citation_source(hit, corpus, sources)
                    hit["path"] = relative
                    hit["root"] = root
                    hit["citation_verified"] = True
            rows = []
            for position, question in enumerate(questions):
                rounds = [measured[round_number * len(questions) + position]
                          for round_number in range(args.rounds)]
                timings = [int(answer["elapsed_us"]) for answer in rounds]
                hits = rounds[0]["hits"]
                rows.append({"question": question["id"], "hits": hits,
                             "rounds": rounds,
                             "elapsed_us": timings, "latency": latency_summary(timings),
                             **score(question, hits)})
            summary = {metric: sum(row[metric] for row in rows)
                       for metric in ("file_hit_at_5", "passage_hit_at_5")}
            summary["questions"] = len(questions)
            summary["latency"] = latency_summary(samples)
            engines[f"{model}/{mode}"] = {
                "index": index, "index_process_ms": index_ms,
                "summary": summary, "results": rows,
            }
            print(phase, model, mode, summary, flush=True)
    return {
        "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
        "citations_verified": len(checked), "engines": engines,
        "warmup_rounds": args.warmup_rounds, "measured_rounds": args.rounds,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", type=Path, default=ROOT / "fixtures/retrieval/public.json")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/semlar")
    parser.add_argument("--baseline-binary", type=Path)
    parser.add_argument("--baseline-revision", default="")
    parser.add_argument("--database-url", default=os.environ.get("DATABASE_URL"))
    parser.add_argument("--model-root", type=Path)
    parser.add_argument("--phase", choices=("baseline", "laravel", "all"), default="all")
    parser.add_argument("--label", help="report key for a single-phase paired run")
    parser.add_argument("--work-dir", type=Path, help="reuse this persistent frozen corpus directory")
    parser.add_argument("--warmup-rounds", type=int, default=2)
    parser.add_argument("--rounds", type=int, default=7)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.warmup_rounds < 1 or args.rounds < 1:
        parser.error("warmup rounds and measured rounds must both be positive")
    if args.label and args.phase == "all":
        parser.error("--label requires a single --phase")
    phases = ("baseline", "laravel") if args.phase == "all" else (args.phase,)
    if "baseline" in phases and not args.baseline_binary:
        parser.error("--baseline-binary is required for the baseline phase")
    if "laravel" in phases and not args.database_url:
        parser.error("--database-url must name a dedicated, freshly migrated PostgreSQL database")
    manifest = load_manifest(args.manifest)
    sources = frozen_sources(manifest)
    digest = hashlib.sha256(args.manifest.read_bytes()).hexdigest()
    report = json.loads(args.out.read_text()) if args.out.exists() else {}
    if report and report["manifest_sha256"] != digest:
        raise RuntimeError("existing report used a different frozen manifest")
    report.update(manifest_sha256=digest, methodology=manifest["methodology"],
                  corpus_files=len(manifest["files"]), questions=manifest["questions"],
                  source_identities=manifest["files"])
    if args.baseline_revision:
        report["baseline_revision"] = args.baseline_revision
    args.out.parent.mkdir(parents=True, exist_ok=True)
    for phase in phases:
        key = args.label or phase
        if args.work_dir:
            args.work_dir.mkdir(parents=True, exist_ok=True)
            report[key] = measure(args, manifest, sources, args.work_dir, phase)
        else:
            with tempfile.TemporaryDirectory(prefix=f"semlar-benchmark-{phase}-") as temporary:
                report[key] = measure(args, manifest, sources, Path(temporary), phase)
        args.out.write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
