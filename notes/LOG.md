# Log

- 2026-12-04: Built in the cloud workspace: Foundry 1.5.1, solc 0.8.28, Rust 1.97, alloy 2.7, web3.py 8.0. Contract and tests about 20 min, service about 45 min, harness about 30 min, runs and write-up about 20 min (about 2 h in total).
- 2026-12-04: forge test: 6/6 pass (invariants 256 runs).
- 2026-12-04: clean run, 200 jobs: 200/200 released, ~25 jobs/s, 0 reverted.
- 2026-12-04: fault runs, seeds 7/11/23/42: all pass; 100 kills total, 0 double payouts, 380 txs for 380 releases, 20/20 RPC faults recovered, DB↔chain 400/400.
- Note: double payouts are also blocked on-chain by the contract's settle-once guard. The service-level measure is that it sent exactly one settlement transaction per job (0 reverted), so no gas was wasted on retries.
