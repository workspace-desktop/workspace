use super::Scene;
use smithay::{
    reexports::wayland_server::{
        backend::{ClientId, ObjectId},
        delegate_dispatch, delegate_global_dispatch,
        protocol::{
            wl_buffer::WlBuffer,
            wl_shm::{self, WlShm},
            wl_shm_pool::{self, WlShmPool},
        },
        Client, DataInit, Dispatch, DisplayHandle, New, Resource,
    },
    wayland::shm::{ShmBufferUserData, ShmPoolUserData, ShmState},
};
use std::{
    any::Any,
    collections::HashMap,
    sync::{Arc, Weak},
};

delegate_global_dispatch!(Scene: [WlShm: ()] => ShmState);
delegate_dispatch!(Scene: [WlBuffer: ShmBufferUserData] => ShmState);

#[derive(Clone, Copy, Default)]
struct Usage {
    pools: usize,
    bytes: usize,
    buffers: usize,
}

impl Usage {
    fn charge(&mut self, pool: &Pool) {
        self.pools += 1;
        self.bytes += pool.bytes;
        self.buffers += pool.buffers.len();
    }
}

#[derive(Default)]
pub(super) struct Pools(HashMap<ObjectId, Pool>);

struct Pool {
    owner: ClientId,
    bytes: usize,
    destroyed: bool,
    // A renderer or a pending commit can retain a buffer past wl_buffer.destroy.
    buffers: HashMap<ObjectId, Option<Weak<dyn Any + Send + Sync>>>,
}

impl Pools {
    fn admits(&mut self, client: &ClientId, mut run: Usage) -> bool {
        let mut own = run;
        self.0.retain(|_, pool| {
            pool.buffers
                .retain(|_, weak| weak.as_ref().is_none_or(|w| w.strong_count() > 0));
            if pool.destroyed && pool.buffers.is_empty() {
                return false;
            }
            run.charge(pool);
            if pool.owner == *client {
                own.charge(pool);
            }
            true
        });
        own.pools <= 64
            && run.pools <= 128
            && own.bytes <= 128 << 20
            && run.bytes <= 256 << 20
            && own.buffers <= 256
            && run.buffers <= 512
    }

    pub(super) fn buffer_destroyed(&mut self, buffer: &WlBuffer) {
        for pool in self.0.values_mut() {
            if let Some(record) = pool.buffers.get_mut(&buffer.id()) {
                *record = buffer.object_data().map(Arc::downgrade);
                break;
            }
        }
    }
}

// New hides the object ID. Read it through DataInit before Smithay installs
// its own resource data in the same slot. Only the final data is published.
struct Pending;
impl<I: Resource> Dispatch<I, Pending> for Scene {
    fn request(
        _: &mut Self,
        _: &Client,
        resource: &I,
        _: I::Request,
        _: &Pending,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        resource.post_error(0u32, "Uninitialized shared memory object");
    }

    fn destroyed(scene: &mut Self, _: ClientId, object: &I, _: &Pending) {
        // Smithay rejected the constructor before installing its data.
        scene.pools.0.remove(&object.id());
        for pool in scene.pools.0.values_mut() {
            pool.buffers.remove(&object.id());
        }
    }
}

impl Dispatch<WlShm, ()> for Scene {
    fn request(
        scene: &mut Self,
        client: &Client,
        shm: &WlShm,
        request: wl_shm::Request,
        data: &(),
        dh: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let request = match request {
            wl_shm::Request::CreatePool { id, fd, size } => {
                if size <= 0
                    || !scene.pools.admits(
                        &client.id(),
                        Usage {
                            pools: 1,
                            bytes: size as usize,
                            ..Default::default()
                        },
                    )
                {
                    shm.post_error(
                        wl_shm::Error::InvalidFd,
                        "Invalid agent pool size or quota exceeded",
                    );
                    return;
                }
                let pool = init.init(id, Pending);
                scene.pools.0.insert(
                    pool.id(),
                    Pool {
                        owner: client.id(),
                        bytes: size as usize,
                        destroyed: false,
                        buffers: HashMap::new(),
                    },
                );
                wl_shm::Request::CreatePool {
                    id: New::wrap(pool),
                    fd,
                    size,
                }
            }
            other => other,
        };
        ShmState::request(scene, client, shm, request, data, dh, init);
    }
}

impl Dispatch<WlShmPool, ShmPoolUserData> for Scene {
    fn request(
        scene: &mut Self,
        client: &Client,
        pool: &WlShmPool,
        request: wl_shm_pool::Request,
        data: &ShmPoolUserData,
        dh: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        use wl_shm_pool::Request;
        let request = match request {
            Request::Resize { size } => {
                // Smithay 0.7 posts the error but continues into a nonzero conversion.
                let previous = scene.pools.0[&pool.id()].bytes;
                if size <= 0
                    || !scene.pools.admits(
                        &client.id(),
                        Usage {
                            bytes: (size as usize).saturating_sub(previous),
                            ..Default::default()
                        },
                    )
                {
                    pool.post_error(wl_shm::Error::InvalidFd, "Invalid wl_shm_pool size");
                    return;
                }
                scene.pools.0.get_mut(&pool.id()).unwrap().bytes = previous.max(size as usize);
                Request::Resize { size }
            }
            Request::CreateBuffer {
                id,
                offset,
                width,
                height,
                stride,
                format,
            } => {
                if !scene.pools.admits(
                    &client.id(),
                    Usage {
                        buffers: 1,
                        ..Default::default()
                    },
                ) {
                    pool.post_error(wl_shm::Error::InvalidFd, "Too many agent buffers");
                    return;
                }
                let buffer = init.init(id, Pending);
                scene
                    .pools
                    .0
                    .get_mut(&pool.id())
                    .unwrap()
                    .buffers
                    .insert(buffer.id(), None);
                Request::CreateBuffer {
                    id: New::wrap(buffer),
                    offset,
                    width,
                    height,
                    stride,
                    format,
                }
            }
            other => other,
        };
        ShmState::request(scene, client, pool, request, data, dh, init);
    }

    fn destroyed(scene: &mut Self, _: ClientId, pool: &WlShmPool, _: &ShmPoolUserData) {
        if let Some(record) = scene.pools.0.get_mut(&pool.id()) {
            record.destroyed = true;
        }
    }
}
