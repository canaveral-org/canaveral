//! The processes of this account on a Mac, read from the kernel.
//!
//! `ps` knows the same. But a simulator that starts takes so much memory that the Mac
//! hardly starts another process for a while: `ps` took over 20 s there. One missed list
//! costs the proof that the simulator stopped, and a few of them end its lease. These
//! calls start nothing, and apart from `arguments` they read no memory of a process.
use crate::simulator_tree::Process;
use std::ffi::{CStr, c_char};
use std::io::{Error, ErrorKind, Result};

/// Every live process of this account. Its command is the path of its program, or the
/// whole command line when `by_arguments` asks for that by its PID and short name.
pub fn list(by_arguments: impl Fn(i32, &str) -> bool) -> Result<Vec<Process>> {
    let mut processes = Vec::new();
    for pid in pids()? {
        let info = match info(pid) {
            Ok(Some(info)) => info,
            Ok(None) => continue,
            // Another account's process. A simulator has none.
            Err(error) if error.raw_os_error() == Some(libc::EPERM) => continue,
            Err(error) => return Err(error),
        };
        let name = text(&info.pbi_comm);
        // The path is unknown once the program's file is deleted.
        let path = (!by_arguments(pid, &name)).then(|| path(pid)).flatten();
        let command = path.or_else(|| arguments(pid));
        processes.push(Process {
            pid,
            ppid: number(info.pbi_ppid)?,
            pgid: number(info.pbi_pgid)?,
            zombie: info.pbi_status == libc::SZOMB,
            started: start(&info),
            command: command.unwrap_or_else(|| format!("({name})")),
        });
    }
    if processes.is_empty() {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(processes)
}

/// The start time of one process, or `None` when there is no such process.
pub fn started(pid: i32) -> Result<Option<String>> {
    Ok(info(pid)?.as_ref().map(start))
}

/// With the PID this identifies one process.
fn start(info: &libc::proc_bsdinfo) -> String {
    format!("{}.{:06}", info.pbi_start_tvsec, info.pbi_start_tvusec)
}

fn number(value: u32) -> Result<i32> {
    i32::try_from(value).map_err(|_| ErrorKind::InvalidData.into())
}

fn pids() -> Result<Vec<i32>> {
    let mut found = vec![0_i32; 4096];
    loop {
        let bytes = i32::try_from(std::mem::size_of_val(&*found)).map_err(Error::other)?;
        // SAFETY: the kernel writes at most `bytes` bytes into the buffer of that size.
        let count = unsafe { libc::proc_listallpids(found.as_mut_ptr().cast(), bytes) };
        let count = usize::try_from(count)
            .ok()
            .filter(|count| *count > 0)
            .ok_or_else(Error::last_os_error)?;
        // A full buffer may have cut the list short.
        if count < found.len() {
            found.truncate(count);
            found.retain(|pid| *pid > 0);
            return Ok(found);
        }
        found.resize(found.len() * 2, 0);
    }
}

/// `Ok(None)` only when the kernel says that no such process lives. It says so of a
/// zombie too.
fn info(pid: i32) -> Result<Option<libc::proc_bsdinfo>> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: the kernel writes at most `size` bytes into the storage of that size.
    let count = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if count == size {
        // SAFETY: the kernel filled the whole record.
        return Ok(Some(unsafe { info.assume_init() }));
    }
    let error = Error::last_os_error();
    match error.raw_os_error() {
        // A short record is never a definite answer.
        _ if count > 0 => Err(ErrorKind::InvalidData.into()),
        Some(libc::ESRCH) => Ok(None),
        _ => Err(error),
    }
}

fn path(pid: i32) -> Option<String> {
    let mut path = [0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the kernel writes at most as many bytes as the buffer has.
    let length = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    let length = usize::try_from(length).ok().filter(|length| *length > 0)?;
    Some(String::from_utf8_lossy(path.get(..length)?).into_owned())
}

/// The command line as `ps` prints it. The kernel reads it from the process's own memory.
fn arguments(pid: i32) -> Option<String> {
    // The most that the arguments and the environment of a process can take.
    let mut data = vec![0_u8; 1 << 20];
    let mut size = data.len();
    let mut query = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    // SAFETY: the kernel writes at most `size` bytes into the buffer and the count into `size`.
    let status = unsafe {
        libc::sysctl(
            query.as_mut_ptr(),
            query.len() as u32,
            data.as_mut_ptr().cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return None;
    }
    // The number of arguments, the program's path, zeros up to a boundary, the arguments.
    let (count, rest) = data.get(..size)?.split_first_chunk::<4>()?;
    let path = rest.iter().position(|byte| *byte == 0)?;
    let zeros = rest[path..].iter().position(|byte| *byte != 0)?;
    let arguments: Vec<_> = rest[path + zeros..]
        .split(|byte| *byte == 0)
        .take(usize::try_from(i32::from_ne_bytes(*count)).ok()?)
        .map(String::from_utf8_lossy)
        .collect();
    Some(arguments.join(" "))
}

fn text(name: &[c_char]) -> String {
    let bytes: Vec<u8> = name.iter().map(|byte| *byte as u8).chain([0]).collect();
    CStr::from_bytes_until_nul(&bytes)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}
