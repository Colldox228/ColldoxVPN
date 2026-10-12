#!/usr/bin/env python3
"""Summarises lab check results (checks.jsonl) as Markdown.

Usage: summary.py <results-dir> [> SUMMARY.md]
Every line comes from a check that actually ran; nothing is inferred.
"""
import json
import os
import sys

path = os.path.join(sys.argv[1], "checks.jsonl")
rows = [json.loads(l) for l in open(path) if l.strip()]
icon = {"PASS": "✅", "FAIL": "❌", "SKIP": "⏭️"}
counts = {k: sum(1 for r in rows if r["status"] == k) for k in icon}

print(f"## Лабораторные сценарии: {counts['PASS']} пройдено, {counts['FAIL']} провалено, {counts['SKIP']} пропущено\n")
print("| Сценарий | Проверка | Результат | Детали |")
print("|---|---|---|---|")
for r in rows:
    d = r.get("details") or {}
    det = ", ".join(f"{k}={v:.3g}" if isinstance(v, float) else f"{k}={v}" for k, v in d.items()
                    if not isinstance(v, (dict, list)))
    print(f"| {r['scenario']} | {r['check']} | {icon.get(r['status'], r['status'])} {r['status']} | {det[:160]} |")
sys.exit(1 if counts["FAIL"] else 0)
