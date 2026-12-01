#!/usr/bin/env python3
"""Sampler for the Spacetime native workload protocol.

Runs the workload command as a child, samples the RSS of the whole process tree at a fixed
interval, records the child's stdout verbatim, and prints an annotated trace in the shared
grammar (see crates/spacetime-bench/src/workload.rs).

Why a sampler instead of `/usr/bin/time -v`: peak RSS of a *tree* needs summing over children, and
the 4 GB target may not have GNU time installed. Only the Python standard library is used, so this
runs unchanged on the potato, on a laptop, and in CI.

This script measures. It does not decide. `spacetime-ctl workload interpret` decides, and even an
accepting run stays `gate=unmeasured` until provenance is reviewed out of band.

Usage:
    python3 bench/workload/sample.py --out trace.txt -- COMMAND [ARGS...]

Options:
    --out PATH         where to write the trace (required; use a path outside the repository)
    --interval-ms N    RSS sampling interval (default 50)
    --label TEXT       free-text label; defaults to the command basename
    --cwd PATH         working directory for the child (default: current directory)
"""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
import threading
import time


def read_rss_kb(pid: int) -> int:
    """Resident set size of one process in KiB. 0 if the process vanished."""
    try:
        with open(f"/proc/{pid}/status", "r", encoding="utf-8", errors="replace") as handle:
            for line in handle:
                if line.startswith("VmRSS:"):
                    return int(line.split()[1])
    except (OSError, ValueError, IndexError):
        return 0
    return 0


def tree_pids(root: int) -> list[int]:
    """All descendants of `root`, read from /proc. Linux only; elsewhere returns [root]."""
    if not os.path.isdir("/proc"):
        return [root]
    children: dict[int, list[int]] = {}
    try:
        entries = os.listdir("/proc")
    except OSError:
        return [root]
    for entry in entries:
        if not entry.isdigit():
            continue
        pid = int(entry)
        try:
            with open(f"/proc/{pid}/stat", "rb") as handle:
                fields = handle.read().split()
        except OSError:
            continue
        if len(fields) < 4:
            continue
        try:
            ppid = int(fields[3])
        except ValueError:
            continue
        children.setdefault(ppid, []).append(pid)
    seen = []
    stack = [root]
    while stack:
        pid = stack.pop()
        seen.append(pid)
        stack.extend(children.get(pid, []))
    return seen


class Sampler(threading.Thread):
    """Polls the process tree until told to stop."""

    def __init__(self, pid: int, interval_s: float) -> None:
        super().__init__(daemon=True)
        self.pid = pid
        self.interval_s = interval_s
        self.stopping = threading.Event()
        self.samples: list[tuple[float, int]] = []

    def run(self) -> None:
        started = time.monotonic()
        while not self.stopping.is_set():
            total = sum(read_rss_kb(pid) for pid in tree_pids(self.pid))
            if total:
                self.samples.append((time.monotonic() - started, total))
            self.stopping.wait(self.interval_s)

    def stop(self) -> None:
        self.stopping.set()
        self.join(timeout=5)


def cpu_percent_of_child(usage_user: float, usage_system: float, wall_s: float) -> int | None:
    """Child CPU as a percent of one core. `resource.getrusage` is whole-tree on Linux."""
    if wall_s <= 0:
        return None
    return int(round(((usage_user + usage_system) / wall_s) * 100.0))


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(add_help=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--interval-ms", type=int, default=50)
    parser.add_argument("--label", default=None)
    parser.add_argument("--cwd", default=None)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args(argv)

    command = args.command
    if command and command[0] == "--":
        command = command[1:]
    if not command:
        parser.error("no command supplied; pass it after --")

    if args.interval_ms <= 0 or args.interval_ms > 5000:
        parser.error("--interval-ms must be between 1 and 5000")

    label = args.label or os.path.basename(command[0])
    started_at = time.time()

    try:
        child = subprocess.Popen(
            command,
            cwd=args.cwd,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            bufsize=1,
        )
    except OSError as error:
        print(f"sampler: could not start {command[0]}: {error}", file=sys.stderr)
        return 2

    sampler = Sampler(child.pid, args.interval_ms / 1000.0)
    sampler.start()
    child_started = time.monotonic()

    captured: list[str] = []
    assert child.stdout is not None
    for line in child.stdout:
        sys.stdout.write(line)
        sys.stdout.flush()
        captured.append(line.rstrip("\n"))

    exit_code = child.wait()
    sampler.stop()
    wall_s = time.monotonic() - child_started

    try:
        import resource

        usage = resource.getrusage(resource.RUSAGE_CHILDREN)
        cpu = cpu_percent_of_child(usage.ru_utime, usage.ru_stime, wall_s)
        peak_from_rusage = usage.ru_maxrss
    except Exception:  # pragma: no cover - non-POSIX
        cpu = None
        peak_from_rusage = 0

    sampled_peak = max((rss for _, rss in sampler.samples), default=0)
    peak_kb = max(sampled_peak, peak_from_rusage)

    header = [
        "# Spacetime native workload trace",
        "# produced by bench/workload/sample.py; this file is raw evidence, keep it out of band",
        f"# label={label}",
        f"# trace_utc={time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime(started_at))}",
        f"# wall_ms={int(wall_s * 1000)}",
        f"# exit_code={exit_code}",
        f"# interval_ms={args.interval_ms}",
        f"# rss_samples={len(sampler.samples)}",
        f"# sampler_peak_rss_kb={sampled_peak}",
        f"# rusage_peak_rss_kb={peak_from_rusage}",
        f"# cpu_percent={'unavailable' if cpu is None else cpu}",
        "#",
    ]
    for offset, rss in sampler.samples:
        header.append(f"SPACETIME-WORKLOAD-SAMPLE at_ms={int(offset * 1000)} rss_kb={rss} source=sampler")
    header.append(f"SPACETIME-WORKLOAD-SAMPLE at_ms={int(wall_s * 1000)} rss_kb={peak_kb} "
                  f"cpu_percent={0 if cpu is None else cpu} source=summary")

    text = "\n".join(header + captured) + "\n"
    try:
        os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
        with open(args.out, "w", encoding="utf-8") as handle:
            handle.write(text)
    except OSError as error:
        print(f"sampler: could not write {args.out}: {error}", file=sys.stderr)
        return 2

    print(
        f"sampler: wrote {args.out} wall_ms={int(wall_s * 1000)} "
        f"peak_rss_kb={peak_kb} rss_samples={len(sampler.samples)} exit_code={exit_code}",
        file=sys.stderr,
    )
    return 0 if exit_code == 0 else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
