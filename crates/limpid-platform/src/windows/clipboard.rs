use std::{
    io,
    process::Command,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::{
    DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable,
        OpenClipboard, SetClipboardData,
    },
    Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
};

const CF_UNICODETEXT: u32 = 13;

pub(crate) fn native_copy(text: &str) -> Result<(), String> {
    let mut text: Vec<u16> = text.encode_utf16().collect();
    text.push(0);
    let bytes = text.len() * size_of::<u16>();
    let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) };
    if handle.is_null() {
        return Err(format!("GlobalAlloc: {}", io::Error::last_os_error()));
    }
    let pointer = unsafe { GlobalLock(handle) };
    if pointer.is_null() {
        let error = io::Error::last_os_error();
        unsafe { windows_sys::Win32::Foundation::GlobalFree(handle) };
        return Err(format!("GlobalLock: {error}"));
    }
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), pointer.cast::<u16>(), text.len());
        GlobalUnlock(handle);
    }
    let _clipboard = Clipboard::open()?;
    if unsafe { EmptyClipboard() } == 0 {
        let error = io::Error::last_os_error();
        unsafe { windows_sys::Win32::Foundation::GlobalFree(handle) };
        return Err(format!("EmptyClipboard: {error}"));
    }
    if unsafe { SetClipboardData(CF_UNICODETEXT, handle) }.is_null() {
        let error = io::Error::last_os_error();
        unsafe { windows_sys::Win32::Foundation::GlobalFree(handle) };
        return Err(format!("SetClipboardData: {error}"));
    }
    Ok(())
}

/// Run a configured clipboard command with `text` on stdin.
pub(crate) fn pipe_into(mut command: Command, text: &str) -> Result<(), String> {
    use std::io::Write;
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| format!("{program}: {error}"))?;
    let written = child
        .stdin
        .take()
        .ok_or_else(|| format!("{program}: no stdin"))?
        .write_all(text.as_bytes());
    // A command that exits without reading closes the pipe; its exit status
    // and stderr explain why better than the broken pipe does.
    if let Err(error) = written
        && error.kind() != std::io::ErrorKind::BrokenPipe
    {
        return Err(format!("{program}: {error}"));
    }
    let status = child
        .wait()
        .map_err(|error| format!("{program}: {error}"))?;
    if !status.success() {
        return Err(format!("{program}: {status}"));
    }
    Ok(())
}

pub(crate) fn native_read() -> Result<String, String> {
    let _clipboard = Clipboard::open()?;
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) } == 0 {
        return Ok(String::new());
    }
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
    if handle.is_null() {
        return Err(format!("GetClipboardData: {}", io::Error::last_os_error()));
    }
    let pointer = unsafe { GlobalLock(handle) };
    if pointer.is_null() {
        return Err(format!("GlobalLock: {}", io::Error::last_os_error()));
    }
    let mut length = 0;
    unsafe {
        while *pointer.cast::<u16>().add(length) != 0 {
            length += 1;
        }
    }
    let text = unsafe { std::slice::from_raw_parts(pointer.cast::<u16>(), length) };
    let text = String::from_utf16_lossy(text);
    unsafe { GlobalUnlock(handle) };
    Ok(text)
}

struct Clipboard;

impl Clipboard {
    fn open() -> Result<Self, String> {
        let started = Instant::now();
        loop {
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return Ok(Self);
            }
            let error = io::Error::last_os_error();
            if started.elapsed() >= crate::clipboard::CLIPBOARD_TIMEOUT {
                return Err(format!("OpenClipboard: {error}"));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe { CloseClipboard() };
    }
}
