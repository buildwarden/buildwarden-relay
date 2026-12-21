//! What every entry point serves the build with, whatever its sockets: the
//! build-facing ports' servers, each for the relay's life (a listener that
//! dies ends the relay with status 1), and a claimed frame link's.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use crate::claim::BuildLink;
use crate::frames::Link;
use crate::io::{BoxFuture, BoxStream, Datagrams, Listener};
use crate::log::{Level, Log};
use crate::proxy::Conn;
use crate::start::Services;

/// How long a socket rests after a transient error before it is tried
/// again, so that running out of descriptors does not spin.
pub const PAUSE: Duration = Duration::from_millis(100);

/// The build-facing ports, each with what the log calls it.
pub struct Ports {
    /// The proxy's connections (port 80, or every port but 443, 8300 and
    /// 53 on a frame link).
    pub proxy: (String, Box<dyn Listener>),
    /// Port 443's.
    pub intercept: (String, Box<dyn Listener>),
    /// Port 8300's.
    pub control: (String, Box<dyn Listener>),
    /// Port 53's, over TCP.
    pub dns_tcp: (String, Box<dyn Listener>),
    /// Port 53, over UDP.
    pub dns_udp: (String, Arc<dyn Datagrams>),
}

/// What the servers need of the entry point.
#[derive(Clone)]
pub struct Server {
    /// The relay's log.
    pub log: Arc<dyn Log>,
    /// Whether an accept or a receive failed for the moment, not for good:
    /// which errors those are is the system's to say.
    pub transient: fn(&io::Error) -> bool,
}

impl Server {
    /// Runs `op` until it succeeds or fails with an error that is not
    /// transient, which it returns; each transient one is logged, naming
    /// `what`, and followed by a [`PAUSE`].
    ///
    /// # Errors
    ///
    /// The first error of `op` that is not transient.
    pub async fn retrying<'a, T>(
        &self,
        what: &str,
        mut op: impl FnMut() -> BoxFuture<'a, io::Result<T>>,
    ) -> io::Result<T> {
        loop {
            match op().await {
                Err(e) if (self.transient)(&e) => {
                    self.log
                        .event(Level::Warn, &format!("{what}: {e}: trying again"));
                    tokio::time::sleep(PAUSE).await;
                }
                done => return done,
            }
        }
    }

    /// Accepts on `listener`, named `what` in the log, and hands each stream
    /// to `serve`, until it fails with an error that is not transient, which
    /// it returns; a transient one is logged and tried again after a pause.
    async fn accept_each(
        &self,
        what: &str,
        listener: &dyn Listener,
        mut serve: impl FnMut(BoxStream),
    ) -> io::Error {
        loop {
            match self.retrying(what, || listener.accept()).await {
                Ok(stream) => serve(stream),
                Err(e) => return e,
            }
        }
    }

    /// Runs `server`, named `what`, for the relay's life: when it ends, with
    /// its socket's error, the relay logs why and exits 1 (a listener that
    /// dies), since the build can no longer reach that port.
    pub fn keep_serving(
        &self,
        what: String,
        server: impl Future<Output = io::Error> + Send + 'static,
    ) {
        let log = Arc::clone(&self.log);
        tokio::spawn(async move {
            let e = server.await;
            log.event(Level::Error, &format!("{what} died: {e}: the relay stops"));
            std::process::exit(1);
        });
    }

    /// Accepts on a port for the relay's life, `serve` given each stream.
    fn keep_accepting(
        &self,
        (name, listener): (String, Box<dyn Listener>),
        serve: impl FnMut(BoxStream) + Send + 'static,
    ) {
        let server = self.clone();
        self.keep_serving(name.clone(), async move {
            server.accept_each(&name, &*listener, serve).await
        });
    }

    /// Serves each of `ports` for the relay's life: a listener that dies
    /// ends the relay.
    pub fn serve_on(&self, services: &Services, ports: Ports) {
        let proxy = Arc::clone(&services.proxy);
        self.keep_accepting(ports.proxy, move |stream| {
            let proxy = Arc::clone(&proxy);
            tokio::spawn(async move { proxy.serve(&mut Conn::new(stream), None).await });
        });
        let proxy = Arc::clone(&services.proxy);
        let config = Arc::clone(&services.intercept);
        self.keep_accepting(ports.intercept, move |stream| {
            let proxy = Arc::clone(&proxy);
            let config = Arc::clone(&config);
            tokio::spawn(async move { proxy.serve_intercepted(stream, config).await });
        });
        let control = Arc::clone(&services.control);
        self.keep_accepting(ports.control, move |stream| {
            let control = Arc::clone(&control);
            tokio::spawn(async move { control.serve(&mut Conn::new(stream)).await });
        });
        let dns = Arc::clone(&services.dns);
        let relay = services.relay;
        self.keep_accepting(ports.dns_tcp, move |stream| {
            let dns = Arc::clone(&dns);
            tokio::spawn(async move { dns.serve_tcp(stream, relay).await });
        });
        let (name, socket) = ports.dns_udp;
        self.keep_serving(name, Arc::clone(&services.dns).serve_udp(socket, relay));
    }

    /// Claims the frame link `frames` for `link` and serves the build on it:
    /// the lease (GUEST-7), before the claim is answered (CLAIM-37), and
    /// every port (GUEST-6).
    ///
    /// # Errors
    ///
    /// Why the link cannot be claimed.
    pub fn serve_frames(
        &self,
        services: &Services,
        frames: &Link,
        link: BuildLink,
    ) -> Result<(), String> {
        let ports = frames.claim(link)?;
        let on = |port: &str| format!("the frame link's port {port}");
        self.keep_serving(on("67/udp"), crate::dhcp::serve(ports.lease, link));
        self.serve_on(
            services,
            Ports {
                proxy: (on("80 and every other"), ports.proxy),
                intercept: (on("443"), ports.intercept),
                control: (on("8300"), ports.control),
                dns_tcp: (on("53/tcp"), ports.dns_tcp),
                dns_udp: (on("53/udp"), ports.dns),
            },
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex};

    use super::Server;
    use crate::io::{BoxFuture, BoxStream, Listener};
    use crate::log::Lines;

    /// A listener that gives what its script says, from the front, then
    /// fails for good.
    struct Script(Mutex<Vec<io::Result<()>>>);

    impl Listener for Script {
        fn accept(&self) -> BoxFuture<'_, io::Result<BoxStream>> {
            let mut script = self.0.lock().unwrap();
            let next = if script.is_empty() {
                Err(io::ErrorKind::InvalidInput.into())
            } else {
                script.remove(0)
            };
            Box::pin(async move { next.map(|()| Box::new(tokio::io::duplex(16).0) as BoxStream) })
        }
    }

    #[test]
    fn a_listener_serves_past_a_transient_error_and_ends_with_any_other() {
        let busy = || io::Error::from(io::ErrorKind::ResourceBusy);
        let listener = Script(Mutex::new(vec![Ok(()), Err(busy()), Ok(())]));
        let log = Arc::new(Lines::default());
        let server = Server {
            log: Arc::clone(&log) as _,
            transient: |e| e.kind() == io::ErrorKind::ResourceBusy,
        };
        let mut accepted = 0;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let ended = runtime.block_on(server.accept_each("port 80", &listener, |_| accepted += 1));
        assert_eq!(accepted, 2);
        assert_eq!(ended.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(
            log.lines(),
            [format!("Warn port 80: {}: trying again", busy())]
        );
    }
}
