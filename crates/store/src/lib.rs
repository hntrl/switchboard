//! The Postgres log and everything stored beside it: the single writer and insert path, the
//! catalog, subscription keys and leases, ticks, and projector state.
//!
//! [`Store::run`] runs the statements of a call. `events` owns the table and knows nothing about
//! subscriptions, leases, targets or MCP; `cargo xtask boundaries` enforces that.

mod catalog;
mod cron;
mod error;
pub mod events;
mod failures;
mod leases;
mod listeners;
mod live;
mod projections;
mod statements;
mod subscriptions;

use std::collections::BTreeMap;
use std::sync::Arc;

use deadpool_postgres::{Manager, ManagerConfig, Object, Pool, RecyclingMethod, Transaction};
use switchboard_dialect::catalog::Catalog;
use tokio::sync::watch;
use tokio_postgres::{Config, NoTls};

pub use error::{Error, Failure, Result};
pub use events::Appended;
pub use failures::Outage;
pub use leases::{Lease, Running};
pub use listeners::{Arrival, Batch, Listener, Skipped, Status, replace_text};
pub use live::Live;
pub use statements::{MAX_ROWS, Offers, Outcome};

/// What the compiled SQL expects: UTC, one way to print times and intervals, and quotes as the
/// only special character in a string.
const SESSION: &str = "-c TimeZone=UTC -c DateStyle=ISO -c IntervalStyle=postgres \
                       -c standard_conforming_strings=on";

/// Who appends what the layer records by itself.
const LAYER: &str = "switchboard";

pub struct Store {
    pool: Pool,
    catalog: catalog::Cache,
    /// The last position this process knows of.
    appended: watch::Sender<i64>,
    /// Each projection's live build and its position, as this process last saw them.
    projected: watch::Sender<BTreeMap<String, (i64, i64)>>,
    /// Changes when a key may have become free.
    freed: watch::Sender<()>,
}

impl Store {
    /// Opens the log in the database at `url`, creating its tables if they're missing.
    pub async fn open(url: &str) -> Result<Self> {
        Self::connect(url.parse()?).await
    }

    /// [`Store::open`], from a parsed config.
    pub async fn connect(mut config: Config) -> Result<Self> {
        config.options(SESSION);
        let manager = ManagerConfig {
            recycling_method: RecyclingMethod::Fast,
        };
        let pool = Pool::builder(Manager::from_config(config, NoTls, manager))
            .build()
            .expect("a pool without timeouts needs no runtime");
        let store = Self {
            pool,
            catalog: catalog::Cache::default(),
            appended: watch::Sender::new(0),
            projected: watch::Sender::default(),
            freed: watch::Sender::new(()),
        };
        let mut client = store.connection().await?;
        events::create_table(&mut client).await?;
        listeners::create_table(&mut client).await?;
        subscriptions::create_tables(&mut client).await?;
        projections::create_tables(&mut client).await?;
        Ok(store)
    }

    pub async fn catalog(&self) -> Result<Arc<Catalog>> {
        let mut client = self.connection().await?;
        let folded = self.folded(&client.transaction().await?).await?;
        Ok(folded.catalog.clone())
    }

    /// Wakes when this process appends to the log, or its projector finds that another did.
    pub fn appended(&self) -> watch::Receiver<i64> {
        self.appended.subscribe()
    }

    /// Wakes when this process frees a key.
    pub fn freed(&self) -> watch::Receiver<()> {
        self.freed.subscribe()
    }

    fn wake(&self) {
        self.freed.send_replace(());
    }

    /// Becomes the log's one writer, as `caller`, until `tx` ends.
    async fn begin<'a>(&self, tx: Transaction<'a>, caller: &'a str) -> Result<events::Writer<'a>> {
        let writer = events::Writer::begin(tx, caller).await?;
        self.is_at(writer.head());
        Ok(writer)
    }

    async fn commit(&self, writer: events::Writer<'_>) -> Result<()> {
        self.is_at(writer.commit().await?);
        Ok(())
    }

    /// Notes that the log has got to `head`, which is committed.
    fn is_at(&self, head: i64) {
        self.appended.send_if_modified(|last| {
            let moved = head > *last;
            *last = head.max(*last);
            moved
        });
    }

    async fn connection(&self) -> Result<Object> {
        Ok(self.pool.get().await?)
    }
}
