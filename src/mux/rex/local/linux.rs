//! SO_PEERCRED names the listener (possibly systemd). SCM_CREDENTIALS
//! names the process writing each part of the reply, even after activation.
use super::super::control::Timed;
use std::{
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::net::UnixStream,
    },
    time::Duration,
};

pub(in crate::mux::rex) struct Responder {
    socket: UnixStream,
    pid: Option<u32>,
}

impl Responder {
    pub(super) fn new(socket: UnixStream) -> io::Result<Self> {
        let enable: libc::c_int = 1;
        // SAFETY: the socket is borrowed and the option points to a live int.
        if unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PASSCRED,
                (&raw const enable).cast(),
                size_of_val(&enable) as _,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { socket, pid: None })
    }

    pub(super) fn pid(&self) -> io::Result<u32> {
        self.pid
            .ok_or_else(|| io::Error::other("Rex sent no process credentials"))
    }
}

impl Read for Responder {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // One aligned control message. Linux supplies SCM_CREDENTIALS first
        // with SO_PASSCRED enabled. No room for a second header or rights.
        #[repr(C)]
        struct Credentials {
            header: libc::cmsghdr,
            sender: libc::ucred,
        }
        // SAFETY: both C structs admit all-zero initialization.
        let mut credentials: Credentials = unsafe { std::mem::zeroed() };
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        let mut data = libc::iovec {
            iov_base: buf.as_mut_ptr().cast(),
            iov_len: buf.len(),
        };
        message.msg_iov = &raw mut data;
        message.msg_iovlen = 1;
        message.msg_control = (&raw mut credentials).cast();
        message.msg_controllen = size_of::<Credentials>() as _;
        // SAFETY: the iovec and ancillary buffer remain writable for the call.
        let n = unsafe {
            libc::recvmsg(
                self.socket.as_raw_fd(),
                &raw mut message,
                libc::MSG_CMSG_CLOEXEC,
            )
        };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if n == 0 {
            return Ok(0);
        }
        let header = credentials.header;
        let len = size_of::<libc::cmsghdr>() + size_of::<libc::ucred>();
        if message.msg_flags & libc::MSG_CTRUNC != 0
            || (message.msg_controllen as usize) < len
            || header.cmsg_level != libc::SOL_SOCKET
            || header.cmsg_type != libc::SCM_CREDENTIALS
            || header.cmsg_len as usize != len
            || credentials.sender.pid <= 0
        {
            return Err(io::Error::other(
                "missing or invalid Rex sender credentials",
            ));
        }
        let pid = credentials.sender.pid as u32;
        if self.pid.is_some_and(|first| first != pid) {
            return Err(io::Error::other("Rex sender changed during the connection"));
        }
        self.pid = Some(pid);
        Ok(n as usize)
    }
}

impl AsFd for Responder {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.socket.as_fd()
    }
}
impl Write for Responder {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.socket.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}
impl Timed for Responder {
    fn read_within(&self, timeout: Duration) {
        self.socket.read_within(timeout)
    }
    fn write_within(&self, timeout: Duration) {
        self.socket.write_within(timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_credentials_and_a_different_sender_fail_closed() {
        let (socket, mut writer) = UnixStream::pair().unwrap();
        let mut missing = Responder { socket, pid: None };
        writer.write_all(b"x").unwrap();
        assert!(missing.read_exact(&mut [0]).is_err());
        assert!(missing.pid().is_err());

        let mut reader = Responder::new(missing.socket).unwrap();
        reader.pid = Some(std::process::id() + 1);
        writer.write_all(b"y").unwrap();
        assert!(reader.read_exact(&mut [0]).is_err());
    }
}
