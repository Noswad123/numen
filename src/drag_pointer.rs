//! Read-only snapshots scoped to an accepted ordinary-window user drag.
//! X11 keeps the WM's native move semantics; only macOS drives window placement.

use crate::motion::Point;
use anyhow::Result;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum PositionKind {
    Logical,
    #[cfg(target_os = "linux")]
    Physical,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Snapshot {
    pub position: Point,
    pub kind: PositionKind,
    pub down: bool,
}

pub(super) struct Reader {
    #[cfg(target_os = "macos")]
    pointer: crate::pointer::PointerReader,
    #[cfg(target_os = "linux")]
    x11: x11::Reader,
}

impl Reader {
    pub fn new() -> Result<Self> {
        #[cfg(target_os = "macos")]
        return Ok(Self {
            pointer: crate::pointer::PointerReader::new()?,
        });
        #[cfg(target_os = "linux")]
        return Ok(Self {
            x11: x11::Reader::new()?,
        });
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        anyhow::bail!("Drag pointer observation is unavailable on this desktop")
    }

    pub fn snapshot(&self) -> Result<Option<Snapshot>> {
        #[cfg(target_os = "macos")]
        return Ok(Some(Snapshot {
            position: self.pointer.position()?,
            kind: PositionKind::Logical,
            down: crate::context_menu::left_button_down(),
        }));
        #[cfg(target_os = "linux")]
        return self.x11.snapshot();
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        anyhow::bail!("Drag pointer observation is unavailable on this desktop")
    }
}

#[derive(Clone, Copy)]
pub(super) struct ManualDragSession {
    pointer: Point,
    origin: Point,
}

impl ManualDragSession {
    pub fn new(pointer: Point, origin: Point) -> Self {
        Self { pointer, origin }
    }

    pub fn placement(&self, pointer: Point) -> Point {
        Point {
            x: self.origin.x + pointer.x - self.pointer.x,
            y: self.origin.y + pointer.y - self.pointer.y,
        }
    }
}

#[cfg(target_os = "linux")]
mod x11 {
    use super::*;
    use std::{
        cell::Cell,
        io,
        os::fd::AsRawFd,
        sync::{
            Arc, Mutex, OnceLock,
            atomic::{AtomicBool, Ordering},
            mpsc::{self, SyncSender},
        },
        time::{Duration, Instant},
    };
    use x11rb::{
        connection::Connection,
        protocol::xproto::{ConnectionExt, KeyButMask},
        reexports::x11rb_protocol::{
            parse_display::{ConnectAddress, parse_display},
            xauth::get_auth,
        },
        rust_connection::{DefaultStream, PollMode, RustConnection, Stream},
        utils::RawFdContainer,
    };

    // Protocol setup and round trips are timed. OS connect/authentication can
    // block; the single broker below bounds that exposure across all readers.
    struct BoundedStream {
        stream: DefaultStream,
        stop: Arc<AtomicBool>,
        deadline: Mutex<Instant>,
    }

    impl Stream for BoundedStream {
        fn poll(&self, mode: PollMode) -> io::Result<()> {
            loop {
                if self.stop.load(Ordering::Acquire)
                    || Instant::now() >= *self.deadline.lock().unwrap()
                {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "X11 drag snapshot timed out",
                    ));
                }
                let mut fd = libc::pollfd {
                    fd: self.stream.as_raw_fd(),
                    events: (if mode.readable() { libc::POLLIN } else { 0 })
                        | (if mode.writable() { libc::POLLOUT } else { 0 }),
                    revents: 0,
                };
                // SAFETY: One live borrowed socket descriptor, never closed here.
                let result = unsafe { libc::poll(&mut fd, 1, 10) };
                if result > 0 {
                    return Ok(());
                }
                if result < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    return Err(io::Error::last_os_error());
                }
            }
        }

        fn read(&self, buf: &mut [u8], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
            self.stream.read(buf, fds)
        }

        fn write(&self, buf: &[u8], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
            self.stream.write(buf, fds)
        }
    }

    struct Request {
        stop: Arc<AtomicBool>,
        latest: Arc<Mutex<Option<Result<Snapshot>>>>,
    }

    impl Request {
        fn check(&self) -> Result<()> {
            anyhow::ensure!(
                !self.stop.load(Ordering::Acquire),
                "Drag observation cancelled"
            );
            Ok(())
        }
    }

    struct Broker {
        requests: SyncSender<Request>,
    }

    impl Broker {
        fn new<S: 'static>(
            mut setup: impl FnMut(&Request) -> Result<S> + Send + 'static,
            mut observe: impl FnMut(S, &Request) -> Result<()> + Send + 'static,
        ) -> Result<Self> {
            let (requests, pending) = mpsc::sync_channel::<Request>(1);
            std::thread::Builder::new()
                .name("numen-drag-pointer".into())
                .spawn(move || {
                    for request in pending {
                        let result = (|| {
                            request.check()?;
                            let session = setup(&request)?;
                            // A cancelled setup must drop its socket before any query.
                            request.check()?;
                            observe(session, &request)
                        })();
                        if let Err(error) = result
                            && !request.stop.load(Ordering::Acquire)
                        {
                            *request.latest.lock().unwrap() = Some(Err(error));
                        }
                    }
                })?;
            Ok(Self { requests })
        }

        fn shared() -> Result<&'static Self> {
            static BROKER: OnceLock<std::result::Result<Broker, String>> = OnceLock::new();
            BROKER
                .get_or_init(|| Self::new(setup, observe).map_err(|error| error.to_string()))
                .as_ref()
                .map_err(|error| anyhow::anyhow!("{error}"))
        }
    }

    fn setup(request: &Request) -> Result<(RustConnection<BoundedStream>, u32)> {
        request.check()?;
        let display = parse_display(None)?;
        request.check()?;
        // Only local sockets: no remote TCP/DNS connection attempts.
        let mut connected = None;
        for address in display.connect_instruction() {
            request.check()?;
            if !matches!(address, ConnectAddress::Socket(_)) {
                continue;
            }
            let connection = DefaultStream::connect(&address);
            request.check()?;
            if let Ok(pair) = connection {
                connected = Some(pair);
                break;
            }
        }
        let (stream, (family, address)) =
            connected.ok_or_else(|| anyhow::anyhow!("No local X11 drag snapshot connection"))?;
        request.check()?;
        let (auth_name, auth_data) =
            get_auth(family, &address, display.display)?.unwrap_or_default();
        request.check()?;
        let stream = BoundedStream {
            stream,
            stop: request.stop.clone(),
            deadline: Mutex::new(Instant::now() + Duration::from_millis(200)),
        };
        let connection = RustConnection::connect_to_stream_with_auth_info(
            stream,
            display.screen.into(),
            auth_name,
            auth_data,
        )?;
        request.check()?;
        let root = connection.setup().roots[usize::from(display.screen)].root;
        Ok((connection, root))
    }

    fn observe(
        (connection, root): (RustConnection<BoundedStream>, u32),
        request: &Request,
    ) -> Result<()> {
        loop {
            request.check()?;
            *connection.stream().deadline.lock().unwrap() =
                Instant::now() + Duration::from_millis(100);
            let reply = connection.query_pointer(root)?.reply()?;
            request.check()?;
            let snapshot = Snapshot {
                position: Point {
                    x: f64::from(reply.root_x),
                    y: f64::from(reply.root_y),
                },
                kind: PositionKind::Physical,
                down: reply.mask.contains(KeyButMask::BUTTON1),
            };
            *request.latest.lock().unwrap() = Some(Ok(snapshot));
            if !snapshot.down {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub(super) struct Reader {
        stop: Arc<AtomicBool>,
        latest: Arc<Mutex<Option<Result<Snapshot>>>>,
        received: Cell<Instant>,
    }

    impl Reader {
        pub fn new() -> Result<Self> {
            Self::with_broker(Broker::shared()?)
        }

        fn with_broker(broker: &Broker) -> Result<Self> {
            let stop = Arc::new(AtomicBool::new(false));
            let latest = Arc::new(Mutex::new(None));
            let reader = Self {
                stop: stop.clone(),
                latest: latest.clone(),
                received: Cell::new(Instant::now()),
            };
            broker
                .requests
                .try_send(Request { stop, latest })
                .map_err(|_| anyhow::anyhow!("X11 drag observer busy or unavailable"))?;
            Ok(reader)
        }

        pub fn snapshot(&self) -> Result<Option<Snapshot>> {
            if let Some(snapshot) = self.latest.lock().unwrap().take() {
                self.received.set(Instant::now());
                return snapshot.map(Some);
            }
            anyhow::ensure!(
                self.received.get().elapsed() < Duration::from_millis(500),
                "X11 drag snapshot stopped responding"
            );
            Ok(None)
        }
    }

    impl Drop for Reader {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::net::UnixStream;

        #[test]
        fn blocked_setup_reuses_one_worker_bounds_pending_and_discards_cancelled_before_query() {
            let (entered, setup_calls) = mpsc::sync_channel(4);
            let (release, gate) = mpsc::sync_channel(1);
            let (cleaned, cleanup) = mpsc::sync_channel(4);
            let (queried, queries) = mpsc::sync_channel(4);
            struct Resource(SyncSender<()>);
            impl Drop for Resource {
                fn drop(&mut self) {
                    let _ = self.0.try_send(());
                }
            }
            let mut first = true;
            let broker = Broker::new(
                move |_| {
                    let resource = Resource(cleaned.clone());
                    entered.send(std::thread::current().id()).unwrap();
                    if first {
                        first = false;
                        gate.recv().unwrap();
                    }
                    Ok(resource)
                },
                move |_, _| {
                    queried.send(()).unwrap();
                    Ok(())
                },
            )
            .unwrap();

            let active = Reader::with_broker(&broker).unwrap();
            let worker = setup_calls.recv_timeout(Duration::from_secs(2)).unwrap();
            drop(active);
            // One cancelled request can wait behind blocked setup, never more.
            drop(Reader::with_broker(&broker).unwrap());
            for _ in 0..128 {
                assert!(Reader::with_broker(&broker).is_err());
            }
            assert!(setup_calls.try_recv().is_err());
            assert!(queries.try_recv().is_err());
            release.send(()).unwrap();
            cleanup.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(
                queries.try_recv().is_err(),
                "cancelled setup cannot reach a pointer query"
            );

            let deadline = Instant::now() + Duration::from_secs(2);
            let fresh = loop {
                if let Ok(reader) = Reader::with_broker(&broker) {
                    break reader;
                }
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            };
            assert_eq!(
                setup_calls.recv_timeout(Duration::from_secs(2)).unwrap(),
                worker
            );
            queries.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(
                setup_calls.try_recv().is_err(),
                "cancelled pending request must skip setup"
            );
            drop(fresh);
        }

        #[test]
        fn silent_x11_socket_and_cancelled_tracking_are_bounded_without_a_server() {
            let (socket, _peer) = UnixStream::pair().unwrap();
            let (stream, _) = DefaultStream::from_unix_stream(socket).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let stream = BoundedStream {
                stream,
                stop: stop.clone(),
                deadline: Mutex::new(Instant::now() + Duration::from_millis(20)),
            };
            assert_eq!(
                stream.poll(PollMode::Readable).unwrap_err().kind(),
                io::ErrorKind::TimedOut
            );
            *stream.deadline.lock().unwrap() = Instant::now() + Duration::from_secs(10);
            stop.store(true, Ordering::Release);
            assert_eq!(
                stream.poll(PollMode::Readable).unwrap_err().kind(),
                io::ErrorKind::TimedOut
            );
        }

        #[test]
        fn physical_release_is_retained_and_reader_drop_cancels_connection_work() {
            let stop = Arc::new(AtomicBool::new(false));
            let reader = Reader {
                stop: stop.clone(),
                latest: Arc::new(Mutex::new(Some(Ok(Snapshot {
                    position: Point { x: -20.0, y: 40.0 },
                    kind: PositionKind::Physical,
                    down: false,
                })))),
                received: Cell::new(Instant::now()),
            };
            let snapshot = reader.snapshot().unwrap().unwrap();
            assert!(!snapshot.down);
            assert_eq!(snapshot.position.x, -20.0);
            assert!(reader.snapshot().unwrap().is_none());
            reader.received.set(Instant::now() - Duration::from_secs(1));
            assert!(reader.snapshot().is_err());
            drop(reader);
            assert!(stop.load(Ordering::Acquire));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_session_uses_desktop_anchor_without_local_cursor_or_dpi_scaling() {
        let session = ManualDragSession::new(
            Point {
                x: -100.0,
                y: 200.0,
            },
            Point { x: -20.0, y: 50.0 },
        );
        assert_eq!(
            session.placement(Point { x: -90.0, y: 195.0 }),
            Point { x: -10.0, y: 45.0 }
        );
        assert_eq!(
            session.placement(Point {
                x: -110.0,
                y: 220.0
            }),
            Point { x: -30.0, y: 70.0 }
        );
    }
}
