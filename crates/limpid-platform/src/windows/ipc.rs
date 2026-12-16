use interprocess::{
    ConnectWaitMode, TryClone as _,
    os::windows::{
        named_pipe::{DuplexPipeStream, PipeListener, PipeListenerOptions, pipe_mode},
        security_descriptor::{
            AsSecurityDescriptorExt as _, BorrowedSecurityDescriptor, SecurityDescriptor,
        },
    },
};
use std::{
    collections::HashMap,
    io,
    os::windows::io::{AsHandle as _, AsRawHandle as _},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED,
        ERROR_PIPE_NOT_CONNECTED, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Security::{
        Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
            SDDL_REVISION_1, SE_KERNEL_OBJECT,
        },
        EqualSid, GetTokenInformation, IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSID,
        SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser, WinBuiltinAdministratorsSid,
        WinLocalSystemSid,
    },
    Storage::FileSystem::{
        CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
        PIPE_ACCESS_INBOUND, READ_CONTROL, ReadFile, WriteFile,
    },
    System::{
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_MESSAGE,
            PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
        },
        Threading::{
            CreateEventW, GetCurrentProcess, INFINITE, OpenProcessToken, WaitForSingleObject,
        },
    },
};

/// How long [`connect`] waits for a free instance when the pipe exists but
/// every instance is busy: a listener between two `accept`s.
const CONNECT_BUSY_WAIT: Duration = Duration::from_secs(2);

/// One end of a named pipe. Reads and writes honour the timeouts set with
/// [`set_read_timeout`] and [`set_write_timeout`]; one that runs out fails
/// with [`io::ErrorKind::TimedOut`].
#[derive(Debug)]
pub struct Stream {
    pipe: DuplexPipeStream<pipe_mode::Bytes>,
    /// Milliseconds; 0 means no limit.
    read_timeout: AtomicU32,
    write_timeout: AtomicU32,
}

impl Stream {
    fn new(pipe: DuplexPipeStream<pipe_mode::Bytes>) -> Self {
        Self {
            pipe,
            read_timeout: AtomicU32::new(0),
            write_timeout: AtomicU32::new(0),
        }
    }

    /// A second handle to the same end of the pipe, with the same timeouts.
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            pipe: self.pipe.try_clone()?,
            read_timeout: AtomicU32::new(self.read_timeout.load(Ordering::Relaxed)),
            write_timeout: AtomicU32::new(self.write_timeout.load(Ordering::Relaxed)),
        })
    }

    fn handle(&self) -> HANDLE {
        self.pipe.as_handle().as_raw_handle()
    }

    fn read_some(&self, buffer: &mut [u8]) -> io::Result<usize> {
        let handle = self.handle();
        let length = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
        let read = overlapped(handle, self.read_timeout.load(Ordering::Relaxed), |pending| {
            // SAFETY: `buffer` holds `length` bytes and outlives the
            // operation: `overlapped` returns only once it has ended.
            unsafe {
                ReadFile(
                    handle,
                    buffer.as_mut_ptr(),
                    length,
                    std::ptr::null_mut(),
                    pending,
                )
            }
        });
        match read {
            // The other end closed: the end of the stream, as on a socket.
            Err(error) if is_closed(&error) => Ok(0),
            other => other,
        }
    }

    fn write_some(&self, buffer: &[u8]) -> io::Result<usize> {
        let handle = self.handle();
        let length = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
        let written = overlapped(
            handle,
            self.write_timeout.load(Ordering::Relaxed),
            |pending| {
                // SAFETY: as in `read_some`.
                unsafe { WriteFile(handle, buffer.as_ptr(), length, std::ptr::null_mut(), pending) }
            },
        )?;
        // Tell `interprocess` there are bytes in flight, so that dropping the
        // stream waits for the other end to read them instead of discarding them.
        self.pipe.mark_dirty();
        Ok(written)
    }
}

fn is_closed(error: &io::Error) -> bool {
    let code = error.raw_os_error().map(|code| code as u32);
    code == Some(ERROR_BROKEN_PIPE) || code == Some(ERROR_PIPE_NOT_CONNECTED)
}

/// An event that is closed when dropped.
struct Event(HANDLE);

impl Event {
    fn new() -> io::Result<Self> {
        // SAFETY: an unnamed manual-reset event; the result is checked.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(event))
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: the handle is open and closed only here.
        unsafe { CloseHandle(self.0) };
    }
}

/// Wait for `event` for `timeout_ms` (0: without limit). The system's
/// clock ticks in steps of about 15 ms, so one wait can end a little early;
/// this waits again for what is left.
fn wait_for(event: &Event, timeout_ms: u32) -> u32 {
    if timeout_ms == 0 {
        // SAFETY: the event is open.
        return unsafe { WaitForSingleObject(event.0, INFINITE) };
    }
    let deadline = std::time::Instant::now() + Duration::from_millis(u64::from(timeout_ms));
    let mut wait = timeout_ms;
    loop {
        // SAFETY: the event is open.
        let waited = unsafe { WaitForSingleObject(event.0, wait) };
        if waited != WAIT_TIMEOUT {
            return waited;
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return waited;
        }
        wait = u32::try_from(left.as_millis()).unwrap_or(u32::MAX).max(1);
    }
}

/// Run one overlapped read or write on `handle` and wait for it, for at
/// most `timeout_ms` (0: without limit). `start` begins the operation with
/// the `OVERLAPPED` it is given. Returns the bytes moved. The operation has
/// ended, one way or another, when this returns.
fn overlapped(
    handle: HANDLE,
    timeout_ms: u32,
    start: impl FnOnce(*mut OVERLAPPED) -> i32,
) -> io::Result<usize> {
    let event = Event::new()?;
    // SAFETY: zero is a valid OVERLAPPED.
    let mut pending: OVERLAPPED = unsafe { std::mem::zeroed() };
    pending.hEvent = event.0;
    if start(&mut pending) == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
            return Err(error);
        }
    }
    let waited = wait_for(&event, timeout_ms);
    let timed_out = waited == WAIT_TIMEOUT;
    if !timed_out && waited != WAIT_OBJECT_0 {
        let error = io::Error::last_os_error();
        // SAFETY: `pending` is the operation started above. It must have
        // ended before `pending` goes away, so cancel it and wait below.
        unsafe { CancelIoEx(handle, &pending) };
        let mut moved = 0;
        unsafe { GetOverlappedResult(handle, &pending, &mut moved, 1) };
        return Err(error);
    }
    if timed_out {
        // SAFETY: as above.
        unsafe { CancelIoEx(handle, &pending) };
    }
    let mut moved = 0;
    // SAFETY: `pending` is the operation started above; waiting (the last
    // argument) is immediate unless it was just cancelled.
    let finished = unsafe { GetOverlappedResult(handle, &pending, &mut moved, 1) };
    if finished != 0 {
        // It may have completed just before the cancel: those bytes moved.
        return Ok(moved as usize);
    }
    if timed_out {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Err(io::Error::last_os_error())
}

impl io::Read for Stream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.read_some(buffer)
    }
}

impl io::Read for &Stream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.read_some(buffer)
    }
}

impl io::Write for Stream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.write_some(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl io::Write for &Stream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.write_some(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Listener {
    listener: PipeListener<pipe_mode::Bytes, pipe_mode::Bytes>,
}

pub struct Incoming<'a> {
    listener: &'a Listener,
}

impl std::fmt::Debug for Listener {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.listener.fmt(formatter)
    }
}

impl Listener {
    /// The next connection. The pipe's access list admits only this user
    /// (and the system and administrators), so there is no peer to check.
    pub fn accept(&self) -> io::Result<Stream> {
        self.listener.accept().map(Stream::new)
    }

    pub fn incoming(&self) -> Incoming<'_> {
        Incoming { listener: self }
    }
}

impl Iterator for Incoming<'_> {
    type Item = io::Result<Stream>;

    fn next(&mut self) -> Option<Self::Item> {
        Some(self.listener.accept())
    }
}

fn is_pipe(path: &Path) -> bool {
    path.to_string_lossy().starts_with(r"\\.\pipe\")
}

/// The pipe a socket path stands for: the path itself when it already
/// names a pipe, else `\\.\pipe\limpid-<hex of the path>`.
fn pipe_path(path: &Path) -> String {
    if is_pipe(path) {
        return path.to_string_lossy().into_owned();
    }
    let mut name = String::from(r"\\.\pipe\limpid-");
    for byte in path.to_string_lossy().bytes() {
        use std::fmt::Write as _;
        let _ = write!(name, "{byte:02x}");
    }
    name
}

/// Connect to the pipe `path` stands for. Fails at once when nothing
/// listens there; waits a short while when every instance is busy. The
/// pipe must belong to this user (or the system or an administrator):
/// anyone may create a pipe of any name, and a handoff must not go to a
/// stranger's.
pub fn connect(path: &Path) -> io::Result<Stream> {
    let name = pipe_path(path);
    let pipe = DuplexPipeStream::<pipe_mode::Bytes>::connect_by_path_with_wait_mode(
        Path::new(&name),
        ConnectWaitMode::Timeout(CONNECT_BUSY_WAIT),
    )?;
    let stream = Stream::new(pipe);
    if !owned_by_this_user(stream.handle())? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("the pipe at {} belongs to another user", path.display()),
        ));
    }
    Ok(stream)
}

/// Listen on the pipe `path` stands for. The pipe is created as the first
/// instance of its name, so this fails rather than join a pipe some other
/// process already made.
pub fn bind(path: &Path) -> io::Result<Listener> {
    let name = pipe_path(path);
    let listener = PipeListenerOptions::new()
        .path(Path::new(&name))
        .security_descriptor(Some(owner_only()?))
        .create_duplex::<pipe_mode::Bytes>()
        .map_err(|error| {
            if error.kind() != io::ErrorKind::PermissionDenied {
                return error;
            }
            // Access is denied when the name is taken (the first-instance
            // flag), whoever holds it.
            io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("already running at {}", path.display()),
            )
        })?;
    Ok(Listener { listener })
}

/// A security descriptor that admits only the owner, the system and the
/// administrators, as `interprocess` wants it.
fn owner_only() -> io::Result<SecurityDescriptor> {
    with_owner_only(|raw| {
        // SAFETY: `raw` is a valid descriptor for the length of the call.
        unsafe { BorrowedSecurityDescriptor::from_ptr(raw).to_owned_sd() }
    })?
}

/// Call `with` with a pointer to that descriptor, valid only for the call.
fn with_owner_only<T>(with: impl FnOnce(*mut std::ffi::c_void) -> T) -> io::Result<T> {
    let descriptor: Vec<u16> = "D:P(A;;GA;;;OW)(A;;GA;;;SY)(A;;GA;;;BA)\0"
        .encode_utf16()
        .collect();
    let mut raw = std::ptr::null_mut();
    // SAFETY: the string is NUL-terminated; `raw` receives a buffer that is
    // freed below.
    let converted = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            descriptor.as_ptr(),
            SDDL_REVISION_1,
            &mut raw,
            std::ptr::null_mut(),
        )
    };
    if converted == 0 {
        return Err(io::Error::last_os_error());
    }
    let result = with(raw);
    // SAFETY: allocated by the conversion above, freed once.
    unsafe { LocalFree(raw) };
    Ok(result)
}

/// Whether the kernel object behind `handle` is owned by the user this
/// process runs as, by the system, or by the administrators group (which
/// owns what an elevated process creates).
fn owned_by_this_user(handle: HANDLE) -> io::Result<bool> {
    let mut owner: PSID = std::ptr::null_mut();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: only the owner is asked for; `descriptor` receives the buffer
    // `owner` points into and is freed below.
    let status = unsafe {
        GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let trusted = (|| {
        // SAFETY: `owner` is a valid SID until `descriptor` is freed.
        let well_known = unsafe {
            IsWellKnownSid(owner, WinLocalSystemSid) != 0
                || IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0
        };
        if well_known {
            return Ok(true);
        }
        let user = token_user()?;
        // SAFETY: both SIDs are valid; `user` holds a TOKEN_USER.
        Ok(unsafe { EqualSid(owner, (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid) } != 0)
    })();
    // SAFETY: allocated by GetSecurityInfo, freed once.
    unsafe { LocalFree(descriptor) };
    trusted
}

/// The `TOKEN_USER` of this process, in a buffer aligned for it.
pub(super) fn token_user() -> io::Result<Vec<u64>> {
    // SAFETY: the pseudo-handle of this process is always valid.
    token_user_of(unsafe { GetCurrentProcess() })
}

/// The `TOKEN_USER` of the process behind `process` (opened with at least
/// `PROCESS_QUERY_LIMITED_INFORMATION`), in a buffer aligned for it.
pub(super) fn token_user_of(process: HANDLE) -> io::Result<Vec<u64>> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: `process` is open for querying; the token is closed below.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut needed = 0;
    // SAFETY: a size query: no buffer, so it fails and reports the size.
    unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8).max(1)];
    // SAFETY: the buffer holds at least `needed` bytes.
    let read = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            &mut needed,
        )
    };
    let error = io::Error::last_os_error();
    // SAFETY: opened above, closed once.
    unsafe { CloseHandle(token) };
    if read == 0 {
        return Err(error);
    }
    Ok(buffer)
}

/// The largest message a [`DatagramReceiver`] takes.
const DATAGRAM_LIMIT: usize = 64 * 1024;

/// How long a datagram may wait for room in the pipe before it is dropped.
const DATAGRAM_WRITE_WAIT_MS: u32 = 50;

/// A raw handle that is closed when dropped.
#[derive(Debug)]
struct Handle(HANDLE);

// SAFETY: a kernel handle may be used from any thread.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is open and closed only here.
        unsafe { CloseHandle(self.0) };
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Sends small messages, each whole or not at all, to listeners that may
/// not be there. Sending never waits long. On Windows a listener is a
/// message-mode named pipe; the sender connects to it once and writes each
/// message with one write, connecting again when the pipe has gone.
#[derive(Debug, Default)]
pub struct DatagramSender {
    pipes: Mutex<HashMap<PathBuf, Handle>>,
}

impl DatagramSender {
    pub fn new() -> io::Result<Self> {
        Ok(Self::default())
    }

    /// Send `bytes` as one message to the listener at `path`. Fails when
    /// nothing listens there, when the pipe is another user's, or when the
    /// listener has stopped reading.
    pub fn send_to(&self, bytes: &[u8], path: &Path) -> io::Result<()> {
        let mut pipes = self
            .pipes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !pipes.contains_key(path) {
            pipes.insert(path.to_path_buf(), open_for_messages(path)?);
        }
        let handle = pipes[path].0;
        let length = u32::try_from(bytes.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
        let written = overlapped(handle, DATAGRAM_WRITE_WAIT_MS, |pending| {
            // SAFETY: `bytes` outlives the operation: `overlapped` returns
            // only once it has ended.
            unsafe { WriteFile(handle, bytes.as_ptr(), length, std::ptr::null_mut(), pending) }
        });
        match written {
            Ok(count) if count == bytes.len() => Ok(()),
            Ok(_) => {
                pipes.remove(path);
                Err(io::ErrorKind::WriteZero.into())
            }
            Err(error) => {
                // Gone or stuck: connect afresh next time.
                pipes.remove(path);
                Err(error)
            }
        }
    }
}

/// Open the pipe `path` stands for, for writing, if it is this user's.
fn open_for_messages(path: &Path) -> io::Result<Handle> {
    let name = wide(&pipe_path(path));
    // SAFETY: the name is NUL-terminated; the result is checked.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE | READ_CONTROL,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let handle = Handle(handle);
    if !owned_by_this_user(handle.0)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("the pipe at {} belongs to another user", path.display()),
        ));
    }
    Ok(handle)
}

/// The listening end of a [`DatagramSender`]: a message-mode named pipe
/// that any number of senders may connect to. One thread waits for senders
/// and one more reads from each.
#[derive(Debug)]
pub struct DatagramReceiver {
    messages: mpsc::Receiver<Vec<u8>>,
    shared: Arc<ReceiverShared>,
    name: Vec<u16>,
}

#[derive(Debug, Default)]
struct ReceiverShared {
    stopping: AtomicBool,
    /// Every pipe instance a thread may be blocked on.
    instances: Mutex<Vec<Arc<Handle>>>,
}

impl DatagramReceiver {
    pub fn bind(path: &Path) -> io::Result<Self> {
        let name = wide(&pipe_path(path));
        let first = datagram_instance(&name, true).map_err(|error| {
            if error.kind() != io::ErrorKind::PermissionDenied {
                return error;
            }
            io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("already listening at {}", path.display()),
            )
        })?;
        let (sender, messages) = mpsc::channel();
        let shared = Arc::new(ReceiverShared::default());
        let (accept_name, accept_shared) = (name.clone(), shared.clone());
        std::thread::Builder::new()
            .name("limpid-datagrams".into())
            .spawn(move || accept_datagram_senders(first, &accept_name, &accept_shared, &sender))?;
        Ok(Self {
            messages,
            shared,
            name,
        })
    }

    /// The next message, waiting at most `timeout` for it
    /// ([`io::ErrorKind::TimedOut`] when none comes).
    pub fn recv_timeout(&self, timeout: Duration) -> io::Result<Vec<u8>> {
        self.messages.recv_timeout(timeout).map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => io::ErrorKind::TimedOut.into(),
            mpsc::RecvTimeoutError::Disconnected => io::ErrorKind::BrokenPipe.into(),
        })
    }
}

impl Drop for DatagramReceiver {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        let instances = self
            .shared
            .instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for instance in instances.iter() {
            // SAFETY: the handle is open while its `Arc` lives. This ends
            // the blocking call another thread has on it.
            unsafe { CancelIoEx(instance.0, std::ptr::null()) };
        }
        drop(instances);
        // The accepting thread may be between two calls: a connection wakes it.
        // SAFETY: the name is NUL-terminated; the handle, if any, is closed at once.
        unsafe {
            let wake = CreateFileW(
                self.name.as_ptr(),
                GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if wake != INVALID_HANDLE_VALUE {
                CloseHandle(wake);
            }
        }
    }
}

/// One instance of the message pipe `name`, for reading.
fn datagram_instance(name: &[u16], first: bool) -> io::Result<Handle> {
    let mut open_mode = PIPE_ACCESS_INBOUND;
    if first {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let created = with_owner_only(|descriptor| {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        // SAFETY: the name is NUL-terminated and `attributes` outlives the call.
        let handle = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                open_mode,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                0,
                DATAGRAM_LIMIT as u32,
                0,
                &attributes,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(handle)
    })?;
    Ok(Handle(created?))
}

/// Wait for senders, one pipe instance each, and start a reader for each.
fn accept_datagram_senders(
    first: Handle,
    name: &[u16],
    shared: &Arc<ReceiverShared>,
    messages: &mpsc::Sender<Vec<u8>>,
) {
    let mut next = Some(first);
    while let Some(instance) = next.take() {
        let instance = Arc::new(instance);
        {
            let mut instances = shared
                .instances
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if shared.stopping.load(Ordering::SeqCst) {
                return;
            }
            instances.push(instance.clone());
        }
        // SAFETY: the handle is open; a blocking wait for a client.
        let connected = unsafe { ConnectNamedPipe(instance.0, std::ptr::null_mut()) } != 0
            || io::Error::last_os_error().raw_os_error() == Some(ERROR_PIPE_CONNECTED as i32);
        if shared.stopping.load(Ordering::SeqCst) {
            return;
        }
        // Make the next instance before reading, so the name never goes away.
        next = datagram_instance(name, false).ok();
        if !connected {
            forget_instance(shared, &instance);
            continue;
        }
        let (reader_shared, reader_messages) = (shared.clone(), messages.clone());
        let spawned = std::thread::Builder::new()
            .name("limpid-datagram-reader".into())
            .spawn(move || {
                read_datagrams(&instance, &reader_messages);
                forget_instance(&reader_shared, &instance);
            });
        if spawned.is_err() {
            return;
        }
    }
}

fn forget_instance(shared: &ReceiverShared, instance: &Arc<Handle>) {
    shared
        .instances
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .retain(|kept| !Arc::ptr_eq(kept, instance));
}

/// Pass on each message one sender writes, until it goes away.
fn read_datagrams(instance: &Handle, messages: &mpsc::Sender<Vec<u8>>) {
    let mut buffer = vec![0u8; DATAGRAM_LIMIT];
    loop {
        let mut length = 0;
        // SAFETY: the buffer holds DATAGRAM_LIMIT bytes; a blocking read.
        let read = unsafe {
            ReadFile(
                instance.0,
                buffer.as_mut_ptr(),
                DATAGRAM_LIMIT as u32,
                &mut length,
                std::ptr::null_mut(),
            )
        };
        if read == 0 {
            // The sender closed, the receiver is going, or the message was
            // larger than any we take.
            return;
        }
        if messages.send(buffer[..length as usize].to_vec()).is_err() {
            return;
        }
    }
}

/// How long a read may wait for data; `None` for as long as it takes.
pub fn set_read_timeout(stream: &Stream, timeout: Option<Duration>) -> io::Result<()> {
    stream.read_timeout.store(millis(timeout)?, Ordering::Relaxed);
    Ok(())
}

/// How long a write may wait for room in the pipe; `None` for as long as it takes.
pub fn set_write_timeout(stream: &Stream, timeout: Option<Duration>) -> io::Result<()> {
    stream
        .write_timeout
        .store(millis(timeout)?, Ordering::Relaxed);
    Ok(())
}

/// A timeout in whole milliseconds, at least one; 0 for none. A zero
/// timeout is an error, as it is for a socket.
fn millis(timeout: Option<Duration>) -> io::Result<u32> {
    let Some(timeout) = timeout else {
        return Ok(0);
    };
    if timeout.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot set a zero timeout",
        ));
    }
    // INFINITE is u32::MAX: stay below it.
    Ok(u32::try_from(timeout.as_millis())
        .unwrap_or(u32::MAX - 1)
        .clamp(1, u32::MAX - 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read as _, Write as _},
        time::Instant,
    };

    fn pipe(name: &str) -> std::path::PathBuf {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        std::path::PathBuf::from(format!(
            r"\\.\pipe\limpid-test-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn pair(name: &str) -> (Stream, Stream, Listener) {
        let path = pipe(name);
        let listener = bind(&path).unwrap();
        let client = connect(&path).unwrap();
        let server = listener.accept().unwrap();
        (client, server, listener)
    }

    #[test]
    fn should_keep_a_pipe_name_and_encode_a_path() {
        assert_eq!(
            pipe_path(Path::new(r"\\.\pipe\limpid-agent")),
            r"\\.\pipe\limpid-agent"
        );
        assert!(pipe_path(Path::new(r"C:\Temp\limpid.sock")).starts_with(r"\\.\pipe\limpid-"));
    }

    #[test]
    fn should_give_different_pipes_to_paths_that_differ_only_in_unicode_or_spaces() {
        let names: Vec<String> = [
            r"C:\Users\Zoë\limpid.sock",
            r"C:\Users\Zoe\limpid.sock",
            r"C:\Users\Zoe \limpid.sock",
            r"\\server\share\limpid.sock",
        ]
        .iter()
        .map(|path| pipe_path(Path::new(path)))
        .collect();
        for (index, name) in names.iter().enumerate() {
            assert!(name.is_ascii());
            assert!(!names[index + 1..].contains(name));
        }
    }

    #[test]
    fn should_carry_bytes_both_ways() {
        let (mut client, mut server, _listener) = pair("echo");
        client.write_all(b"ping").unwrap();
        let mut buffer = [0; 4];
        server.read_exact(&mut buffer).unwrap();
        assert_eq!(&buffer, b"ping");
        server.write_all(b"pong").unwrap();
        client.read_exact(&mut buffer).unwrap();
        assert_eq!(&buffer, b"pong");
    }

    #[test]
    fn should_read_what_was_written_when_the_writer_has_gone() {
        let (mut client, mut server, _listener) = pair("late");
        server.write_all(b"last words").unwrap();
        drop(server);
        let mut text = String::new();
        client.read_to_string(&mut text).unwrap();
        assert_eq!(text, "last words");
    }

    #[test]
    fn should_time_out_a_read_when_the_peer_sends_nothing() {
        let (mut client, _server, _listener) = pair("read-timeout");
        set_read_timeout(&client, Some(Duration::from_millis(100))).unwrap();
        let started = Instant::now();
        let error = client.read(&mut [0; 8]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn should_still_carry_bytes_after_a_read_timed_out() {
        let (mut client, mut server, _listener) = pair("after-timeout");
        set_read_timeout(&client, Some(Duration::from_millis(50))).unwrap();
        assert!(client.read(&mut [0; 8]).is_err());
        server.write_all(b"late").unwrap();
        let mut buffer = [0; 4];
        client.read_exact(&mut buffer).unwrap();
        assert_eq!(&buffer, b"late");
    }

    #[test]
    fn should_time_out_a_write_when_the_peer_stops_reading() {
        let (mut client, _server, _listener) = pair("write-timeout");
        set_write_timeout(&client, Some(Duration::from_millis(100))).unwrap();
        let chunk = vec![0u8; 1 << 20];
        let started = Instant::now();
        let error = loop {
            match client.write(&chunk) {
                Ok(_) => assert!(started.elapsed() < Duration::from_secs(20)),
                Err(error) => break error,
            }
        };
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn should_wait_without_limit_when_the_timeout_is_cleared() {
        let (mut client, mut server, _listener) = pair("cleared");
        set_read_timeout(&client, Some(Duration::from_millis(50))).unwrap();
        set_read_timeout(&client, None).unwrap();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            server.write_all(b"x").unwrap();
            server
        });
        let mut buffer = [0; 1];
        client.read_exact(&mut buffer).unwrap();
        assert_eq!(&buffer, b"x");
        writer.join().unwrap();
    }

    #[test]
    fn should_refuse_a_zero_timeout() {
        let (client, _server, _listener) = pair("zero");
        let error = set_read_timeout(&client, Some(Duration::ZERO)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn should_report_the_end_of_the_stream_when_the_peer_closes() {
        let (mut client, server, _listener) = pair("eof");
        drop(server);
        assert_eq!(client.read(&mut [0; 8]).unwrap(), 0);
    }

    #[test]
    fn should_fail_at_once_when_nothing_listens() {
        let started = Instant::now();
        let error = connect(&pipe("nobody")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(started.elapsed() < CONNECT_BUSY_WAIT);
    }

    #[test]
    fn should_refuse_a_second_listener_when_the_name_is_taken() {
        let path = pipe("taken");
        let _first = bind(&path).unwrap();
        let error = bind(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
    }

    #[test]
    fn should_listen_again_when_the_first_listener_has_gone() {
        let path = pipe("again");
        drop(bind(&path).unwrap());
        bind(&path).unwrap();
    }

    #[test]
    fn should_wait_for_a_free_instance_when_the_pipe_is_busy() {
        // The listener makes its next instance only in `accept`, so a
        // client that arrives while the first connection is being accepted
        // finds every instance busy.
        let path = pipe("busy");
        let listener = bind(&path).unwrap();
        let first = connect(&path).unwrap();
        let second = {
            let path = path.clone();
            std::thread::spawn(move || connect(&path))
        };
        std::thread::sleep(Duration::from_millis(300));
        let _served_first = listener.accept().unwrap();
        let _served_second = listener.accept().unwrap();
        second.join().unwrap().unwrap();
        drop(first);
    }

    #[test]
    fn should_deliver_each_message_whole_when_a_receiver_listens() {
        let path = pipe("datagram");
        let receiver = DatagramReceiver::bind(&path).unwrap();
        let sender = DatagramSender::new().unwrap();
        sender.send_to(b"one", &path).unwrap();
        sender.send_to(b"two", &path).unwrap();
        sender.send_to(&[7; 2048], &path).unwrap();
        let wait = Duration::from_secs(5);
        assert_eq!(receiver.recv_timeout(wait).unwrap(), b"one");
        assert_eq!(receiver.recv_timeout(wait).unwrap(), b"two");
        assert_eq!(receiver.recv_timeout(wait).unwrap(), vec![7; 2048]);
        let error = receiver.recv_timeout(Duration::from_millis(50)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn should_hear_several_senders_when_they_send_at_once() {
        let path = pipe("datagram-many");
        let receiver = DatagramReceiver::bind(&path).unwrap();
        let senders: Vec<_> = (0..4u8)
            .map(|id| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let sender = DatagramSender::new().unwrap();
                    // A listener between two senders is busy for a moment.
                    let started = Instant::now();
                    while sender.send_to(&[id], &path).is_err() {
                        assert!(started.elapsed() < Duration::from_secs(5));
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    sender.send_to(&[id, id], &path).unwrap();
                    sender
                })
            })
            .collect();
        let mut heard = Vec::new();
        for _ in 0..8 {
            heard.push(receiver.recv_timeout(Duration::from_secs(5)).unwrap());
        }
        heard.sort();
        let expected: Vec<Vec<u8>> = (0..4u8).flat_map(|id| [vec![id], vec![id, id]]).collect();
        assert_eq!(heard, expected);
        for sender in senders {
            sender.join().unwrap();
        }
    }

    #[test]
    fn should_fail_without_waiting_when_nothing_listens() {
        let sender = DatagramSender::new().unwrap();
        let started = Instant::now();
        let error = sender.send_to(b"x", &pipe("datagram-missing")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn should_reach_a_new_receiver_when_the_old_one_has_gone() {
        let path = pipe("datagram-again");
        let sender = DatagramSender::new().unwrap();
        let first = DatagramReceiver::bind(&path).unwrap();
        sender.send_to(b"a", &path).unwrap();
        assert_eq!(first.recv_timeout(Duration::from_secs(5)).unwrap(), b"a");
        drop(first);
        // The name is free once the old receiver's threads have let go.
        let started = Instant::now();
        let second = loop {
            match DatagramReceiver::bind(&path) {
                Ok(receiver) => break receiver,
                Err(_) => {
                    // Writing to the dead pipe makes the sender let go of it.
                    let _ = sender.send_to(b"lost", &path);
                    assert!(started.elapsed() < Duration::from_secs(5));
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        };
        let started = Instant::now();
        while sender.send_to(b"b", &path).is_err() {
            assert!(started.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(second.recv_timeout(Duration::from_secs(5)).unwrap(), b"b");
    }

    #[test]
    fn should_refuse_a_second_receiver_when_the_name_is_taken() {
        let path = pipe("datagram-taken");
        let _first = DatagramReceiver::bind(&path).unwrap();
        let error = DatagramReceiver::bind(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
    }

    #[test]
    fn should_trust_a_pipe_this_process_made() {
        let (client, server, _listener) = pair("owner");
        assert!(owned_by_this_user(client.handle()).unwrap());
        assert!(owned_by_this_user(server.handle()).unwrap());
    }

    #[test]
    fn should_share_the_pipe_and_timeouts_when_cloned() {
        let (client, mut server, _listener) = pair("clone");
        set_read_timeout(&client, Some(Duration::from_millis(80))).unwrap();
        let mut twin = client.try_clone().unwrap();
        assert_eq!(
            twin.read(&mut [0; 1]).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        server.write_all(b"z").unwrap();
        let mut buffer = [0; 1];
        twin.read_exact(&mut buffer).unwrap();
        assert_eq!(&buffer, b"z");
    }
}
