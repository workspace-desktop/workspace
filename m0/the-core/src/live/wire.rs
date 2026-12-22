//! One nonblocking stream. Read one message per dispatch so a busy peer
//! cannot starve the input sources. A partial write retires the stream.
use smithay::reexports::rustix::net::{
    recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
};
use std::{
    io::{self, IoSlice, IoSliceMut},
    mem::MaybeUninit,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
};
use voice_protocol::live::{ToCore, ToHelper, MAX_LIVE_BYTES};

#[derive(Default)]
pub(super) struct Reader(Vec<u8>, Option<OwnedFd>);

impl Reader {
    pub fn take_kept(&mut self) -> Option<OwnedFd> {
        self.1.take()
    }
    pub fn next(&mut self, socket: &UnixStream) -> io::Result<Option<ToCore>> {
        let mut bytes = [0; 4096];
        loop {
            let goal = if self.0.len() < 4 {
                4
            } else {
                let n = u32::from_be_bytes(self.0[..4].try_into().unwrap()) as usize;
                if !(1..=MAX_LIVE_BYTES).contains(&n) {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                n + 4
            };
            let count = (goal - self.0.len()).min(bytes.len());
            if count == 0 {
                let msg = serde_json::from_slice(&self.0[4..])?;
                match (&msg, &self.1) {
                    (ToCore::Keep { bytes: 0 }, None) => {}
                    (ToCore::Keep { bytes }, Some(fd)) if *bytes > 0 && msg.valid() => {
                        use smithay::reexports::rustix::fs::{fcntl_get_seals, fstat, SealFlags};
                        let all = SealFlags::WRITE
                            | SealFlags::SHRINK
                            | SealFlags::GROW
                            | SealFlags::SEAL;
                        if !fcntl_get_seals(fd)?.contains(all)
                            || fstat(fd)?.st_size != i64::from(*bytes)
                        {
                            return Err(io::ErrorKind::InvalidData.into());
                        }
                    }
                    (ToCore::Keep { .. }, _) | (_, Some(_)) => {
                        return Err(io::ErrorKind::InvalidData.into())
                    }
                    _ => {}
                }
                self.0.clear();
                return Ok(Some(msg));
            }
            let mut buffer = [MaybeUninit::uninit(); 64];
            let mut control = RecvAncillaryBuffer::new(&mut buffer);
            let msg = match recvmsg(
                socket,
                &mut [IoSliceMut::new(&mut bytes[..count])],
                &mut control,
                RecvFlags::CMSG_CLOEXEC | RecvFlags::DONTWAIT,
            ) {
                Ok(msg) => msg,
                Err(smithay::reexports::rustix::io::Errno::AGAIN) => return Ok(None),
                Err(e) => return Err(e.into()),
            };
            if msg.bytes == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            if msg
                .flags
                .intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            for cmsg in control.drain() {
                let RecvAncillaryMessage::ScmRights(mut rights) = cmsg else {
                    return Err(io::ErrorKind::InvalidData.into());
                };
                if self.1.is_some() || !self.0.is_empty() {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                self.1 = rights.next();
                if rights.next().is_some() {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            }
            self.0.extend_from_slice(&bytes[..msg.bytes]);
        }
    }
}

// A descriptor can keep a large image alive for a tiny socket message.
// Count across tasks. Only an empty Linux send queue proves that all
// previous descriptors have left the socket.
#[derive(Default)]
pub(super) struct Pictures(u8);

impl Pictures {
    pub fn ready(&mut self, socket: &UnixStream) -> io::Result<bool> {
        if self.0 != 0 {
            let mut queued: libc::c_int = 0;
            // SAFETY: TIOCOUTQ writes one int. The stream stays open.
            if unsafe { libc::ioctl(socket.as_raw_fd(), libc::TIOCOUTQ, &mut queued) } < 0 {
                return Err(io::Error::last_os_error());
            }
            if queued == 0 {
                self.0 = 0;
            }
        }
        Ok(self.0 < 2)
    }

    pub fn send(&mut self, socket: &UnixStream, msg: ToHelper, fd: &OwnedFd) -> io::Result<bool> {
        if !self.ready(socket)? || !send(socket, msg, Some(fd))? {
            return Ok(false);
        }
        self.0 += 1;
        Ok(true)
    }
}

pub(super) fn send(
    socket: &UnixStream,
    msg: ToHelper,
    frame: Option<&OwnedFd>,
) -> io::Result<bool> {
    let bytes = serde_json::to_vec(&msg)?;
    if bytes.len() > MAX_LIVE_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let len = (bytes.len() as u32).to_be_bytes();
    let mut buffer = [MaybeUninit::uninit(); 64];
    let mut control = SendAncillaryBuffer::new(&mut buffer);
    let rights;
    if let Some(fd) = frame {
        rights = [fd.as_fd()];
        if !control.push(SendAncillaryMessage::ScmRights(&rights)) {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    match sendmsg(
        socket,
        &[IoSlice::new(&len), IoSlice::new(&bytes)],
        &mut control,
        SendFlags::DONTWAIT | SendFlags::NOSIGNAL,
    ) {
        Ok(n) if n == 4 + bytes.len() => Ok(true),
        Ok(_) => Err(io::ErrorKind::WriteZero.into()),
        Err(smithay::reexports::rustix::io::Errno::AGAIN) if frame.is_some() => Ok(false),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn split_header_and_coalesced_messages() {
        let (mut writer, reader) = UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let mut rx = Reader::default();
        let bytes = br#"{"kind":"status","heard":"","read":0,"tasks":[]}"#;
        for _ in 0..2 {
            writer
                .write_all(&(bytes.len() as u32).to_be_bytes())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        for _ in 0..2 {
            assert!(matches!(rx.next(&reader).unwrap(), Some(ToCore::Status(_))));
        }
        writer.write_all(&[0, 1]).unwrap();
        assert!(rx.next(&reader).unwrap().is_none());
        writer.write_all(&[0, 1]).unwrap();
        assert!(rx.next(&reader).is_err());
    }

    #[test]
    fn memory_needs_one_fully_sealed_descriptor_of_the_declared_size() {
        use smithay::reexports::rustix::fs::{memfd_create, MemfdFlags};
        let sealed = crate::agent::seal_bytes(b"abc").unwrap();
        let unsealed = memfd_create("test", MemfdFlags::ALLOW_SEALING).unwrap();
        smithay::reexports::rustix::io::write(&unsealed, b"abc").unwrap();
        for (bytes, fd, accept) in [
            (0, None, true),
            (0, Some(&sealed), false),
            (3, Some(&sealed), true),
            (3, Some(&unsealed), false),
            (4, Some(&sealed), false),
            (3, None, false),
        ] {
            let (writer, reader) = UnixStream::pair().unwrap();
            let payload = serde_json::to_vec(&ToCore::Keep { bytes }).unwrap();
            let len = (payload.len() as u32).to_be_bytes();
            let mut buffer = [MaybeUninit::uninit(); 64];
            let mut control = SendAncillaryBuffer::new(&mut buffer);
            let rights;
            if let Some(fd) = fd {
                rights = [fd.as_fd()];
                assert!(control.push(SendAncillaryMessage::ScmRights(&rights)));
            }
            sendmsg(
                &writer,
                &[IoSlice::new(&len), IoSlice::new(&payload)],
                &mut control,
                SendFlags::NOSIGNAL,
            )
            .unwrap();
            let mut rx = Reader::default();
            let answer = rx.next(&reader);
            assert_eq!(answer.is_ok(), accept);
            if accept {
                assert!(matches!(answer,Ok(Some(ToCore::Keep{bytes:b})) if b==bytes));
                assert_eq!(rx.take_kept().is_some(), bytes > 0);
            }
        }
    }
}
