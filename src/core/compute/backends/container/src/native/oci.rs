use crate::attached_volumes::{self, DirectoryMount};
use crate::{AttachedNetwork, ContainerSpec, Error, spec::is_launcher};
use serde_json::json;

#[cfg(target_os = "linux")]
pub(crate) const SPEC_TYPE: &str = "types.containerd.io/opencontainers/runtime-spec/1/Spec";
pub(super) const OWNER: &str = "canaveral.execution";
const CLONE_NAMESPACE_MASK: u64 = 0x7e02_0080;
const LINUX_ENOSYS: u32 = 38;

// Moby default allows these x86-64 ABI entries. Each row names the
// unfiltered equivalent already in our common allowlist.
// Compare Linux's syscall_64.tbl with the ARM64 asm-generic ABI when updating.
const X86_ALIASES: &[(&str, &str)] = &[
    ("access", "faccessat"),
    ("creat", "openat"),
    ("dup2", "dup3"),
    ("epoll_create", "epoll_create1"),
    ("epoll_wait", "epoll_pwait"),
    ("eventfd", "eventfd2"),
    ("getdents", "getdents64"),
    ("getpgrp", "getpgid"),
    ("lstat", "newfstatat"),
    ("mkdir", "mkdirat"),
    ("open", "openat"),
    ("pause", "rt_sigsuspend"),
    ("pipe", "pipe2"),
    ("poll", "ppoll"),
    ("readlink", "readlinkat"),
    ("rename", "renameat"),
    ("rmdir", "unlinkat"),
    ("select", "pselect6"),
    ("stat", "newfstatat"),
    ("time", "clock_gettime"),
    ("unlink", "unlinkat"),
];

// These argumentless ABI entries use fixed flags in the kernel. Apply the
// same namespace mask as clone before admitting either entry.
const X86_FIXED_CLONES: &[(&str, u64)] = &[
    ("fork", 0x11),    // SIGCHLD
    ("vfork", 0x4111), // CLONE_VFORK | CLONE_VM | SIGCHLD
];

// What a plugin may ask for on top of the common list. Early writes of a
// server's own files harm nobody else.
const GIVEN: [&str; 1] = ["sync_file_range"];

/// Whether a container may get this system call because its plugin asks.
pub fn may_give(call: &str) -> bool {
    GIVEN.contains(&call)
}

// SOCK_NONBLOCK and SOCK_CLOEXEC may accompany either socket type.
const SOCKET_TYPE_MASK: u64 = 0xffff_ffff & !(0x800 | 0x8_0000);
// The kernel reads the protocol as an int. A program may leave anything in
// the upper half of the register, and that must not refuse its socket.
const PROTOCOL_MASK: u64 = 0xffff_ffff;

// The kernel loads a protocol's module when a process first asks for it, so
// an open socket() call lets any workload add code to the host's kernel.
// (type, protocols): TCP and MPTCP streams, and UDP datagrams. Go asks for
// MPTCP whenever it listens. Zero selects the type's default.
const INTERNET_SOCKETS: [(u64, &[u64]); 2] = [(1, &[0, 6, 262]), (2, &[0, 17])];

/// The descriptions that this release may find on a host, oldest first. A
/// host knows its own containers by comparing the stored description byte for
/// byte with one it writes itself, so a change to it needs an entry here.
/// Containers are created with the newest alone. Drop an entry once no
/// supported upgrade starts from a release that wrote it.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Rendering {
    /// Checks only the address family of an internet socket, as 0.10.0-rc.1
    /// did. Frozen in `oci.json`.
    AnyProtocol,
    /// Limits internet sockets to TCP and UDP.
    TcpAndUdp,
    /// Any port can be listened on, and `/run` is writable memory.
    LowPorts,
    /// File modes, file locks and the parent death signal are allowed.
    FileCalls,
}

impl Rendering {
    pub(super) const CURRENT: Self = Self::FileCalls;
    pub(super) const ALL: [Self; 4] = [
        Self::FileCalls,
        Self::LowPorts,
        Self::TcpAndUdp,
        Self::AnyProtocol,
    ];
}

pub(super) fn spec(
    member: &ContainerSpec,
    cgroup: &str,
    owner: &str,
    network: Option<&AttachedNetwork>,
    directories: &[DirectoryMount<'_>],
    system_calls: &[&str],
    rendering: Rendering,
) -> Result<Vec<u8>, Error> {
    render(
        member,
        cgroup,
        owner,
        network,
        directories,
        system_calls,
        std::env::consts::ARCH,
        rendering,
    )
}

fn internet_socket_rules(rendering: Rendering) -> Vec<serde_json::Value> {
    let mut rules = Vec::new();
    for family in [2, 10] {
        let family = json!({"index":0,"value":family,"op":"SCMP_CMP_EQ"});
        if rendering < Rendering::TcpAndUdp {
            rules.push(json!({"names":["socket"],"action":"SCMP_ACT_ALLOW","args":[family]}));
            continue;
        }
        for (kind, protocols) in INTERNET_SOCKETS {
            for protocol in protocols {
                rules.push(json!({"names":["socket"],"action":"SCMP_ACT_ALLOW","args":[
                    family,
                    {"index":1,"value":SOCKET_TYPE_MASK,"valueTwo":kind,"op":"SCMP_CMP_MASKED_EQ"},
                    {"index":2,"value":PROTOCOL_MASK,"valueTwo":protocol,"op":"SCMP_CMP_MASKED_EQ"}
                ]}));
            }
        }
    }
    rules
}

#[cfg(test)]
fn matches_spec(
    member: &ContainerSpec,
    cgroup: &str,
    owner: &str,
    network: Option<&AttachedNetwork>,
    directories: &[DirectoryMount<'_>],
    actual: &[u8],
    architecture: &str,
) -> Result<bool, Error> {
    Ok(actual
        == render(
            member,
            cgroup,
            owner,
            network,
            directories,
            &[],
            architecture,
            Rendering::CURRENT,
        )?)
}

#[allow(
    clippy::too_many_arguments,
    reason = "every argument is a separate fact"
)]
fn render(
    member: &ContainerSpec,
    cgroup: &str,
    owner: &str,
    network: Option<&AttachedNetwork>,
    directories: &[DirectoryMount<'_>],
    system_calls: &[&str],
    arch: &str,
    rendering: Rendering,
) -> Result<Vec<u8>, Error> {
    if !system_calls.iter().all(|call| may_give(call)) {
        return Err(Error::EngineRejected);
    }
    if !attached_volumes::matches(member, directories) {
        return Err(Error::PrivateDirectory);
    }
    let annotation = if network.is_some() {
        "attached-project"
    } else {
        "isolated-placeholder"
    };
    let architecture = match arch {
        "x86_64" => "SCMP_ARCH_X86_64",
        "aarch64" => "SCMP_ARCH_AARCH64",
        _ => return Err(Error::EngineUnavailable),
    };
    let environment: Vec<_> = member
        .environment
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    // Moby's Apache-2.0 default is a compatibility reference. This list is a
    // deliberately smaller independent allowlist. See the crate contract.
    // Allow ordinary application I/O, memory, process and thread operations.
    // Administrative interfaces (including namespace changes, mounting, BPF,
    // ptrace, keyrings and kernel modules) are denied by default.
    let mut syscalls = vec![
        "access",
        "arch_prctl",
        "bind",
        "brk",
        "capget",
        "chdir",
        "clock_gettime",
        "clock_nanosleep",
        "close",
        "close_range",
        "connect",
        "dup",
        "dup2",
        "dup3",
        "epoll_create1",
        "epoll_ctl",
        "epoll_pwait",
        "epoll_pwait2",
        "epoll_wait",
        "eventfd2",
        "execve",
        "execveat",
        "exit",
        "exit_group",
        "faccessat",
        "faccessat2",
        "fcntl",
        "fstat",
        "fstatfs",
        "futex",
        "getcwd",
        "getdents64",
        "getegid",
        "geteuid",
        "getgid",
        "getgroups",
        "getpeername",
        "getpgid",
        "getpid",
        "getppid",
        "getrandom",
        "getrlimit",
        "getrusage",
        "getsockname",
        "getsockopt",
        "gettid",
        "gettimeofday",
        "getuid",
        "ioctl",
        "kill",
        "listen",
        "lseek",
        "madvise",
        "membarrier",
        "mmap",
        "mprotect",
        "mremap",
        "munmap",
        "nanosleep",
        "newfstatat",
        "openat",
        "pipe2",
        "poll",
        "ppoll",
        "pread64",
        "preadv",
        "prlimit64",
        "pselect6",
        "pwrite64",
        "pwritev",
        "read",
        "readlink",
        "readlinkat",
        "readv",
        "recvfrom",
        "recvmmsg",
        "recvmsg",
        "restart_syscall",
        "rseq",
        "rt_sigaction",
        "rt_sigpending",
        "rt_sigprocmask",
        "rt_sigreturn",
        "rt_sigsuspend",
        "rt_sigtimedwait",
        "sched_getaffinity",
        "sched_yield",
        "select",
        // Transfer between already-open readable and writable descriptors.
        "sendfile",
        "sendmmsg",
        "sendmsg",
        "sendto",
        "set_robust_list",
        "set_tid_address",
        "setpgid",
        "setsid",
        "setsockopt",
        "shutdown",
        "sigaltstack",
        "stat",
        "statfs",
        "statx",
        "sysinfo",
        "tgkill",
        "umask",
        "uname",
        "wait4",
        "waitid",
        "write",
        "writev",
        "accept",
        "accept4",
        "fallocate",
        "fdatasync",
        "ftruncate",
        "fsync",
        "mkdir",
        "mkdirat",
        "renameat",
        "renameat2",
        "rmdir",
        "sched_setaffinity",
        "unlink",
        "unlinkat",
    ];
    // Keep the historical ordering for exact OCI ownership checks. Names
    // without an ARM64 syscall number have no effect on that architecture.
    if arch == "x86_64" {
        let aliases: Vec<_> = X86_ALIASES
            .iter()
            .filter(|(legacy, modern)| syscalls.contains(modern) && !syscalls.contains(legacy))
            .map(|&(legacy, _)| legacy)
            .collect();
        syscalls.extend(aliases);
        syscalls.extend(
            X86_FIXED_CLONES.iter().filter_map(|&(legacy, flags)| {
                (flags & CLONE_NAMESPACE_MASK == 0).then_some(legacy)
            }),
        );
    }
    let namespaces: Vec<_> = ["pid", "network", "ipc", "uts", "mount", "cgroup"]
        .into_iter()
        .map(|kind| match network {
            Some(network) if kind == "network" => {
                json!({"type":kind, "path":network.namespace_path()})
            }
            _ => json!({"type":kind}),
        })
        .collect();
    let mut mounts = vec![
        json!({"destination":"/proc","type":"proc","source":"proc","options":["nosuid","noexec","nodev"]}),
        json!({"destination":"/dev","type":"tmpfs","source":"tmpfs","options":["nosuid","noexec","mode=755","size=65536k"]}),
        json!({"destination":"/tmp","type":"tmpfs","source":"tmpfs","options":["nosuid","noexec","nodev","mode=1777","size=65536k"]}),
    ];
    if rendering >= Rendering::LowPorts {
        // Most servers keep a process ID or socket here. The image's own
        // directories in it are copied, with who may write to them. Its pages
        // count against the container's memory limit, like those of /tmp.
        mounts.push(json!({
            "destination":"/run",
            "type":"tmpfs",
            "source":"tmpfs",
            "options":["nosuid","noexec","nodev","tmpcopyup","mode=1777","size=65536k"]
        }));
    }
    if let Some(network) = network {
        mounts.push(json!({
            "destination":"/etc/resolv.conf",
            "type":"bind",
            "source":network.resolver_path(),
            "options":["bind","ro","nosuid","nodev","noexec"]
        }));
    }
    for folder in &member.temporary_folders {
        // The image's own files there are copied in, like those of /run.
        mounts.push(json!({
            "destination":folder,
            "type":"tmpfs",
            "source":"tmpfs",
            "options":["nosuid","noexec","nodev","tmpcopyup","mode=1777",
                format!("size={}k", canaveral_domain_container::TEMPORARY_FOLDER_BYTES >> 10)]
        }));
    }
    for directory in directories {
        let access = if directory.mount.read_only {
            "ro"
        } else {
            "rw"
        };
        mounts.push(json!({
            "destination":directory.mount.destination,
            "type":"bind",
            "source":directory.source,
            "options": if is_launcher(directory.mount) {
                json!(["bind",access,"nosuid","nodev"])
            } else {
                json!(["bind",access,"nosuid","nodev","noexec"])
            }
        }));
    }
    let mut value = json!({
        "ociVersion": "1.1.0",
        "process": {
            "terminal": false, "user": {"uid": 65534, "gid": 65534},
            "args": member.process(), "env": environment,
            "cwd": member.working_directory.as_deref().unwrap_or("/"),
            "noNewPrivileges": true, "oomScoreAdj": 1000,
            "rlimits": [
                {"type":"RLIMIT_CORE","hard":0,"soft":0},
                {"type":"RLIMIT_NOFILE","hard":1024,"soft":1024}
            ],
            "capabilities": {"bounding":[],"effective":[],"inheritable":[],"permitted":[],"ambient":[]}
        },
        "root": {"path":"rootfs", "readonly":true},
        "hostname": "container",
        "mounts": mounts,
        "linux": {
            "namespaces": namespaces,
            "cgroupsPath": cgroup,
            "resources": {
                "devices": [{"allow":false,"access":"rwm"}],
                "cpu":{"quota":u64::from(member.limits.cpu_millis)*100,"period":100_000},
                "memory":{"limit":member.limits.memory_bytes,"swap":member.limits.memory_bytes},
                "pids":{"limit":member.limits.processes}
            },
            "maskedPaths":["/proc/acpi","/proc/kcore","/proc/keys","/proc/latency_stats","/proc/timer_list","/proc/scsi","/proc/sched_debug","/proc/timer_stats","/proc/interrupts","/proc/uptime","/sys/firmware"],
            "readonlyPaths":["/proc/asound","/proc/bus","/proc/fs","/proc/irq","/proc/sys","/proc/sysrq-trigger"],
            "seccomp": {
                "defaultAction":"SCMP_ACT_ERRNO",
                "architectures":[architecture],
                "syscalls":[
                    {"names":syscalls,"action":"SCMP_ACT_ALLOW"},
                    {"names":["clone"],"action":"SCMP_ACT_ALLOW",
                     "args":[{"index":0,"value":CLONE_NAMESPACE_MASK,"valueTwo":0,"op":"SCMP_CMP_MASKED_EQ"}]},
                    {"names":["clone3"],"action":"SCMP_ACT_ERRNO","errnoRet":LINUX_ENOSYS},
                    {"names":["socket","socketpair"],"action":"SCMP_ACT_ALLOW",
                     "args":[{"index":0,"value":1,"op":"SCMP_CMP_EQ"}]},
                    {"names":["prctl"],"action":"SCMP_ACT_ALLOW",
                     "args":[{"index":0,"value":15,"op":"SCMP_CMP_EQ"}]},
                    {"names":["prctl"],"action":"SCMP_ACT_ALLOW",
                     "args":[{"index":0,"value":16,"op":"SCMP_CMP_EQ"}]},
                    {"names":["prctl"],"action":"SCMP_ACT_ALLOW",
                     "args":[{"index":0,"value":39,"op":"SCMP_CMP_EQ"}]}
                ]
            }
        },
        "annotations": {OWNER: owner, "canaveral.network": annotation}
    });
    if rendering >= Rendering::LowPorts {
        // The namespace is the project network's own, or the container's.
        // Only what runs in it can listen there, so a low port needs no
        // privilege. This gives the process no capability.
        value["linux"]["sysctl"] = json!({"net.ipv4.ip_unprivileged_port_start": "0"});
    }
    let rules = value["linux"]["seccomp"]["syscalls"]
        .as_array_mut()
        .expect("seccomp rules are a list");
    // Directly after the AF_UNIX rule, where the previous release had them.
    let unix = rules
        .iter()
        .position(|rule| rule["names"][0] == "socket")
        .expect("the AF_UNIX rule is present");
    rules.splice((unix + 1)..=unix, internet_socket_rules(rendering));
    if rendering >= Rendering::FileCalls {
        // Databases set the mode of their own files and lock them. A set-user-ID
        // bit gives nothing: a process owns only files of its own user, it can
        // gain no privilege, and no writable mount runs programs.
        rules.push(json!({"names":[
            "chmod", "fchmod", "fchmodat", "fchmodat2", "flock",
            // What else the official database images and other programs need to
            // start. Shared memory stays in the container's own IPC namespace
            // and counts towards its memory limit.
            "fchdir", "sched_getparam", "sched_getscheduler", "setitimer",
            "signalfd4", "shmat", "shmctl", "shmdt", "shmget",
            // A database empties the file of a dropped table by its path.
            "truncate",
        ],"action":"SCMP_ACT_ALLOW"}));
        // PR_SET_PDEATHSIG: a child asks to be told when its parent ends.
        rules.push(json!({"names":["prctl"],"action":"SCMP_ACT_ALLOW",
            "args":[{"index":0,"value":1,"op":"SCMP_CMP_EQ"}]}));
    }
    if !system_calls.is_empty() {
        rules.push(json!({"names":system_calls,"action":"SCMP_ACT_ALLOW"}));
    }
    // The directory pilot has only its own loopback interface. The .NET
    // network-change listener and libc getifaddrs use NETLINK_ROUTE. Allow
    // those two socket forms only in an isolated lab namespace, never on a
    // project network. No administrative capability is added.
    #[cfg(any(test, feature = "native-fixture"))]
    if network.is_none() && !directories.is_empty() {
        let rules = value["linux"]["seccomp"]["syscalls"]
            .as_array_mut()
            .unwrap();
        // A .NET File.Copy backup restores timestamps on the new file. The
        // root and read-only mounts stay immutable.
        let names: &[&str] = if rendering >= Rendering::FileCalls {
            &["utimensat"]
        } else {
            &["utimensat", "fchmod"]
        };
        rules.push(json!({"names":names,"action":"SCMP_ACT_ALLOW"}));
        for kind in [3, 3 | 0x80000] {
            // SOCK_RAW, optionally SOCK_CLOEXEC
            rules.push(json!({"names":["socket"],"action":"SCMP_ACT_ALLOW",
                "args":[
                    {"index":0,"value":16,"op":"SCMP_CMP_EQ"},
                    {"index":1,"value":kind,"op":"SCMP_CMP_EQ"},
                    {"index":2,"value":0,"op":"SCMP_CMP_EQ"}
                ]
            }));
        }
    }
    // Libc can retry newer syscalls such as pwritev2 through allowed older
    // interfaces when the kernel reports ENOSYS.
    value["linux"]["seccomp"]["defaultErrnoRet"] = json!(LINUX_ENOSYS);
    serde_json::to_vec(&value).map_err(|_| Error::EngineUnavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Limits;
    use serde_json::Value;
    use sha2::{Digest, Sha256};

    fn member() -> ContainerSpec {
        ContainerSpec {
            name: "fixture".to_owned().try_into().unwrap(),
            image: format!("registry.example/test@sha256:{}", "a".repeat(64))
                .try_into()
                .unwrap(),
            working_directory: None,
            temporary_folders: Vec::new(),
            command: vec!["/bin/process".into(), "fixture".into()],
            environment: [("LANG".into(), "C".into())].into(),
            secret_variables: Default::default(),
            limits: Limits {
                cpu_millis: 500,
                memory_bytes: 32 << 20,
                processes: 32,
            },
            volumes: Vec::new(),
            ports: Vec::new(),
            secrets: Vec::new(),
            profile: crate::Profile::Standard,
        }
    }

    fn actual(member: &ContainerSpec) -> Value {
        serde_json::from_slice(
            &spec(
                member,
                "/canaveral-fixture/r-fixture/member",
                "execution-fixture",
                None,
                &[],
                &[],
                Rendering::CURRENT,
            )
            .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn oci_directory_binds_require_exact_mounts_and_keep_the_sandbox() {
        use crate::{AttachmentId, Id, SecretId, SecretReference, VolumeMount};
        let id = |id| Id::try_from(uuid::Uuid::from_u128(id)).unwrap();
        let mounted = |id_number, destination: &str, read_only| VolumeMount {
            attachment: AttachmentId(id(id_number)),
            destination: destination.into(),
            read_only,
        };
        let mut member = member();
        member.volumes = vec![mounted(1, "/config", false), mounted(2, "/media", true)];
        let directories = [
            DirectoryMount {
                mount: &member.volumes[0],
                source: "/run/pilot/config",
            },
            DirectoryMount {
                mount: &member.volumes[1],
                source: "/run/pilot/media",
            },
        ];
        let cgroup = "/canaveral-fixture/r-fixture/member";
        let owner = "execution-fixture";
        let actual = spec(
            &member,
            cgroup,
            owner,
            None,
            &directories,
            &[],
            Rendering::CURRENT,
        )
        .unwrap();
        let doc: Value = serde_json::from_slice(&actual).unwrap();
        let original = actual_for(std::env::consts::ARCH);
        assert_eq!(doc["root"], original["root"]);
        assert_eq!(
            doc["process"]["capabilities"],
            original["process"]["capabilities"]
        );
        let mut policy = doc["linux"].clone();
        let rules = policy["seccomp"]["syscalls"].as_array_mut().unwrap();
        for kind in [0x80003, 3] {
            assert_eq!(
                rules.pop().unwrap(),
                json!({
                    "names":["socket"], "action":"SCMP_ACT_ALLOW","args":[
                        {"index":0,"value":16,"op":"SCMP_CMP_EQ"},
                        {"index":1,"value":kind,"op":"SCMP_CMP_EQ"},
                        {"index":2,"value":0,"op":"SCMP_CMP_EQ"}
                    ]
                })
            );
        }
        assert_eq!(
            rules.pop().unwrap(),
            json!({"names":["utimensat"],"action":"SCMP_ACT_ALLOW"})
        );
        assert_eq!(policy, original["linux"]);
        let network = crate::attached_network::fixture_network(
            id(1),
            crate::Execution {
                organisation: id(2),
                workload: id(3),
                generation: std::num::NonZeroU64::MIN,
                slot: 0,
                node_incarnation: std::num::NonZeroU64::MIN,
                permit: id(4),
            },
            1,
        );
        let attached: Value = serde_json::from_slice(
            &spec(
                &member,
                cgroup,
                owner,
                Some(&network),
                &directories,
                &[],
                Rendering::CURRENT,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(attached["linux"]["seccomp"], original["linux"]["seccomp"]);
        for (index, (destination, source, access)) in [
            ("/config", "/run/pilot/config", "rw"),
            ("/media", "/run/pilot/media", "ro"),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                doc["mounts"][index + 4],
                json!({
                    "destination": destination, "source": source, "type": "bind",
                    "options": ["bind", access, "nosuid", "nodev", "noexec"]
                })
            );
        }
        let compares = |bindings: &[DirectoryMount<'_>], bytes: &[u8]| {
            matches_spec(
                &member,
                cgroup,
                owner,
                None,
                bindings,
                bytes,
                std::env::consts::ARCH,
            )
        };
        assert!(compares(&directories, &actual).unwrap());
        assert!(compares(&directories[..1], &actual).is_err());
        let mut changed = doc;
        changed["mounts"][4]["source"] = json!("/run/pilot/replacement");
        assert!(!compares(&directories, &serde_json::to_vec(&changed).unwrap()).unwrap());
        changed["mounts"][4]["source"] = json!("/run/pilot/config");
        changed["mounts"][4]["options"][0] = json!("rbind");
        assert!(!compares(&directories, &serde_json::to_vec(&changed).unwrap()).unwrap());

        let mut invalid = member.clone();
        invalid.secrets.push(SecretReference {
            secret: SecretId(id(3)),
            destination: "/secret".into(),
        });
        assert!(
            spec(
                &invalid,
                cgroup,
                owner,
                None,
                &directories,
                &[],
                Rendering::CURRENT
            )
            .is_err()
        );
        invalid.secrets.clear();
        invalid.volumes.clear();
        assert!(
            spec(
                &invalid,
                cgroup,
                owner,
                None,
                &directories,
                &[],
                Rendering::CURRENT
            )
            .is_err()
        );

        for mount in [
            mounted(3, "/config", true),
            mounted(1, "/media", true),
            mounted(3, "/etc", true),
            mounted(3, "/config/subdir", true),
        ] {
            invalid.volumes = vec![member.volumes[0].clone(), mount];
            let bindings = [
                DirectoryMount {
                    mount: &invalid.volumes[0],
                    source: "/run/pilot/config",
                },
                DirectoryMount {
                    mount: &invalid.volumes[1],
                    source: "/run/pilot/media",
                },
            ];
            assert!(
                spec(
                    &invalid,
                    cgroup,
                    owner,
                    None,
                    &bindings,
                    &[],
                    Rendering::CURRENT
                )
                .is_err()
            );
        }
    }

    /// A changed fingerprint means that a host no longer knows the containers
    /// it already runs. Add a rendering instead of editing one.
    #[test]
    fn every_rendering_keeps_its_exact_bytes() {
        for (rendering, fingerprint) in [
            (
                Rendering::AnyProtocol,
                "9c5d8ed82735391fad5d2efbd6a4f8bb99ce49ff2705c78eda01a94e44ea2ba4",
            ),
            (
                Rendering::TcpAndUdp,
                "ce8d2804f7b1a89b482fe6db545aa87c02bacbe9906548717ed4790a326615a4",
            ),
            (
                Rendering::LowPorts,
                "90281ed30102f677a6a581c54242dd1f6f78ae44a0d582d720a5c48983dab6d0",
            ),
            (
                Rendering::FileCalls,
                "0b005af44c57147180e82caa40ec0acdf6497568ae4c676d4f4d4967949afc39",
            ),
        ] {
            assert_eq!(
                format!("{:x}", Sha256::digest(rendered("x86_64", rendering))),
                fingerprint,
                "{rendering:?}"
            );
        }
        let newest = Rendering::ALL.iter().max();
        assert_eq!(newest, Some(&Rendering::CURRENT));
    }

    #[test]
    fn only_a_new_container_gets_low_ports_and_a_writable_run() {
        let render = |rendering| -> Value {
            let document = spec(&member(), "/group", "owner", None, &[], &[], rendering);
            serde_json::from_slice(&document.unwrap()).unwrap()
        };
        let mut current = render(Rendering::LowPorts);
        assert_eq!(
            current["linux"]["sysctl"],
            json!({"net.ipv4.ip_unprivileged_port_start": "0"})
        );
        let run = current["mounts"].as_array_mut().unwrap().remove(3);
        assert_eq!(
            (&run["destination"], &run["type"]),
            (&json!("/run"), &json!("tmpfs"))
        );
        let options = run["options"].as_array().unwrap();
        for option in ["nosuid", "noexec", "nodev", "size=65536k"] {
            assert!(options.contains(&json!(option)), "{option}");
        }
        current["linux"].as_object_mut().unwrap().remove("sysctl");
        // Nothing else changes: same user, root, capabilities and calls.
        assert_eq!(current, render(Rendering::TcpAndUdp));
    }

    #[test]
    fn a_container_starts_in_the_directory_of_its_image() {
        let mut member = member();
        assert_eq!(actual(&member)["process"]["cwd"], "/");
        let before = serde_json::to_value(&member).unwrap();
        assert!(before.get("working_directory").is_none());
        // A journal from before this field still reads as the same container.
        let read: ContainerSpec = serde_json::from_value(before).unwrap();
        assert_eq!(read, member);
        member.working_directory = Some("/srv/app".into());
        assert_eq!(actual(&member)["process"]["cwd"], "/srv/app");
    }

    #[test]
    fn a_temporary_folder_is_bounded_memory_without_privileges() {
        let mut member = member();
        let without = actual(&member);
        member.temporary_folders = vec!["/var/cache/app".into()];
        let mut with = actual(&member);
        let mounts = with["mounts"].as_array_mut().unwrap();
        let folder = mounts.pop().unwrap();
        assert_eq!(
            folder,
            json!({"destination":"/var/cache/app","type":"tmpfs","source":"tmpfs",
                "options":["nosuid","noexec","nodev","tmpcopyup","mode=1777","size=65536k"]})
        );
        assert_eq!(with, without);
    }

    #[test]
    fn oci_golden() {
        // The first is what 0.10.0-rc.1 wrote.
        assert_golden(
            include_str!("../../tests/fixtures/oci.json"),
            Rendering::AnyProtocol,
        );
        assert_golden(
            include_str!("../../tests/fixtures/oci-tcp-udp.json"),
            Rendering::TcpAndUdp,
        );
        assert_eq!(actual(&member()), actual_for(std::env::consts::ARCH));
    }

    fn assert_golden(golden: &str, rendering: Rendering) {
        let parsed =
            |arch| -> Value { serde_json::from_slice(&rendered(arch, rendering)).unwrap() };
        let expected: Value = serde_json::from_str(golden).unwrap();
        assert_eq!(parsed("x86_64"), expected);
        let mut arm_expected = expected;
        arm_expected["linux"]["seccomp"]["architectures"] = json!(["SCMP_ARCH_AARCH64"]);
        let arm_syscalls = arm_expected["linux"]["seccomp"]["syscalls"][0]["names"]
            .as_array_mut()
            .unwrap();
        let last_common = arm_syscalls
            .iter()
            .position(|name| name == "unlinkat")
            .unwrap();
        arm_syscalls.truncate(last_common + 1);
        assert_eq!(parsed("aarch64"), arm_expected);
    }

    fn actual_for(arch: &str) -> Value {
        serde_json::from_slice(&rendered(arch, Rendering::CURRENT)).unwrap()
    }

    fn rendered(arch: &str, rendering: Rendering) -> Vec<u8> {
        render(
            &member(),
            "/canaveral-fixture/r-fixture/member",
            "execution-fixture",
            None,
            &[],
            &[],
            arch,
            rendering,
        )
        .unwrap()
    }

    #[test]
    fn attached_project_uses_exact_namespace_and_read_only_stub() {
        use crate::{Execution, Id};
        let id = |id| Id::try_from(uuid::Uuid::from_u128(id)).unwrap();
        let execution = Execution {
            organisation: id(1),
            workload: id(2),
            generation: std::num::NonZeroU64::MIN,
            slot: 0,
            node_incarnation: std::num::NonZeroU64::MIN,
            permit: id(3),
        };
        let network = crate::attached_network::fixture_network(id(4), execution, 5);
        let member = member();
        let cgroup = "/canaveral-fixture/r-fixture/member";
        let owner = "execution-fixture";
        let attached = spec(
            &member,
            cgroup,
            owner,
            Some(&network),
            &[],
            &[],
            Rendering::CURRENT,
        )
        .unwrap();
        let document: Value = serde_json::from_slice(&attached).unwrap();
        assert_eq!(
            document["annotations"]["canaveral.network"],
            "attached-project"
        );
        let namespaces = document["linux"]["namespaces"].as_array().unwrap();
        assert!(namespaces.contains(&json!({
            "type":"network", "path":"/run/fixture/namespace"
        })));
        assert!(!namespaces.contains(&json!({"type":"network"})));
        assert!(document["mounts"].as_array().unwrap().contains(&json!({
            "destination":"/etc/resolv.conf",
            "type":"bind",
            "source":"/run/fixture/resolv.conf",
            "options":["bind","ro","nosuid","nodev","noexec"]
        })));
        assert!(
            !matches_spec(
                &member,
                cgroup,
                owner,
                None,
                &[],
                &attached,
                std::env::consts::ARCH,
            )
            .unwrap()
        );
    }

    #[test]
    fn x86_fork_uses_current_profile() {
        let member = member();
        let cgroup = "/canaveral-fixture/r-fixture/member";
        let owner = "execution-fixture";
        let current = render(
            &member,
            cgroup,
            owner,
            None,
            &[],
            &[],
            "x86_64",
            Rendering::CURRENT,
        )
        .unwrap();
        assert!(matches_spec(&member, cgroup, owner, None, &[], &current, "x86_64").unwrap());
        assert!(!matches_spec(&member, cgroup, "foreign", None, &[], &current, "x86_64").unwrap());
        let x86 = actual_for("x86_64");
        let arm = actual_for("aarch64");
        for (profile, allow_fork) in [(x86, true), (arm, false)] {
            let rules = profile["linux"]["seccomp"]["syscalls"].as_array().unwrap();
            assert_eq!(
                rules.iter().any(|rule| rule["action"] == "SCMP_ACT_ALLOW"
                    && rule["names"].as_array().unwrap().contains(&json!("fork"))),
                allow_fork
            );
            assert!(rules.contains(&json!({
                "names":["clone"],"action":"SCMP_ACT_ALLOW",
                "args":[{"index":0,"value":0x7e02_0080_u64,"valueTwo":0,"op":"SCMP_CMP_MASKED_EQ"}]
            })));
            assert!(rules.contains(&json!({
                "names":["clone3"],"action":"SCMP_ACT_ERRNO","errnoRet":38
            })));
        }
    }

    #[test]
    fn x86_aliases_follow_the_unfiltered_generic_allowlist() {
        fn unfiltered(profile: &Value, name: &str) -> bool {
            profile["linux"]["seccomp"]["syscalls"]
                .as_array()
                .unwrap()
                .iter()
                .any(|rule| {
                    rule["action"] == "SCMP_ACT_ALLOW"
                        && rule["args"].is_null()
                        && rule["names"].as_array().unwrap().contains(&json!(name))
                })
        }

        let arm = actual_for("aarch64");
        let x86 = actual_for("x86_64");
        for &(legacy, modern) in X86_ALIASES {
            assert_eq!(
                unfiltered(&x86, legacy),
                unfiltered(&arm, modern),
                "{legacy} vs {modern}"
            );
        }
        for &(name, flags) in X86_FIXED_CLONES {
            assert_eq!(
                unfiltered(&x86, name),
                flags & CLONE_NAMESPACE_MASK == 0,
                "{name}"
            );
            assert!(!unfiltered(&arm, name), "{name}");
        }
        for name in [
            "alarm",
            "chown",
            "futimesat",
            "inotify_init",
            "ioperm",
            "iopl",
            "lchown",
            "link",
            "mknod",
            "modify_ldt",
            "signalfd",
            "symlink",
            "utime",
            "utimes",
        ] {
            assert!(
                !unfiltered(&x86, name),
                "unexpected x86-64 admission of {name}"
            );
        }
    }

    #[test]
    fn a_plugin_gets_only_the_extra_calls_that_may_be_given() {
        let member = member();
        for arch in ["x86_64", "aarch64"] {
            let of = |calls: &[&str]| -> Result<Value, Error> {
                let bytes = render(
                    &member,
                    "/group",
                    "owner",
                    None,
                    &[],
                    calls,
                    arch,
                    Rendering::CURRENT,
                )?;
                Ok(serde_json::from_slice(&bytes).unwrap())
            };
            assert!(of(&["sync_file_range", "mount"]).is_err());
            let plain = of(&[]).unwrap();
            let mut extended = of(&GIVEN).unwrap();
            let rules = extended["linux"]["seccomp"]["syscalls"]
                .as_array_mut()
                .unwrap();
            let added = rules.pop().unwrap();
            assert_eq!(added, json!({"names":GIVEN,"action":"SCMP_ACT_ALLOW"}));
            // Nothing else about the sandbox differs.
            assert_eq!(extended, plain);
            for rule in plain["linux"]["seccomp"]["syscalls"].as_array().unwrap() {
                assert!(!rule["names"].as_array().unwrap().contains(&json!(GIVEN[0])));
            }
        }
    }

    #[test]
    fn seccomp_unlisted_calls_return_enosys() {
        for arch in ["x86_64", "aarch64"] {
            let value = actual_for(arch);
            let seccomp = &value["linux"]["seccomp"];
            assert_eq!(seccomp["defaultAction"], "SCMP_ACT_ERRNO");
            assert_eq!(seccomp["defaultErrnoRet"], 38);
            let rules = seccomp["syscalls"].as_array().unwrap();
            for name in [
                "preadv2",
                "pwritev2",
                "openat2",
                "unshare",
                "mount",
                "setns",
                "init_module",
                "ptrace",
                "add_key",
                "bpf",
                "perf_event_open",
                "clock_settime",
            ] {
                assert!(
                    !rules
                        .iter()
                        .any(|rule| rule["names"].as_array().unwrap().contains(&json!(name))),
                    "{arch}: {name} must use the default denial"
                );
            }
        }
    }

    #[test]
    fn oci_limits_and_syscalls_are_deny_by_default() {
        for processes in [1, 32, 65536] {
            let mut member = member();
            member.limits.processes = processes;
            let value = actual(&member);
            let process = &value["process"];
            assert_eq!(process["noNewPrivileges"], true);
            assert_eq!(process["oomScoreAdj"], 1000);
            assert_eq!(process["user"]["uid"], 65534);
            assert!(
                process["capabilities"]
                    .as_object()
                    .unwrap()
                    .values()
                    .all(|list| list.as_array().unwrap().is_empty())
            );
            for (name, cap) in [("RLIMIT_CORE", 0), ("RLIMIT_NOFILE", 1024)] {
                assert!(
                    process["rlimits"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|entry| entry["type"] == name
                            && entry["soft"] == cap
                            && entry["hard"] == cap)
                );
            }
            assert_eq!(process["rlimits"].as_array().unwrap().len(), 2);
            assert_eq!(value["root"]["readonly"], true);
            assert_eq!(value["linux"]["resources"]["pids"]["limit"], processes);
            assert_eq!(
                value["linux"]["resources"]["memory"]["limit"],
                value["linux"]["resources"]["memory"]["swap"]
            );
            for masked in [
                "/proc/kcore",
                "/proc/sched_debug",
                "/proc/timer_stats",
                "/proc/interrupts",
                "/proc/uptime",
                "/sys/firmware",
            ] {
                assert!(
                    value["linux"]["maskedPaths"]
                        .as_array()
                        .unwrap()
                        .contains(&Value::from(masked))
                );
            }
            assert_eq!(value["linux"]["seccomp"]["defaultAction"], "SCMP_ACT_ERRNO");
            let allow: Vec<_> = value["linux"]["seccomp"]["syscalls"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|rule| rule["action"] == "SCMP_ACT_ALLOW")
                .collect();
            for forbidden in [
                "unshare",
                "mount",
                "setns",
                "bpf",
                "ptrace",
                "io_uring_setup",
                "mknod",
                "mknodat",
                "chown",
                "fchownat",
                "setuid",
                "setresuid",
                "seccomp",
                "sched_setparam",
                "sched_setscheduler",
            ] {
                assert!(!allow.iter().any(|rule| {
                    rule["names"]
                        .as_array()
                        .unwrap()
                        .contains(&Value::from(forbidden))
                }));
            }
            for (name, wanted) in [("socketpair", vec![1]), ("prctl", vec![15, 16, 39, 1])] {
                let mut selected = Vec::new();
                for rule in &allow {
                    if rule["names"]
                        .as_array()
                        .unwrap()
                        .contains(&Value::from(name))
                    {
                        let args = rule["args"]
                            .as_array()
                            .expect("sensitive syscall was allowed unconditionally");
                        assert_eq!(args.len(), 1);
                        assert_eq!(args[0]["index"], 0);
                        assert_eq!(args[0]["op"], "SCMP_CMP_EQ");
                        selected.push(args[0]["value"].as_i64().unwrap());
                    }
                }
                assert_eq!(selected, wanted, "{name}");
            }
            // An internet socket must be a TCP, MPTCP or UDP one.
            let mut sockets = Vec::new();
            for rule in &allow {
                if !rule["names"]
                    .as_array()
                    .unwrap()
                    .contains(&Value::from("socket"))
                {
                    continue;
                }
                match rule["args"].as_array().unwrap().as_slice() {
                    [family] => assert_eq!(family["value"], 1, "only AF_UNIX is unrestricted"),
                    [family, kind, protocol] => {
                        assert_eq!(kind["op"], "SCMP_CMP_MASKED_EQ");
                        assert_eq!(kind["value"], 0xfff7_f7ff_u64);
                        assert_eq!(protocol["op"], "SCMP_CMP_MASKED_EQ");
                        assert_eq!(protocol["value"], 0xffff_ffff_u64);
                        sockets.push(
                            [&family["value"], &kind["valueTwo"], &protocol["valueTwo"]]
                                .map(|value| value.as_u64().unwrap()),
                        );
                    }
                    other => panic!("unexpected socket rule {other:?}"),
                }
            }
            let expected: Vec<_> = [2, 10]
                .into_iter()
                .flat_map(|family| {
                    [[1, 0], [1, 6], [1, 262], [2, 0], [2, 17]]
                        .map(|[kind, protocol]| [family, kind, protocol])
                })
                .collect();
            assert_eq!(sockets, expected);
        }
    }
}
