use crate::config::{validate_control_parent, GatewayConfig};
use crate::events::EventSink;
use crate::grants::GrantAuthority;
use crate::protocol::{ErrorCode, MAX_CONTROL_REQUEST_BYTES};
use crate::shutdown;
use crate::sys::{self, UmaskGuard};
use std::fmt;
use std::fs::{self, FileType, Permissions};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const MAX_CONTROL_CONNECTIONS: usize = 32;
pub const CONTROL_LISTENER_BACKLOG: i32 = 64;
pub const OPERATION_TIMEOUT: Duration = Duration::from_secs(2);
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerError {
    reason: &'static str,
}

impl ServerError {
    pub(crate) const fn new(reason: &'static str) -> Self {
        Self { reason }
    }

    pub fn reason_code(self) -> &'static str {
        self.reason
    }
}

impl fmt::Display for ServerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.reason)
    }
}

impl std::error::Error for ServerError {}

#[derive(Clone, Copy)]
pub struct ServerSummary {
    remaining_connections: usize,
}

impl ServerSummary {
    pub fn remaining_connections(self) -> usize {
        self.remaining_connections
    }
}

pub struct RunningControlServer {
    control_socket: PathBuf,
    shutdown: Arc<AtomicBool>,
    join: Option<JoinHandle<Result<ServerSummary, ServerError>>>,
}

impl RunningControlServer {
    pub fn control_socket(&self) -> &Path {
        &self.control_socket
    }

    pub fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }

    pub fn wait(mut self) -> Result<ServerSummary, ServerError> {
        let join = self
            .join
            .take()
            .ok_or_else(|| ServerError::new("control_server_unavailable"))?;
        match join.join() {
            Ok(result) => result,
            Err(_) => Err(ServerError::new("control_server_panicked")),
        }
    }
}

impl Drop for RunningControlServer {
    fn drop(&mut self) {
        if self.join.is_some() {
            self.shutdown.store(true, Ordering::SeqCst);
        }
    }
}

#[derive(Clone, Copy)]
struct SocketIdentity {
    device: u64,
    inode: u64,
}

struct ConnectionContext {
    config: Arc<GatewayConfig>,
    authority: Arc<Mutex<GrantAuthority>>,
    events: Arc<EventSink>,
    shutdown: Arc<AtomicBool>,
    active_connections: AtomicUsize,
}

pub fn start_control_server(
    config: GatewayConfig,
    authority: Arc<Mutex<GrantAuthority>>,
    events: Arc<EventSink>,
    shutdown: Arc<AtomicBool>,
) -> Result<RunningControlServer, ServerError> {
    let config = Arc::new(config);
    let control_socket = config.control_socket().to_path_buf();
    validate_control_parent(&control_socket)
        .map_err(|error| ServerError::new(error.reason_code()))?;

    match fs::symlink_metadata(&control_socket) {
        Ok(_) => return Err(ServerError::new("control_socket_exists")),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(_) => return Err(ServerError::new("control_socket_unavailable")),
    }

    let listener = {
        let _guard = UmaskGuard::restrict(0o077);
        UnixListener::bind(&control_socket)
    }
    .map_err(|_| ServerError::new("control_socket_bind_failed"))?;

    let identity = match socket_identity(&control_socket) {
        Ok(identity) => identity,
        Err(error) => {
            let _ = remove_created_socket(&control_socket, None);
            return Err(error);
        }
    };

    if let Err(error) = configure_listener(&control_socket, &listener, identity) {
        let _ = remove_created_socket(&control_socket, Some(identity));
        return Err(error);
    }

    if let Err(error) = validate_control_parent(&control_socket) {
        let _ = remove_created_socket(&control_socket, Some(identity));
        return Err(ServerError::new(error.reason_code()));
    }

    let context = Arc::new(ConnectionContext {
        config,
        authority,
        events: Arc::clone(&events),
        shutdown,
        active_connections: AtomicUsize::new(0),
    });

    let thread_context = Arc::clone(&context);
    let thread_socket = control_socket.clone();
    let join = match thread::Builder::new()
        .name("gateway-control-accept".to_owned())
        .spawn(move || accept_loop(listener, thread_context, thread_socket, identity))
    {
        Ok(join) => join,
        Err(_) => {
            let _ = remove_created_socket(&control_socket, Some(identity));
            return Err(ServerError::new("control_server_spawn_failed"));
        }
    };

    events.gateway_ready(context.config.route_count());

    Ok(RunningControlServer {
        control_socket: context.config.control_socket().to_path_buf(),
        shutdown: Arc::clone(&context.shutdown),
        join: Some(join),
    })
}

fn configure_listener(
    socket_path: &Path,
    listener: &UnixListener,
    identity: SocketIdentity,
) -> Result<(), ServerError> {
    fs::set_permissions(socket_path, Permissions::from_mode(0o600))
        .map_err(|_| ServerError::new("control_socket_permission_failed"))?;
    listener
        .set_nonblocking(true)
        .map_err(|_| ServerError::new("control_listener_configuration_failed"))?;
    sys::set_listener_backlog(listener.as_raw_fd(), CONTROL_LISTENER_BACKLOG)
        .map_err(|_| ServerError::new("control_listener_configuration_failed"))?;

    let metadata = fs::symlink_metadata(socket_path)
        .map_err(|_| ServerError::new("control_socket_inspection_failed"))?;
    if !metadata.file_type().is_socket()
        || metadata.uid() != sys::effective_uid()
        || metadata.permissions().mode() & 0o777 != 0o600
        || metadata.dev() != identity.device
        || metadata.ino() != identity.inode
    {
        return Err(ServerError::new("control_socket_permissions_invalid"));
    }
    Ok(())
}

fn socket_identity(socket_path: &Path) -> Result<SocketIdentity, ServerError> {
    let metadata = fs::symlink_metadata(socket_path)
        .map_err(|_| ServerError::new("control_socket_inspection_failed"))?;
    if !metadata.file_type().is_socket() || metadata.uid() != sys::effective_uid() {
        return Err(ServerError::new("control_socket_permissions_invalid"));
    }
    Ok(SocketIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

fn accept_loop(
    listener: UnixListener,
    context: Arc<ConnectionContext>,
    socket_path: PathBuf,
    identity: SocketIdentity,
) -> Result<ServerSummary, ServerError> {
    let mut handles = Vec::new();
    let mut accept_failed = false;

    loop {
        reap_finished(&mut handles);
        if shutdown_requested(&context.shutdown) {
            break;
        }

        match listener.accept() {
            Ok((stream, _address)) => {
                let active = context.active_connections.fetch_add(1, Ordering::SeqCst);
                if active >= MAX_CONTROL_CONNECTIONS {
                    context.active_connections.fetch_sub(1, Ordering::SeqCst);
                    context.events.control_saturation();
                    drop(stream);
                    continue;
                }

                let worker_context = Arc::clone(&context);
                match thread::Builder::new()
                    .name("gateway-control-connection".to_owned())
                    .spawn(move || serve_connection(stream, &worker_context))
                {
                    Ok(handle) => handles.push(handle),
                    Err(_) => {
                        context.active_connections.fetch_sub(1, Ordering::SeqCst);
                        context
                            .events
                            .control_connection("thread_spawn_failed");
                    }
                }
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => {
                context.events.control_connection("accept_failed");
                accept_failed = true;
                break;
            }
        }
    }

    drop(listener);
    let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
    while context.active_connections.load(Ordering::SeqCst) != 0
        && Instant::now() < deadline
    {
        reap_finished(&mut handles);
        thread::sleep(Duration::from_millis(10));
    }
    reap_finished(&mut handles);

    let remaining_connections = context.active_connections.load(Ordering::SeqCst);
    let cleanup_result = remove_created_socket(&socket_path, Some(identity));
    context.events.control_shutdown(
        remaining_connections,
        if remaining_connections == 0 {
            "complete"
        } else {
            "deadline"
        },
    );
    cleanup_result?;

    if accept_failed {
        Err(ServerError::new("control_accept_failed"))
    } else {
        Ok(ServerSummary {
            remaining_connections,
        })
    }
}

fn serve_connection(mut stream: UnixStream, context: &ConnectionContext) {
    let _active = ActiveConnectionGuard(&context.active_connections);
    if stream.set_nonblocking(false).is_err() {
        context
            .events
            .control_connection("stream_configuration_failed");
        return;
    }
    let deadline = Instant::now() + OPERATION_TIMEOUT;
    match read_frame(&mut stream, deadline) {
        Ok(frame) => {
            let result = crate::protocol::handle_frame(
                &frame,
                &context.config,
                &context.authority,
                &context.shutdown,
            );
            context
                .events
                .control_request(result.operation(), result.outcome());
            if write_response(&mut stream, result.body(), deadline).is_err() {
                context.events.control_connection("write_failed");
            } else {
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
        }
        Err(FrameError::InvalidFraming) => {
            context
                .events
                .control_request(None, ErrorCode::InvalidRequest.as_str());
            if write_response(
                &mut stream,
                &crate::protocol::error_response(ErrorCode::InvalidRequest),
                deadline,
            )
            .is_err()
            {
                context.events.control_connection("write_failed");
            }
        }
        Err(FrameError::Timeout) => {
            context.events.control_connection("operation_timeout");
        }
        Err(FrameError::Io) => {
            context.events.control_connection("read_failed");
        }
    }
}

fn read_frame(stream: &mut UnixStream, deadline: Instant) -> Result<Vec<u8>, FrameError> {
    let mut frame = Vec::new();
    let mut chunk = [0_u8; 4_096];
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or(FrameError::Timeout)?;
        if remaining.is_zero() {
            return Err(FrameError::Timeout);
        }
        stream
            .set_read_timeout(Some(remaining))
            .map_err(|_| FrameError::Io)?;
        let read = match stream.read(&mut chunk) {
            Ok(read) => read,
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return Err(FrameError::Timeout);
            }
            Err(_) => return Err(FrameError::Io),
        };
        if read == 0 {
            return Err(FrameError::InvalidFraming);
        }

        let search_start = frame.len();
        frame.extend_from_slice(&chunk[..read]);
        if let Some(relative) = frame[search_start..]
            .iter()
            .position(|byte| *byte == b'\n')
        {
            let newline = search_start + relative;
            if newline > MAX_CONTROL_REQUEST_BYTES || newline + 1 != frame.len() {
                return Err(FrameError::InvalidFraming);
            }
            frame.truncate(newline);
            return Ok(frame);
        }
        if frame.len() > MAX_CONTROL_REQUEST_BYTES {
            return Err(FrameError::InvalidFraming);
        }
    }
}

fn write_response(
    stream: &mut UnixStream,
    body: &[u8],
    deadline: Instant,
) -> Result<(), ()> {
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .ok_or(())?;
    stream.set_write_timeout(Some(remaining)).map_err(|_| ())?;
    stream.write_all(body).map_err(|_| ())
}

fn shutdown_requested(local: &AtomicBool) -> bool {
    local.load(Ordering::SeqCst) || shutdown::signal_received()
}

fn reap_finished(handles: &mut Vec<JoinHandle<()>>) {
    let mut index = 0;
    while index < handles.len() {
        if handles[index].is_finished() {
            let handle = handles.swap_remove(index);
            let _ = handle.join();
        } else {
            index += 1;
        }
    }
}

fn remove_created_socket(
    socket_path: &Path,
    identity: Option<SocketIdentity>,
) -> Result<(), ServerError> {
    let metadata = match fs::symlink_metadata(socket_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(ServerError::new("control_socket_cleanup_failed")),
    };
    let file_type: FileType = metadata.file_type();
    let owned = file_type.is_socket()
        && metadata.uid() == sys::effective_uid()
        && identity.is_none_or(|identity| {
            metadata.dev() == identity.device && metadata.ino() == identity.inode
        });
    if !owned {
        return Ok(());
    }
    fs::remove_file(socket_path)
        .map_err(|_| ServerError::new("control_socket_cleanup_failed"))
}

struct ActiveConnectionGuard<'a>(&'a AtomicUsize);

impl Drop for ActiveConnectionGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

enum FrameError {
    InvalidFraming,
    Timeout,
    Io,
}
