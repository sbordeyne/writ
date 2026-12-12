#!/usr/bin/env python3
"""Load-tests the Go, Rust and Writ todo-servers under the same limits.

Each server runs in Docker with 1 CPU and 2 GiB of RAM (no swap). hey runs in its own container on
the same Docker network, so host port forwarding is not measured. Results go to benchmark.json and
to the generated part of BENCHMARK.md.

Usage, from benchmarks/todo-server:
    python3 bench.py                      # every implementation
    python3 bench.py --only writ --duration 5
"""

import argparse
import datetime
import json
import platform
import re
import subprocess
import threading
import time
import urllib.request
from pathlib import Path

from rich.console import Console
from rich.table import Table

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
NETWORK = "todo-bench"
# The host may default to amd64 (DOCKER_DEFAULT_PLATFORM); emulation would skew every number.
PLATFORM = "linux/arm64"
CPUS = "1"
MEMORY = "2g"
CONCURRENCY = [1, 10, 50, 100, 250, 500, 1000]
IMPLS = {
    "go": {"dockerfile": HERE / "go/Dockerfile", "context": HERE},
    "rust": {"dockerfile": HERE / "rust/Dockerfile", "context": HERE},
    "writ": {"dockerfile": HERE / "writ/Dockerfile", "context": REPO},
}
SCENARIOS = {
    "read": {"method": "GET", "path": "/todos/1", "body": None},
    "list": {"method": "GET", "path": "/todos?owner_id=1", "body": None},
    "create": {
        "method": "POST",
        "path": "/todos",
        "body": json.dumps({"owner_id": 2, "title": "bench", "body": "a todo created under load"}),
    },
}
console = Console()


def sh(*args, check=True, capture=True):
    r = subprocess.run(args, capture_output=capture, text=True)
    if check and r.returncode != 0:
        raise RuntimeError(f"{' '.join(args)} failed:\n{r.stderr}")
    return r.stdout.strip() if capture else ""


def build(name):
    impl = IMPLS[name]
    console.print(f"[bold]build[/] todo-{name}")
    sh("docker", "build", "-q", "--platform", PLATFORM, "-f", str(impl["dockerfile"]), "-t", f"todo-{name}",
       str(impl["context"]))
    sh("docker", "build", "-q", "--platform", PLATFORM, "-f", str(HERE / "hey/Dockerfile"), "-t", "todo-hey",
       str(HERE / "hey"))
    size = sh("docker", "image", "inspect", f"todo-{name}", "--format", "{{.Size}}")
    return round(int(size) / 2**20, 1)


def start(name):
    container = f"bench-{name}"
    sh("docker", "rm", "-f", container, check=False)
    sh(
        "docker", "run", "-d", "--platform", PLATFORM, "--name", container, "--network", NETWORK,
        "--cpus", CPUS, "--memory", MEMORY, "--memory-swap", MEMORY,
        "-p", "127.0.0.1::8080", f"todo-{name}",
    )
    port = sh("docker", "port", container, "8080").splitlines()[0].rsplit(":", 1)[1]
    base = f"http://127.0.0.1:{port}"
    for _ in range(200):
        try:
            with urllib.request.urlopen(base + "/health", timeout=1) as r:
                if r.status == 200:
                    return container, base
        except OSError:
            time.sleep(0.1)
    raise RuntimeError(f"{container} did not become healthy:\n{sh('docker', 'logs', container, check=False)}")


def post(base, path, body):
    req = urllib.request.Request(base + path, data=json.dumps(body).encode(), method="POST")
    req.add_header("Content-Type", "application/json")
    with urllib.request.urlopen(req, timeout=10) as r:
        return json.loads(r.read())


def seed(base):
    """50 users, 10 todos each, and 2 comments on each todo: 1550 rows."""
    users = [post(base, "/users", {"username": f"user{i}"})["id"] for i in range(50)]
    for u in users:
        for t in range(10):
            todo = post(base, "/todos", {"owner_id": u, "title": f"todo {t}", "body": "seeded"})
            for c in range(2):
                post(base, "/comments", {"owner_id": users[c], "todo_id": todo["id"], "body": "seeded"})


def settle(base, limit=120.0):
    """Waits until the server answers /health within 0.5 s again, and returns how long that took:
    each run starts on an idle server instead of the previous run's leftover connections."""
    start = time.monotonic()
    while time.monotonic() - start < limit:
        t = time.monotonic()
        try:
            with urllib.request.urlopen(base + "/health", timeout=5) as r:
                if r.status == 200 and time.monotonic() - t < 0.5:
                    break
        except OSError:
            pass
        time.sleep(0.2)
    return round(time.monotonic() - start, 1)


def stats(container):
    """The container's memory in MiB and CPU use in percent of one core, from docker stats."""
    out = sh("docker", "stats", "--no-stream", "--format", "{{.MemUsage}}|{{.CPUPerc}}", container, check=False)
    m = re.match(r"([\d.]+)\s*([KMG]i?B).*\|([\d.]+)%", out)
    if not m:
        return None, None
    scale = {"KiB": 1 / 1024, "kB": 1 / 1024, "MiB": 1, "MB": 1, "GiB": 1024, "GB": 1024, "B": 1 / 2**20}
    return float(m.group(1)) * scale.get(m.group(2), 1), float(m.group(3))


def memory_mib(container):
    return stats(container)[0]


class Sampler:
    """Polls the container's memory and CPU while a load runs and keeps the peaks."""

    def __init__(self, container):
        self.container, self.peak, self.cpu, self.running = container, 0.0, 0.0, True
        self.thread = threading.Thread(target=self.loop, daemon=True)
        self.thread.start()

    def loop(self):
        while self.running:
            m, cpu = stats(self.container)
            if m is not None:
                self.peak = max(self.peak, m)
                self.cpu = max(self.cpu, cpu)

    def stop(self):
        self.running = False
        self.thread.join()
        return round(self.peak, 1)


def start_hey():
    """One long-lived hey container. Removing a container per run would drop its open sockets without
    a FIN, leaving dead connections that stall a server serving one connection at a time."""
    sh("docker", "rm", "-f", "bench-hey", check=False)
    sh("docker", "run", "-d", "--platform", PLATFORM, "--name", "bench-hey", "--network", NETWORK,
       "--entrypoint", "sleep", "todo-hey", "infinity")


def hey(container, scenario, concurrency, duration):
    s = SCENARIOS[scenario]
    args = ["docker", "exec", "bench-hey", "hey",
            "-z", f"{duration}s", "-c", str(concurrency), "-t", "10", "-m", s["method"]]
    if s["body"]:
        args += ["-T", "application/json", "-d", s["body"]]
    out = sh(*args, f"http://{container}:8080{s['path']}", check=False)
    return parse_hey(out)


def parse_hey(out):
    def num(pattern):
        m = re.search(pattern, out)
        return float(m.group(1)) if m else None

    statuses = {int(code): int(n) for code, n in re.findall(r"\[(\d{3})\]\s+(\d+) responses", out)}
    error_part = out.split("Error distribution:", 1)[1] if "Error distribution:" in out else ""
    errors = sum(int(n) for n in re.findall(r"^\s+\[(\d+)\]\s", error_part, re.M))
    ok = sum(n for code, n in statuses.items() if 200 <= code < 300)
    p50, p99 = num(r"50%+ in ([\d.]+) secs"), num(r"99%+ in ([\d.]+) secs")
    return {
        "rps": round(num(r"Requests/sec:\s+([\d.]+)") or 0, 1),
        "p50_ms": round(p50 * 1000, 2) if p50 is not None else None,
        "p99_ms": round(p99 * 1000, 2) if p99 is not None else None,
        "ok": ok,
        "non_2xx": sum(statuses.values()) - ok,
        "errors": errors,
    }


def run(name, duration):
    image_mib = build(name)
    start_hey()
    container, base = start(name)
    try:
        seed(base)
        time.sleep(1)
        idle = round(memory_mib(container) or 0, 1)
        scenarios = {}
        for scenario in SCENARIOS:
            rows = []
            for c in CONCURRENCY:
                recovery = settle(base)
                sampler = Sampler(container)
                row = hey(container, scenario, c, duration)
                row["peak_mem_mib"] = sampler.stop()
                row["peak_cpu_percent"] = round(sampler.cpu, 1)
                row["concurrency"] = c
                row["settle_before_s"] = recovery
                rows.append(row)
                console.print(f"  {name} {scenario:6} c={c:<5} settle {recovery:>5}s {row['rps']:>9} req/s  "
                              f"p99 {row['p99_ms']} ms  errors {row['errors'] + row['non_2xx']}  "
                              f"mem {row['peak_mem_mib']} MiB  cpu {row['peak_cpu_percent']}%")
            scenarios[scenario] = rows
        state = json.loads(sh("docker", "inspect", container, "--format", "{{json .State}}"))
    finally:
        sh("docker", "rm", "-f", container, "bench-hey", check=False)
    return {
        "image_mib": image_mib,
        "idle_mem_mib": idle,
        "oom_killed": state.get("OOMKilled", False),
        "scenarios": scenarios,
        "summary": summary(scenarios),
    }


def summary(scenarios):
    """Per scenario: the highest concurrency served with no error, and the best throughput."""
    out = {}
    for scenario, rows in scenarios.items():
        clean = [r for r in rows if r["errors"] == 0 and r["non_2xx"] == 0 and r["ok"] > 0]
        best = max(rows, key=lambda r: r["rps"])
        out[scenario] = {
            "max_clean_concurrency": max((r["concurrency"] for r in clean), default=0),
            "best_rps": best["rps"],
            "best_rps_concurrency": best["concurrency"],
            "peak_mem_mib": max(r["peak_mem_mib"] for r in rows),
            "peak_cpu_percent": max(r["peak_cpu_percent"] for r in rows),
        }
    return out


def clean_label(c):
    return f"≥ {c} (all tested)" if c == max(CONCURRENCY) else ("none" if c == 0 else str(c))


def render(results):
    """The generated part of BENCHMARK.md: tables only, between the markers."""
    names = [n for n in IMPLS if n in results["results"]]
    lines = ["| | " + " | ".join(names) + " |", "|---|" + "---|" * len(names)]

    def row(label, f):
        lines.append(f"| {label} | " + " | ".join(f(results["results"][n], n) for n in names) + " |")

    tokens = results.get("token_usage", {})
    row("Tokens to build the app", lambda r, n: f"{tokens[n]['total_tokens']:,}" if n in tokens else "–")
    row("Agent tool calls / minutes",
        lambda r, n: f"{tokens[n]['tool_uses']} / {tokens[n]['duration_s'] / 60:.1f}" if n in tokens else "–")
    row("Image size (MiB)", lambda r, n: str(r["image_mib"]))
    row("Idle memory after seeding (MiB)", lambda r, n: str(r["idle_mem_mib"]))
    for s in SCENARIOS:
        row(f"`{s}`: max concurrency with no error",
            lambda r, n, s=s: clean_label(r["summary"][s]["max_clean_concurrency"]))
        row(f"`{s}`: best req/s (at concurrency)",
            lambda r, n, s=s: f"{r['summary'][s]['best_rps']:,} ({r['summary'][s]['best_rps_concurrency']})")
        row(f"`{s}`: peak memory (MiB)", lambda r, n, s=s: str(r["summary"][s]["peak_mem_mib"]))
        row(f"`{s}`: peak CPU (% of one core)", lambda r, n, s=s: str(r["summary"][s]["peak_cpu_percent"]))
    out = ["### Summary", "", *lines, ""]
    for s in SCENARIOS:
        out += [f"### `{s}`: {SCENARIOS[s]['method']} {SCENARIOS[s]['path']}", "",
                "| Concurrency | " + " | ".join(f"{n} req/s | {n} p99 ms | {n} errors" for n in names) + " |",
                "|---|" + "---|---|---|" * len(names)]
        for i, c in enumerate(CONCURRENCY):
            cells = []
            for n in names:
                r = results["results"][n]["scenarios"][s][i]
                cells += [f"{r['rps']:,}", str(r["p99_ms"]), str(r["errors"] + r["non_2xx"])]
            out.append(f"| {c} | " + " | ".join(cells) + " |")
        out.append("")
    return "\n".join(out)


def write_markdown(results):
    path = HERE / "BENCHMARK.md"
    start, end = "<!-- results:start -->", "<!-- results:end -->"
    text = path.read_text() if path.exists() else f"# todo-server benchmark\n\n{start}\n{end}\n"
    head, rest = text.split(start, 1)
    tail = rest.split(end, 1)[1]
    path.write_text(f"{head}{start}\n{render(results)}\n{end}{tail}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--only", choices=list(IMPLS), action="append")
    parser.add_argument("--duration", type=int, default=10, help="seconds per hey run")
    args = parser.parse_args()
    sh("docker", "network", "create", NETWORK, check=False)
    out_path = HERE / "benchmark.json"
    results = json.loads(out_path.read_text()) if out_path.exists() else {}
    tokens_path = HERE / "tokens.json"
    if tokens_path.exists():
        results["token_usage"] = json.loads(tokens_path.read_text())
    results["meta"] = {
        "date": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
        "host": f"{platform.system()} {platform.machine()}",
        "docker": sh("docker", "version", "--format", "{{.Server.Version}}"),
        "limits": {"cpus": CPUS, "memory": MEMORY, "swap": "none"},
        "platform": PLATFORM,
        "load": {"tool": "hey v0.1.5, run with docker exec in a long-lived container on the same Docker network",
                 "duration_s": args.duration, "concurrency": CONCURRENCY, "timeout_s": 10},
        "seed": "50 users, 500 todos, 1000 comments",
        "between_runs": "wait until GET /health answers within 0.5 s (settle_before_s records how long)",
        "scenarios": {k: f"{v['method']} {v['path']}" for k, v in SCENARIOS.items()},
    }
    results.setdefault("results", {})
    for name in args.only or list(IMPLS):
        console.rule(name)
        results["results"][name] = run(name, args.duration)
        out_path.write_text(json.dumps(results, indent=2) + "\n")
    write_markdown(results)
    table = Table("impl", *SCENARIOS, title="best req/s (max clean concurrency)")
    for name, r in results["results"].items():
        table.add_row(name, *(f"{r['summary'][s]['best_rps']} ({r['summary'][s]['max_clean_concurrency']})" for s in SCENARIOS))
    console.print(table)


if __name__ == "__main__":
    main()
