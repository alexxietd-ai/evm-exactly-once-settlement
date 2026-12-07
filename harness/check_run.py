"""Check one harness run against the acceptance criteria; exit 1 if any fails.

usage: python harness/check_run.py <run_dir>

Fault runs use the same criteria as summarize.py; clean runs check payouts,
settlement and DB/chain agreement.
"""
import json
import os
import sys

m = json.load(open(os.path.join(sys.argv[1], "metrics.json")))
n = m["jobs"]
checks = {
    "double_payouts == 0": m["double_payouts"] == 0,
    "unsettled 60 s after final restart == 0": m["unsettled_correct_jobs_60s_after_final_restart"] == 0,
    f"db_chain_agreement == {n}/{n}": m["db_chain_agreement"] == f"{n}/{n}",
    "settlement_txs_sent == released_events": m["settlement_txs_sent"] == m["released_events"],
    "settlement_txs_reverted == 0": m["settlement_txs_reverted"] == 0,
    "escrow_balance_after_wei == 0": m["escrow_balance_after_wei"] == 0,
    "provider balances match": m["provider_balances_match_expected"] is True,
}
if m["mode"] == "faults":
    checks.update({
        "kills_fired == 25": m["kills_fired"] == 25,
        "duplicates rejected == 10": m["duplicate_submissions_rejected_without_payout"] == 10,
        "rpc_faults_injected == 5": m["rpc_faults_injected"] == 5,
    })

for name, ok in checks.items():
    print(f"{'PASS' if ok else 'FAIL'}  {name}")
sys.exit(0 if all(checks.values()) else 1)
