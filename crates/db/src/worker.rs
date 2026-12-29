//! SQLite worker transactions. A write must be the first statement to avoid a
//! deferred transaction upgrading a stale read snapshot (SQLITE_BUSY).
use super::{compress_json, Db};
use anyhow::{ensure, Result};
use async_trait::async_trait;
use fulgorart_core::repository::*;
use sqlx::{Sqlite, SqliteConnection, Transaction};

fn random_id() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).map_err(|_| anyhow::anyhow!("OS randomness unavailable"))?;
    Ok(hex::encode(bytes))
}

impl Db {
    // Acquire the SQLite write lock before reading a lease.
    pub(crate) async fn writer(&self) -> Result<Transaction<'_, Sqlite>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("UPDATE image_asset SET id=id WHERE 0")
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }
}

mod import;
mod tag;

#[cfg(test)]
mod tests;
