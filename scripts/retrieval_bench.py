#!/usr/bin/env python3
"""Compare Semlar 0.1 and Laravel Search on the frozen sibling sem corpus."""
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


def execute(command, *, env=None, input_text=None):
    result = subprocess.run(
        [str(part) for part in command], input=input_text, text=True,
        capture_output=True, env=env, timeout=600,
    )
    if result.returncode:
        raise RuntimeError(f"{command!r} exited {result.returncode}\n{result.stderr[-4000:]}")
    return result.stdout


def snapshot(manifest, corpus):
    for item in manifest["files"]:
        name, relative = item["path"].split("/", 1)
        source = Path(manifest["roots"][name]) / relative
        data = source.read_bytes()
        if hashlib.sha256(data).hexdigest() != item["sha256"]:
            raise RuntimeError(f"frozen source changed: {source}")
        target = corpus / item["path"]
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


def check_citation(binary, common, env, hit, corpus):
    evidence = json.loads(execute([binary, "get", hit["handle"], *common, "--json"], env=env))
    for field in ("handle", "path", "start_line", "end_line", "text"):
        if evidence[field] != hit[field]:
            raise RuntimeError(f"citation {hit['handle']} differs in {field}")
    path = Path(hit["path"]).resolve()
    path.relative_to(corpus.resolve())
    lines = path.read_text().splitlines(keepends=True)
    start, end = hit["start_line"], hit["end_line"]
    if start < 1 or end < start or end > len(lines):
        raise RuntimeError(f"citation range is outside {path}: {start}-{end}")
    if hit["text"] not in "".join(lines[start - 1:end]):
        raise RuntimeError(f"citation text differs from {path}: {start}-{end}")


def measure(args, manifest, directory, phase):
    corpus = directory.resolve() / "corpus"
    snapshot(manifest, corpus)
    roots = [corpus / name for name in manifest["roots"]]
    questions = manifest["questions"]
    queries = "".join(question["query"] + "\n" for question in questions)
    binary = args.baseline_binary if phase == "baseline" else args.binary
    binary = binary.resolve()
    engines = {}
    checked = set()
    for model in MODELS:
        env = dict(os.environ)
        if phase == "baseline":
            common = ["--db", directory / f"{model}.sqlite", "--model", model]
        else:
            common = []
            env.update(DATABASE_URL=args.database_url, SEMLAR_MODEL=model)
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
            rows = []
            for position, (question, answer) in enumerate(zip(questions, measured)):
                hits = answer["hits"]
                if len(hits) > 5:
                    raise RuntimeError("search exceeded its five-result limit")
                for hit in hits:
                    key = (model, hit["handle"])
                    if key not in checked:
                        check_citation(binary, common, env, hit, corpus)
                        checked.add(key)
                    hit["path"] = str(Path(hit["path"]).relative_to(corpus))
                    hit["root"] = str(Path(hit["root"]).relative_to(corpus))
                timings = [int(measured[round_number * len(questions) + position]["elapsed_us"])
                           for round_number in range(args.rounds)]
                rows.append({"question": question["id"], "hits": hits,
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
    parser.add_argument("--manifest", type=Path, default=ROOT.parent / "sem/fixtures/retrieval/questions.json")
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
    manifest = json.loads(args.manifest.read_text())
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
            report[key] = measure(args, manifest, args.work_dir, phase)
        else:
            with tempfile.TemporaryDirectory(prefix=f"semlar-benchmark-{phase}-") as temporary:
                report[key] = measure(args, manifest, Path(temporary), phase)
        args.out.write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
