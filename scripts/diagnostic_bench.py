#!/usr/bin/env python3
"""Compare causal lines and supporting tests across three Semlar rankings."""
import argparse
import io
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile

from retrieval_bench import latency_summary

ROOT = Path(__file__).resolve().parents[1]


def snapshot(repo, revision, directory):
    archive = subprocess.check_output(["git", "-C", repo, "archive", revision, "--", "*.go"])
    with tarfile.open(fileobj=io.BytesIO(archive)) as files:
        files.extractall(directory, members=(item for item in files if item.isfile()), filter="data")


def measure_anchor(hits, directory, anchor):
    path, line, snippet = anchor
    target = directory / path
    if snippet not in target.read_text().splitlines()[line - 1]:
        raise ValueError(f"anchor drift at {path}:{line}")
    files = set()
    for rank, hit in enumerate(hits, 1):
        files.add(hit["path"])
        if (Path(hit["path"]) == target and hit["start_line"] <= line <= hit["end_line"]
                and snippet in hit["text"]):
            return {"rank": rank, "distinct_files": len(files)}
    return {"rank": None, "distinct_files": len(files)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jskill", type=Path, required=True)
    parser.add_argument("--baseline", type=Path, required=True, help="unchanged Semlar 0.2 binary")
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--database-url", required=True, help="fresh disposable Semlar database")
    args = parser.parse_args()
    env = dict(os.environ, DATABASE_URL=args.database_url, SEMLAR_MODEL="potion-base-32M")
    subprocess.run([args.candidate, "migrate", "--force"], check=True, env=env)
    cases = json.loads((ROOT / "fixtures/diagnostic-ranking.json").read_text())
    with tempfile.TemporaryDirectory(prefix="semlar-diagnostics-") as tmp:
        for index, case in enumerate(cases):
            directory = Path(tmp).resolve() / f"source{index}"
            snapshot(args.jskill, case["revision"], directory)
            subprocess.run([args.candidate, "index", directory, "--json"], env=env,
                           stdout=subprocess.DEVNULL, check=True)
            for label, binary, flags in [
                ("hybrid", args.baseline, []),
                ("prior-rerank", args.baseline, ["--rerank"]),
                ("candidate-rerank", args.candidate, ["--rerank"]),
            ]:
                for intent in ("query", "test_query"):
                    if intent not in case:
                        continue
                    command = [binary, "search", "--root", directory, "--limit", "10",
                               "--stdin", "--json", *flags]
                    output = subprocess.check_output(command, env=env, text=True,
                                                     input=(case[intent] + "\n") * 9)
                    rows = [json.loads(line) for line in output.splitlines()]
                    if len(rows) != 9:
                        raise ValueError("incomplete batch search")
                    measured = rows[2:]
                    anchors = {key: measure_anchor(measured[0]["hits"], directory, case[key])
                               for key in ("causal", "supporting_test") if key in case}
                    print(json.dumps({"case": case["id"], "intent": intent, "mode": label, **anchors,
                                      "latency": latency_summary([row["elapsed_us"] for row in measured])}),
                          flush=True)


if __name__ == "__main__":
    main()
