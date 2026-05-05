//! Cancellation-safe timeout wrapper around `monoio::time::timeout`.
//!
//! Per the design document §5.2: never combine raw `monoio::select!` with TCP
//! I/O for timeouts. Always go through this wrapper.

use std::future::Future;
use std::time::Duration;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum TimedError {
    #[error("operation timed out")]
    Elapsed,
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Run `fut` with a deadline. On elapse, the inner io_uring SQE is cancelled
/// by Monoio's timer machinery (the underlying `time::timeout` is itself
/// cancellation-safe).
pub async fn timed<F, T>(deadline: Duration, fut: F) -> Result<T, TimedError>
where
    F: Future<Output = std::io::Result<T>>,
{
    match monoio::time::timeout(deadline, fut).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(TimedError::Io(e)),
        Err(_) => Err(TimedError::Elapsed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[monoio::test_all(timer_enabled = true)]
    async fn fast_future_returns_ok() {
        let r = timed::<_, i32>(Duration::from_millis(50), async {
            Ok::<_, std::io::Error>(42)
        })
        .await
        .unwrap();
        assert_eq!(r, 42);
    }

    #[monoio::test_all(timer_enabled = true)]
    async fn slow_future_elapses() {
        let r: Result<(), _> = timed(Duration::from_millis(5), async {
            monoio::time::sleep(Duration::from_millis(50)).await;
            Ok::<(), std::io::Error>(())
        })
        .await;
        match r {
            Err(TimedError::Elapsed) => {}
            other => panic!("expected Elapsed, got {other:?}"),
        }
    }

    #[monoio::test_all(timer_enabled = true)]
    async fn inner_io_error_propagates() {
        let r: Result<(), _> = timed(Duration::from_millis(50), async {
            Err(std::io::Error::other("boom"))
        })
        .await;
        match r {
            Err(TimedError::Io(e)) => assert!(e.to_string().contains("boom")),
            other => panic!("expected Io, got {other:?}"),
        }
    }
}
