//! Runs a command for the host in a Windows guest: as the account that the job names, signed in
//! without its password, as the task scheduler signs one in for a task that runs whether or
//! not anyone is signed in (S4U). Its input, output and errors travel as frames, and its exit
//! code ends the job.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use proto::agent::{Answer, Ended, Exec, Kind};
use proto::{Error, ErrorCode, NAME};
use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_NO_SUCH_USER, ERROR_PATH_NOT_FOUND, HANDLE, HANDLE_FLAG_INHERIT, LUID,
    NTSTATUS, SetHandleInformation,
};
use windows_sys::Win32::Security::Authentication::Identity::{
    LSA_STRING, LSA_UNICODE_STRING, LsaDeregisterLogonProcess, LsaFreeReturnBuffer, LsaLogonUser,
    LsaLookupAuthenticationPackage, LsaNtStatusToWinError, LsaRegisterLogonProcess, MSV1_0_S4U_LOGON,
    MsV1_0S4ULogon, SECURITY_LOGON_TYPE,
};
use windows_sys::Win32::Security::{AllocateLocallyUniqueId, QUOTA_LIMITS, TOKEN_SOURCE};
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE,
    InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, ResumeThread,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    GetUserProfileDirectoryW, LoadUserProfileW, PROFILEINFOW, UnloadUserProfile,
};

use crate::Stream;
use crate::frames::{LOOK_UP, OUTPUT_GRACE, Sender, feed, finish, pass_on};
use crate::windows::{text, wide};

/// What LoadUserProfileW is told: that nobody is there to see a message.
const PI_NOUI: u32 = 1;
/// The package that signs in local accounts.
const MSV1_0: &str = "MICROSOFT_AUTHENTICATION_PACKAGE_V1_0";
/// The exit code of a command that its job ended.
const ENDED: u32 = 1;

fn failed(what: &str, error: io::Error) -> Error {
    Error::new(ErrorCode::Io, format!("Couldn't {what}: {error}."))
}

fn last_error() -> io::Error {
    io::Error::last_os_error()
}

fn nt_error(status: NTSTATUS) -> io::Error {
    // Safety: takes any status.
    io::Error::from_raw_os_error(unsafe { LsaNtStatusToWinError(status) } as i32)
}

fn lsa_string(text: &'static str) -> LSA_STRING {
    LSA_STRING {
        Length: text.len() as u16,
        MaximumLength: text.len() as u16,
        // Only read.
        Buffer: text.as_ptr().cast_mut(),
    }
}

/// This program's connection to the system's authority, which signs accounts in.
struct Lsa(HANDLE);

impl Lsa {
    fn connect() -> io::Result<Self> {
        let name = lsa_string(NAME);
        let (mut handle, mut mode) = (null_mut(), 0);
        // Safety: valid pointers. It takes SeTcbPrivilege, which SYSTEM has.
        let status = unsafe { LsaRegisterLogonProcess(&name, &mut handle, &mut mode) };
        if status != 0 {
            return Err(nt_error(status));
        }
        Ok(Self(handle))
    }
}

impl Drop for Lsa {
    fn drop(&mut self) {
        // Safety: a handle that LsaRegisterLogonProcess gave.
        unsafe { LsaDeregisterLogonProcess(self.0) };
    }
}

/// A token of `user`, a local account, signed in without its password.
fn s4u_token(user: &str) -> io::Result<OwnedHandle> {
    let lsa = Lsa::connect()?;
    let package_name = lsa_string(MSV1_0);
    let mut package = 0;
    // Safety: valid pointers.
    let status = unsafe { LsaLookupAuthenticationPackage(lsa.0, &package_name, &mut package) };
    if status != 0 {
        return Err(nt_error(status));
    }
    // The request, and after it the names that it points to, in one buffer, as LSA wants them.
    let user: Vec<u16> = user.encode_utf16().collect();
    let domain: Vec<u16> = std::env::var("COMPUTERNAME")
        .unwrap_or_else(|_| ".".into())
        .encode_utf16()
        .collect();
    let header = size_of::<MSV1_0_S4U_LOGON>();
    let length = header + (user.len() + domain.len()) * 2;
    // In eights, for the request's alignment.
    let mut request = vec![0u64; length.div_ceil(8)];
    let base = request.as_mut_ptr().cast::<u8>();
    let name = |text: &[u16], at: *mut u16| LSA_UNICODE_STRING {
        Length: (text.len() * 2) as u16,
        MaximumLength: (text.len() * 2) as u16,
        Buffer: at,
    };
    // Safety: the buffer has room for the request and both names, which are copied after it.
    unsafe {
        let user_at = base.add(header).cast::<u16>();
        let domain_at = user_at.add(user.len());
        std::ptr::copy_nonoverlapping(user.as_ptr(), user_at, user.len());
        std::ptr::copy_nonoverlapping(domain.as_ptr(), domain_at, domain.len());
        base.cast::<MSV1_0_S4U_LOGON>().write(MSV1_0_S4U_LOGON {
            MessageType: MsV1_0S4ULogon,
            Flags: 0,
            UserPrincipalName: name(&user, user_at),
            DomainName: name(&domain, domain_at),
        });
    }
    // Safety: plain data, which zero bytes make valid.
    let mut source: TOKEN_SOURCE = unsafe { std::mem::zeroed() };
    for (to, from) in source.SourceName.iter_mut().zip(NAME.bytes().take(7)) {
        *to = from as i8;
    }
    // Safety: a valid pointer.
    unsafe { AllocateLocallyUniqueId(&mut source.SourceIdentifier) };
    let origin = lsa_string(NAME);
    let (mut profile, mut profile_length) = (null_mut(), 0);
    // Safety: plain data, which zero bytes make valid.
    let (mut logon, mut quotas): (LUID, QUOTA_LIMITS) = unsafe { std::mem::zeroed() };
    let (mut token, mut substatus) = (null_mut(), 0);
    // Safety: valid pointers, and a request of `length` bytes.
    let status = unsafe {
        LsaLogonUser(
            lsa.0,
            &origin,
            SECURITY_LOGON_TYPE::Batch,
            package,
            request.as_ptr().cast(),
            length as u32,
            null(),
            &source,
            &mut profile,
            &mut profile_length,
            &mut logon,
            &mut token,
            &mut quotas,
            &mut substatus,
        )
    };
    if !profile.is_null() {
        // Safety: what LsaLogonUser gave.
        unsafe { LsaFreeReturnBuffer(profile) };
    }
    if status != 0 {
        return Err(nt_error(status));
    }
    // Safety: a token that this program owns from here on.
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

/// An account signed in, with its profile loaded, which is unloaded when this is dropped.
struct Session {
    token: OwnedHandle,
    profile: HANDLE,
    home: PathBuf,
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.profile.is_null() {
            // Safety: the profile that LoadUserProfileW loaded with this token.
            unsafe { UnloadUserProfile(self.token.as_raw_handle(), self.profile) };
        }
    }
}

fn log_on(user: &str) -> Result<Session, Error> {
    let token = s4u_token(user).map_err(|error| {
        if error.raw_os_error() == Some(ERROR_NO_SUCH_USER as i32) {
            Error::new(
                ErrorCode::NotFound,
                format!("There is no account \"{user}\" in the guest."),
            )
        } else {
            failed(&format!("sign in as {user}"), error)
        }
    })?;
    // Loads the account's registry, and makes its profile the first time.
    let mut name = wide(user);
    // Safety: plain data, which zero bytes make valid.
    let mut profile: PROFILEINFOW = unsafe { std::mem::zeroed() };
    profile.dwSize = size_of::<PROFILEINFOW>() as u32;
    profile.dwFlags = PI_NOUI;
    profile.lpUserName = name.as_mut_ptr();
    // Safety: a valid token and profile.
    if unsafe { LoadUserProfileW(token.as_raw_handle(), &mut profile) } == 0 {
        return Err(failed(&format!("load the profile of {user}"), last_error()));
    }
    let mut session = Session {
        token,
        profile: profile.hProfile,
        home: PathBuf::new(),
    };
    let mut size = 0;
    // Safety: asks for the size, which it fails for.
    unsafe { GetUserProfileDirectoryW(session.token.as_raw_handle(), null_mut(), &mut size) };
    let mut home = vec![0u16; size as usize];
    // Safety: a buffer of `size` characters.
    if unsafe { GetUserProfileDirectoryW(session.token.as_raw_handle(), home.as_mut_ptr(), &mut size) } == 0 {
        return Err(failed(&format!("find the profile of {user}"), last_error()));
    }
    let end = home
        .iter()
        .position(|&character| character == 0)
        .unwrap_or(home.len());
    session.home = PathBuf::from(OsString::from_wide(&home[..end]));
    Ok(session)
}

/// The name of `variable`, `NAME=value`. It starts at the first character, which may be `=` in
/// names that Windows keeps.
fn variable_name(variable: &str) -> &str {
    let first = variable.chars().next().map_or(0, char::len_utf8);
    let end = variable[first..]
        .find('=')
        .map_or(variable.len(), |end| end + first);
    &variable[..end]
}

/// The value of the variable `name` in `variables`, whose names are without regard to case.
fn variable_value<'a>(variables: &'a [String], name: &str) -> Option<&'a str> {
    variables.iter().find_map(|variable| {
        let found = variable_name(variable);
        found
            .eq_ignore_ascii_case(name)
            .then(|| variable.get(found.len() + 1..).unwrap_or(""))
    })
}

/// The account's own environment, as a sign-in gives it, with `added`: `NAME=value` each.
fn environment(token: &OwnedHandle, added: &BTreeMap<String, String>) -> Result<Vec<String>, Error> {
    for (name, value) in added {
        if name.is_empty() || name.contains(['=', '\0']) || value.contains('\0') {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                format!("\"{name}\" can't be the name of an environment variable."),
            ));
        }
    }
    let mut block = null_mut();
    // Safety: a valid token. The block is destroyed below.
    if unsafe { CreateEnvironmentBlock(&mut block, token.as_raw_handle(), 0) } == 0 {
        return Err(failed("make the environment", last_error()));
    }
    let mut variables = Vec::new();
    let mut entry = block.cast::<u16>().cast_const();
    // Safety: strings that each end in a zero, then an empty one.
    unsafe {
        loop {
            let variable = text(entry);
            if variable.is_empty() {
                break;
            }
            entry = entry.add(variable.encode_utf16().count() + 1);
            variables.push(variable);
        }
        DestroyEnvironmentBlock(block);
    }
    let name_of = |variable: &str| variable_name(variable).to_uppercase();
    for (name, value) in added {
        let upper = name.to_uppercase();
        variables.retain(|variable| name_of(variable) != upper);
        variables.push(format!("{name}={value}"));
    }
    // Windows keeps them in order of their names, regardless of case.
    variables.sort_by_key(|variable| name_of(variable));
    Ok(variables)
}

/// `variables` as CreateProcess takes them.
fn environment_block(variables: &[String]) -> Vec<u16> {
    let mut block: Vec<u16> = Vec::new();
    for variable in variables {
        block.extend(variable.encode_utf16());
        block.push(0);
    }
    block.push(0);
    block
}

/// Where `program` is, as a shell of the account would find it: by a path from `directory`, or
/// on the PATH of the account's environment. Windows would look on the agent's, which neither
/// has the account's own folders nor what was installed since the agent started. `None` leaves
/// it to Windows.
fn find_program(program: &str, variables: &[String], directory: &Path) -> Option<PathBuf> {
    let with_extensions = |base: PathBuf| -> Option<PathBuf> {
        if base.extension().is_some() && base.is_file() {
            return Some(base);
        }
        // What CreateProcess runs, of what PATHEXT names.
        ["exe", "com", "bat", "cmd"].iter().find_map(|extension| {
            let mut name = base.clone().into_os_string();
            name.push(".");
            name.push(extension);
            Some(PathBuf::from(name)).filter(|candidate| candidate.is_file())
        })
    };
    if program.contains(['\\', '/', ':']) {
        return with_extensions(directory.join(program));
    }
    variable_value(variables, "PATH")?
        .split(';')
        .map(|folder| folder.trim().trim_matches('"'))
        .filter(|folder| !folder.is_empty())
        .find_map(|folder| with_extensions(Path::new(folder).join(program)))
}

/// `argument` as the C runtime and CommandLineToArgvW read it back from a command line.
fn quote(argument: &str, line: &mut String) {
    if !argument.is_empty() && !argument.contains([' ', '\t', '\n', '\x0b', '"']) {
        line.push_str(argument);
        return;
    }
    line.push('"');
    let mut backslashes = 0;
    for character in argument.chars() {
        match character {
            '\\' => backslashes += 1,
            '"' => {
                // Each backslash before a quote is doubled, and the quote is escaped.
                line.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                line.push('"');
                backslashes = 0;
            }
            _ => {
                line.extend(std::iter::repeat_n('\\', backslashes));
                line.push(character);
                backslashes = 0;
            }
        }
    }
    // Before the closing quote, which they would otherwise escape.
    line.extend(std::iter::repeat_n('\\', backslashes * 2));
    line.push('"');
}

fn command_line(arguments: &[String]) -> Result<Vec<u16>, Error> {
    if arguments.iter().any(|argument| argument.contains('\0')) {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "An argument can't hold a zero byte.",
        ));
    }
    let mut line = String::new();
    for argument in arguments {
        if !line.is_empty() {
            line.push(' ');
        }
        quote(argument, &mut line);
    }
    Ok(wide(line))
}

/// A command that runs, in a job of its own, which ends it and what it started.
struct Child {
    process: OwnedHandle,
    job: OwnedHandle,
    input: std::io::PipeWriter,
    output: std::io::PipeReader,
    errors: std::io::PipeReader,
}

/// Inheritable copies of the child's ends of its pipes, which only it inherits.
fn inheritable(handle: impl Into<OwnedHandle>) -> io::Result<OwnedHandle> {
    let handle = handle.into();
    // Safety: a handle that this program owns.
    if unsafe { SetHandleInformation(handle.as_raw_handle(), HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0
    {
        return Err(last_error());
    }
    Ok(handle)
}

fn start(exec: &Exec, session: &Session) -> Result<Child, Error> {
    if exec.arguments.is_empty() {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "Say which command to run.",
        ));
    }
    let directory = match &exec.directory {
        // An absolute path replaces the home folder.
        Some(directory) => session.home.join(directory),
        None if session.home.is_dir() => session.home.clone(),
        None => std::env::var_os("SystemDrive").map_or_else(
            || PathBuf::from(r"C:\"),
            |drive| {
                let mut root = PathBuf::from(drive);
                root.push(r"\");
                root
            },
        ),
    };
    if !directory.is_dir() {
        return Err(Error::new(
            ErrorCode::NotFound,
            format!("There is no folder {} in the guest.", directory.display()),
        ));
    }
    let variables = environment(&session.token, &exec.environment)?;
    let program = find_program(&exec.arguments[0], &variables, &directory).map(wide);
    let environment = environment_block(&variables);
    let mut line = command_line(&exec.arguments)?;
    let directory = wide(&directory);
    let pipes = || -> io::Result<_> {
        let (input, input_end) = std::io::pipe().map(|(reader, writer)| (writer, reader))?;
        let (output, output_end) = std::io::pipe()?;
        let (errors, errors_end) = std::io::pipe()?;
        let ends = [
            inheritable(input_end)?,
            inheritable(output_end)?,
            inheritable(errors_end)?,
        ];
        Ok((input, output, errors, ends))
    };
    let (input, output, errors, ends) = pipes().map_err(|error| failed("make the command's pipes", error))?;
    let handles: [HANDLE; 3] = [
        ends[0].as_raw_handle(),
        ends[1].as_raw_handle(),
        ends[2].as_raw_handle(),
    ];

    // The child inherits its three ends, and nothing else that another job's child could.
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
        return Err(failed("prepare the command", last_error()));
    }
    // Safety: plain data, which zero bytes make valid.
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = handles[0];
    startup.StartupInfo.hStdOutput = handles[1];
    startup.StartupInfo.hStdError = handles[2];
    // Empty rather than none: the account gets a window station of its own sign-in, which it
    // may use, rather than the agent's, which it may not.
    let mut desktop = [0u16];
    startup.StartupInfo.lpDesktop = desktop.as_mut_ptr();
    startup.lpAttributeList = list;
    // Safety: no name and the default rights.
    let job = unsafe { CreateJobObjectW(null(), null()) };
    if job.is_null() {
        // Safety: the list made above.
        unsafe { DeleteProcThreadAttributeList(list) };
        return Err(failed("make the command's job", last_error()));
    }
    // Safety: a handle that this program owns from here on.
    let job = unsafe { OwnedHandle::from_raw_handle(job) };
    // Safety: plain data, which zero bytes make valid.
    let mut information: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // Safety: everything that it is given lives through the call.
    let created = unsafe {
        CreateProcessAsUserW(
            session.token.as_raw_handle(),
            program.as_ref().map_or(null(), |program| program.as_ptr()),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            environment.as_ptr().cast(),
            directory.as_ptr(),
            // The whole of the extended structure, which the flag says it is.
            (&raw const startup).cast(),
            &mut information,
        )
    };
    let error = last_error();
    // Safety: the list made above, which is used no more.
    unsafe { DeleteProcThreadAttributeList(list) };
    // The child's ends are the child's: while this program holds them, its outputs don't end.
    drop(ends);
    if created == 0 {
        let program = &exec.arguments[0];
        return Err(match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => Error::new(
                ErrorCode::NotFound,
                format!("There is no program \"{program}\" in the guest."),
            ),
            _ => failed(&format!("start \"{program}\""), error),
        });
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
            return Err(failed("put the command in a job", error));
        }
        ResumeThread(thread.as_raw_handle());
    }
    Ok(Child {
        process,
        job,
        input,
        output,
        errors,
    })
}

/// Ends the command and what it started.
fn end(job: &OwnedHandle) {
    // Safety: a job that this program made.
    unsafe { TerminateJobObject(job.as_raw_handle(), ENDED) };
}

/// Runs `exec` for the host on `stream`, from the answer to the end of the job.
pub fn run(mut stream: Stream, exec: &Exec) {
    let started = log_on(&exec.user).and_then(|session| start(exec, &session).map(|child| (session, child)));
    let (session, child) = match started {
        Ok(started) => started,
        Err(error) => {
            _ = proto::send(&mut stream, &Answer::no(error));
            return;
        }
    };
    if proto::send(&mut stream, &Answer::yes()).is_err() {
        end(&child.job);
        return;
    }
    let ended = watch(child, &stream, exec.timeout.map(Duration::from_secs));
    drop(session);
    if let Some((ended, hung_up)) = ended {
        finish(&mut stream, &ended, &hung_up);
    }
}

/// Passes the command's input and output on until it ends. `None` when the host hung up first,
/// and there is nobody to tell how it ended.
fn watch(child: Child, stream: &Stream, timeout: Option<Duration>) -> Option<(Ended, mpsc::Receiver<()>)> {
    let Child {
        process,
        job,
        input,
        output,
        errors,
    } = child;
    let sender: Sender = Arc::new(Mutex::new(stream.try_clone().ok()));
    let (output_done, outputs) = mpsc::channel();
    {
        let (sender, done) = (sender.clone(), output_done.clone());
        std::thread::spawn(move || pass_on(output, Kind::Output, sender, done));
    }
    {
        let sender = sender.clone();
        std::thread::spawn(move || pass_on(errors, Kind::Errors, sender, output_done));
    }
    let (hang_up, hung_up) = mpsc::channel();
    let Ok(from) = stream.try_clone() else {
        end(&job);
        return None;
    };
    std::thread::spawn(move || feed(from, Some(input), hang_up));
    let (waited, exits) = mpsc::channel();
    std::thread::spawn(move || {
        let mut code = 0;
        // Safety: the process's handle, which this thread owns.
        let result = unsafe {
            if WaitForSingleObject(process.as_raw_handle(), INFINITE) == 0
                && GetExitCodeProcess(process.as_raw_handle(), &mut code) != 0
            {
                Ok(code)
            } else {
                Err(last_error())
            }
        };
        _ = waited.send(result);
    });
    let deadline = timeout.map(|timeout| Instant::now() + timeout);
    let mut timed_out = false;
    // Looks up now and then for the host hanging up, and for the time running out.
    let status = loop {
        let wait = match deadline {
            Some(deadline) if !timed_out => deadline.saturating_duration_since(Instant::now()).min(LOOK_UP),
            _ => LOOK_UP,
        };
        if let Ok(status) = exits.recv_timeout(wait) {
            break status;
        }
        if hung_up.try_recv().is_ok() {
            end(&job);
            return None;
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) && !timed_out {
            timed_out = true;
            end(&job);
        }
    };
    // What is left running in the background may hold the output open: once the command has
    // ended, it gets a moment, and what it says after that isn't sent.
    let deadline = Instant::now() + OUTPUT_GRACE;
    for _ in 0..2 {
        if outputs
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .is_err()
        {
            break;
        }
    }
    sender.lock().unwrap().take();
    let ended = match status {
        Ok(code) => Ended {
            status: Some(code as i32),
            signal: None,
            timed_out,
            error: None,
        },
        Err(error) => Ended {
            error: Some(failed("wait for the command", error)),
            ..Ended::default()
        },
    };
    Some((ended, hung_up))
}

/// Runs this agent's own program with `arguments`, as `exec` would run a command.
pub fn run_self(stream: Stream, program: &Path, arguments: &[&str], user: String) {
    let mut all = vec![program.to_string_lossy().into_owned()];
    all.extend(arguments.iter().map(|argument| argument.to_string()));
    let exec = Exec {
        arguments: all,
        user,
        directory: None,
        environment: Default::default(),
        timeout: None,
    };
    run(stream, &exec);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables_are_named_and_found_without_regard_to_case() {
        assert_eq!(variable_name("Path=C:\\x"), "Path");
        assert_eq!(variable_name("=C:=C:\\"), "=C:");
        assert_eq!(variable_name("ÜBER=1"), "ÜBER");
        assert_eq!(variable_name("Ä"), "Ä");
        let variables = vec!["Path=C:\\a;C:\\b".to_string(), "EMPTY".to_string()];
        assert_eq!(variable_value(&variables, "PATH"), Some("C:\\a;C:\\b"));
        assert_eq!(variable_value(&variables, "empty"), Some(""));
        assert_eq!(variable_value(&variables, "missing"), None);
    }

    #[test]
    fn arguments_are_quoted_as_windows_reads_them() {
        let line = |arguments: &[&str]| {
            let mut line = String::new();
            for argument in arguments {
                if !line.is_empty() {
                    line.push(' ');
                }
                quote(argument, &mut line);
            }
            line
        };
        assert_eq!(line(&["cmd", "/c", "dir"]), "cmd /c dir");
        assert_eq!(line(&["a b", ""]), "\"a b\" \"\"");
        assert_eq!(line(&["say \"hi\""]), r#""say \"hi\"""#);
        assert_eq!(line(&[r"C:\a dir\"]), r#""C:\a dir\\""#);
        assert_eq!(line(&[r#"a\"b"#]), r#""a\\\"b""#);
        assert_eq!(line(&[r"C:\plain\path"]), r"C:\plain\path");
    }
}
