//! The Postgres log and everything stored beside it: the single writer and insert path, the
//! catalog, subscription keys and leases, and projector state.
//!
//! [`Store::execute`] runs one statement. `events` owns the table and knows nothing about
//! subscriptions, leases, targets or MCP; `cargo xtask boundaries` enforces that.

mod catalog;
mod error;
pub mod events;
mod leases;
mod listeners;
mod live;
mod projections;
mod statements;
mod subscriptions;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use deadpool_postgres::{Manager, ManagerConfig, Object, Pool, RecyclingMethod};
use switchboard_dialect::catalog::Catalog;
use tokio::sync::watch;
use tokio_postgres::{Config, NoTls};

pub use error::{Error, Result};
pub use events::Appended;
pub use leases::{Lease, Running};
pub use listeners::{Arrival, Batch, Listener, Status};
pub use live::Live;
pub use statements::{MAX_ROWS, Outcome};

/// What the compiled SQL expects: UTC, and quotes as the only special character in a string.
const SESSION: &str = "-c TimeZone=UTC -c standard_conforming_strings=on";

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
    /// How long a key waits after its first failed attempt.
    first_wait: Duration,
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
            first_wait: Duration::from_secs(1),
        };
        let mut client = store.connection().await?;
        events::create_table(&mut client).await?;
        listeners::create_table(&mut client).await?;
        subscriptions::create_tables(&mut client).await?;
        projections::create_tables(&mut client).await?;
        Ok(store)
    }

    /// Makes a key wait `first` after its first failed attempt instead of a second, so that tests
    /// don't have to.
    pub fn retry_after(self, first: Duration) -> Self {
        Self {
            first_wait: first,
            ..self
        }
    }

    pub async fn catalog(&self) -> Result<Arc<Catalog>> {
        let mut client = self.connection().await?;
        let folded = self.catalog.current(&client.transaction().await?).await?;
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

    async fn commit(&self, writer: events::Writer<'_>) -> Result<()> {
        self.is_at(writer.commit().await?);
        Ok(())
    }

    /// Notes that the log has got to `head`.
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
