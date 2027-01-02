use std::sync::{Arc, Weak};

use sqlx::{postgres::PgListener, PgPool};
use tokio::sync::{watch, Mutex};

#[derive(Default)]
pub(super) struct OngoingPokes {
    database: Mutex<Weak<watch::Sender<()>>>,
    runtime: watch::Sender<()>,
}

impl OngoingPokes {
    pub(super) fn changed(&self) {
        self.runtime.send_replace(());
    }

    pub(super) async fn subscribe(
        &self,
        pool: &PgPool,
    ) -> Result<(watch::Receiver<()>, watch::Receiver<()>), sqlx::Error> {
        let runtime = self.runtime.subscribe();
        let mut slot = self.database.lock().await;
        if let Some(tx) = slot.upgrade() {
            return Ok((tx.subscribe(), runtime));
        }
        // INVARIANT: One LISTEN for all open streams, ready before their hello.
        // The last stream to close gives its connection back.
        // A broken LISTEN ends every current stream rather than silently
        // dropping changes during reconnect. The next stream listens afresh.
        let mut listener = PgListener::connect_with(pool).await?;
        listener.eager_reconnect(false);
        listener.listen("ongoing_thread_changes").await?;
        let (tx, rx) = watch::channel(());
        let tx = Arc::new(tx);
        *slot = Arc::downgrade(&tx);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tx.closed() => break,
                    notification = listener.try_recv() => match notification {
                        Ok(Some(_)) => { tx.send_replace(()); }
                        Ok(None) => break,
                        Err(error) => {
                            crate::log_legacy!("[Ongoing] Database listener closed: {error}");
                            break;
                        }
                    },
                }
            }
        });
        Ok((rx, runtime))
    }
}
