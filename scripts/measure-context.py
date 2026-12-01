#!/usr/bin/env python3
"""Token figures for one run transcript (issue #89 before/after measurement).

Usage: measure-context.py RUN_DIR [RUN_DIR...]

Reads per-request usage from the harness stream in RUN_DIR/transcript.jsonl and prints:
  first_prompt  input + cache-read tokens of the first model request (fixed prompt)
  tool_output   context growth between requests not explained by the previous
                request's own output: (ctx[n] - ctx[n-1] - out[n-1]), summed
  requests, total_input (input + cache read over all requests), output
Works for agy (`usage` objects in step updates) and codex (`token_count` events).
"""
import json
import sys
from pathlib import Path


def requests(transcript: Path):
    out = []
    for line in transcript.read_text().splitlines():
        try:
            raw = json.loads(line).get("raw")
            ev = json.loads(raw) if isinstance(raw, str) else None
        except (json.JSONDecodeError, TypeError):
            continue
        if not isinstance(ev, dict):
            continue
        # agy: per-request usage sits on step updates; turn totals are cumulative.
        if ev.get("event") not in (None, "step_update") or "turn" in str(ev.get("type", "")):
            continue
        u = find_usage(ev)
        if u:
            out.append(u)
    return out


def find_usage(obj):
    """First per-request usage dict inside a stream event, as (context, output)."""
    if isinstance(obj, dict):
        if "input_tokens" in obj and "output_tokens" in obj:
            ctx = obj.get("input_tokens", 0) + obj.get("cache_read_tokens", obj.get("cached_input_tokens", 0))
            # Thinking is billed as output but not sent back as context.
            return ctx, obj.get("output_tokens", 0) - obj.get("thinking_tokens", 0)
        for v in obj.values():
            r = find_usage(v)
            if r:
                return r
    elif isinstance(obj, list):
        for v in obj:
            r = find_usage(v)
            if r:
                return r
    return None


def main():
    print("run\trequests\tfirst_prompt\ttool_output\ttotal_input\toutput")
    for d in sys.argv[1:]:
        reqs = requests(Path(d) / "transcript.jsonl")
        if not reqs:
            print(f"{Path(d).name}\t0\t-\t-\t-\t-")
            continue
        tool = sum(max(0, reqs[i][0] - reqs[i - 1][0] - reqs[i - 1][1]) for i in range(1, len(reqs)))
        print(f"{Path(d).name}\t{len(reqs)}\t{reqs[0][0]}\t{tool}\t{sum(c for c, _ in reqs)}\t{sum(o for _, o in reqs)}")


if __name__ == "__main__":
    main()
