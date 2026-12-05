# Exactly-once settlement of off-chain job results to an EVM escrow (reference build)

A small reference build on public tools. Not client or production work.

## Question
Can off-chain job results be paid out through an EVM escrow contract exactly once (no double
payouts, no stuck funds) even with service crashes, duplicate result submissions, RPC failures
and retries?

## What is here
- `contracts/`: `JobEscrow.sol` (Solidity 0.8.28, Foundry). The requester funds a job with a
  committed output hash; only the settler can release it, and only on a matching hash; after the
  deadline an unsettled job is refunded. Each job settles at most once. Includes unit tests and
  invariant tests (balance == locked funds; no job settled twice).
- `service/`: `settler` (Rust: tokio, axum, alloy, SQLite). Three parts:
  - an event indexer that commits each batch of rows and its block cursor together;
  - a submission API with deterministic verification (output-hash match) that is idempotent on
    duplicates;
  - a settlement worker that signs the release transaction, stores the signed bytes durably
    *before* broadcasting, and after a restart resends the same bytes and reconciles against the
    chain.
- `harness/`: fault-injection acceptance harness (Python, web3.py) against a local `anvil` node,
  plus a JSON-RPC fault proxy.

## Acceptance test (per run)
100 jobs (95 correct results, 5 wrong results later refunded), 25 SIGKILLs of the service (18 at
six named crash points in the settle/API/indexer paths, 7 at random times), 10 duplicate
submissions, 5 injected RPC faults (request dropped before or after reaching the node, HTTP 502).
To pass, every run needs:
- 0 double payouts
- 0 unsettled jobs 60 s after the final restart
- 10/10 duplicates rejected
- 5/5 faults recovered
- database matches chain for 100/100 jobs
- Foundry invariants green over 256 runs

## Result: PASS (4 seeds)
Measured 2026-12-05 on macOS (Intel x86_64), Foundry/anvil 1.10.1, seeds 7, 11, 23, 42.

| | per run | 4 runs |
|---|---|---|
| SIGKILLs delivered | 25/25 | 100 |
| Double payouts | 0 | 0 |
| Settlement txs sent / jobs released | 95 / 95 | 380 / 380 (0 reverted, 0 wasted) |
| Unsettled 60 s after final restart | 0 | 0 |
| Duplicate submissions rejected, no payout | 10/10 | 40/40 |
| RPC faults injected and recovered | 5/5 | 20/20 |
| DB ↔ chain agreement | 100/100 | 400/400 |
| Escrow balance after refunds | 0 | 0 |

Foundry: 4 unit + 2 invariant tests pass (256 runs × 16,384 calls per invariant).

Informational, local anvil (instant blocks), one settlement transaction in flight at a time:
- Fault runs, up to 12 submissions/s: submit → settled p50 0.05 s, p95 0.54 s (380 jobs pooled);
  final restart → all settled 2.3–2.6 s.
- Clean burst of 200 jobs: about 336 jobs/s, p95 0.21 s.

Not measured: real network latency, gas markets or reorgs.

### History of these numbers
- The first runs (cloud workspace, 2026-12-04, in git history) gave the same correctness numbers;
  timings differed (clean burst about 25 jobs/s, p95 7.4 s; not investigated).
- Re-run on this Mac with that first harness, seed 7 ×3: every correctness check matched, but
  only 21, 23 and 21 of 25 kills fired. Restarts were slower here, so the jobs ran out before
  the last crash points were reached and the harness recorded those kills as not fired.
- Harness fix: in fault mode each submission now waits (at most 1.5 s) for the kill plan to keep
  pace, so the plan finishes while work is still arriving. The wait per run is reported as
  `submission_gate_wait_s` (1.4–13.4 s above). The results above are from the fixed harness.
  Details in `notes/LOG.md`.

Numbers: `results/metrics.json`; per-run data: `results/runs/`; plots: `results/plots/`.

## Reproduce
Needs Rust 1.94.1+ (alloy 2.7 minimum), Foundry (forge, anvil) and Python 3.10+ (`pip install -r harness/requirements.txt`).
```bash
(cd contracts && forge build && forge test)
(cd service && cargo build --release)
python3 harness/run_acceptance.py faults /tmp/run_faults_7 7
python3 harness/run_acceptance.py clean /tmp/run_clean
# copy the run dirs into results/runs/, then:
python3 harness/summarize.py
```

## Not done (later, in a lab build)
- Chain reorg handling.
- Pipelined settlement (several transactions in flight).
- k-of-n re-execution and other verification policies.
- Postgres.
- A testnet deployment.
- Load testing beyond one local node.
