//! Delivery acknowledgement.
//!
//! A source that must know when its events have been delivered, such as a file tailer that only advances its
//! checkpoint once the intake accepted the lines, attaches a [`DeliveryToken`] to the events of one batch. Every
//! component that carries those events forward keeps a clone of the token, and drops it once it is done with them.
//! When the last clone is dropped, the source's [`DeliveryReceiver`] resolves with the batch's status: delivered,
//! unless some holder called [`DeliveryToken::mark_failed`].
//!
//! Dropping a token without marking it failed counts as delivered. That is the right outcome for events that a
//! component deliberately drops (for example, logs excluded by a processing rule): they are done, and the source must
//! not read them again.

use std::{
    fmt,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

use tokio::sync::oneshot;

/// The final status of a batch of events.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeliveryStatus {
    /// Every holder released the events without marking them failed.
    Delivered,

    /// At least one holder marked the events failed.
    Failed,
}

struct Inner {
    failed: AtomicBool,
    notify: Mutex<Option<oneshot::Sender<DeliveryStatus>>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        let status = if self.failed.load(Ordering::Acquire) {
            DeliveryStatus::Failed
        } else {
            DeliveryStatus::Delivered
        };
        let sender = match self.notify.get_mut() {
            Ok(sender) => sender.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(sender) = sender {
            // The source may have stopped waiting; that is not an error.
            let _ = sender.send(status);
        }
    }
}

/// A shared handle on the delivery of one batch of events.
///
/// Cloning is cheap (one reference count). Two tokens are equal when they belong to the same batch.
#[derive(Clone)]
pub struct DeliveryToken(Arc<Inner>);

impl DeliveryToken {
    /// Creates a token for a new batch, and the receiver that resolves once every clone of it is dropped.
    pub fn new() -> (Self, DeliveryReceiver) {
        let (tx, rx) = oneshot::channel();
        let token = Self(Arc::new(Inner {
            failed: AtomicBool::new(false),
            notify: Mutex::new(Some(tx)),
        }));
        (token, DeliveryReceiver(rx))
    }

    /// Marks the batch failed. The receiver resolves with [`DeliveryStatus::Failed`] once every clone is dropped.
    pub fn mark_failed(&self) {
        self.0.failed.store(true, Ordering::Release);
    }

    /// Returns `true` if both tokens belong to the same batch.
    pub fn same_batch(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl PartialEq for DeliveryToken {
    fn eq(&self, other: &Self) -> bool {
        self.same_batch(other)
    }
}

impl fmt::Debug for DeliveryToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeliveryToken")
            .field("failed", &self.0.failed.load(Ordering::Relaxed))
            .finish()
    }
}

/// Resolves with the status of a batch once every clone of its [`DeliveryToken`] is dropped.
#[derive(Debug)]
pub struct DeliveryReceiver(oneshot::Receiver<DeliveryStatus>);

impl std::future::Future for DeliveryReceiver {
    type Output = DeliveryStatus;

    fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Self::Output> {
        // The sender lives in the token, so it can only be gone without a value if the token's drop failed to send,
        // which does not happen. Treat it as a failure to stay on the safe side: the source reads the events again.
        std::pin::Pin::new(&mut self.0)
            .poll(cx)
            .map(|result| result.unwrap_or(DeliveryStatus::Failed))
    }
}

/// The delivery tokens of the events in one payload, shared by every request built from the same flush.
///
/// Encoders put this into the payload metadata; forwarders keep it with the transaction until the intake has answered.
/// Unlike a bare [`DeliveryToken`], a payload is only delivered once a forwarder confirms it with
/// [`DeliveryTokens::mark_delivered`]: if the last clone is dropped without that, every batch in it is marked failed.
/// This covers every way a payload can leave the forwarder without reaching the intake: dropped when the retry queue
/// overflows, moved to disk (its tokens do not survive serialization), purged at shutdown, or lost with a failed task.
#[derive(Clone, Debug, Default)]
pub struct DeliveryTokens(Arc<TokensInner>);

#[derive(Debug, Default)]
struct TokensInner {
    tokens: Vec<DeliveryToken>,
    delivered: AtomicBool,
}

impl Drop for TokensInner {
    fn drop(&mut self) {
        if !self.delivered.load(Ordering::Acquire) {
            for token in &self.tokens {
                token.mark_failed();
            }
        }
    }
}

impl DeliveryTokens {
    /// Wraps the tokens of one flush.
    pub fn new(tokens: Vec<DeliveryToken>) -> Self {
        Self(Arc::new(TokensInner {
            tokens,
            delivered: AtomicBool::new(false),
        }))
    }

    /// Returns `true` if there are no tokens.
    pub fn is_empty(&self) -> bool {
        self.0.tokens.is_empty()
    }

    /// Confirms that the intake accepted this payload.
    pub fn mark_delivered(&self) {
        self.0.delivered.store(true, Ordering::Release);
    }

    /// Marks every batch with events in this payload failed, even if another request confirmed it.
    pub fn mark_failed(&self) {
        for token in &self.0.tokens {
            token.mark_failed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn resolves_delivered_when_the_last_clone_drops() {
        let (token, rx) = DeliveryToken::new();
        let clone = token.clone();
        drop(token);
        drop(clone);
        assert_eq!(rx.await, DeliveryStatus::Delivered);
    }

    #[tokio::test]
    async fn resolves_failed_when_any_holder_marks_it() {
        let (token, rx) = DeliveryToken::new();
        let tokens = DeliveryTokens::new(vec![token.clone()]);
        drop(token);
        tokens.mark_failed();
        drop(tokens);
        assert_eq!(rx.await, DeliveryStatus::Failed);
    }

    #[tokio::test]
    async fn payload_resolves_delivered_once_confirmed() {
        let (token, rx) = DeliveryToken::new();
        let tokens = DeliveryTokens::new(vec![token]);
        let retry_copy = tokens.clone();
        tokens.mark_delivered();
        drop(tokens);
        drop(retry_copy);
        assert_eq!(rx.await, DeliveryStatus::Delivered);
    }

    #[tokio::test]
    async fn payload_dropped_without_confirmation_resolves_failed() {
        // A transaction evicted from the retry queue, or purged at shutdown, is dropped without an answer.
        let (token, rx) = DeliveryToken::new();
        let tokens = DeliveryTokens::new(vec![token.clone()]);
        drop(tokens);
        drop(token);
        assert_eq!(rx.await, DeliveryStatus::Failed);
    }

    #[test]
    fn tokens_of_one_batch_are_equal() {
        let (a, _rx_a) = DeliveryToken::new();
        let (b, _rx_b) = DeliveryToken::new();
        assert_eq!(a, a.clone());
        assert_ne!(a, b);
    }
}
