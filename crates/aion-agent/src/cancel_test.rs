use std::time::Duration;

use super::CancelFlag;

#[test]
fn new_flag_starts_uncancelled() {
    let flag = CancelFlag::new();
    assert!(!flag.is_cancelled());
}

#[test]
fn cancel_sets_and_reset_clears() {
    let flag = CancelFlag::new();
    flag.cancel();
    assert!(flag.is_cancelled());
    flag.reset();
    assert!(!flag.is_cancelled());
}

#[tokio::test]
async fn cancelled_resolves_immediately_when_already_cancelled() {
    let flag = CancelFlag::new();
    flag.cancel();
    tokio::time::timeout(Duration::from_millis(100), flag.cancelled())
        .await
        .expect("already-cancelled flag must resolve immediately");
}

#[tokio::test]
async fn cancelled_resolves_after_async_cancel() {
    let flag = std::sync::Arc::new(CancelFlag::new());
    let waiter = {
        let flag = flag.clone();
        tokio::spawn(async move { flag.cancelled().await })
    };
    tokio::time::sleep(Duration::from_millis(10)).await;
    flag.cancel();
    tokio::time::timeout(Duration::from_millis(500), waiter)
        .await
        .expect("waiter should finish after cancel")
        .expect("waiter task should not panic");
}

#[tokio::test]
async fn cancelled_waiter_does_not_resolve_on_uncancelled_reset() {
    let flag = std::sync::Arc::new(CancelFlag::new());
    flag.cancel();
    flag.reset();
    let result = tokio::time::timeout(Duration::from_millis(50), flag.cancelled()).await;
    assert!(result.is_err(), "reset flag must not resolve cancelled()");
}
