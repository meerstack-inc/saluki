//! A runtime of its own for the receive loop of a UDP socket.
//!
//! The receive loop of a UDP socket does little work per datagram, but it must run as soon as datagrams arrive: the
//! socket receive buffer is all that absorbs a burst, and the kernel drops whatever does not fit in it. On the shared
//! runtime, a woken receive loop waits in a run queue behind decoders and the aggregator, which can hold a worker for
//! milliseconds (and, while flushing many contexts, for far longer). Senders that write a burst faster than that
//! overflow the buffer. On a thread of its own, the receive loop is scheduled by the operating system as soon as it is
//! woken, and drains the socket while the rest of the pipeline is busy.
//!
//! A Unix datagram socket does not get a thread. The kernel never drops a datagram queued on one: when the receive queue
//! is full, the send blocks, or fails in the sender if the sender does not block. The thread costs memory, so a Unix
//! datagram socket is received on the shared runtime, like the connection-oriented streams.

use std::{io, thread};

use saluki_io::net::ListenAddress;
use tokio::{runtime::Handle, sync::oneshot};

/// The name of the receive thread of a UDP listener.
///
/// Linux keeps at most 15 bytes of a thread name, and tools such as `top` and `perf` show the name it keeps, so it fits
/// in 15 bytes.
const UDP_THREAD_NAME: &str = "dsd-recv-udp";

/// Returns `true` if the receive loop of a listener on the given address runs on a thread of its own.
pub(super) const fn receives_on_own_thread(listen_addr: &ListenAddress) -> bool {
    matches!(listen_addr, ListenAddress::Udp(_))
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
    /// Starts the runtime for the receive loop of a listener on the given address.
    ///
    /// Returns `None` if the listener receives on the shared runtime.
    ///
    /// # Errors
    ///
    /// If the runtime can't be built or the thread can't be spawned, an error is returned.
    pub(super) fn start_for(listen_addr: &ListenAddress) -> io::Result<Option<Self>> {
        if receives_on_own_thread(listen_addr) {
            Self::start(UDP_THREAD_NAME).map(Some)
        } else {
            Ok(None)
        }
    }

    /// Starts a runtime on a new thread with the given name.
    ///
    /// # Errors
    ///
    /// If the runtime can't be built or the thread can't be spawned, an error is returned.
    fn start(thread_name: &str) -> io::Result<Self> {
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
    fn thread_name_fits_in_a_linux_thread_name() {
        assert!(UDP_THREAD_NAME.len() <= 15, "{UDP_THREAD_NAME} is longer than 15 bytes");
    }

    #[tokio::test]
    async fn udp_receives_on_its_own_thread() {
        let listen_addr = ListenAddress::Udp("127.0.0.1:0".parse().unwrap());
        let runtime = ReceiveRuntime::start_for(&listen_addr)
            .unwrap()
            .expect("UDP should get a receive thread");
        let thread_name = runtime
            .handle()
            .spawn(async { thread::current().name().map(str::to_string) })
            .await
            .unwrap();
        assert_eq!(thread_name.as_deref(), Some("dsd-recv-udp"));
    }

    #[test]
    fn other_listeners_stay_on_the_shared_runtime() {
        for listen_addr in [
            ListenAddress::Unixgram("/tmp/dsd.sock".into()),
            ListenAddress::Unix("/tmp/dsd.sock".into()),
            ListenAddress::Tcp("127.0.0.1:0".parse().unwrap()),
        ] {
            assert!(
                ReceiveRuntime::start_for(&listen_addr).unwrap().is_none(),
                "{listen_addr} should not get a receive thread"
            );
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
