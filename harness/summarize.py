"""Aggregate the per-run outputs into results/metrics.json and draw results/plots/.

usage: python harness/summarize.py   (expects results/runs/run_clean and run_faults_<seed>)
"""
import json
import os

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt

R = "results/runs"
seeds = sorted(int(d.split("_")[-1]) for d in os.listdir(R) if d.startswith("run_faults_"))
ms = {s: json.load(open(f"{R}/run_faults_{s}/metrics.json")) for s in seeds}
clean = json.load(open(f"{R}/run_clean/metrics.json")) if os.path.exists(f"{R}/run_clean/metrics.json") else None

acc = {
    "double_payouts_0": all(m["double_payouts"] == 0 for m in ms.values()),
    "unsettled_0": all(m["unsettled_correct_jobs_60s_after_final_restart"] == 0 for m in ms.values()),
    "duplicates_10_of_10": all(m["duplicate_submissions_rejected_without_payout"] == 10 for m in ms.values()),
    "rpc_faults_5_of_5": all(m["rpc_faults_injected"] == 5 for m in ms.values()),
    "db_chain_100_of_100": all(m["db_chain_agreement"] == "100/100" for m in ms.values()),
    "kills_25_of_25": all(m["kills_fired"] == 25 for m in ms.values()),
}
acc["PASS"] = all(acc.values())
summary = {
    "seeds": seeds,
    "acceptance_result": acc,
    "totals": {
        "jobs": 100 * len(ms),
        "kills_fired": sum(m["kills_fired"] for m in ms.values()),
        "double_payouts": sum(m["double_payouts"] for m in ms.values()),
        "settlement_txs_sent": sum(m["settlement_txs_sent"] for m in ms.values()),
        "jobs_released": sum(m["released_events"] for m in ms.values()),
        "settlement_txs_reverted": sum(m["settlement_txs_reverted"] for m in ms.values()),
        "rpc_faults_injected": sum(m["rpc_faults_injected"] for m in ms.values()),
    },
    "runs": {str(s): m for s, m in ms.items()},
    "clean_baseline": clean,
}
json.dump(summary, open("results/metrics.json", "w"), indent=2)
print(json.dumps(acc), json.dumps(summary["totals"]))

os.makedirs("results/plots", exist_ok=True)
pts = {}
for m in ms.values():
    for k, v in m["kills_by_point"].items():
        pts[k] = pts.get(k, 0) + v["fired"]
order = [p for p in ["settle_before_persist", "settle_after_persist", "settle_after_broadcast",
                     "settle_after_receipt", "api_after_verify_commit", "indexer_before_commit", "external"] if p in pts]
fig, ax = plt.subplots(figsize=(8, 4))
ax.barh(order, [pts[o] for o in order], color="#3b6ea5")
ax.invert_yaxis()
ax.set_xlabel(f"SIGKILLs delivered ({len(ms)} runs × 25)")
ax.set_title("Crash injections by point", fontsize=10)
plt.tight_layout()
plt.savefig("results/plots/crash_points.png", dpi=150)
plt.close()

lf = []
for s in seeds:
    lf += json.load(open(f"{R}/run_faults_{s}/latencies.json"))
fig, ax = plt.subplots(figsize=(5, 3.5))
ax.hist(lf, bins=30, color="#3b6ea5")
ax.set_xlabel("submit → settled (s)")
ax.set_title("Fault runs", fontsize=10)
plt.tight_layout()
plt.savefig("results/plots/latency.png", dpi=150)
plt.close()
