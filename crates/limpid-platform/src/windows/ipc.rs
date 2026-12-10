use interprocess::{
    ConnectWaitMode,
    local_socket::{GenericFilePath, GenericNamespaced, Name, ToFsName as _, ToNsName as _},
    os::windows::{
        named_pipe::{PipeListener, PipeListenerOptions, pipe_mode},
        security_descriptor::{
            AsSecurityDescriptorExt as _, BorrowedSecurityDescriptor, SecurityDescriptor,
        },
    },
};
use std::{io, path::Path, time::Duration};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    },
};

pub type Stream = interprocess::os::windows::named_pipe::DuplexPipeStream<pipe_mode::Bytes>;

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
    pub fn accept(&self) -> io::Result<Stream> {
        self.listener.accept()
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

pub fn address(path: &Path) -> io::Result<Name<'static>> {
    if is_pipe(path) {
        return path.to_path_buf().to_fs_name::<GenericFilePath>();
    }
    let mut name = String::from("limpid-");
    for byte in path.to_string_lossy().bytes() {
        use std::fmt::Write as _;
        let _ = write!(name, "{byte:02x}");
    }
    name.to_ns_name::<GenericNamespaced>()
}

fn is_pipe(path: &Path) -> bool {
    path.to_string_lossy().starts_with(r"\\.\pipe\")
}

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

pub fn connect(path: &Path) -> io::Result<Stream> {
    let name = pipe_path(path);
    Stream::connect_by_path_with_wait_mode(
        Path::new(&name),
        ConnectWaitMode::Timeout(Duration::ZERO),
    )
}

pub fn bind(path: &Path) -> io::Result<Listener> {
    if connect(path).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            format!("already running at {}", path.display()),
        ));
    }
    let name = pipe_path(path);
    let listener = PipeListenerOptions::new()
        .path(Path::new(&name))
        .security_descriptor(Some(owner_only()?))
        .create_duplex::<pipe_mode::Bytes>()?;
    Ok(Listener { listener })
}

fn owner_only() -> io::Result<SecurityDescriptor> {
    let descriptor: Vec<u16> = "D:P(A;;GA;;;OW)(A;;GA;;;SY)(A;;GA;;;BA)\0"
        .encode_utf16()
        .collect();
    let mut raw = std::ptr::null_mut();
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
    let owned = unsafe { BorrowedSecurityDescriptor::from_ptr(raw).to_owned_sd() };
    unsafe { LocalFree(raw) };
    owned
}

pub fn set_read_timeout(_stream: &Stream, _timeout: Option<Duration>) -> io::Result<()> {
    Ok(())
}

pub fn set_write_timeout(_stream: &Stream, _timeout: Option<Duration>) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_keep_a_pipe_name_and_encode_a_path() {
        assert_eq!(
            pipe_path(Path::new(r"\\.\pipe\limpid-agent")),
            r"\\.\pipe\limpid-agent"
        );
        assert!(pipe_path(Path::new(r"C:\Temp\limpid.sock")).starts_with(r"\\.\pipe\limpid-"));
    }
}
