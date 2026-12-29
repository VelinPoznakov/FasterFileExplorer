//! Starts the helper with as few rights as possible.
use super::Spec;
use super::protocol::{self, EXIT_IDLE};
use crate::images::Image;
use crossbeam_channel::{Receiver, RecvTimeoutError, bounded};
use std::ffi::{OsString, c_void};
use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation,
    WAIT_OBJECT_0,
};
use windows::Win32::Security::{
    CreateRestrictedToken, CreateWellKnownSid, DISABLE_MAX_PRIVILEGE, PSID, SECURITY_MAX_SID_SIZE,
    SID_AND_ATTRIBUTES, SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY,
    TOKEN_DUPLICATE, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel, WELL_KNOWN_SID_TYPE,
    WinBuiltinAdministratorsSid, WinLowLabelSid,
};
use windows::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOB_OBJECT_UILIMIT,
    JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOBOBJECTINFOCLASS,
    JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation, SetInformationJobObject,
    TerminateJobObject,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::SystemServices::SE_GROUP_INTEGRITY;
use windows::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT,
    CreateProcessAsUserW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetCurrentProcess, GetExitCodeProcess, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcessToken, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_JOB_LIST, PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, PROCESS_INFORMATION,
    STARTF_FORCEOFFFEEDBACK, STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows::core::{HSTRING, PCWSTR, PWSTR, Result};

/// Memory the helper may use, far below what would disturb other programs.
const MEMORY: usize = 512 << 20;
/// Starting may take a while when a virus scanner looks at the program first.
const START: Duration = Duration::from_secs(10);

/// What came back for a request.
pub enum Answer {
    /// Also when there is no picture in the file.
    Done(Option<Image>),
    /// It had just ended because there was nothing to do: ask a new one.
    WasIdle,
    /// Crashed, hung, or answered nonsense.
    Failed,
    /// The caller has lost interest.
    Stopped,
}

/// A running helper. It ends when this is dropped, and with this process, however that ends.
pub struct Helper {
    process: OwnedHandle,
    job: OwnedHandle,
    requests: File,
    replies: Receiver<io::Result<(u32, Option<Image>)>>,
    next: u32,
}

fn raw(handle: &impl AsRawHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

/// # Safety
/// `handle` must be valid and owned by nobody else.
unsafe fn owned(handle: HANDLE) -> OwnedHandle {
    // SAFETY: per contract.
    unsafe { OwnedHandle::from_raw_handle(handle.0) }
}

impl Helper {
    /// `None` also when `stopped`.
    pub fn start(stopped: &dyn Fn() -> bool) -> Option<Self> {
        let nonce = nonce();
        let (child_requests, requests) = pipe(true).ok()?;
        let (replies, child_replies) = pipe(false).ok()?;
        let spec = Spec {
            nonce,
            requests: child_requests.as_raw_handle() as u64,
            replies: child_replies.as_raw_handle() as u64,
        };
        let job = job().ok()?;
        let process = spawn(&job, &spec, [raw(&child_requests), raw(&child_replies)]).ok()?;
        drop((child_requests, child_replies));

        let (tx, rx) = bounded(1);
        let mut replies = File::from(replies);
        std::thread::Builder::new()
            .name("fx-helper".into())
            .spawn(move || {
                // Told apart from replies by its number, which no request has.
                let greeted = protocol::check_greeting(&mut replies, nonce).map(|()| (0, None));
                let mut go_on = greeted.is_ok();
                if tx.send(greeted).is_err() {
                    return;
                }
                // Ends when the helper does, as the pipe breaks then.
                while go_on {
                    let reply = protocol::receive_reply(&mut replies);
                    go_on = reply.is_ok();
                    if tx.send(reply).is_err() {
                        return;
                    }
                }
            })
            .ok()?;
        let mut helper = Self {
            process,
            job,
            requests: requests.into(),
            replies: rx,
            next: 1,
        };
        match helper.wait(0, START, stopped) {
            Answer::Done(None) => Some(helper),
            _ => None,
        }
    }

    pub fn has_ended(&self) -> bool {
        // SAFETY: valid handle.
        unsafe { WaitForSingleObject(raw(&self.process), 0) == WAIT_OBJECT_0 }
    }

    pub fn ask(
        &mut self,
        kind: protocol::Kind,
        file: &File,
        px: u32,
        limit: Duration,
        stopped: &dyn Fn() -> bool,
    ) -> Answer {
        let mut handle = HANDLE::default();
        // SAFETY: valid handles. The copy belongs to the helper, which closes it, at the latest when it ends.
        let copied = unsafe {
            let ours = GetCurrentProcess();
            DuplicateHandle(
                ours,
                raw(file),
                raw(&self.process),
                &mut handle,
                0,
                false,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if copied.is_err() {
            return self.gone();
        }
        let number = self.next;
        self.next = self.next.wrapping_add(1).max(1);
        let request = protocol::Request {
            number,
            kind,
            px,
            handle: handle.0 as u64,
        };
        if request.send(&mut self.requests).is_err() {
            return self.gone();
        }
        match self.wait(number, limit, stopped) {
            Answer::Done(Some(image)) if image.width.max(image.height) > px => Answer::Failed,
            other => other,
        }
    }

    fn wait(&mut self, number: u32, limit: Duration, stopped: &dyn Fn() -> bool) -> Answer {
        let start = Instant::now();
        loop {
            if stopped() {
                return Answer::Stopped;
            }
            let Some(rest) = limit.checked_sub(start.elapsed()) else {
                return Answer::Failed;
            };
            match self
                .replies
                .recv_timeout(rest.min(Duration::from_millis(50)))
            {
                Ok(Ok((got, image))) if got == number => return Answer::Done(image),
                // An answer to something that was never asked.
                Ok(Ok(_)) => return Answer::Failed,
                Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => return self.gone(),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    /// The connection is broken. Why?
    fn gone(&self) -> Answer {
        let mut code = 0;
        // SAFETY: valid handle; pointer to a live local.
        let ended = unsafe {
            WaitForSingleObject(raw(&self.process), 500) == WAIT_OBJECT_0
                && GetExitCodeProcess(raw(&self.process), &mut code).is_ok()
        };
        if ended && code == EXIT_IDLE {
            Answer::WasIdle
        } else {
            Answer::Failed
        }
    }

    #[cfg(test)]
    pub fn process_id(&self) -> u32 {
        // SAFETY: valid handle.
        unsafe { windows::Win32::System::Threading::GetProcessId(raw(&self.process)) }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // SAFETY: valid handles. Waiting makes sure that no file is held open any more once we return.
        unsafe {
            let _ = TerminateJobObject(raw(&self.job), 1);
            WaitForSingleObject(raw(&self.process), 1000);
        }
    }
}

/// Not guessable from outside.
fn nonce() -> u64 {
    use std::hash::{BuildHasher, Hasher, RandomState};
    RandomState::new().build_hasher().finish()
}

/// (reading end, writing end). Only the helper's end can be inherited.
fn pipe(helper_reads: bool) -> Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write) = Default::default();
    // SAFETY: pointers to live locals; both handles are ours then.
    unsafe {
        CreatePipe(&mut read, &mut write, None, 1 << 16)?;
        let ends = (owned(read), owned(write));
        let inherited = if helper_reads { read } else { write };
        SetHandleInformation(inherited, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)?;
        Ok(ends)
    }
}

fn job() -> Result<OwnedHandle> {
    fn set<T>(job: &OwnedHandle, class: JOBOBJECTINFOCLASS, info: &T) -> Result<()> {
        // SAFETY: both callers pair the class with its structure.
        unsafe {
            SetInformationJobObject(
                raw(job),
                class,
                (info as *const T).cast(),
                size_of::<T>() as u32,
            )
        }
    }
    // SAFETY: plain call; the handle is ours.
    let job = unsafe { owned(CreateJobObjectW(None, PCWSTR::null())?) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
        | JOB_OBJECT_LIMIT_PROCESS_MEMORY
        | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
    limits.BasicLimitInformation.ActiveProcessLimit = 1;
    limits.ProcessMemoryLimit = MEMORY;
    set(&job, JobObjectExtendedLimitInformation, &limits)?;
    // No clipboard, no windows of others, no other desktop, no display settings, no logging off.
    let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
        UIRestrictionsClass: JOB_OBJECT_UILIMIT(0xFF),
    };
    set(&job, JobObjectBasicUIRestrictions, &ui)?;
    Ok(job)
}

/// Our own token without privileges, without administrator rights, and with low integrity: files, settings and windows of
/// the user can then not be changed.
fn token() -> Result<OwnedHandle> {
    struct Sid([u64; (SECURITY_MAX_SID_SIZE as usize).div_ceil(8)]);
    impl Sid {
        fn new(kind: WELL_KNOWN_SID_TYPE) -> Result<Self> {
            let mut sid = Self([0; _]);
            let mut size = size_of_val(&sid.0) as u32;
            // SAFETY: aligned room of the size said.
            unsafe {
                CreateWellKnownSid(kind, None, Some(PSID(sid.0.as_mut_ptr().cast())), &mut size)
            }?;
            Ok(sid)
        }
        fn get(&self) -> PSID {
            PSID(self.0.as_ptr().cast_mut().cast())
        }
    }
    let (administrators, low) = (
        Sid::new(WinBuiltinAdministratorsSid)?,
        Sid::new(WinLowLabelSid)?,
    );
    let access = TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT;
    // SAFETY: valid handles, and structures that outlive the calls.
    unsafe {
        let mut own = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), access, &mut own)?;
        let own = owned(own);
        let disabled = [SID_AND_ATTRIBUTES {
            Sid: administrators.get(),
            Attributes: 0,
        }];
        let mut token = HANDLE::default();
        CreateRestrictedToken(
            raw(&own),
            DISABLE_MAX_PRIVILEGE,
            Some(&disabled),
            None,
            None,
            &mut token,
        )?;
        let token = owned(token);
        let label = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES {
                Sid: low.get(),
                Attributes: SE_GROUP_INTEGRITY as u32,
            },
        };
        let size = size_of_val(&label) as u32;
        SetTokenInformation(
            raw(&token),
            TokenIntegrityLevel,
            (&raw const label).cast(),
            size,
        )?;
        Ok(token)
    }
}

/// Attributes for a new process; what they point to must outlive them.
struct Attributes(Vec<u64>);

impl Attributes {
    fn new(count: u32) -> Result<Self> {
        let mut size = 0;
        // SAFETY: the first call only tells the size; the second gets aligned room of that size.
        unsafe {
            let _ = InitializeProcThreadAttributeList(None, count, None, &mut size);
            let mut list = Self(vec![0; size.div_ceil(8)]);
            InitializeProcThreadAttributeList(Some(list.get()), count, None, &mut size)?;
            Ok(list)
        }
    }
    fn get(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        LPPROC_THREAD_ATTRIBUTE_LIST(self.0.as_mut_ptr().cast())
    }
    /// # Safety
    /// `value` must be of the type that belongs to the attribute and live as long as the list.
    unsafe fn set<T: ?Sized>(&mut self, attribute: u32, value: &T) -> Result<()> {
        let pointer = (value as *const T).cast::<c_void>();
        // SAFETY: per contract.
        unsafe {
            UpdateProcThreadAttribute(
                self.get(),
                0,
                attribute as usize,
                Some(pointer),
                size_of_val(value),
                None,
                None,
            )
        }
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: initialised in `new`.
        unsafe { DeleteProcThreadAttributeList(self.get()) }
    }
}

fn spawn(job: &OwnedHandle, spec: &Spec, inherited: [HANDLE; 2]) -> Result<OwnedHandle> {
    /// Libraries neither from other computers, nor by way of the old methods to get into every process.
    const NO_REMOTE_IMAGES: u64 = 1 << 52;
    const NO_EXTENSION_POINTS: u64 = 1 << 32;
    let token = token()?;
    let program = std::env::current_exe()?;
    let mut command = OsString::from("\"");
    command.push(&program);
    command.push("\" ");
    command.push(super::arguments(spec));
    let mut command = crate::util::wide(command);
    // Not the current folder, which could not be renamed then.
    let folder = HSTRING::from(super::system_folder().as_os_str());
    let jobs = [raw(job)];
    let policy = NO_REMOTE_IMAGES | NO_EXTENSION_POINTS;
    let mut attributes = Attributes::new(3)?;
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: everything passed lives until the end of this function; the command line may be written to.
    unsafe {
        attributes.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &inherited)?;
        attributes.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;
        attributes.set(PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, &policy)?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_FORCEOFFFEEDBACK;
        startup.lpAttributeList = attributes.get();
        CreateProcessAsUserW(
            Some(raw(&token)),
            &HSTRING::from(program.as_os_str()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            true,
            EXTENDED_STARTUPINFO_PRESENT
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT
                | BELOW_NORMAL_PRIORITY_CLASS,
            None,
            &folder,
            &startup.StartupInfo,
            &mut info,
        )?;
        drop(owned(info.hThread));
        Ok(owned(info.hProcess))
    }
}
