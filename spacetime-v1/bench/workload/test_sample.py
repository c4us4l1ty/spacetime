#!/usr/bin/env python3
"""Tests for the workload sampler. Standard library only, no target machine required.

Run: python3 bench/workload/test_sample.py
"""

from __future__ import annotations

import os
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SAMPLER = os.path.join(HERE, "sample.py")

STEPS = [
    "boot",
    "terminal-attach",
    "ai-action",
    "hidden-continue",
    "reattach",
    "ring3-blocker",
    "steady",
]

CHILD = r"""
import sys, time
print("SPACETIME-WORKLOAD-BEGIN")
steps = ["boot","terminal-attach","ai-action","hidden-continue","reattach","ring3-blocker","steady"]
for index, slug in enumerate(steps, 1):
    print(f"SPACETIME-WORKLOAD-STEP {index}/7 {slug}")
    if slug == "boot":
        print("SPACETIME-WORKLOAD-SAMPLE at_ms=0 rss_kb=90000 surface=real boot_ms=800 mode=headless")
    if slug == "reattach":
        print("SPACETIME-WORKLOAD-SAMPLE at_ms=400 rss_kb=120000 surface=real tab_switch_ms=210")
    time.sleep(0.02)
print("SPACETIME-WORKLOAD-END")
"""


class SamplerTests(unittest.TestCase):
    def run_sampler(self, child: str, extra: list[str] | None = None) -> tuple[subprocess.CompletedProcess, str, str]:
        with tempfile.TemporaryDirectory() as directory:
            out = os.path.join(directory, "trace.txt")
            command = [sys.executable, SAMPLER, "--out", out, "--", sys.executable, "-c", child]
            if extra:
                command = [sys.executable, SAMPLER, *extra, "--out", out, "--", sys.executable, "-c", child]
            completed = subprocess.run(command, capture_output=True, text=True, timeout=60)
            trace = ""
            if os.path.exists(out):
                with open(out, encoding="utf-8") as handle:
                    trace = handle.read()
            return completed, trace, out

    def test_writes_trace_with_header_samples_and_verbatim_stdout(self):
        completed, trace, _ = self.run_sampler(CHILD)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn("# Spacetime native workload trace", trace)
        self.assertIn("# rss_samples=", trace)
        self.assertIn("# sampler_peak_rss_kb=", trace)
        self.assertIn("SPACETIME-WORKLOAD-SAMPLE at_ms=", trace)
        self.assertIn("source=sampler", trace)
        self.assertIn("source=summary", trace)
        self.assertIn("SPACETIME-WORKLOAD-BEGIN", trace)
        for index, slug in enumerate(STEPS, 1):
            self.assertIn(f"SPACETIME-WORKLOAD-STEP {index}/7 {slug}", trace)
        self.assertIn("SPACETIME-WORKLOAD-END", trace)

    def test_peak_rss_is_positive_and_cpu_is_recorded(self):
        _, trace, _ = self.run_sampler(CHILD)
        peaks = [
            int(line.split("rss_kb=")[1].split()[0])
            for line in trace.splitlines()
            if "rss_kb=" in line
        ]
        self.assertTrue(peaks, "no RSS samples were recorded")
        self.assertGreater(max(peaks), 0)
        self.assertRegex(trace, r"# cpu_percent=(\d+|unavailable)")

    def test_child_failure_is_reported_and_propagated(self):
        completed, trace, _ = self.run_sampler("raise SystemExit(7)")
        self.assertEqual(completed.returncode, 1)
        self.assertIn("# exit_code=7", trace)

    def test_interval_option_is_honoured_and_bounded(self):
        completed, trace, _ = self.run_sampler(CHILD, ["--interval-ms", "20"])
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn("# interval_ms=20", trace)
        bad = subprocess.run(
            [sys.executable, SAMPLER, "--interval-ms", "0", "--out", "/tmp/nope", "--", "true"],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(bad.returncode, 0)

    def test_missing_command_is_an_error(self):
        completed = subprocess.run(
            [sys.executable, SAMPLER, "--out", "/tmp/nope"],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("no command supplied", completed.stderr)

    def test_parser_and_sampler_agree_on_grammar(self):
        """The trace the sampler writes must satisfy the Rust parser's documented rules."""
        _, trace, _ = self.run_sampler(CHILD)
        seen = [line for line in trace.splitlines() if line.startswith("SPACETIME-WORKLOAD-STEP")]
        self.assertEqual(len(seen), 7)
        self.assertEqual(len(set(seen)), 7, "sampler duplicated a step marker")
        self.assertNotIn("surface=simulated", trace)


if __name__ == "__main__":
    unittest.main(verbosity=2)
