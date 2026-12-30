//! Starts the helper with as few rights as possible: no writing, no files but the ones handed over, no network, no other
//! programs, and nothing of our process. If one of these walls cannot be put up there is no helper.
use super::Spec;
use super::protocol::{self, EXIT_IDLE};
use crate::images::Image;
use crossbeam_channel::{Receiver, RecvTimeoutError, bounded};
use std::ffi::{OsString, c_void};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, FILETIME, GENERIC_ALL, HANDLE, HANDLE_FLAG_INHERIT,
    NTSTATUS, SetHandleInformation, WAIT_OBJECT_0,
};
use windows::Win32::Security::Isolation::DeriveAppContainerSidFromAppContainerName;
use windows::Win32::Security::{
    ACL, ACL_REVISION, AddAccessAllowedAce, CreateRestrictedToken, CreateWellKnownSid,
    DISABLE_MAX_PRIVILEGE, FreeSid, GetTokenInformation, InitializeAcl, PSID,
    SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, SetTokenInformation, TOKEN_ADJUST_DEFAULT,
    TOKEN_ALL_ACCESS, TOKEN_ASSIGN_PRIMARY, TOKEN_DEFAULT_DACL, TOKEN_DUPLICATE,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenDefaultDacl, TokenIntegrityLevel,
    TokenUser, WELL_KNOWN_SID_TYPE, WinBuiltinAdministratorsSid, WinLocalSystemSid, WinLowLabelSid,
};
use windows::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOB_OBJECT_UILIMIT,
    JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOBOBJECTINFOCLASS,
    JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation, SetInformationJobObject,
    TerminateJobObject,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::SystemServices::SE_GROUP_INTEGRITY;
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
    GetExitCodeProcess, GetProcessIoCounters, GetProcessTimes, IO_COUNTERS,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcessToken,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
    PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, PROCESS_INFORMATION, STARTF_FORCEOFFFEEDBACK,
    STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows::core::{Error, HSTRING, PCWSTR, PWSTR, Result, s, w};

/// Memory the helper may use, far below what would disturb other programs.
const MEMORY: usize = 512 << 20;
/// How long a helper may take. Time on the clock says little, as the computer may be busy with other things: the 5 s
/// allowed once were exceeded by perfectly good videos. So what it does itself is measured too.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Until it is ready. Virus scanners hold up a program they do not know yet, sometimes for more than 40 s.
    pub start: Duration,
    /// Processor time for one file, on all processors together.
    pub work: Duration,
    /// Without having computed or read anything at all.
    pub idle: Duration,
    /// For one file altogether.
    pub total: Duration,
}

impl Limits {
    pub const USUAL: Self = Self {
        start: Duration::from_secs(90),
        work: Duration::from_secs(15),
        idle: Duration::from_secs(20),
        total: Duration::from_secs(60),
    };
}

/// What came back for a request.
pub enum Answer {
    /// Also when there is no picture in the file.
    Done(Option<Image>),
    /// It had just ended because there was nothing to do: ask a new one.
    WasIdle,
    /// Crashed, or answered nonsense.
    Failed,
    /// Got stuck, or into work without end.
    Hung,
    /// Not finished in time, through no fault of its own as far as can be seen.
    TooSlow,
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

/// Why there is no helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The caller has lost interest.
    Stopped,
    /// The step that did not work, and what the system says.
    System(&'static str, String),
    /// It ended before it was ready, with this exit code.
    Ended(u32),
    /// It did not say anything, or not the right thing.
    NoGreeting,
}

fn step<T, E: std::fmt::Display>(
    name: &'static str,
    result: std::result::Result<T, E>,
) -> std::result::Result<T, Refusal> {
    result.map_err(|e| Refusal::System(name, e.to_string()))
}

/// What a process has done so far.
#[derive(Clone, Copy, PartialEq)]
struct Effort {
    work: Duration,
    read: u64,
}

impl Helper {
    pub fn start(
        limit: Duration,
        stopped: &dyn Fn() -> bool,
    ) -> std::result::Result<Self, Refusal> {
        let nonce = nonce();
        let (child_requests, requests) = step("pipe", pipe(true))?;
        let (replies, child_replies) = step("pipe", pipe(false))?;
        let spec = Spec {
            nonce,
            requests: child_requests.as_raw_handle() as u64,
            replies: child_replies.as_raw_handle() as u64,
        };
        let job = step("job", job())?;
        let token = step("token", token())?;
        let token = step("container", contained(&token))?;
        let ends = [raw(&child_requests), raw(&child_replies)];
        let process = step("process", spawn(&job, &token, &spec, ends))?;
        drop((child_requests, child_replies));

        let (tx, rx) = bounded(1);
        let mut replies = File::from(replies);
        let listener = std::thread::Builder::new()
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
            });
        let helper = Self {
            process,
            job,
            requests: requests.into(),
            replies: rx,
            next: 1,
        };
        step("thread", listener)?;
        match helper.wait(
            0,
            |waited, _| (waited > limit).then_some(Answer::TooSlow),
            stopped,
        ) {
            Answer::Done(None) => Ok(helper),
            Answer::Stopped => Err(Refusal::Stopped),
            _ => Err(helper
                .exit_code()
                .map_or(Refusal::NoGreeting, Refusal::Ended)),
        }
    }

    /// `None` = still running.
    fn exit_code(&self) -> Option<u32> {
        let mut code = 0;
        // SAFETY: valid handle; pointer to a live local.
        let known = unsafe { GetExitCodeProcess(raw(&self.process), &mut code) }.is_ok();
        (self.has_ended() && known).then_some(code)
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
        limits: &Limits,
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
        let before = self.effort();
        let mut last = (before, Instant::now());
        let too_long = |waited: Duration, helper: &Self| {
            let now = helper.effort();
            if now != last.0 {
                last = (now, Instant::now());
            }
            if now.work.saturating_sub(before.work) > limits.work || last.1.elapsed() > limits.idle
            {
                Some(Answer::Hung)
            } else {
                (waited > limits.total).then_some(Answer::TooSlow)
            }
        };
        match self.wait(number, too_long, stopped) {
            Answer::Done(Some(image)) if image.width.max(image.height) > px => Answer::Failed,
            other => other,
        }
    }

    /// `too_long` is asked now and then, with the time waited so far.
    fn wait(
        &self,
        number: u32,
        mut too_long: impl FnMut(Duration, &Self) -> Option<Answer>,
        stopped: &dyn Fn() -> bool,
    ) -> Answer {
        let start = Instant::now();
        loop {
            if stopped() {
                return Answer::Stopped;
            }
            match self.replies.recv_timeout(Duration::from_millis(50)) {
                Ok(Ok((got, image))) if got == number => return Answer::Done(image),
                // An answer to something that was never asked.
                Ok(Ok(_)) => return Answer::Failed,
                Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => return self.gone(),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if let Some(answer) = too_long(start.elapsed(), self) {
                return answer;
            }
        }
    }

    fn effort(&self) -> Effort {
        let [mut created, mut ended, mut kernel, mut user] = [FILETIME::default(); 4];
        let mut io = IO_COUNTERS::default();
        // SAFETY: valid handle, and pointers to live locals. After a failure they are zero, or as they were.
        unsafe {
            let process = raw(&self.process);
            let _ = GetProcessTimes(process, &mut created, &mut ended, &mut kernel, &mut user);
            let _ = GetProcessIoCounters(process, &mut io);
        }
        let ticks = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
        Effort {
            work: Duration::from_nanos((ticks(kernel) + ticks(user)).saturating_mul(100)),
            read: io.ReadTransferCount,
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
        // What the helper creates belongs to the user. By default an elevated process leaves that to administrators, and
        // without that right the helper could not even load its libraries.
        let mut user = [0u64; 32];
        let mut size = size_of_val(&user) as u32;
        GetTokenInformation(
            raw(&own),
            TokenUser,
            Some(user.as_mut_ptr().cast()),
            size,
            &mut size,
        )?;
        let user = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let system = Sid::new(WinLocalSystemSid)?;
        let mut acl = [0u64; 32];
        let list: *mut ACL = acl.as_mut_ptr().cast();
        InitializeAcl(list, size_of_val(&acl) as u32, ACL_REVISION)?;
        AddAccessAllowedAce(list, ACL_REVISION, GENERIC_ALL.0, user)?;
        AddAccessAllowedAce(list, ACL_REVISION, GENERIC_ALL.0, system.get())?;
        let dacl = TOKEN_DEFAULT_DACL { DefaultDacl: list };
        let size = size_of_val(&dacl) as u32;
        SetTokenInformation(
            raw(&token),
            TokenDefaultDacl,
            (&raw const dacl).cast(),
            size,
        )?;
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

/// The same token inside of an "AppContainer" without any capabilities: files and names of the user and the network are out
/// of reach then. The documented way demands a profile, which would leave traces in the registry and in a folder. So the
/// token is made with the function underneath, which is the same since Windows 8.
fn contained(token: &OwnedHandle) -> Result<OwnedHandle> {
    type CreateLowBoxToken = unsafe extern "system" fn(
        token: *mut HANDLE,
        existing: HANDLE,
        access: u32,
        attributes: *const c_void,
        container: PSID,
        capability_count: u32,
        capabilities: *const SID_AND_ATTRIBUTES,
        handle_count: u32,
        handles: *const HANDLE,
    ) -> NTSTATUS;
    struct Name(PSID);
    impl Drop for Name {
        fn drop(&mut self) {
            // SAFETY: allocated by the system for us.
            unsafe { FreeSid(self.0) };
        }
    }
    // SAFETY: the function is of the type above; everything passed outlives the call, and the new handle is ours.
    unsafe {
        let name = Name(DeriveAppContainerSidFromAppContainerName(w!(
            "FasterFileExplorer.Preview"
        ))?);
        let function = GetProcAddress(
            GetModuleHandleW(w!("ntdll.dll"))?,
            s!("NtCreateLowBoxToken"),
        )
        .ok_or_else(Error::from_thread)?;
        let create: CreateLowBoxToken = std::mem::transmute(function);
        let mut out = HANDLE::default();
        let nothing = std::ptr::null();
        create(
            &mut out,
            raw(token),
            TOKEN_ALL_ACCESS.0,
            nothing,
            name.0,
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
        )
        .ok()?;
        Ok(owned(out))
    }
}

/// Only what Windows itself needs; the rest is nobody's business.
fn environment() -> Vec<u16> {
    let mut all = Vec::new();
    for name in ["SystemDrive", "SystemRoot", "windir"] {
        if let Some(value) = std::env::var_os(name) {
            all.extend(name.encode_utf16().chain([u16::from(b'=')]));
            all.extend(value.encode_wide().chain([0]));
        }
    }
    #[cfg(test)]
    for (name, value) in
        std::env::vars_os().filter(|v| v.0.to_string_lossy().starts_with("FX_TELL_"))
    {
        all.extend(
            name.encode_wide()
                .chain([u16::from(b'=')])
                .chain(value.encode_wide())
                .chain([0]),
        );
    }
    all.push(0);
    all
}

fn spawn(
    job: &OwnedHandle,
    token: &OwnedHandle,
    spec: &Spec,
    inherited: [HANDLE; 2],
) -> Result<OwnedHandle> {
    /// Libraries neither from other computers, nor by way of the old methods to get into every process.
    const NO_REMOTE_IMAGES: u64 = 1 << 52;
    const NO_EXTENSION_POINTS: u64 = 1 << 32;
    /// Nor any that are not by Microsoft, or that a program with low rights has written.
    const ONLY_MICROSOFT: u64 = 1 << 44;
    const NO_LOW_LABEL_IMAGES: u64 = 1 << 56;
    const PREFER_SYSTEM32: u64 = 1 << 60;
    /// Using a handle that is not valid ends the process.
    const STRICT_HANDLES: u64 = 1 << 24;
    /// Reading fonts has been a way in more than once; those of the system are still there.
    const NO_FOREIGN_FONTS: u64 = 1 << 48;
    let program = super::program()?;
    let mut command = OsString::from("\"");
    command.push(&program);
    command.push("\" ");
    command.push(super::arguments(spec));
    let mut command = crate::util::wide(command);
    // Not the current folder, which could not be renamed then.
    let folder = HSTRING::from(super::system_folder().as_os_str());
    let environment = environment();
    let jobs = [raw(job)];
    let policy = NO_REMOTE_IMAGES
        | NO_EXTENSION_POINTS
        | ONLY_MICROSOFT
        | NO_LOW_LABEL_IMAGES
        | PREFER_SYSTEM32
        | STRICT_HANDLES
        | NO_FOREIGN_FONTS;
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
            Some(raw(token)),
            &HSTRING::from(program.as_os_str()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            true,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            Some(environment.as_ptr().cast()),
            &folder,
            &startup.StartupInfo,
            &mut info,
        )?;
        drop(owned(info.hThread));
        Ok(owned(info.hProcess))
    }
}
