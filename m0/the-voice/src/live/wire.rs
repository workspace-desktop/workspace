//! Read only as far as the current message. Unix streams may coalesce two
//! writes and split a header, but a descriptor belongs to exactly one frame.
use super::*;
use rustix::net::{
    recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
};
use std::{
    fs::File,
    io::{self, IoSlice, IoSliceMut},
    mem::MaybeUninit,
    os::fd::AsFd,
};
use tokio::{
    io::{AsyncWriteExt, Interest},
    net::UnixStream,
};

fn bad() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

#[derive(Default)]
pub(super) struct Reader {
    bytes: Vec<u8>,
    file: Option<File>,
}

impl Reader {
    pub async fn read(&mut self, socket: &UnixStream) -> io::Result<(ToHelper, Option<File>)> {
        loop {
            let goal = if self.bytes.len() < 4 {
                4
            } else {
                let n = u32::from_be_bytes(self.bytes[..4].try_into().map_err(|_| bad())?) as usize;
                if !(1..=MAX_LIVE_BYTES).contains(&n) {
                    return Err(bad());
                }
                n + 4
            };
            let count = (goal - self.bytes.len()).min(8192);
            if count == 0 {
                let msg: ToHelper = serde_json::from_slice(&self.bytes[4..])?;
                self.bytes.clear();
                let file = self.file.take();
                if matches!(msg, ToHelper::Frame { .. } | ToHelper::Kept { bytes: 1.. })
                    != file.is_some()
                {
                    return Err(bad());
                }
                return Ok((msg, file));
            }
            socket
                .async_io(Interest::READABLE, || {
                    let mut bytes = [0; 8192];
                    let mut buf = [MaybeUninit::uninit(); 64];
                    let mut ancillary = RecvAncillaryBuffer::new(&mut buf);
                    let m = recvmsg(
                        socket,
                        &mut [IoSliceMut::new(&mut bytes[..count])],
                        &mut ancillary,
                        RecvFlags::CMSG_CLOEXEC | RecvFlags::DONTWAIT,
                    )?;
                    if m.bytes == 0 {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                    if m.flags.intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC) {
                        return Err(bad());
                    }
                    for c in ancillary.drain() {
                        let RecvAncillaryMessage::ScmRights(fds) = c else {
                            return Err(bad());
                        };
                        for fd in fds {
                            if self.file.replace(File::from(fd)).is_some() {
                                return Err(bad());
                            }
                        }
                    }
                    self.bytes.extend_from_slice(&bytes[..m.bytes]);
                    Ok(())
                })
                .await?;
        }
    }
}

pub(super) async fn write(
    socket: &mut UnixStream,
    msg: &ToCore,
    file: Option<&File>,
) -> io::Result<()> {
    if !msg.valid() || matches!(msg, ToCore::Keep { bytes: 1.. }) != file.is_some() {
        return Err(bad());
    }
    let mut bytes = vec![0; 4];
    serde_json::to_writer(&mut bytes, msg)?;
    let size = bytes.len() - 4;
    if size > MAX_LIVE_BYTES {
        return Err(bad());
    }
    bytes[..4].copy_from_slice(&(size as u32).to_be_bytes());
    tokio::time::timeout(Duration::from_millis(150), async {
        let n = if let Some(file) = file {
            socket
                .async_io(Interest::WRITABLE, || {
                    let mut buf = [MaybeUninit::uninit(); 64];
                    let mut control = SendAncillaryBuffer::new(&mut buf);
                    let fds = [file.as_fd()];
                    if !control.push(SendAncillaryMessage::ScmRights(&fds)) {
                        return Err(bad());
                    }
                    let n = sendmsg(
                        &*socket,
                        &[IoSlice::new(&bytes)],
                        &mut control,
                        SendFlags::DONTWAIT | SendFlags::NOSIGNAL,
                    )?;
                    if n == 0 {
                        return Err(io::ErrorKind::WriteZero.into());
                    }
                    Ok(n)
                })
                .await?
        } else {
            0
        };
        socket.write_all(&bytes[n..]).await
    })
    .await?
}
