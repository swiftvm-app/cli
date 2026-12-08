//! Runs a program in the session of whoever is logged in at the guest's screen: the console
//! session, where the desktop is. The agent itself lives in session 0, which has no desktop, and
//! a command that [`crate::job`] runs is signed in without one, so neither can see a window.
//! The account's own token for the console session, which only the system may ask for, can.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::Duration;

use proto::{Error, ErrorCode};
use windows_sys::Win32::Foundation::{ERROR_NO_TOKEN, HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
};
use windows_sys::Win32::System::RemoteDesktop::{
    WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSQuerySessionInformationW, WTSQueryUserToken, WTSUserName,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
    InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, ResumeThread,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};

use crate::arguments::quote;
use crate::job::{environment, environment_block, failed, inheritable, last_error};
use crate::windows::{text, wide};

/// What the session number is when no session has the screen.
const NO_SESSION: u32 = 0xFFFF_FFFF;
/// The exit code of a program that was ended.
const ENDED: u32 = 1;
/// The window station and desktop that a person at the screen sees.
const SCREEN: &str = r"winsta0\default";

/// How a program that ran in the console session ended.
#[derive(Debug)]
pub struct Output {
    pub status: u32,
    pub output: Vec<u8>,
    pub errors: Vec<u8>,
    pub timed_out: bool,
}

/// The session at the screen, and the account in it, `None` while the screen shows a login.
fn at_the_screen() -> Option<(u32, String)> {
    // Safety: takes nothing.
    let session = unsafe { WTSGetActiveConsoleSessionId() };
    if session == NO_SESSION {
        return None;
    }
    let mut name = null_mut();
    let mut length = 0;
    // Safety: valid pointers; 0 is the server this program runs on.
    let asked =
        unsafe { WTSQuerySessionInformationW(null_mut(), session, WTSUserName, &mut name, &mut length) };
    if asked == 0 {
        return None;
    }
    // Safety: a string that the call gave, which is freed below.
    let user = unsafe { text(name) };
    // Safety: what WTSQuerySessionInformationW gave.
    unsafe { WTSFreeMemory(name.cast()) };
    (!user.is_empty()).then_some((session, user))
}

/// The guest's screen has nobody logged in.
fn nobody() -> Error {
    Error::new(
        ErrorCode::Guest,
        "Nobody is logged in at the guest's screen: it shows the login screen, which has no parts to \
         read or work. Log in there, or have the machine log in on its own at its start.",
    )
}

/// The token of `user`, who has to be the account at the guest's screen.
fn token_of(user: &str) -> Result<OwnedHandle, Error> {
    let (session, at_it) = at_the_screen().ok_or_else(nobody)?;
    if !at_it.eq_ignore_ascii_case(user) {
        return Err(Error::new(
            ErrorCode::Guest,
            format!("{at_it} is the one logged in at the guest's screen, not {user}."),
        ));
    }
    let mut token: HANDLE = null_mut();
    // Safety: a valid pointer. It takes SeTcbPrivilege, which SYSTEM has.
    if unsafe { WTSQueryUserToken(session, &mut token) } == 0 {
        let error = last_error();
        if error.raw_os_error() == Some(ERROR_NO_TOKEN as i32) {
            return Err(nobody());
        }
        return Err(failed(&format!("get the session of {user}"), error));
    }
    // Safety: a token that this program owns from here on.
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

/// Where a program of the account starts: its own folder, or the system's.
fn start_in(variables: &[String]) -> PathBuf {
    let profile = variables
        .iter()
        .find_map(|variable| variable.strip_prefix("USERPROFILE="))
        .map(PathBuf::from)
        .filter(|folder| folder.is_dir());
    profile.unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
    })
}

/// Runs `program` with `arguments`, and `added` to the account's environment, on the account's
/// desktop, until it ends or `timeout` has passed, which ends it and what it started. Its output
/// is what it wrote to its standard output and errors.
pub fn run(
    user: &str,
    program: &Path,
    arguments: &[String],
    added: &BTreeMap<String, String>,
    timeout: Duration,
) -> Result<Output, Error> {
    let token = token_of(user)?;
    let variables = environment(&token, added)?;
    let environment = environment_block(&variables);
    let directory = wide(start_in(&variables));
    let mut line = String::new();
    for argument in std::iter::once(&program.to_string_lossy().into_owned()).chain(arguments) {
        if argument.contains('\0') {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "An argument can't hold a zero byte.",
            ));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        quote(argument, &mut line);
    }
    let mut line = wide(line);
    let program = wide(program);

    let pipes = || -> io::Result<_> {
        // The program reads nothing: its input ends at once.
        let (input_end, _input) = std::io::pipe()?;
        let (output, output_end) = std::io::pipe()?;
        let (errors, errors_end) = std::io::pipe()?;
        Ok((
            output,
            errors,
            [
                inheritable(input_end)?,
                inheritable(output_end)?,
                inheritable(errors_end)?,
            ],
        ))
    };
    let (output, errors, ends) = pipes().map_err(|error| failed("make the program's pipes", error))?;
    let handles: [HANDLE; 3] = [
        ends[0].as_raw_handle(),
        ends[1].as_raw_handle(),
        ends[2].as_raw_handle(),
    ];

    // The program inherits its three ends, and nothing else.
    let mut size = 0;
    // Safety: asks for the size, which it fails for.
    unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size) };
    let mut attributes = vec![0u64; size.div_ceil(8)];
    let list = attributes.as_mut_ptr().cast();
    // Safety: a list of `size` bytes, and handles that live until the process is made.
    let listed = unsafe {
        InitializeProcThreadAttributeList(list, 1, 0, &mut size) != 0
            && (UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast(),
                size_of_val(&handles),
                null_mut(),
                null(),
            ) != 0
                || {
                    DeleteProcThreadAttributeList(list);
                    false
                })
    };
    if !listed {
        return Err(failed("prepare the program", last_error()));
    }
    // Safety: plain data, which zero bytes make valid.
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = handles[0];
    startup.StartupInfo.hStdOutput = handles[1];
    startup.StartupInfo.hStdError = handles[2];
    // The desktop that the person at the screen sees, rather than one of the agent's own.
    let mut desktop = wide(SCREEN);
    startup.StartupInfo.lpDesktop = desktop.as_mut_ptr();
    startup.lpAttributeList = list;
    // Safety: no name and the default rights.
    let job = unsafe { CreateJobObjectW(null(), null()) };
    if job.is_null() {
        // Safety: the list made above.
        unsafe { DeleteProcThreadAttributeList(list) };
        return Err(failed("make the program's job", last_error()));
    }
    // Safety: a handle that this program owns from here on.
    let job = unsafe { OwnedHandle::from_raw_handle(job) };
    // Safety: plain data, which zero bytes make valid.
    let mut information: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // Safety: everything that it is given lives through the call.
    let created = unsafe {
        CreateProcessAsUserW(
            token.as_raw_handle(),
            program.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            environment.as_ptr().cast(),
            directory.as_ptr(),
            (&raw const startup).cast(),
            &mut information,
        )
    };
    let error = last_error();
    // Safety: the list made above, which is used no more.
    unsafe { DeleteProcThreadAttributeList(list) };
    // The program's ends are the program's: while this one holds them, its outputs don't end.
    drop(ends);
    if created == 0 {
        return Err(failed("start a program in the guest's session", error));
    }
    // Safety: handles that this program owns from here on.
    let (process, thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(information.hProcess),
            OwnedHandle::from_raw_handle(information.hThread),
        )
    };
    // Safety: valid handles. The process starts once it is in the job, so that what it starts
    // is in it too.
    unsafe {
        if AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) == 0 {
            let error = last_error();
            TerminateProcess(process.as_raw_handle(), ENDED);
            return Err(failed("put the program in a job", error));
        }
        ResumeThread(thread.as_raw_handle());
    }

    let read = |mut from: std::io::PipeReader| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            _ = from.read_to_end(&mut bytes);
            bytes
        })
    };
    let (output_thread, errors_thread) = (read(output), read(errors));
    let milliseconds = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
    // Safety: the process's handle.
    let waited = unsafe { WaitForSingleObject(process.as_raw_handle(), milliseconds) };
    let timed_out = waited == WAIT_TIMEOUT;
    if timed_out {
        // Safety: a job that this program made.
        unsafe { TerminateJobObject(job.as_raw_handle(), ENDED) };
        // Safety: the process's handle.
        unsafe { WaitForSingleObject(process.as_raw_handle(), 5000) };
    }
    let mut status = 0;
    // Safety: the process's handle.
    if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut status) } == 0 {
        return Err(failed("wait for the program", last_error()));
    }
    // What the program started and left running ends with its job.
    // Safety: a job that this program made.
    unsafe { TerminateJobObject(job.as_raw_handle(), status) };
    Ok(Output {
        status,
        output: output_thread.join().unwrap_or_default(),
        errors: errors_thread.join().unwrap_or_default(),
        timed_out,
    })
}
