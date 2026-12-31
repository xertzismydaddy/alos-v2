"""Summarize a completed run, without mixing different connection counts."""
import csv
from statistics import median
import sys
from collections import defaultdict

rows = defaultdict(list)
with open(sys.argv[1], newline="") as f:
    for row in csv.DictReader(f):
        rows[row["workload"], row["server"]].append(row)
if not rows:
    raise SystemExit("no results")
reference = [(r["round"],r["connections"],r["seconds"]) for r in rows["text","killer"]]
if not reference or len(set(reference)) != len(reference):
    raise SystemExit("missing or duplicate rounds")
for key, values in rows.items():
    if [(r["round"],r["connections"],r["seconds"]) for r in values] != reference:
        raise SystemExit("unmatched trials")
for workload in ("text", "json"):
    rates = []
    for name in ("killer", "alos"):
        trials = rows[workload, name]
        rate, p50, p99 = [median(int(t[k]) for t in trials)
                           for k in ("requests_per_second", "p50_us", "p99_us")]
        rates.append(rate)
        print(f"{workload:4} {name} {rate:,.1f} req/s  p50 {p50} us  p99 {p99} us")
    print(f"Throughput difference {(rates[0]/rates[1]-1):+.2%}")
