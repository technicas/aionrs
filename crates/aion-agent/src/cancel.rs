use tokio::sync::watch;

/// Cooperative cancellation flag shared between a sub-agent driver task and
/// the `AgentEngine` it owns.
///
/// Uses a `watch` channel so `cancelled()` never misses a cancellation that
/// races with subscription, and so the flag can be reset before a resumed run.
#[derive(Debug)]
pub struct CancelFlag {
    tx: watch::Sender<bool>,
}

impl Default for CancelFlag {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelFlag {
    pub fn new() -> Self {
        let (tx, _rx) = watch::channel(false);
        Self { tx }
    }

    /// Request cancellation. Safe to call from synchronous code.
    pub fn cancel(&self) {
        self.tx.send_replace(true);
    }

    /// Clear a previous cancellation before starting a new run.
    pub fn reset(&self) {
        self.tx.send_replace(false);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.tx.borrow()
    }

    /// Resolve once the flag is cancelled.
    pub async fn cancelled(&self) {
        let mut rx = self.tx.subscribe();
        if *rx.borrow() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
    }
}

#[async_trait::async_trait]
impl aion_tools::CancelWait for CancelFlag {
    fn is_cancelled(&self) -> bool {
        CancelFlag::is_cancelled(self)
    }

    async fn cancelled(&self) {
        CancelFlag::cancelled(self).await
    }
}

#[cfg(test)]
#[path = "cancel_test.rs"]
mod cancel_test;
