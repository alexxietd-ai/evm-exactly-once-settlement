"""Acceptance run for the exactly-once settlement reference build.

modes:
  faults  100 jobs; 18 self-SIGKILLs at 6 named crash points + 7 external SIGKILLs at
          random times; 10 duplicate submissions; 5 injected RPC faults; 5 jobs get a
          wrong result and are refunded after the deadline.
  clean   200 jobs, no faults: throughput and latency baseline.

usage: python run_acceptance.py <mode> <out_dir> [seed]
"""
import json
import os
import random
import signal
import sqlite3
import statistics
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor

import requests
from web3 import Web3

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ANVIL = os.environ.get("ANVIL", "anvil")
SERVICE_BIN = os.path.join(ROOT, "service/target/release/settler")
ARTIFACT = os.path.join(ROOT, "contracts/out/JobEscrow.sol/JobEscrow.json")
SETTLER_KEY = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80"  # anvil default #0

MODE, OUT = sys.argv[1], sys.argv[2]
SEED = int(sys.argv[3]) if len(sys.argv) > 3 else 7
rng = random.Random(SEED)
os.makedirs(OUT, exist_ok=True)
NODE_PORT, PROXY_PORT, API_PORT = 8545, 8546, 7070
API = f"http://127.0.0.1:{API_PORT}"
DB_PATH = os.path.join(OUT, "settler.db")
for f in (DB_PATH, DB_PATH + "-wal", DB_PATH + "-shm"):
    if os.path.exists(f):
        os.remove(f)

CRASH_POINTS = [
    "settle_before_persist",
    "settle_after_persist",
    "settle_after_broadcast",
    "settle_after_receipt",
    "api_after_verify_commit",
    "indexer_before_commit",
]
FAULT_PLAN = [
    {"method": "eth_sendRawTransaction", "nth": 3, "mode": "drop_before"},
    {"method": "eth_sendRawTransaction", "nth": 11, "mode": "drop_after"},
    {"method": "eth_sendRawTransaction", "nth": 19, "mode": "drop_after"},
    {"method": "eth_getTransactionReceipt", "nth": 30, "mode": "http_502"},
    {"method": "eth_getLogs", "nth": 20, "mode": "drop_before"},
]

procs = []


def cleanup(*_):
    for p in procs:
        try:
            p.kill()
        except Exception:
            pass


# ------------------------------------------------------------------ chain setup
anvil = subprocess.Popen([ANVIL, "--port", str(NODE_PORT), "--silent", "--accounts", "10"],
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
procs.append(anvil)
w3 = Web3(Web3.HTTPProvider(f"http://127.0.0.1:{NODE_PORT}"))
for _ in range(100):
    try:
        if w3.is_connected():
            break
    except Exception:
        pass
    time.sleep(0.1)
accts = w3.eth.accounts
settler_addr = accts[0]
requesters, providers = accts[1:5], accts[5:9]
art = json.load(open(ARTIFACT))
Escrow = w3.eth.contract(abi=art["abi"], bytecode=art["bytecode"]["object"])
txh = Escrow.constructor(settler_addr).transact({"from": accts[9]})
escrow_addr = w3.eth.wait_for_transaction_receipt(txh).contractAddress
esc = w3.eth.contract(address=escrow_addr, abi=art["abi"])

rpc_for_service = f"http://127.0.0.1:{NODE_PORT}"
fault_log = os.path.join(OUT, "faults.jsonl")
if MODE == "faults":
    plan_path = os.path.join(OUT, "fault_plan.json")
    json.dump(FAULT_PLAN, open(plan_path, "w"), indent=1)
    open(fault_log, "w").close()
    proxy = subprocess.Popen([sys.executable, os.path.join(ROOT, "harness/fault_proxy.py"), str(PROXY_PORT),
                              f"http://127.0.0.1:{NODE_PORT}", plan_path, fault_log])
    procs.append(proxy)
    time.sleep(0.5)
    rpc_for_service = f"http://127.0.0.1:{PROXY_PORT}"

# ------------------------------------------------------------------ service supervisor
events_path = os.path.join(OUT, "service_events.jsonl")
events_f = open(events_path, "w")
starts, kills = [], []
stop_supervisor = threading.Event()
all_done = threading.Event()

if MODE == "faults":
    hook = [(p, rng.randint(1, 3)) for p in CRASH_POINTS for _ in range(3)]  # 18
    rng.shuffle(hook)
    external = [("external", None)] * 7
    kill_plan = hook + external
    rng.shuffle(kill_plan)
else:
    kill_plan = []


def run_service(entry):
    env = dict(os.environ, RPC_URL=rpc_for_service, ESCROW=escrow_addr, SETTLER_KEY=SETTLER_KEY,
               DB_PATH=DB_PATH, LISTEN=f"127.0.0.1:{API_PORT}", RUST_LOG="warn")
    if entry and entry[0] != "external":
        env["CRASH_POINT"], env["CRASH_AT"] = entry[0], str(entry[1])
    p = subprocess.Popen([SERVICE_BIN], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    procs.append(p)
    t0 = time.time()
    starts.append({"t": t0, "plan": entry[0] if entry else None})

    def pump():
        for line in p.stderr:
            line = line.strip()
            if line.startswith("{"):
                try:
                    ev = json.loads(line)
                except Exception:
                    continue
                ev["t_harness"] = time.time()
                events_f.write(json.dumps(ev) + "\n")
                events_f.flush()
    th = threading.Thread(target=pump, daemon=True)
    th.start()
    return p, t0


def supervisor():
    i = 0
    while not stop_supervisor.is_set():
        entry = kill_plan[i] if i < len(kill_plan) else None
        p, t0 = run_service(entry)
        if entry and entry[0] == "external":
            # kill at a random moment while work is in flight
            time.sleep(rng.uniform(0.15, 0.9))
            if p.poll() is None:
                p.send_signal(signal.SIGKILL)
        if entry and entry[0] != "external":
            # hook entries die by themselves when the point is reached; if work runs
            # out first, give up on this entry after 20 s (recorded as not fired)
            deadline = time.time() + 20
            while p.poll() is None and time.time() < deadline and not stop_supervisor.is_set():
                time.sleep(0.02)
            if p.poll() is None:
                p.terminate()
                p.wait()
                kills.append({"t": time.time(), "plan": entry[0], "fired": False, "rc": p.returncode})
                i += 1
                continue
        rc = p.wait()
        if entry is None:
            return  # final, uninjected run ended (only on harness shutdown)
        kills.append({"t": time.time(), "plan": entry[0], "fired": rc == -signal.SIGKILL, "rc": rc})
        i += 1
        time.sleep(0.05)


sup = threading.Thread(target=supervisor, daemon=True)
sup.start()

# ------------------------------------------------------------------ jobs
N = 100 if MODE == "faults" else 200
job_ids = [Web3.keccak(text=f"job-{SEED}-{i}") for i in range(N)]
results = [f"result-{i}".encode() for i in range(N)]
wrong = set(rng.sample(range(N), 5)) if MODE == "faults" else set()
amounts = {}
blk = w3.eth.get_block("latest")
deadline = blk.timestamp + 3600
for i, jid in enumerate(job_ids):
    amt = Web3.to_wei(0.01 * (1 + i % 5), "ether")
    amounts[jid.hex()] = (amt, providers[i % 4])
    esc.functions.fund(jid, providers[i % 4], deadline, Web3.keccak(results[i])).transact(
        {"from": requesters[i % 4], "value": amt})
prov_bal0 = {p: w3.eth.get_balance(p) for p in providers}

responses = []  # (job index, kind, status code, outcome)
resp_lock = threading.Lock()


def post_until_final(i, payload, kind):
    url = f"{API}/jobs/0x{job_ids[i].hex().removeprefix('0x')}/result"
    conn_errors = 0
    for _ in range(4000):
        try:
            r = requests.post(url, json={"result_hex": "0x" + payload.hex()}, timeout=3)
            if r.status_code == 404:
                time.sleep(0.05)
                continue
            if r.status_code >= 500:
                time.sleep(0.05)
                continue
            with resp_lock:
                responses.append({"i": i, "kind": kind, "code": r.status_code,
                                  "outcome": r.json().get("outcome"), "conn_errors": conn_errors,
                                  "t": time.time()})
            return r.status_code
        except requests.RequestException:
            conn_errors += 1
            time.sleep(0.05)
    with resp_lock:
        responses.append({"i": i, "kind": kind, "code": None, "outcome": "gave_up", "conn_errors": conn_errors})


t_submit0 = time.time()
order = list(range(N))
rng.shuffle(order)
dup_targets = [i for i in order if i not in wrong][:10] if MODE == "faults" else []
pace = 1 / 12 if MODE == "faults" else 0.0
# Kill-plan gate (faults mode). Hook kills only fire while there is work reaching their
# crash point, so submissions must not run ahead of the kill plan: before the k-th
# submission, wait until about k/(N - GATE_RESERVE) of the plan is done, so the plan
# finishes with ~GATE_RESERVE first submissions (plus the duplicates) still to come.
# Each wait is capped at GATE_MAX_WAIT so a pending kill that needs a new submission
# still gets one; the gate can slow submission down but never stall it.
GATE_RESERVE, GATE_MAX_WAIT = 15, 1.5
gate_wait_s = 0.0
with ThreadPoolExecutor(max_workers=6) as ex:
    futs = []
    for k, i in enumerate(order):
        if kill_plan:
            needed = min(len(kill_plan), -(-k * len(kill_plan) // (N - GATE_RESERVE)))
            g0 = time.time()
            while len(kills) < needed and time.time() - g0 < GATE_MAX_WAIT:
                time.sleep(0.02)
            gate_wait_s += time.time() - g0
        if i in wrong:
            futs.append(ex.submit(post_until_final, i, results[i] + b"-wrong", "wrong"))
        else:
            futs.append(ex.submit(post_until_final, i, results[i], "first"))
        if pace:
            time.sleep(pace)
    for f in futs:
        f.result()
    # duplicate submissions of already-accepted results, while settlement is still running
    dfuts = [ex.submit(post_until_final, i, results[i], "duplicate") for i in dup_targets]
    for f in dfuts:
        f.result()
t_submit1 = time.time()

# ------------------------------------------------------------------ wait for settlement
correct = [i for i in range(N) if i not in wrong]


def unsettled():
    return [i for i in correct if esc.functions.statusOf(job_ids[i]).call() != 2]


# wait for the kill plan to finish, then measure recovery from the final restart
while len(kills) < len(kill_plan):
    time.sleep(0.1)
t_final_restart = starts[-1]["t"]
t_all_settled = None
unsettled_at_60 = None
while time.time() < t_final_restart + 180:
    u = unsettled()
    if not u:
        t_all_settled = time.time()
        break
    if unsettled_at_60 is None and time.time() >= t_final_restart + 60:
        unsettled_at_60 = len(u)
    time.sleep(0.2)
if unsettled_at_60 is None:
    unsettled_at_60 = len(unsettled())

# ------------------------------------------------------------------ refunds for wrong results
w3.provider.make_request("evm_increaseTime", [3700])
w3.provider.make_request("evm_mine", [])
for i in wrong:
    esc.functions.refund(job_ids[i]).transact({"from": requesters[i % 4]})
time.sleep(1.5)  # let the indexer pick up the refunds

# ------------------------------------------------------------------ verification
stop_supervisor.set()
time.sleep(0.3)
for p in procs[2:] if MODE == "faults" else procs[1:]:
    if p.poll() is None:
        p.send_signal(signal.SIGTERM)
time.sleep(0.5)

rel_logs = esc.events.Released.get_logs(from_block=0)
ref_logs = esc.events.Refunded.get_logs(from_block=0)
rel_count, ref_count = {}, {}
for l in rel_logs:
    rel_count[l.args.jobId.hex()] = rel_count.get(l.args.jobId.hex(), 0) + 1
for l in ref_logs:
    ref_count[l.args.jobId.hex()] = ref_count.get(l.args.jobId.hex(), 0) + 1
double_payouts = sum(1 for v in rel_count.values() if v > 1) + sum(
    1 for k in rel_count if k in ref_count)

expected_paid = {p: 0 for p in providers}
for i in correct:
    amt, prov = amounts[job_ids[i].hex()]
    expected_paid[prov] += amt
paid_ok = all(w3.eth.get_balance(p) - prov_bal0[p] == expected_paid[p] for p in providers)

# every settlement transaction the settler sent
head = w3.eth.block_number
settler_txs, settler_reverted = 0, 0
for b in range(head + 1):
    for tx in w3.eth.get_block(b, full_transactions=True).transactions:
        if tx["from"] == settler_addr:
            settler_txs += 1
            if w3.eth.get_transaction_receipt(tx["hash"]).status == 0:
                settler_reverted += 1

onchain = {jid.hex(): esc.functions.statusOf(jid).call() for jid in job_ids}
db = sqlite3.connect(DB_PATH)
dbrows = {r[0]: r for r in db.execute(
    "SELECT job_id,status,submitted_at_ms,settled_at_ms,settle_attempts FROM jobs")}
db_starts = int(db.execute("SELECT v FROM meta WHERE k='starts'").fetchone()[0])
dbmap = {"funded": 1, "verified": 1, "settling": 1, "settled": 2, "refunded": 3}
agree = 0
for jid in job_ids:
    k = "0x" + jid.hex().removeprefix("0x")
    row = dbrows.get(k)
    if row and dbmap.get(row[1]) == onchain[jid.hex()] and row[1] in ("settled", "refunded"):
        agree += 1
lat = sorted((r[3] - r[2]) / 1000 for r in dbrows.values()
             if r[1] == "settled" and r[2] and r[3] and r[3] >= r[2])
escrow_balance = w3.eth.get_balance(escrow_addr)


def pct(xs, q):
    return xs[min(len(xs) - 1, int(q * len(xs)))] if xs else None


dups = [r for r in responses if r["kind"] == "duplicate"]
first = [r for r in responses if r["kind"] == "first"]
wrongs = [r for r in responses if r["kind"] == "wrong"]
faults = [json.loads(l) for l in open(fault_log)] if MODE == "faults" else []
fired = [k for k in kills if k["fired"]]
by_point = {}
for k in kills:
    d = by_point.setdefault(k["plan"], {"planned": 0, "fired": 0})
    d["planned"] += 1
    d["fired"] += int(k["fired"])

settle_span = None
st = [r[3] for r in dbrows.values() if r[1] == "settled" and r[3]]
sb = [r[2] for r in dbrows.values() if r[1] == "settled" and r[2]]
if st and sb:
    settle_span = (max(st) - min(sb)) / 1000

m = {
    "mode": MODE, "seed": SEED, "jobs": N,
    "jobs_correct_result": len(correct), "jobs_wrong_result": len(wrong),
    "kills_planned": len(kill_plan), "kills_fired": len(fired), "kills_by_point": by_point,
    "service_starts": db_starts,
    "double_payouts": double_payouts,
    "released_events": len(rel_logs), "refunded_events": len(ref_logs),
    "provider_balances_match_expected": paid_ok,
    "escrow_balance_after_wei": escrow_balance,
    "unsettled_correct_jobs_60s_after_final_restart": unsettled_at_60,
    "seconds_final_restart_to_all_settled": None if t_all_settled is None else round(t_all_settled - t_final_restart, 2),
    "duplicate_submissions": len(dups),
    "duplicate_submissions_rejected_without_payout": sum(1 for r in dups if r["outcome"] == "duplicate"),
    "first_submissions_needing_client_retry_after_crash": sum(1 for r in first if r["conn_errors"] > 0),
    "first_submission_outcomes": {o: sum(1 for r in first if r["outcome"] == o) for o in {r["outcome"] for r in first}},
    "wrong_results_rejected": sum(1 for r in wrongs if r["outcome"] == "rejected"),
    "rpc_faults_planned": len(FAULT_PLAN) if MODE == "faults" else 0,
    "rpc_faults_injected": len(faults), "rpc_faults_by_mode": {mm: sum(1 for f in faults if f["mode"] == mm) for mm in {f["mode"] for f in faults}},
    "db_chain_agreement": f"{agree}/{N}",
    "settlement_txs_sent": settler_txs, "settlement_txs_reverted": settler_reverted,
    "latency_submit_to_settled_s": {"p50": pct(lat, 0.5), "p95": pct(lat, 0.95), "max": lat[-1] if lat else None, "n": len(lat)},
    "settle_span_s": settle_span,
    "throughput_jobs_per_s": round(len(st) / settle_span, 2) if settle_span else None,
    "submission_phase_s": round(t_submit1 - t_submit0, 2),
    "submission_gate_wait_s": round(gate_wait_s, 2),
}
json.dump(m, open(os.path.join(OUT, "metrics.json"), "w"), indent=2)
json.dump({"kills": kills, "starts": starts, "responses": responses}, open(os.path.join(OUT, "run_log.json"), "w"), indent=1)
json.dump(lat, open(os.path.join(OUT, "latencies.json"), "w"))
print(json.dumps(m, indent=2))
events_f.close()
cleanup()
