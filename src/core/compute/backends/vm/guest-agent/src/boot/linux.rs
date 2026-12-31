//! The system calls of a guest boot. Only PID 1 runs them.

use super::{Candidate, MKFS, discover, launch_mount, mkfs, require_blank, watch};
use crate::listener::vsock;
use canaveral_agent_protocol::boot::{
    AGENT_PATH, AGENT_VSOCK_PORT, LAUNCH_DIRECTORY, LAUNCH_FILE, Launch, MAX_LAUNCH_BYTES,
    REST_VSOCK_PORT, Result, boot_attempt, launch_serial, sandbox_target,
};
use rustix::fs::{Mode, OFlags, fstatfs, fstatvfs, major, minor, openat, statvfs};
use rustix::fs::{StatVfs, StatVfsMountFlags};
use rustix::mount::MountFlags;
use rustix::process::{Pid, WaitOptions};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt, fchown};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use uuid::Uuid;

const WORKSPACE: &str = "/workspace";
/// The user and group of the agent and of everything it starts.
const WORKLOAD: u32 = 1000;
const EXT4_MAGIC: u64 = 0xef53;
const POLL: Duration = Duration::from_millis(5);
/// How long programs may take to end by themselves before a pause.
const REST_GRACE: Duration = Duration::from_secs(5);

/// Set once the node asked for a pause. PID 1 then outlives the agent.
static RESTING: AtomicBool = AtomicBool::new(false);

/// Boot the guest and supervise its agent. Returns when the boot was refused
/// or a sandbox's agent ended; the kernel panics once PID 1 exits.
pub fn run() -> ExitCode {
    match boot() {
        Ok((agent, Guest::Launched)) => supervise(&agent),
        // The panic ends the machine, so the node sees it stop.
        Ok((agent, Guest::Sandbox)) => {
            let ended = watch(Pid::from_child(&agent), rustix::process::wait);
            while RESTING.load(Ordering::SeqCst) {
                while let Ok(Some(_)) = rustix::process::wait(WaitOptions::NOHANG) {}
                std::thread::sleep(POLL);
            }
            eprintln!("{ended}");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("guest boot refused: {error}");
            ExitCode::FAILURE
        }
    }
}

enum Guest {
    /// A read-only root filesystem, a launch medium and a workspace disk.
    Launched,
    /// One private root disk that only this sandbox ever uses.
    Sandbox,
}

fn boot() -> Result<(Child, Guest)> {
    if std::process::id() != 1 || !rustix::process::geteuid().is_root() {
        return Err("guest boot requires root Linux PID 1".into());
    }
    let base = MountFlags::NOSUID | MountFlags::NODEV;
    let fixed = base | MountFlags::NOEXEC;
    mount("proc", "/proc", "proc", fixed, "")?;
    mount("sysfs", "/sys", "sysfs", fixed | MountFlags::RDONLY, "")?;
    let sandbox = sandbox_target(&fs::read_to_string("/proc/cmdline")?)?;
    // Without a bootstrap in front of it, the kernel mounts /dev itself.
    if sandbox.is_none() || !mounted_at(&fs::read_to_string("/proc/self/mountinfo")?, "/dev") {
        mount(
            "devtmpfs",
            "/dev",
            "devtmpfs",
            MountFlags::NOSUID,
            "mode=0755",
        )?;
    }
    // Terminals need pseudo-terminals.
    mount(
        "devpts",
        "/dev/pts",
        "devpts",
        MountFlags::NOSUID | MountFlags::NOEXEC,
        "mode=0620,ptmxmode=0666",
    )?;
    let launch = if sandbox.is_some() {
        grow_root()?;
        None
    } else {
        if !flag(&statvfs("/")?, StatVfsMountFlags::RDONLY) {
            return Err("root must be read-only".into());
        }
        Some(read_launch()?)
    };
    mount("tmpfs", "/tmp", "tmpfs", base, "size=16777216,mode=1777")?;
    mount("tmpfs", "/run", "tmpfs", fixed, "size=1048576,mode=0755")?;
    // Network streams reach services on the guest's loopback interface.
    loopback()?;
    match (launch, sandbox) {
        (Some(launch), _) => {
            prepare_workspace(&launch)?;
            Ok((start_agent(launch.target)?, Guest::Launched))
        }
        (None, Some(target)) => {
            bind_workspace()?;
            // A program in the guest could take the port once the agent runs.
            serve_rest(vsock::listen(REST_VSOCK_PORT)?)?;
            Ok((start_agent(target)?, Guest::Sandbox))
        }
        (None, None) => Err("missing launch".into()),
    }
}

fn mounted_at(mountinfo: &str, path: &str) -> bool {
    mountinfo
        .lines()
        .any(|line| line.split_whitespace().nth(4) == Some(path))
}

/// Grow the root filesystem to the size of its disk. The node made the disk as
/// large as the lease allows, and the image inside it is usually smaller.
fn grow_root() -> Result<()> {
    // _IOW('f', 16, __u64) from the kernel's fs/ext4/ext4.h.
    const EXT4_IOC_RESIZE_FS: u32 = 0x4008_6610;
    let root = File::open("/")?;
    let filesystem = fstatfs(&root)?;
    if filesystem.f_type as u64 != EXT4_MAGIC
        || flag(&fstatvfs(&root)?, StatVfsMountFlags::RDONLY)
        || filesystem.f_bsize <= 0
    {
        return Err("a sandbox needs a writable ext4 root".into());
    }
    let disk = root.metadata()?.dev();
    let sectors: u64 = fs::read_to_string(format!("/sys/dev/block/{}/size", device(disk)))?
        .trim()
        .parse()?;
    let blocks = sectors.checked_mul(512).ok_or("block size overflow")? / filesystem.f_bsize as u64;
    // SAFETY: the operation reads one u64, and the descriptor is open.
    if unsafe { libc::ioctl(root.as_raw_fd(), EXT4_IOC_RESIZE_FS as _, &blocks) } != 0 {
        let error = io::Error::last_os_error();
        return Err(format!("cannot grow the root filesystem: {error}").into());
    }
    Ok(())
}

/// Make the workspace directory of a sandbox the root of its own mount, as
/// the agent requires. It shares the disk with the root filesystem.
fn bind_workspace() -> Result<()> {
    fs::create_dir_all(WORKSPACE)?;
    let root = File::open(WORKSPACE)?;
    fchown(&root, Some(WORKLOAD), Some(WORKLOAD))?;
    root.set_permissions(fs::Permissions::from_mode(0o700))?;
    let flags = MountFlags::NOSUID | MountFlags::NODEV;
    mount(WORKSPACE, WORKSPACE, "", MountFlags::BIND, "")?;
    rustix::mount::mount_remount(WORKSPACE, MountFlags::BIND | flags, "")
        .map_err(|error| format!("cannot restrict {WORKSPACE}: {error}").into())
}

fn mount(source: &str, target: &str, kind: &str, flags: MountFlags, data: &str) -> Result<()> {
    fs::create_dir_all(target)?;
    rustix::mount::mount(source, target, kind, flags, &*CString::new(data)?)
        .map_err(|error| format!("cannot mount {target}: {error}").into())
}

fn flag(filesystem: &StatVfs, flag: StatVfsMountFlags) -> bool {
    filesystem.f_flag.contains(flag)
}

fn device(id: u64) -> String {
    format!("{}:{}", major(id), minor(id))
}

/// Read the launch from a medium whose serial and content both name the
/// boot attempt on the kernel command line. mountinfo and sysfs come from
/// the kernel mounts above, never from the root filesystem.
fn read_launch() -> Result<Launch> {
    let medium = launch_mount(&fs::read_to_string("/proc/self/mountinfo")?)?;
    let attempt = boot_attempt(&fs::read_to_string("/proc/cmdline")?)?;
    let serial = fs::read_to_string(format!("/sys/dev/block/{medium}/serial"))?;
    if serial.trim() != launch_serial(attempt) {
        return Err("launch medium provenance mismatch".into());
    }
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(LAUNCH_DIRECTORY)?;
    let found = directory.metadata()?;
    if found.uid() != 0 || found.mode() & 0o777 != 0o700 || device(found.dev()) != medium {
        return Err("unsafe launch directory".into());
    }
    let file = File::from(openat(
        &directory,
        LAUNCH_FILE,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let found = file.metadata()?;
    if !found.is_file()
        || found.uid() != 0
        || found.mode() & 0o777 != 0o400
        || device(found.dev()) != medium
    {
        return Err("unsafe launch file".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_LAUNCH_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    let launch = Launch::parse(&bytes)?;
    if launch.boot_attempt != attempt {
        return Err("boot nonce mismatch".into());
    }
    Ok(launch)
}

/// Format the launch's blank disk once and mount it as the workspace, the
/// root of its own mount as the agent requires.
fn prepare_workspace(launch: &Launch) -> Result<()> {
    // Compare the tool before anything destructive.
    require_mkfs(&launch.manifest.tool_versions["mkfsExt4"])?;
    let (disk, device) = open_workspace_disk(launch)?;
    // The claim, mkfs and mount act on the descriptor checked above, not on
    // a second lookup in /dev. It stays open through all three.
    let source = format!("/proc/{}/fd/{}", std::process::id(), disk.as_raw_fd());
    {
        // The kernel refuses this open while a mount, a device mapper target
        // or another exclusive open uses the disk, and refuses those until
        // the scan is done. mkfs and then the mount each need the same claim
        // for themselves and fail while it is held here, so it ends first.
        let mut claim = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_EXCL)
            .open(&source)
            .map_err(|error| format!("cannot claim the workspace device: {error}"))?;
        require_blank(&mut claim, launch.workspace.bytes)?;
    }
    finish(&mut mkfs(&source).spawn()?, Duration::from_secs(120))?;
    let flags = MountFlags::NOSUID | MountFlags::NODEV;
    mount(&source, WORKSPACE, "ext4", flags, "")?;
    let root = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(WORKSPACE)?;
    fchown(&root, Some(WORKLOAD), Some(WORKLOAD))?;
    root.set_permissions(fs::Permissions::from_mode(0o700))?;
    let found = root.metadata()?;
    let options = fstatvfs(&root)?;
    if found.dev() != device
        || (found.uid(), found.gid()) != (WORKLOAD, WORKLOAD)
        || found.mode() & 0o7777 != 0o700
        || fstatfs(&root)?.f_type as u64 != EXT4_MAGIC
        || !flag(&options, StatVfsMountFlags::NOSUID)
        || !flag(&options, StatVfsMountFlags::NODEV)
        || flag(&options, StatVfsMountFlags::RDONLY)
        || flag(&options, StatVfsMountFlags::NOEXEC)
    {
        return Err("workspace mount verification failed".into());
    }
    Ok(())
}

/// Open the one disk with the workspace's serial and return it with its
/// device number.
fn open_workspace_disk(launch: &Launch) -> Result<(File, u64)> {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo")?;
    let mut candidates = Vec::new();
    let mut devices = Vec::new();
    for entry in fs::read_dir("/sys/block")? {
        let entry = entry?;
        let path = entry.path();
        let serial = match fs::read_to_string(path.join("serial")) {
            Ok(serial) => serial.trim().to_owned(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if serial != launch.workspace.serial {
            continue;
        }
        let sectors: u64 = fs::read_to_string(path.join("size"))?.trim().parse()?;
        let mut partitioned = path.join("partition").try_exists()?;
        for child in fs::read_dir(&path)? {
            let child = child?;
            partitioned |=
                child.file_type()?.is_dir() && child.path().join("partition").try_exists()?;
        }
        candidates.push(Candidate {
            serial,
            bytes: sectors.checked_mul(512).ok_or("block size overflow")?,
            partitioned,
            held: fs::read_dir(path.join("holders"))?.next().is_some(),
            mounted: mounted(&mountinfo, &fs::canonicalize(&path)?)?,
        });
        devices.push((entry.file_name(), fs::read_to_string(path.join("dev"))?));
    }
    let index = discover(
        &candidates,
        &launch.workspace.serial,
        launch.workspace.bytes,
    )?;
    let (name, number) = &devices[index];
    // Only mkfs opens the disk for writing.
    let mut disk = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(Path::new("/dev").join(name))?;
    let found = disk.metadata()?;
    if !found.file_type().is_block_device() || device(found.rdev()) != number.trim() {
        return Err("workspace device identity mismatch".into());
    }
    if disk.seek(SeekFrom::End(0))? != launch.workspace.bytes {
        return Err("workspace device size mismatch".into());
    }
    Ok((disk, found.rdev()))
}

/// Whether any mount uses `block`, a canonical sysfs path, or a partition
/// below it.
fn mounted(mountinfo: &str, block: &Path) -> Result<bool> {
    for line in mountinfo.lines() {
        let number = line.split_whitespace().nth(2).ok_or("invalid mountinfo")?;
        let path = Path::new("/sys/dev/block").join(number);
        if path.try_exists()? && fs::canonicalize(path)?.starts_with(block) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Require the version line recorded when the root filesystem was built.
fn require_mkfs(pin: &str) -> Result<()> {
    let mut mkfs = Command::new(MKFS)
        .arg("-V")
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    // A tool that fills the pipe is killed at the deadline.
    finish(&mut mkfs, Duration::from_secs(2))?;
    let mut output = String::new();
    let pipe = mkfs.stderr.take().ok_or("missing mkfs.ext4 output")?;
    pipe.take(4096).read_to_string(&mut output)?;
    if output.lines().next() != Some(pin) {
        return Err("mkfs.ext4 version mismatch".into());
    }
    Ok(())
}

fn finish(child: &mut Child, limit: Duration) -> Result<()> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(format!("mkfs.ext4 failed: {status}").into())
            };
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err("mkfs.ext4 timed out".into());
        }
        std::thread::sleep(POLL);
    }
}

/// Bring up 127.0.0.1/8 on the loopback interface.
fn loopback() -> Result<()> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0")?;
    // SAFETY: `ifreq` is integers and a union of integers and pointers, for
    // which all zeros is a valid value.
    let mut request: libc::ifreq = unsafe { std::mem::zeroed() };
    request.ifr_name[0] = b'l' as libc::c_char;
    request.ifr_name[1] = b'o' as libc::c_char;
    let call = |operation: libc::c_ulong, request: &mut libc::ifreq| {
        // SAFETY: each operation below reads or writes one `ifreq`, and the
        // socket is open. The request type differs between C libraries.
        if unsafe { libc::ioctl(socket.as_raw_fd(), operation as _, request) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    for (operation, address) in [
        (libc::SIOCSIFADDR, [127, 0, 0, 1]),
        (libc::SIOCSIFNETMASK, [255, 0, 0, 0]),
    ] {
        let address = libc::sockaddr_in {
            sin_family: libc::AF_INET as libc::sa_family_t,
            sin_port: 0,
            sin_addr: libc::in_addr {
                s_addr: u32::from_ne_bytes(address),
            },
            sin_zero: [0; 8],
        };
        // SAFETY: `sockaddr_in` and `sockaddr` have the same size and any
        // bytes are valid for both.
        request.ifr_ifru.ifru_addr =
            unsafe { std::mem::transmute::<libc::sockaddr_in, libc::sockaddr>(address) };
        call(operation as _, &mut request)?;
    }
    call(libc::SIOCGIFFLAGS as _, &mut request)?;
    // SAFETY: the successful call above filled the flags.
    let flags = unsafe { request.ifr_ifru.ifru_flags };
    request.ifr_ifru.ifru_flags = flags | (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
    call(libc::SIOCSIFFLAGS as _, &mut request)?;
    Ok(())
}

/// Start this executable again as the workload user. Everything that can
/// refuse the boot has run by now, so the node reaches the port only on a
/// guest that can serve it.
fn start_agent(target: Uuid) -> Result<Child> {
    let id = WORKLOAD.to_string();
    let mut agent = Command::new(AGENT_PATH);
    agent
        .args([WORKSPACE, &id, &id, &target.to_string()])
        .arg(format!("vsock:{AGENT_VSOCK_PORT}"))
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .current_dir("/")
        .stdin(Stdio::null())
        .process_group(0)
        // As root, setting the user also clears the supplementary groups.
        .gid(WORKLOAD)
        .uid(WORKLOAD);
    // SAFETY: the closure makes one system call and does not allocate.
    unsafe {
        agent.pre_exec(|| Ok(rustix::thread::set_no_new_privs(true)?));
    }
    Ok(agent.spawn()?)
}

/// Wait for the node to pause this sandbox. The node asks again when it lost
/// the answer.
fn serve_rest(socket: OwnedFd) -> Result<()> {
    std::thread::Builder::new().spawn(move || {
        let mut rested = false;
        loop {
            let Ok(node) = rustix::net::accept_with(&socket, rustix::net::SocketFlags::CLOEXEC)
            else {
                std::thread::sleep(POLL);
                continue;
            };
            if !vsock::peer_is_host(node.as_fd()) {
                continue;
            }
            if !rested {
                rest();
                rested = true;
            }
            let _ = rustix::io::write(&node, &[1]);
        }
    })?;
    Ok(())
}

/// End every program and write all files to the disk. The main thread reaps.
fn rest() {
    RESTING.store(true, Ordering::SeqCst);
    for (signal, limit) in [(libc::SIGTERM, REST_GRACE), (libc::SIGKILL, REST_GRACE)] {
        // SAFETY: PID 1 of the guest signals every other process in it.
        unsafe { libc::kill(-1, signal) };
        let until = Instant::now() + limit;
        while children() && Instant::now() < until {
            std::thread::sleep(POLL);
        }
    }
    rustix::fs::sync();
    // The next boot then has no journal to replay. Without it the files are
    // safe too.
    let _ = rustix::mount::mount_remount("/", MountFlags::RDONLY, "");
}

/// Whether a process is left. Every orphan becomes a child of PID 1.
fn children() -> bool {
    use rustix::process::{WaitId, WaitIdOptions, waitid};
    let look = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    !matches!(waitid(WaitId::All, look), Err(rustix::io::Errno::CHILD))
}

/// Reap every process the guest orphans until the agent ends or is stopped,
/// then kill everything and hold the guest. The node sees the channel close
/// and stops the machine; nothing restarts in it.
fn supervise(agent: &Child) -> ! {
    eprintln!("{}", watch(Pid::from_child(agent), rustix::process::wait));
    loop {
        // SAFETY: PID 1 of the guest signals every other process in it.
        unsafe { libc::kill(-1, libc::SIGKILL) };
        while let Ok(Some(_)) = rustix::process::wait(WaitOptions::NOHANG) {}
        std::thread::sleep(Duration::from_millis(100));
    }
}
