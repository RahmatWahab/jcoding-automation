use std::io;

unsafe extern "C" {
    fn geteuid() -> u32;
    fn listen(socket: i32, backlog: i32) -> i32;
    fn umask(mask: u32) -> u32;
}

pub(crate) fn effective_uid() -> u32 {
    // SAFETY: geteuid has no arguments or preconditions and is always available
    // on the supported Unix hosts.
    unsafe { geteuid() }
}

pub(crate) struct UmaskGuard {
    previous: u32,
}

impl UmaskGuard {
    pub(crate) fn restrict(mask: u32) -> Self {
        // SAFETY: umask is process-global, and the server applies this guard
        // while startup is single-threaded before worker threads are created.
        let previous = unsafe { umask(mask) };
        Self { previous }
    }
}

impl Drop for UmaskGuard {
    fn drop(&mut self) {
        // SAFETY: restoring the value returned by the matching umask call.
        unsafe {
            umask(self.previous);
        }
    }
}

pub(crate) fn set_listener_backlog(fd: i32, backlog: i32) -> io::Result<()> {
    // SAFETY: fd is an open listening Unix socket owned by the caller for the
    // duration of this call.
    let result = unsafe { listen(fd, backlog) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
