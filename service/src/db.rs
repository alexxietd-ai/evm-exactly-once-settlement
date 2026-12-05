//! Durable job state (SQLite, WAL, synchronous=FULL).
//!
//! Job status: funded -> verified -> settling -> settled, or funded -> refunded.
//! `settling` rows carry the signed raw transaction, written *before* broadcast,
//! so a restart resends the identical transaction instead of creating a new one.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct Db(pub Arc<Mutex<Connection>>);

#[derive(Debug, Clone)]
pub struct JobRow {
    pub job_id: String,
    pub status: String,
    pub expected_hash: String,
    pub result_hash: Option<String>,
    pub tx_hash: Option<String>,
    pub raw_tx: Option<String>,
    pub nonce: Option<i64>,
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

impl Db {
    pub fn open(path: &str) -> Result<Self> {
        let c = Connection::open(path)?;
        c.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             CREATE TABLE IF NOT EXISTS jobs(
               job_id TEXT PRIMARY KEY,
               requester TEXT, provider TEXT, amount TEXT, deadline INTEGER,
               expected_hash TEXT NOT NULL,
               status TEXT NOT NULL,
               result_hash TEXT,
               tx_hash TEXT, raw_tx TEXT, nonce INTEGER,
               funded_at_ms INTEGER, submitted_at_ms INTEGER, settled_at_ms INTEGER,
               settle_attempts INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE IF NOT EXISTS submissions(
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               job_id TEXT, result_hash TEXT, outcome TEXT, at_ms INTEGER);
             CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY, v TEXT NOT NULL);",
        )?;
        Ok(Db(Arc::new(Mutex::new(c))))
    }

    pub fn meta_get(&self, k: &str) -> Result<Option<String>> {
        let c = self.0.lock().unwrap();
        Ok(c.query_row("SELECT v FROM meta WHERE k=?1", [k], |r| r.get(0)).optional()?)
    }

    pub fn meta_set(&self, k: &str, v: &str) -> Result<()> {
        let c = self.0.lock().unwrap();
        c.execute("INSERT INTO meta(k,v) VALUES(?1,?2) ON CONFLICT(k) DO UPDATE SET v=excluded.v", params![k, v])?;
        Ok(())
    }

    pub fn jobs_with_status(&self, statuses: &[&str]) -> Result<Vec<JobRow>> {
        let c = self.0.lock().unwrap();
        let placeholders = statuses.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!(
            "SELECT job_id,status,expected_hash,result_hash,tx_hash,raw_tx,nonce FROM jobs
             WHERE status IN ({placeholders}) ORDER BY COALESCE(nonce, 9223372036854775807), submitted_at_ms"
        );
        let mut st = c.prepare(&sql)?;
        let rows = st
            .query_map(rusqlite::params_from_iter(statuses.iter()), |r| {
                Ok(JobRow {
                    job_id: r.get(0)?,
                    status: r.get(1)?,
                    expected_hash: r.get(2)?,
                    result_hash: r.get(3)?,
                    tx_hash: r.get(4)?,
                    raw_tx: r.get(5)?,
                    nonce: r.get(6)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get(&self, job_id: &str) -> Result<Option<JobRow>> {
        let c = self.0.lock().unwrap();
        Ok(c
            .query_row(
                "SELECT job_id,status,expected_hash,result_hash,tx_hash,raw_tx,nonce FROM jobs WHERE job_id=?1",
                [job_id],
                |r| {
                    Ok(JobRow {
                        job_id: r.get(0)?,
                        status: r.get(1)?,
                        expected_hash: r.get(2)?,
                        result_hash: r.get(3)?,
                        tx_hash: r.get(4)?,
                        raw_tx: r.get(5)?,
                        nonce: r.get(6)?,
                    })
                },
            )
            .optional()?)
    }
}
