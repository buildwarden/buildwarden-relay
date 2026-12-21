//! What every platform of relay-native serves with: the build-facing
//! ports' servers, each for the relay's life (a listener that dies ends the
//! relay with status 1), and the build's completion for a stop to read.

use std::io;
use std::sync::{Arc, OnceLock};

use relay_core::io::{BoxStream, Datagrams, Listener};
use relay_core::log::{Level, Log};
use relay_core::proxy::Conn;
use relay_core::session::Completion;
use relay_core::start::Services;

use super::log::Stderr;
use super::net;

/// The build's completion once the relay is claimed, for a stop to read
/// how it ended.
pub static COMPLETION: OnceLock<Arc<Completion>> = OnceLock::new();

/// Accepts on `listener`, named `what` in the log, and hands each stream
/// to `serve`, until it fails with an error that is not transient, which it
/// returns; a transient one is logged and tried again after a pause.
pub async fn accept_each(
    what: &str,
    listener: &dyn Listener,
    log: &dyn Log,
    mut serve: impl FnMut(BoxStream),
) -> io::Error {
    loop {
        match net::retrying(what, log, || listener.accept()).await {
            Ok(stream) => serve(stream),
            Err(e) => return e,
        }
    }
}

/// Runs `server`, named `what`, for the relay's life: when it ends, with
/// its socket's error, the relay logs why and exits 1 (a listener that
/// dies), since the build can no longer reach that port.
pub fn keep_serving(what: String, server: impl Future<Output = io::Error> + Send + 'static) {
    tokio::spawn(async move {
        let e = server.await;
        super::log::event(Level::Error, &format!("{what} died: {e}: the relay stops"));
        std::process::exit(1);
    });
}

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

/// Serves each of `ports` for the relay's life: a listener that dies ends
/// the relay.
pub fn serve_on(services: &Services, ports: Ports) {
    let _ = COMPLETION.set(Arc::clone(&services.completion));
    let proxy = Arc::clone(&services.proxy);
    let (name, listener) = ports.proxy;
    keep_serving(name.clone(), async move {
        accept_each(&name, &*listener, &Stderr, |stream| {
            let proxy = Arc::clone(&proxy);
            tokio::spawn(async move { proxy.serve(&mut Conn::new(stream), None).await });
        })
        .await
    });
    let proxy = Arc::clone(&services.proxy);
    let config = Arc::clone(&services.intercept);
    let (name, listener) = ports.intercept;
    keep_serving(name.clone(), async move {
        accept_each(&name, &*listener, &Stderr, |stream| {
            let proxy = Arc::clone(&proxy);
            let config = Arc::clone(&config);
            tokio::spawn(async move { proxy.serve_intercepted(stream, config).await });
        })
        .await
    });
    let control = Arc::clone(&services.control);
    let (name, listener) = ports.control;
    keep_serving(name.clone(), async move {
        accept_each(&name, &*listener, &Stderr, |stream| {
            let control = Arc::clone(&control);
            tokio::spawn(async move { control.serve(&mut Conn::new(stream)).await });
        })
        .await
    });
    let dns = Arc::clone(&services.dns);
    let relay = services.relay;
    let (name, listener) = ports.dns_tcp;
    keep_serving(name.clone(), async move {
        accept_each(&name, &*listener, &Stderr, |stream| {
            let dns = Arc::clone(&dns);
            tokio::spawn(async move { dns.serve_tcp(stream, relay).await });
        })
        .await
    });
    let (name, socket) = ports.dns_udp;
    keep_serving(name, Arc::clone(&services.dns).serve_udp(socket, relay));
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::Mutex;

    use relay_core::io::{BoxFuture, BoxStream, Listener};
    use relay_core::log::{Level, Log};

    use super::accept_each;

    /// A listener that gives what its script says, from the front, then
    /// fails for good.
    struct Script(Mutex<Vec<io::Result<()>>>);

    impl Listener for Script {
        fn accept(&self) -> BoxFuture<'_, io::Result<BoxStream>> {
            let mut script = self.0.lock().unwrap();
            let next = if script.is_empty() {
                Err(io::Error::from_raw_os_error(
                    nix::errno::Errno::EBADF as i32,
                ))
            } else {
                script.remove(0)
            };
            Box::pin(async move { next.map(|()| Box::new(tokio::io::duplex(16).0) as BoxStream) })
        }
    }

    #[derive(Default)]
    struct Lines(Mutex<Vec<String>>);

    impl Log for Lines {
        fn event(&self, level: Level, message: &str) {
            self.0.lock().unwrap().push(format!("{level:?} {message}"));
        }
    }

    #[test]
    fn a_listener_serves_past_a_transient_error_and_ends_with_any_other() {
        let emfile = || io::Error::from_raw_os_error(nix::errno::Errno::EMFILE as i32);
        let listener = Script(Mutex::new(vec![Ok(()), Err(emfile()), Ok(())]));
        let log = Lines::default();
        let mut served = 0;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let ended = runtime.block_on(accept_each("port 80", &listener, &log, |_| served += 1));
        assert_eq!(served, 2);
        assert_eq!(ended.raw_os_error(), Some(nix::errno::Errno::EBADF as i32));
        assert_eq!(
            *log.0.lock().unwrap(),
            [format!("Warn port 80: {}: trying again", emfile())]
        );
    }
}
