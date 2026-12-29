use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};

const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;
const SIG_ERR: usize = usize::MAX;

static SIGNAL_RECEIVED: AtomicBool = AtomicBool::new(false);

type SignalHandler = Option<extern "C" fn(i32)>;

unsafe extern "C" {
    fn signal(signal: i32, handler: SignalHandler) -> usize;
}

extern "C" fn record_shutdown_signal(_signal: i32) {
    SIGNAL_RECEIVED.store(true, Ordering::SeqCst);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShutdownError;

impl fmt::Display for ShutdownError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("signal_handler_install_failed")
    }
}

impl std::error::Error for ShutdownError {}

pub fn install_signal_handlers() -> Result<(), ShutdownError> {
    // SAFETY: the handler only performs a lock-free atomic store, which is
    // signal-safe on the supported Unix targets.
    let previous_term = unsafe { signal(SIGTERM, Some(record_shutdown_signal)) };
    let previous_int = unsafe { signal(SIGINT, Some(record_shutdown_signal)) };
    if previous_term == SIG_ERR || previous_int == SIG_ERR {
        Err(ShutdownError)
    } else {
        Ok(())
    }
}

pub fn signal_received() -> bool {
    SIGNAL_RECEIVED.load(Ordering::SeqCst)
}
