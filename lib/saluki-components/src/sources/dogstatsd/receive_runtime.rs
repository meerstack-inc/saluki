//! A runtime of its own for the receive loop of a connectionless socket.
//!
//! The receive loop of a UDP or Unix datagram socket does little work per datagram, but it must run as soon as
//! datagrams arrive: the socket receive buffer is all that absorbs a burst, and the kernel drops whatever does not fit
//! in it. On the shared runtime, a woken receive loop waits in a run queue behind decoders and the aggregator, which
//! can hold a worker for milliseconds (and, while flushing many contexts, for far longer). Senders that write a burst
//! faster than that overflow the buffer. On a thread of its own, the receive loop is scheduled by the operating system
//! as soon as it is woken, and drains the socket while the rest of the pipeline is busy.

use std::{io, thread};

use tokio::{runtime::Handle, sync::oneshot};

/// Returns the name of the receive thread for a listener of the given type, as given by `ListenAddress::listener_type`.
///
/// Linux keeps at most 15 bytes of a thread name, and tools such as `top` and `perf` show the name it keeps, so every
/// name fits in 15 bytes.
pub(super) fn thread_name(listener_type: &str) -> &'static str {
    match listener_type {
        "udp" => "dsd-recv-udp",
        "unixgram" => "dsd-recv-udgram",
        _ => "dsd-recv",
    }
}

/// A single-threaded Tokio runtime driven by a dedicated OS thread.
///
/// The runtime runs until this value is dropped. Dropping it does not wait for the thread: it may be dropped from a
/// task on the runtime itself, so the thread finishes the task in progress, then drops the runtime and every task left
/// on it.
pub(super) struct ReceiveRuntime {
    handle: Handle,
    _stop: oneshot::Sender<()>,
}

impl ReceiveRuntime {
    /// Starts a runtime on a new thread with the given name.
    ///
    /// # Errors
    ///
    /// If the runtime can't be built or the thread can't be spawned, an error is returned.
    pub(super) fn start(thread_name: &str) -> io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let handle = runtime.handle().clone();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();

        thread::Builder::new().name(thread_name.to_string()).spawn(move || {
            // Resolves when the sender is dropped. Tasks spawned through the handle run while this blocks.
            let _ = runtime.block_on(stop_rx);
        })?;

        Ok(Self { handle, _stop: stop_tx })
    }

    /// Returns a handle for spawning tasks onto this runtime.
    pub(super) fn handle(&self) -> &Handle {
        &self.handle
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn thread_names_fit_in_a_linux_thread_name() {
        let names = ["udp", "unixgram", "tcp"].map(thread_name);
        assert_eq!(names, ["dsd-recv-udp", "dsd-recv-udgram", "dsd-recv"]);
        for name in names {
            assert!(name.len() <= 15, "{name} is longer than 15 bytes");
        }
    }

    #[tokio::test]
    async fn runs_tasks_on_its_own_thread() {
        let runtime = ReceiveRuntime::start("dsd-recv-test").unwrap();
        let thread_name = runtime
            .handle()
            .spawn(async { thread::current().name().map(str::to_string) })
            .await
            .unwrap();
        assert_eq!(thread_name.as_deref(), Some("dsd-recv-test"));
    }

    #[tokio::test]
    async fn runs_tasks_while_the_caller_runtime_is_blocked() {
        // The current-thread test runtime is blocked below, so the task can only finish if the receive runtime runs it
        // on its own thread.
        let runtime = ReceiveRuntime::start("dsd-recv-test").unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        runtime.handle().spawn(async move {
            done_tx.send(()).unwrap();
        });
        assert!(done_rx.recv_timeout(Duration::from_secs(5)).is_ok());
    }

    #[tokio::test]
    async fn stops_its_tasks_when_dropped() {
        let runtime = ReceiveRuntime::start("dsd-recv-test").unwrap();
        let (dropped_tx, dropped_rx) = oneshot::channel::<()>();
        runtime.handle().spawn(async move {
            let _dropped_tx = dropped_tx;
            std::future::pending::<()>().await;
        });
        drop(runtime);
        // The pending task is dropped together with the runtime, which drops the sender.
        assert!(tokio::time::timeout(Duration::from_secs(5), dropped_rx)
            .await
            .unwrap()
            .is_err());
    }
}
