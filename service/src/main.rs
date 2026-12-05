//! settler — reference build: exactly-once settlement of off-chain job results
//! to an EVM escrow contract.
//!
//! Tasks:
//! * indexer: follows Funded/Released/Refunded events into SQLite (cursor and rows
//!   committed atomically);
//! * API: accepts result submissions, verifies them against the committed output
//!   hash, idempotent on duplicates;
//! * settler: signs the release transaction, persists the signed bytes before
//!   broadcasting, then drives it to a receipt; after a crash it resends the same
//!   bytes instead of creating a second payment.

mod crash;
mod db;
mod rpc;

use alloy::consensus::{SignableTransaction, TxEip1559, TxEnvelope};
use alloy::eips::eip2718::Encodable2718;
use alloy::network::TxSignerSync;
use alloy::primitives::{Address, B256, Bytes, TxKind, U256, keccak256};
use alloy::signers::local::PrivateKeySigner;
use alloy::sol;
use alloy::sol_types::{SolCall, SolEvent};
use anyhow::{Context, Result, anyhow};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use db::{Db, now_ms};
use rpc::{Rpc, hex_u64};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

sol! {
    function release(bytes32 jobId, bytes32 resultHash);
    function statusOf(bytes32 jobId) returns (uint8);
    event Funded(bytes32 indexed jobId, address indexed requester, address indexed provider, uint256 amount, uint64 deadline, bytes32 expectedHash);
    event Released(bytes32 indexed jobId, address indexed provider, uint256 amount, bytes32 resultHash);
    event Refunded(bytes32 indexed jobId, address indexed requester, uint256 amount);
}

const ONCHAIN_FUNDED: u8 = 1;
const ONCHAIN_RELEASED: u8 = 2;
const ONCHAIN_REFUNDED: u8 = 3;

struct Ctx {
    db: Db,
    rpc: Rpc,
    escrow: Address,
    signer: PrivateKeySigner,
    chain_id: u64,
}

fn event(name: &str, extra: Value) {
    let mut v = json!({"event": name, "t_ms": now_ms()});
    if let (Some(o), Some(e)) = (v.as_object_mut(), extra.as_object()) {
        for (k, val) in e {
            o.insert(k.clone(), val.clone());
        }
    }
    eprintln!("{v}");
}

// ---------------------------------------------------------------- chain reads

async fn onchain_status(ctx: &Ctx, job_id: B256) -> Result<u8> {
    let data = statusOfCall { jobId: job_id }.abi_encode();
    let r = ctx
        .rpc
        .call(
            "eth_call",
            json!([{"to": ctx.escrow, "data": Bytes::from(data)}, "latest"]),
        )
        .await?;
    let s = r.as_str().ok_or_else(|| anyhow!("eth_call result"))?;
    let b = hex::decode(s.trim_start_matches("0x"))?;
    Ok(*b.last().unwrap_or(&0))
}

async fn pending_nonce(ctx: &Ctx) -> Result<u64> {
    let v = ctx
        .rpc
        .call("eth_getTransactionCount", json!([ctx.signer.address(), "pending"]))
        .await?;
    hex_u64(&v)
}

// ---------------------------------------------------------------- indexer

async fn index_once(ctx: &Ctx) -> Result<usize> {
    let head = hex_u64(&ctx.rpc.call("eth_blockNumber", json!([])).await?)?;
    let from = match ctx.db.meta_get("last_block")? {
        Some(v) => v.parse::<u64>()? + 1,
        None => 0,
    };
    if from > head {
        return Ok(0);
    }
    let logs = ctx
        .rpc
        .call(
            "eth_getLogs",
            json!([{
                "fromBlock": format!("0x{from:x}"),
                "toBlock": format!("0x{head:x}"),
                "address": ctx.escrow,
                "topics": [[Funded::SIGNATURE_HASH, Released::SIGNATURE_HASH, Refunded::SIGNATURE_HASH]]
            }]),
        )
        .await?;
    let logs = logs.as_array().cloned().unwrap_or_default();
    let n = logs.len();

    let mut conn = ctx.db.0.lock().unwrap();
    let tx = conn.transaction()?;
    for (i, log) in logs.iter().enumerate() {
        let topics: Vec<B256> = log["topics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| B256::from_str(t.as_str().unwrap()).unwrap())
            .collect();
        let data = hex::decode(log["data"].as_str().unwrap_or("0x").trim_start_matches("0x"))?;
        let word = |k: usize| B256::from_slice(&data[32 * k..32 * (k + 1)]);
        let job_id = format!("{:#x}", topics[1]);
        let txh = log["transactionHash"].as_str().unwrap_or("").to_string();
        let t = now_ms();
        if topics[0] == Funded::SIGNATURE_HASH {
            let requester = Address::from_word(topics[2]);
            let provider = Address::from_word(topics[3]);
            let amount = U256::from_be_bytes(word(0).0);
            let deadline = U256::from_be_bytes(word(1).0).to::<u64>();
            let expected = word(2);
            tx.execute(
                "INSERT OR IGNORE INTO jobs(job_id,requester,provider,amount,deadline,expected_hash,status,funded_at_ms)
                 VALUES(?1,?2,?3,?4,?5,?6,'funded',?7)",
                params![
                    job_id,
                    format!("{requester:#x}"),
                    format!("{provider:#x}"),
                    amount.to_string(),
                    deadline as i64,
                    format!("{expected:#x}"),
                    t
                ],
            )?;
        } else if topics[0] == Released::SIGNATURE_HASH {
            let result_hash = word(1);
            tx.execute(
                "UPDATE jobs SET status='settled', result_hash=COALESCE(result_hash,?2),
                   settled_at_ms=COALESCE(settled_at_ms,?3), tx_hash=?4
                 WHERE job_id=?1",
                params![job_id, format!("{result_hash:#x}"), t, txh],
            )?;
        } else if topics[0] == Refunded::SIGNATURE_HASH {
            tx.execute(
                "UPDATE jobs SET status='refunded', settled_at_ms=COALESCE(settled_at_ms,?2) WHERE job_id=?1",
                params![job_id, t],
            )?;
        }
        if i == n / 2 {
            // Rows and cursor commit together: a kill here must leave neither.
            crash::point("indexer_before_commit");
        }
    }
    tx.execute(
        "INSERT INTO meta(k,v) VALUES('last_block',?1) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
        [head.to_string()],
    )?;
    tx.commit()?;
    Ok(n)
}

async fn indexer_loop(ctx: Arc<Ctx>) {
    loop {
        if let Err(e) = index_once(&ctx).await {
            tracing::warn!(error = %e, "indexer pass failed");
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

// ---------------------------------------------------------------- settlement

fn mark(ctx: &Ctx, job_id: &str, status: &str, from: &str) -> Result<usize> {
    let c = ctx.db.0.lock().unwrap();
    Ok(c.execute(
        "UPDATE jobs SET status=?2, settled_at_ms=COALESCE(settled_at_ms,?4) WHERE job_id=?1 AND status=?3",
        params![job_id, status, from, now_ms()],
    )?)
}

fn bump_meta_counter(ctx: &Ctx, k: &str) -> Result<()> {
    let c = ctx.db.0.lock().unwrap();
    c.execute(
        "INSERT INTO meta(k,v) VALUES(?1,'1') ON CONFLICT(k) DO UPDATE SET v=CAST(v AS INTEGER)+1",
        [k],
    )?;
    Ok(())
}

async fn start_settlement(ctx: &Ctx, row: &db::JobRow) -> Result<()> {
    let job_id = B256::from_str(&row.job_id)?;
    let result_hash = B256::from_str(row.result_hash.as_deref().context("verified row without hash")?)?;

    // Idempotency check against the chain before spending a nonce.
    match onchain_status(ctx, job_id).await? {
        ONCHAIN_RELEASED => {
            mark(ctx, &row.job_id, "settled", "verified")?;
            return Ok(());
        }
        ONCHAIN_REFUNDED => {
            mark(ctx, &row.job_id, "refunded", "verified")?;
            return Ok(());
        }
        ONCHAIN_FUNDED => {}
        s => return Err(anyhow!("unexpected on-chain status {s} for {}", row.job_id)),
    }

    let nonce: u64 = ctx.db.meta_get("next_nonce")?.context("next_nonce unset")?.parse()?;
    let mut tx = TxEip1559 {
        chain_id: ctx.chain_id,
        nonce,
        gas_limit: 200_000,
        max_fee_per_gas: 50_000_000_000,
        max_priority_fee_per_gas: 1_000_000_000,
        to: TxKind::Call(ctx.escrow),
        value: U256::ZERO,
        access_list: Default::default(),
        input: Bytes::from(releaseCall { jobId: job_id, resultHash: result_hash }.abi_encode()),
    };
    let sig = ctx.signer.sign_transaction_sync(&mut tx)?;
    let signed = tx.into_signed(sig);
    let tx_hash = format!("{:#x}", signed.hash());
    let raw = format!("0x{}", hex::encode(TxEnvelope::Eip1559(signed).encoded_2718()));

    crash::point("settle_before_persist");
    {
        let mut c = ctx.db.0.lock().unwrap();
        let t = c.transaction()?;
        let n = t.execute(
            "UPDATE jobs SET status='settling', raw_tx=?2, tx_hash=?3, nonce=?4,
               settle_attempts=settle_attempts+1 WHERE job_id=?1 AND status='verified'",
            params![row.job_id, raw, tx_hash, nonce as i64],
        )?;
        if n == 1 {
            t.execute(
                "INSERT INTO meta(k,v) VALUES('next_nonce',?1) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
                [(nonce + 1).to_string()],
            )?;
        }
        t.commit()?;
        if n != 1 {
            return Ok(());
        }
    }
    crash::point("settle_after_persist");
    broadcast(ctx, &raw).await;
    crash::point("settle_after_broadcast");
    let row = ctx.db.get(&row.job_id)?.unwrap();
    drive_inflight(ctx, &row).await
}

/// Sends the stored signed bytes. Resending is harmless: the node either already
/// has the transaction or has mined it; either way the receipt check decides.
async fn broadcast(ctx: &Ctx, raw: &str) {
    if let Err(e) = ctx.rpc.call("eth_sendRawTransaction", json!([raw])).await {
        tracing::info!(error = %e, "broadcast returned an error; checking receipt");
    }
}

async fn receipt(ctx: &Ctx, tx_hash: &str) -> Result<Option<Value>> {
    let r = ctx.rpc.call("eth_getTransactionReceipt", json!([tx_hash])).await?;
    Ok(if r.is_null() { None } else { Some(r) })
}

async fn drive_inflight(ctx: &Ctx, row: &db::JobRow) -> Result<()> {
    let tx_hash = row.tx_hash.as_deref().context("settling row without tx hash")?;
    let raw = row.raw_tx.as_deref().context("settling row without raw tx")?;
    let mut rebroadcasts = 0;
    for _ in 0..40 {
        if let Some(rc) = receipt(ctx, tx_hash).await? {
            let ok = rc["status"].as_str() == Some("0x1");
            crash::point("settle_after_receipt");
            if ok {
                mark(ctx, &row.job_id, "settled", "settling")?;
            } else {
                bump_meta_counter(ctx, "reverted_txs")?;
                let job_id = B256::from_str(&row.job_id)?;
                match onchain_status(ctx, job_id).await? {
                    ONCHAIN_RELEASED => {
                        mark(ctx, &row.job_id, "settled", "settling")?;
                    }
                    ONCHAIN_REFUNDED => {
                        mark(ctx, &row.job_id, "refunded", "settling")?;
                    }
                    _ => {
                        let c = ctx.db.0.lock().unwrap();
                        c.execute(
                            "UPDATE jobs SET status='verified', raw_tx=NULL, tx_hash=NULL, nonce=NULL
                             WHERE job_id=?1 AND status='settling'",
                            [&row.job_id],
                        )?;
                    }
                }
            }
            return Ok(());
        }
        if rebroadcasts < 3 {
            broadcast(ctx, raw).await;
            rebroadcasts += 1;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(anyhow!("no receipt yet for {tx_hash}"))
}

async fn settler_loop(ctx: Arc<Ctx>) {
    loop {
        let res: Result<bool> = async {
            for row in ctx.db.jobs_with_status(&["settling"])? {
                drive_inflight(&ctx, &row).await?;
            }
            let next = ctx.db.jobs_with_status(&["verified"])?;
            if let Some(row) = next.first() {
                start_settlement(&ctx, row).await?;
                Ok(true)
            } else {
                Ok(false)
            }
        }
        .await;
        match res {
            Ok(true) => {}
            Ok(false) => tokio::time::sleep(Duration::from_millis(30)).await,
            Err(e) => {
                tracing::warn!(error = %e, "settler pass failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

// ---------------------------------------------------------------- startup reconcile

async fn reconcile(ctx: &Ctx) -> Result<Value> {
    // Catch the indexer up to the chain head first.
    while index_once(ctx).await? > 0 {}
    let mut fixes = 0;
    for row in ctx.db.jobs_with_status(&["funded", "verified", "settling"])? {
        let s = onchain_status(ctx, B256::from_str(&row.job_id)?).await?;
        let fixed = match s {
            ONCHAIN_RELEASED => mark(ctx, &row.job_id, "settled", &row.status)?,
            ONCHAIN_REFUNDED => mark(ctx, &row.job_id, "refunded", &row.status)?,
            _ => 0,
        };
        fixes += fixed;
    }
    let inflight = ctx.db.jobs_with_status(&["settling"])?.len();
    let verified = ctx.db.jobs_with_status(&["verified"])?.len();
    Ok(json!({"reconcile_fixes": fixes, "inflight": inflight, "verified_queued": verified}))
}

// ---------------------------------------------------------------- API

#[derive(Deserialize)]
struct Submission {
    result_hex: String,
}

async fn submit(
    State(ctx): State<Arc<Ctx>>,
    Path(job_id): Path<String>,
    Json(body): Json<Submission>,
) -> (StatusCode, Json<Value>) {
    let job_id = job_id.to_lowercase();
    let bytes = match hex::decode(body.result_hex.trim_start_matches("0x")) {
        Ok(b) => b,
        Err(_) => return (StatusCode::BAD_REQUEST, Json(json!({"error": "bad_hex"}))),
    };
    let h = format!("{:#x}", keccak256(&bytes));
    let t = now_ms();
    let outcome: Result<(StatusCode, Value)> = (|| {
        let mut c = ctx.db.0.lock().unwrap();
        let tx = c.transaction()?;
        let row: Option<(String, String, Option<String>)> = tx
            .query_row(
                "SELECT status, expected_hash, result_hash FROM jobs WHERE job_id=?1",
                [&job_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok();
        let (code, outcome, out) = match row {
            None => (StatusCode::NOT_FOUND, "unknown_job", json!({"error": "unknown_job"})),
            Some((status, _, Some(prev))) if ["verified", "settling", "settled"].contains(&status.as_str()) => {
                if prev == h {
                    (StatusCode::OK, "duplicate", json!({"outcome": "duplicate", "status": status}))
                } else {
                    (StatusCode::CONFLICT, "conflict", json!({"outcome": "conflict", "status": status}))
                }
            }
            Some((status, _, _)) if status != "funded" => {
                (StatusCode::CONFLICT, "closed", json!({"outcome": "closed", "status": status}))
            }
            Some((_, expected, _)) if expected != h => {
                (StatusCode::UNPROCESSABLE_ENTITY, "rejected", json!({"outcome": "rejected"}))
            }
            Some(_) => {
                tx.execute(
                    "UPDATE jobs SET status='verified', result_hash=?2, submitted_at_ms=?3 WHERE job_id=?1 AND status='funded'",
                    params![job_id, h, t],
                )?;
                (StatusCode::ACCEPTED, "accepted", json!({"outcome": "accepted"}))
            }
        };
        if code != StatusCode::NOT_FOUND {
            tx.execute(
                "INSERT INTO submissions(job_id,result_hash,outcome,at_ms) VALUES(?1,?2,?3,?4)",
                params![job_id, h, outcome, t],
            )?;
        }
        tx.commit()?;
        Ok((code, out))
    })();
    match outcome {
        Ok((code, v)) => {
            if code == StatusCode::ACCEPTED {
                crash::point("api_after_verify_commit");
            }
            (code, Json(v))
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))),
    }
}

async fn get_job(State(ctx): State<Arc<Ctx>>, Path(job_id): Path<String>) -> (StatusCode, Json<Value>) {
    match ctx.db.get(&job_id.to_lowercase()) {
        Ok(Some(r)) => (StatusCode::OK, Json(json!({"job_id": r.job_id, "status": r.status, "tx_hash": r.tx_hash}))),
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({"error": "unknown_job"}))),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))),
    }
}

// ---------------------------------------------------------------- main

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
        .with_writer(std::io::stderr)
        .init();
    let env = |k: &str| std::env::var(k).with_context(|| format!("missing env {k}"));
    let rpc = Rpc::new(&env("RPC_URL")?);
    let escrow = Address::from_str(&env("ESCROW")?)?;
    let signer = PrivateKeySigner::from_str(&env("SETTLER_KEY")?)?;
    let db = Db::open(&env("DB_PATH")?)?;
    let chain_id = hex_u64(&rpc.call("eth_chainId", json!([])).await?)?;
    let ctx = Arc::new(Ctx { db, rpc, escrow, signer, chain_id });

    // Nonce: never below the chain's view; never below what we have already signed.
    let chain_nonce = pending_nonce(&ctx).await?;
    let db_nonce = ctx.db.meta_get("next_nonce")?.map(|v| v.parse::<u64>()).transpose()?.unwrap_or(0);
    ctx.db.meta_set("next_nonce", &chain_nonce.max(db_nonce).to_string())?;
    bump_meta_counter(&ctx, "starts")?;

    let summary = reconcile(&ctx).await?;
    event("ready", summary);

    tokio::spawn(indexer_loop(ctx.clone()));
    tokio::spawn(settler_loop(ctx.clone()));

    let app = Router::new()
        .route("/jobs/{id}/result", post(submit))
        .route("/jobs/{id}", get(get_job))
        .route("/health", get(|| async { "ok" }))
        .with_state(ctx.clone());
    let listener = tokio::net::TcpListener::bind(env("LISTEN")?).await?;
    axum::serve(listener, app).await?;
    Ok(())
}
