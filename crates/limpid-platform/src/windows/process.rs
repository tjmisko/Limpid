use std::{
    ffi::OsStr,
    io,
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Child, ChildStderr, ChildStdout, Command, ExitStatus},
    sync::{Mutex, Once},
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, LRESULT, WPARAM},
    System::{
        Console::{CTRL_C_EVENT, SetConsoleCtrlHandler},
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
            Thread32Next,
        },
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject, TerminateJobObject,
        },
        LibraryLoader::GetModuleHandleW,
        Threading::{CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME},
    },
    UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, RegisterClassW,
        TranslateMessage, WM_ENDSESSION, WM_QUERYENDSESSION, WNDCLASSW,
    },
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A command for a child whose stdio is piped or null. On Windows it gets
/// no console window: the viewer is a GUI-subsystem program, so each console
/// child would otherwise flash a window. A child that should write to the
/// caller's console must not come from here.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

/// A Job Object that ends every process in it when its last handle closes.
#[derive(Debug)]
struct Job(HANDLE);

// SAFETY: a job handle is a kernel object reference; any thread may use it.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl Job {
    fn new() -> io::Result<Self> {
        // SAFETY: no attributes and no name; the result is checked.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = Self(handle);
        // SAFETY: zero is a valid value for every field of this plain struct.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the pointer and the size describe `limits`, which outlives the call.
        let set = unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if set == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    fn assign(&self, child: &Child) -> io::Result<()> {
        // SAFETY: both handles are open: the job is ours, the process is `child`'s.
        let assigned = unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle()) };
        if assigned == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn terminate(&self) {
        // SAFETY: the handle is open; ending an empty job is harmless.
        unsafe { TerminateJobObject(self.0, 1) };
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: the handle is open and closed only here.
        unsafe { CloseHandle(self.0) };
    }
}

/// A child started detached, with everything it starts, held in a Job
/// Object. [`Group::spawn`] is the only way to make one. Unlike on Unix,
/// dropping a `Group` ends what is left of it: the job closes with its last
/// handle, and so it also ends when this process dies.
#[derive(Debug)]
pub struct Group {
    child: Child,
    job: Job,
}

impl Group {
    /// Start `command` detached, in a process group and a job of its own
    /// (the flags of [`crate::launch::detached`]). Set its arguments and
    /// stdio first.
    ///
    /// The child starts suspended and runs only once it is in the job, so
    /// nothing it starts can escape.
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let job = Job::new()?;
        command.creation_flags(crate::launch::DETACHED_FLAGS | CREATE_SUSPENDED);
        let mut child = command.spawn()?;
        if let Err(error) = job.assign(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        if let Err(error) = resume(child.id()) {
            job.terminate();
            let _ = child.wait();
            return Err(error);
        }
        Ok(Self { child, job })
    }

    /// The child's piped stderr, once.
    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    /// The child's piped stdout, once.
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    /// Kill the child and its descendants, then reap the child.
    pub fn kill(&mut self) {
        self.job.terminate();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Resume the threads of process `pid`, which was created suspended and so
/// has only its main thread. `std` keeps that thread's handle to itself, so
/// the thread is found in a snapshot of the system's threads.
fn resume(pid: u32) -> io::Result<()> {
    // SAFETY: the snapshot handle is checked, and closed before returning.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: zero is a valid THREADENTRY32 once its size is set.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    let mut resumed = Err(io::Error::new(
        io::ErrorKind::NotFound,
        "the new process has no thread to resume",
    ));
    // SAFETY: `entry` is sized as the calls require.
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            resumed = resume_thread(entry.th32ThreadID);
            if resumed.is_err() {
                break;
            }
        }
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    // SAFETY: opened above, closed once.
    unsafe { CloseHandle(snapshot) };
    resumed
}

fn resume_thread(thread_id: u32) -> io::Result<()> {
    // SAFETY: the handle is checked, used once, and closed.
    unsafe {
        let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, thread_id);
        if thread.is_null() {
            return Err(io::Error::last_os_error());
        }
        let count = ResumeThread(thread);
        let error = io::Error::last_os_error();
        CloseHandle(thread);
        if count == u32::MAX {
            return Err(error);
        }
    }
    Ok(())
}

type Notify = Box<dyn FnMut() -> bool + Send>;

/// The callbacks [`on_shutdown`] registered. One that returns `false` is dropped.
static LISTENERS: Mutex<Vec<Notify>> = Mutex::new(Vec::new());

/// How long a closing console or an ending session waits after the
/// listeners were told, so the program can save before Windows ends it.
/// Windows allows about five seconds for both.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(4);

/// Tell every listener. Returns whether any is still listening.
fn notify_listeners() -> bool {
    let mut listeners = LISTENERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    listeners.retain_mut(|notify| notify());
    !listeners.is_empty()
}

/// Ctrl-C, Ctrl-Break, a closing console, logoff and shutdown, for a
/// process that has a console.
unsafe extern "system" fn console_handler(event: u32) -> i32 {
    if !notify_listeners() {
        // Nobody listens any more: let the default handler end the process.
        return 0;
    }
    if event != CTRL_C_EVENT {
        // Windows ends the process when this returns (Ctrl-Break aside,
        // where the wait is harmless): give the listeners time to save.
        std::thread::sleep(SHUTDOWN_GRACE);
    }
    1
}

/// The class of the hidden window that hears the session end.
const SESSION_WINDOW_CLASS: &str = "limpid-session-end";

unsafe extern "system" fn session_window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        // Never veto logoff or shutdown.
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION if wparam != 0 => {
            // The session is ending: Windows may end the process as soon as
            // this returns.
            if notify_listeners() {
                std::thread::sleep(SHUTDOWN_GRACE);
            }
            0
        }
        // SAFETY: the arguments are passed on unchanged.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A hidden top-level window with a message loop of its own. A GUI program
/// has no console, so logoff and shutdown reach it only as window messages,
/// and a message-only window does not get them.
fn session_window_thread() {
    let class = wide(SESSION_WINDOW_CLASS);
    // SAFETY: plain Win32 window setup; every pointer outlives its call, and
    // the window belongs to this thread, which pumps its messages below.
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let mut definition: WNDCLASSW = std::mem::zeroed();
        definition.lpfnWndProc = Some(session_window_proc);
        definition.hInstance = instance;
        definition.lpszClassName = class.as_ptr();
        if RegisterClassW(&definition) == 0 {
            return;
        }
        let window = CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        if window.is_null() {
            return;
        }
        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

/// Call `notify` each time the process is asked to stop, until it returns
/// `false`: Ctrl-C, Ctrl-Break or a closing console when the process has
/// one, and the end of the session (logoff, shutdown) either way. For the
/// events that end the process, Windows is held off for a few seconds after
/// `notify` so the program can save.
pub fn on_shutdown(notify: impl FnMut() -> bool + Send + 'static) -> io::Result<()> {
    LISTENERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(Box::new(notify));
    static HOOKS: Once = Once::new();
    let mut hooked = Ok(());
    HOOKS.call_once(|| {
        // SAFETY: the handler is a plain function that lives for the program.
        if unsafe { SetConsoleCtrlHandler(Some(console_handler), 1) } == 0 {
            hooked = Err(io::Error::last_os_error());
        }
        let spawned = std::thread::Builder::new()
            .name("limpid-session-end".into())
            .spawn(session_window_thread);
        if let Err(error) = spawned {
            hooked = Err(error);
        }
    });
    hooked
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        process::Stdio,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Instant,
    };
    use windows_sys::Win32::{
        Foundation::WAIT_TIMEOUT,
        System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
        UI::WindowsAndMessaging::{FindWindowW, SendMessageW},
    };

    /// Whether process `pid` is still running.
    fn alive(pid: u32) -> bool {
        // SAFETY: the handle is checked, used for one wait, and closed.
        unsafe {
            let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if handle.is_null() {
                return false;
            }
            let running = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
            CloseHandle(handle);
            running
        }
    }

    fn wait_until_gone(pid: u32) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while alive(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        !alive(pid)
    }

    /// A PowerShell child that starts a grandchild, prints its pid, and waits.
    fn parent_with_grandchild() -> (Group, u32) {
        let script = "$p = Start-Process -PassThru -WindowStyle Hidden ping -ArgumentList '-n','60','127.0.0.1'; \
                      Write-Output $p.Id; Start-Sleep 60";
        let mut group = Group::spawn(
            command("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", script])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null()),
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(group.take_stdout().unwrap())
            .read_line(&mut line)
            .unwrap();
        let grandchild: u32 = line.trim().parse().unwrap();
        (group, grandchild)
    }

    #[test]
    fn should_kill_the_children_of_a_group_when_it_is_killed() {
        let (mut group, grandchild) = parent_with_grandchild();
        assert!(alive(grandchild));
        assert!(group.try_wait().unwrap().is_none());
        group.kill();
        assert!(group.try_wait().unwrap().is_some());
        assert!(
            wait_until_gone(grandchild),
            "the grandchild outlived its group"
        );
    }

    #[test]
    fn should_end_the_children_of_a_group_when_it_is_dropped() {
        let (group, grandchild) = parent_with_grandchild();
        let child = group.id();
        assert!(alive(grandchild));
        drop(group);
        assert!(wait_until_gone(child), "the child outlived its group");
        assert!(
            wait_until_gone(grandchild),
            "the grandchild outlived its group"
        );
    }

    #[test]
    fn should_report_the_exit_status_when_the_child_ends_by_itself() {
        let mut group = Group::spawn(
            command("cmd")
                .args(["/C", "exit 3"])
                .stdin(Stdio::null())
                .stdout(Stdio::null()),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = group.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "the child never ended");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.code(), Some(3));
        // Killing a group that is already gone is harmless.
        group.kill();
    }

    #[test]
    fn should_fail_when_the_program_does_not_exist() {
        let error = Group::spawn(&mut command("limpid-no-such-program")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn should_tell_listeners_until_they_decline_when_the_session_ends() {
        let _guard = crate::os::serial();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        // Stays for its first call, declines on its second.
        on_shutdown(move || counter.fetch_add(1, Ordering::SeqCst) == 0).unwrap();
        let class = wide(SESSION_WINDOW_CLASS);
        let deadline = Instant::now() + Duration::from_secs(10);
        let window = loop {
            // SAFETY: both strings are NUL-terminated and outlive the call.
            let window = unsafe { FindWindowW(class.as_ptr(), class.as_ptr()) };
            if !window.is_null() {
                break window;
            }
            assert!(Instant::now() < deadline, "no session window appeared");
            std::thread::sleep(Duration::from_millis(20));
        };
        // SAFETY: the window lives as long as the program; SendMessageW
        // blocks until its thread has handled the message.
        unsafe {
            assert_eq!(SendMessageW(window, WM_QUERYENDSESSION, 0, 0), 1);
            // A cancelled session end (wParam 0) tells nobody.
            SendMessageW(window, WM_ENDSESSION, 0, 0);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let started = Instant::now();
        unsafe { SendMessageW(window, WM_ENDSESSION, 1, 0) };
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(
            started.elapsed() >= SHUTDOWN_GRACE,
            "no time was left to save"
        );
        // The listener declines on its second call, so nothing waits.
        let started = Instant::now();
        unsafe { SendMessageW(window, WM_ENDSESSION, 1, 0) };
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(started.elapsed() < SHUTDOWN_GRACE);
        unsafe { SendMessageW(window, WM_ENDSESSION, 1, 0) };
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
