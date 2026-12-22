//! Shared-memory dispatch with one request checked before Smithay sees it.
//!
//! Smithay 0.7.0 answers `wl_shm_pool.resize` with a size of 0 by posting a
//! protocol error, then continues into `NonZeroUsize::try_from(0).unwrap()`
//! (`smithay/src/wayland/shm/handlers.rs`, the `Request::Resize` arm). Any
//! Wayland client could panic the compositor with one request. The guard
//! rejects sizes below 1 and forwards every other request unchanged. The
//! `smithay_still_panics_on_zero_resize` test fails once Smithay returns
//! after the error, and then this module can go.

use smithay::reexports::wayland_server::protocol::wl_shm_pool;

/// The request Smithay mishandles, or `None` for one it handles correctly.
pub fn rejected(request: &wl_shm_pool::Request) -> Option<&'static str> {
    match request {
        wl_shm_pool::Request::Resize { size } if *size <= 0 => Some("invalid wl_shm_pool size"),
        _ => None,
    }
}

/// `smithay::delegate_shm!` with the `wl_shm_pool` requests checked first.
#[macro_export]
macro_rules! delegate_guarded_shm {
    ($ty:ty) => {
        smithay::reexports::wayland_server::delegate_global_dispatch!($ty: [
            smithay::reexports::wayland_server::protocol::wl_shm::WlShm: ()
        ] => smithay::wayland::shm::ShmState);
        smithay::reexports::wayland_server::delegate_dispatch!($ty: [
            smithay::reexports::wayland_server::protocol::wl_shm::WlShm: ()
        ] => smithay::wayland::shm::ShmState);
        smithay::reexports::wayland_server::delegate_dispatch!($ty: [
            smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer:
                smithay::wayland::shm::ShmBufferUserData
        ] => smithay::wayland::shm::ShmState);

        impl smithay::reexports::wayland_server::Dispatch<
            smithay::reexports::wayland_server::protocol::wl_shm_pool::WlShmPool,
            smithay::wayland::shm::ShmPoolUserData,
        > for $ty
        {
            fn request(
                state: &mut Self,
                client: &smithay::reexports::wayland_server::Client,
                pool: &smithay::reexports::wayland_server::protocol::wl_shm_pool::WlShmPool,
                request: smithay::reexports::wayland_server::protocol::wl_shm_pool::Request,
                data: &smithay::wayland::shm::ShmPoolUserData,
                dh: &smithay::reexports::wayland_server::DisplayHandle,
                data_init: &mut smithay::reexports::wayland_server::DataInit<'_, Self>,
            ) {
                if let Some(message) = $crate::shmguard::rejected(&request) {
                    use smithay::reexports::wayland_server::Resource;
                    pool.post_error(
                        smithay::reexports::wayland_server::protocol::wl_shm::Error::InvalidFd,
                        message,
                    );
                    return;
                }
                <smithay::wayland::shm::ShmState as smithay::reexports::wayland_server::Dispatch<
                    _,
                    _,
                    Self,
                >>::request(state, client, pool, request, data, dh, data_init);
            }

            fn destroyed(
                state: &mut Self,
                client: smithay::reexports::wayland_server::backend::ClientId,
                pool: &smithay::reexports::wayland_server::protocol::wl_shm_pool::WlShmPool,
                data: &smithay::wayland::shm::ShmPoolUserData,
            ) {
                <smithay::wayland::shm::ShmState as smithay::reexports::wayland_server::Dispatch<
                    _,
                    _,
                    Self,
                >>::destroyed(state, client, pool, data);
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use smithay::reexports::wayland_server::{
        backend::{ClientData, ClientId, DisconnectReason},
        protocol::wl_buffer::WlBuffer,
        Display,
    };
    use smithay::wayland::{
        buffer::BufferHandler,
        shm::{ShmHandler, ShmState},
    };
    use std::{
        os::{fd::AsFd, unix::net::UnixStream},
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
        time::{Duration, Instant},
    };
    use wayland_client::{
        protocol::{wl_registry, wl_shm, wl_shm_pool},
        Connection, Dispatch, QueueHandle,
    };

    struct Guarded(ShmState);
    struct Plain(ShmState);
    crate::delegate_guarded_shm!(Guarded);
    smithay::delegate_shm!(Plain);

    macro_rules! test_server {
        ($ty:ty) => {
            impl BufferHandler for $ty {
                fn buffer_destroyed(&mut self, _: &WlBuffer) {}
            }
            impl ShmHandler for $ty {
                fn shm_state(&self) -> &ShmState {
                    &self.0
                }
            }
        };
    }
    test_server!(Guarded);
    test_server!(Plain);

    #[derive(Default)]
    struct Closed(AtomicBool);
    impl ClientData for Closed {
        fn disconnected(&self, _: ClientId, _: DisconnectReason) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[derive(Default)]
    struct App {
        shm: Option<wl_shm::WlShm>,
    }
    impl Dispatch<wl_registry::WlRegistry, ()> for App {
        fn event(
            app: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name, interface, ..
            } = event
            {
                if interface == "wl_shm" {
                    app.shm = Some(registry.bind(name, 1, qh, ()));
                }
            }
        }
    }
    impl Dispatch<wl_shm::WlShm, ()> for App {
        fn event(
            _: &mut Self,
            _: &wl_shm::WlShm,
            _: wl_shm::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_shm_pool::WlShmPool, ()> for App {
        fn event(
            _: &mut Self,
            _: &wl_shm_pool::WlShmPool,
            _: wl_shm_pool::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    /// A real client creates a 4 KiB pool and asks to resize it to `size`.
    /// Returns the client's connection error, if any.
    fn client(stream: UnixStream, size: i32) -> Option<String> {
        let conn = Connection::from_socket(stream).expect("client connection");
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let mut app = App::default();
        conn.display().get_registry(&qh, ());
        queue.roundtrip(&mut app).expect("registry roundtrip");
        let shm = app.shm.clone().expect("wl_shm global");
        let file = tempfile_4k();
        let pool = shm.create_pool(file.as_fd(), 4096, &qh, ());
        pool.resize(size);
        queue.roundtrip(&mut app).err().map(|e| e.to_string())
    }

    fn tempfile_4k() -> std::fs::File {
        let path = std::env::temp_dir().join(format!(
            "shmguard-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("pool file");
        let _ = std::fs::remove_file(&path);
        file.set_len(4096).expect("pool size");
        file
    }

    /// Serve one client until it disconnects. Returns the client's error and
    /// whether a second client still gets an answer afterwards.
    fn serve<S>(mut state: S, display: &mut Display<S>, size: i32) -> (Option<String>, bool)
    where
        S: 'static,
    {
        let mut dh = display.handle();
        let mut run = |state: &mut S, display: &mut Display<S>, size: Option<i32>| {
            let (ours, theirs) = UnixStream::pair().expect("socket pair");
            let closed = Arc::new(Closed::default());
            dh.insert_client(ours, closed.clone())
                .expect("insert client");
            let worker = std::thread::spawn(move || match size {
                Some(size) => client(theirs, size),
                None => {
                    let conn = Connection::from_socket(theirs).expect("client connection");
                    let mut queue = conn.new_event_queue();
                    conn.display().get_registry(&queue.handle(), ());
                    queue
                        .roundtrip(&mut App::default())
                        .err()
                        .map(|e| e.to_string())
                }
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            while !worker.is_finished() {
                assert!(Instant::now() < deadline, "client timed out");
                display.dispatch_clients(state).expect("dispatch");
                display.flush_clients().ok();
                std::thread::sleep(Duration::from_millis(2));
            }
            worker.join().expect("client thread")
        };
        let error = run(&mut state, display, Some(size));
        let second = run(&mut state, display, None).is_none();
        (error, second)
    }

    #[test]
    fn zero_or_negative_resize_disconnects_only_that_client() {
        for size in [0, -1, i32::MIN] {
            let mut display = Display::<Guarded>::new().expect("display");
            let state = Guarded(ShmState::new::<Guarded>(&display.handle(), []));
            let (error, second_served) = serve(state, &mut display, size);
            let error = error.unwrap_or_else(|| panic!("resize({size}) was accepted"));
            assert!(
                error.contains("wl_shm_pool") || error.to_lowercase().contains("protocol"),
                "{error}"
            );
            assert!(
                second_served,
                "the compositor stopped serving after resize({size})"
            );
        }
    }

    #[test]
    fn a_valid_resize_still_reaches_smithay() {
        let mut display = Display::<Guarded>::new().expect("display");
        let state = Guarded(ShmState::new::<Guarded>(&display.handle(), []));
        let (error, second_served) = serve(state, &mut display, 8192);
        assert_eq!(error, None);
        assert!(second_served);
    }

    #[test]
    #[should_panic(expected = "TryFromIntError")]
    fn smithay_still_panics_on_zero_resize() {
        let mut display = Display::<Plain>::new().expect("display");
        let state = Plain(ShmState::new::<Plain>(&display.handle(), []));
        let _ = serve(state, &mut display, 0);
    }
}
