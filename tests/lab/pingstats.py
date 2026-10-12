#!/usr/bin/env python3
"""Summarise `ping -i <interval>` output read from stdin as JSON.

Fields: sent, received, loss_pct, dup (duplicate replies), max_gap_ms (longest
interruption: largest jump between consecutive answered sequence numbers
times the interval), rtt_p50_ms, rtt_p95_ms, first_ok_after_ms (time from the
first sequence number to the first answer — recovery time).
Usage: ping ... | pingstats.py <interval_seconds>
"""
import json
import re
import sys

interval = float(sys.argv[1]) if len(sys.argv) > 1 else 0.1
seqs, dups, rtts = [], 0, []
sent = 0
for line in sys.stdin:
    m = re.search(r"icmp_seq=(\d+).*time=([\d.]+)", line)
    if m:
        seq = int(m.group(1))
        if "DUP!" in line:
            dups += 1
            continue
        seqs.append(seq)
        rtts.append(float(m.group(2)))
    m = re.search(r"(\d+) packets transmitted", line)
    if m:
        sent = int(m.group(1))

seqs.sort()
gaps = [b - a for a, b in zip(seqs, seqs[1:])]
max_gap = (max(gaps) if gaps else 0) * interval * 1000
rtts.sort()


def pct(p):
    if not rtts:
        return None
    return rtts[min(len(rtts) - 1, round(p / 100 * (len(rtts) - 1)))]


out = {
    "sent": sent,
    "received": len(seqs),
    "loss_pct": round(100 * (sent - len(seqs)) / sent, 2) if sent else None,
    "dup": dups,
    "max_gap_ms": round(max_gap, 1),
    "rtt_p50_ms": pct(50),
    "rtt_p95_ms": pct(95),
    "first_ok_after_ms": round((seqs[0] - 1) * interval * 1000, 1) if seqs else None,
}
print(json.dumps(out))
