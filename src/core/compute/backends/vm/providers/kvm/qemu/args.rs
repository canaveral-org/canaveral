use super::{lasting, AGENT_CHANNEL, FIRMWARE_VARS, OVERLAY, QMP_SOCKET, SCREEN_SOCKET};
use crate::{first_boot::mac_text, Architecture, Boot, Network, VmSpec, WindowsPhase};
use serde_json::json;
use std::{
    io,
    path::{Component, Path},
};

pub(super) fn clean_path(path: &Path) -> io::Result<&str> {
    let value = path
        .to_str()
        .filter(|value| !value.chars().any(|c| c.is_control() || c == ','))
        .ok_or(io::ErrorKind::InvalidInput)?;
    if !path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
        || value
            .split('/')
            .skip(1)
            .any(|part| part.is_empty() || part == ".")
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(value)
}

fn validate_tap(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name.len() > 15
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

pub(super) fn validate(spec: &VmSpec, directory: &Path) -> io::Result<()> {
    if spec.network == Network::Isolated || !spec.additional_devices.is_empty() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    clean_path(directory)?;
    clean_path(&spec.disk.base)?;
    if spec.disk.base.starts_with(directory) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // The screen has the longest name. Only a guest that has one may be
    // refused for it.
    let screen = matches!(spec.boot, Boot::Lasting(_)).then_some(SCREEN_SOCKET);
    for name in [super::AGENT_SOCKET, QMP_SOCKET, super::WATCH_SOCKET]
        .into_iter()
        .chain(screen)
    {
        rustix::net::SocketAddrUnix::new(directory.join(name))?;
    }
    match &spec.network {
        Network::NamedAttachment(name) => validate_tap(name)?,
        Network::Namespace(link) => {
            clean_path(&link.namespace)?;
            validate_tap(&link.tap)?;
            // A group address or all zeroes cannot name a sender.
            if link.mac[0] & 1 != 0 || link.mac == [0; 6] {
                return Err(io::ErrorKind::InvalidInput.into());
            }
        }
        Network::None | Network::Isolated => {}
    }
    match &spec.boot {
        Boot::Kernel {
            kernel,
            initrd,
            command_line,
        } => {
            clean_path(kernel)?;
            if let Some(initrd) = initrd {
                clean_path(initrd)?;
            }
            if command_line.len() > 4096 || command_line.chars().any(char::is_control) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
        }
        Boot::Efi => {}
        Boot::Lasting(boot) => {
            clean_path(&boot.directory)?;
            if boot.directory.starts_with(directory) || directory.starts_with(&boot.directory) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
        }
        Boot::Windows(_) => super::windows::validate(spec, directory)?,
        Boot::MacOs | Boot::MacOsRestore { .. } => return Err(io::ErrorKind::Unsupported.into()),
    }
    Ok(())
}

pub(super) fn build(
    spec: &VmSpec,
    directory: &Path,
    software: bool,
    firmware: Option<&Path>,
    base_fd: i32,
    windows: Option<(WindowsPhase, uuid::Uuid)>,
) -> io::Result<Vec<String>> {
    validate(spec, directory)?;
    let (mut machine, mut qemu_cpu) = match (spec.architecture, software) {
        (Architecture::X86_64, true) => ("q35", "max"),
        (Architecture::Aarch64, true) => ("virt", "max"),
        (Architecture::X86_64, false) => ("q35", "host"),
        (Architecture::Aarch64, false) => ("virt", "host"),
    };
    if let Boot::Windows(request) = &spec.boot {
        machine = super::windows::machine(request);
        qemu_cpu = super::windows::CPU;
    }
    let disk_index = if windows.is_some_and(|(phase, _)| phase == WindowsPhase::Install) {
        1
    } else {
        0
    };
    let mut arguments = vec![
        "-nodefaults".into(),
        "-no-user-config".into(),
        "-display".into(),
        "none".into(),
        "-monitor".into(),
        "none".into(),
        "-S".into(),
        "-accel".into(),
        if software && !spec.boot.is_windows() {
            "tcg"
        } else {
            "kvm"
        }
        .into(),
        "-machine".into(),
        machine.into(),
        "-cpu".into(),
        qemu_cpu.into(),
        "-smp".into(),
        spec.vcpus.to_string(),
        "-m".into(),
        spec.memory_mib.to_string(),
        "-qmp".into(),
        format!(
            "unix:{},server=on,wait=off",
            clean_path(&directory.join(QMP_SOCKET))?
        ),
        "-add-fd".into(),
        format!("fd={base_fd},set=1"),
        "-blockdev".into(),
        json!({
            "driver": "raw", "node-name": "base", "read-only": true,
            "file": { "driver": "file", "filename": "/dev/fdset/1", "read-only": true }
        })
        .to_string(),
        "-blockdev".into(),
        match &spec.boot {
            // The lock stops a second QEMU from writing the same disk.
            Boot::Lasting(boot) => json!({
                "driver": "raw", "node-name": "boot",
                "file": {
                    "driver": "file", "locking": "on",
                    "filename": clean_path(&boot.directory.join(lasting::DISK))?
                }
            }),
            _ => json!({
                "driver": "qcow2", "node-name": "boot", "backing": "base",
                "file": { "driver": "file", "filename": clean_path(&directory.join(OVERLAY))? }
            }),
        }
        .to_string(),
        "-device".into(),
        match &spec.boot {
            // QEMU's x86 kernel loader uses boot index zero.
            Boot::Kernel { .. } => "virtio-blk-pci,drive=boot".into(),
            Boot::Windows(_) => format!("ide-hd,bus=ide.0,drive=boot,bootindex={disk_index}"),
            _ => "virtio-blk-pci,drive=boot,bootindex=0".into(),
        },
    ];
    if spec.serial_log {
        arguments.extend([
            "-chardev".into(),
            "stdio,id=serial,signal=off".into(),
            "-serial".into(),
            "chardev:serial".into(),
        ]);
    }
    if spec.agent_channel {
        arguments.extend([
            "-chardev".into(),
            format!(
                "socket,id=agent,path={},server=on,wait=off",
                clean_path(&directory.join(super::AGENT_SOCKET))?
            ),
            "-device".into(),
            "virtio-serial-pci".into(),
            "-device".into(),
            format!("virtserialport,chardev=agent,name={AGENT_CHANNEL}"),
        ]);
    }
    arguments.extend(["-nic".into(), "none".into()]);
    let link = match &spec.network {
        Network::NamedAttachment(name) => Some((name, None)),
        Network::Namespace(link) => Some((&link.tap, Some(link.mac))),
        Network::None | Network::Isolated => None,
    };
    if let Some((name, mac)) = link {
        let mut device = if spec.boot.is_windows() {
            "e1000e,netdev=link"
        } else {
            "virtio-net-pci,netdev=link"
        }
        .to_owned();
        if let Some(mac) = mac {
            device.push_str(&format!(",mac={}", mac_text(mac)));
        }
        arguments.extend([
            "-netdev".into(),
            format!("tap,id=link,ifname={name},script=no,downscript=no"),
            "-device".into(),
            device,
        ]);
    }
    match &spec.boot {
        Boot::Kernel {
            kernel,
            initrd,
            command_line,
        } => {
            arguments.extend(["-kernel".into(), clean_path(kernel)?.into()]);
            if let Some(initrd) = initrd {
                arguments.extend(["-initrd".into(), clean_path(initrd)?.into()]);
            }
            if !command_line.is_empty() {
                arguments.extend(["-append".into(), command_line.clone()]);
            }
        }
        Boot::Efi | Boot::Lasting(_) => {
            let code = firmware.ok_or(io::ErrorKind::InvalidInput)?;
            let variables = match &spec.boot {
                Boot::Lasting(boot) => boot.directory.join(FIRMWARE_VARS),
                _ => directory.join(FIRMWARE_VARS),
            };
            arguments.extend([
                "-drive".into(),
                format!(
                    "if=pflash,unit=0,format=raw,readonly=on,file={}",
                    clean_path(code)?
                ),
                "-drive".into(),
                format!(
                    "if=pflash,unit=1,format=raw,file={}",
                    clean_path(&variables)?
                ),
            ]);
            if matches!(spec.boot, Boot::Lasting(_)) {
                lasting_devices(&mut arguments, spec.architecture, directory)?;
            }
        }
        Boot::Windows(request) => {
            let (phase, id) = windows.ok_or(io::ErrorKind::InvalidInput)?;
            super::windows::extend_qemu_args(&mut arguments, request, directory, phase, id)?;
        }
        Boot::MacOs | Boot::MacOsRestore { .. } => return Err(io::ErrorKind::Unsupported.into()),
    }
    Ok(arguments)
}

/// The settings disk, a screen with keyboard and pointer that works from the
/// firmware on, and QEMU's own system-call filter. Only the host user can
/// open the screen socket.
fn lasting_devices(
    arguments: &mut Vec<String>,
    architecture: Architecture,
    directory: &Path,
) -> io::Result<()> {
    let display = match architecture {
        Architecture::X86_64 => "VGA",
        Architecture::Aarch64 => "virtio-gpu-pci",
    };
    for device in [
        "virtio-blk-pci,drive=base",
        "virtio-rng-pci",
        display,
        "qemu-xhci",
        "usb-kbd",
        "usb-tablet",
    ] {
        arguments.extend(["-device".into(), device.into()]);
    }
    arguments.extend([
        "-vnc".into(),
        format!("unix:{}", clean_path(&directory.join(SCREEN_SOCKET))?),
        "-sandbox".into(),
        "on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny".into(),
    ]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BootDisk;
    use std::path::PathBuf;

    fn spec() -> VmSpec {
        VmSpec {
            architecture: Architecture::X86_64,
            vcpus: 2,
            memory_mib: 512,
            disk: BootDisk {
                base: "/images/linux.raw".into(),
                sha256: [0; 32],
            },
            boot: Boot::Kernel {
                kernel: "/images/vmlinuz".into(),
                initrd: Some("/images/initrd".into()),
                command_line: "console=ttyS0 root=/dev/vda".into(),
            },
            network: Network::NamedAttachment("tap-42".into()),
            serial_log: true,
            agent_channel: true,
            additional_devices: Vec::new(),
        }
    }

    #[test]
    fn rejects_isolated_network_and_unimplemented_devices() {
        let mut request = spec();
        request.network = Network::Isolated;
        assert!(validate(&request, Path::new("/instance")).is_err());
        request.network = Network::None;
        request
            .additional_devices
            .push(crate::AdditionalDevice::UsbController);
        assert!(validate(&request, Path::new("/instance")).is_err());
    }

    #[test]
    fn kernel_kvm_arguments() {
        let spec = spec();
        let actual = build(&spec, Path::new("/private/vm"), false, None, 3, None).unwrap();
        assert_eq!(actual.join("\n") + "\n", include_str!("kernel-kvm.txt"));
    }

    #[test]
    fn firmware_tcg_arguments() {
        let mut spec = spec();
        spec.architecture = Architecture::Aarch64;
        spec.boot = Boot::Efi;
        spec.network = Network::None;
        let actual = build(
            &spec,
            Path::new("/private/vm"),
            true,
            Some(Path::new("/images/uefi.fd")),
            3,
            None,
        )
        .unwrap();
        assert_eq!(actual.join("\n") + "\n", include_str!("firmware-tcg.txt"));
    }

    fn lasting_spec() -> VmSpec {
        let mut spec = spec();
        spec.boot = Boot::Lasting(crate::LastingBoot {
            directory: "/volumes/web".into(),
        });
        spec.network = Network::Namespace(crate::NamespaceLink {
            namespace: "/run/netns/web".into(),
            tap: "tap0".into(),
            mac: [2, 0, 0, 0, 7, 0x1f],
        });
        spec
    }

    #[test]
    fn lasting_kvm_arguments() {
        let actual = build(
            &lasting_spec(),
            Path::new("/private/vm"),
            false,
            Some(Path::new("/images/uefi.fd")),
            3,
            None,
        )
        .unwrap();
        assert_eq!(actual.join("\n") + "\n", include_str!("lasting-kvm.txt"));
    }

    #[test]
    fn a_lasting_guest_needs_its_own_directory_and_a_sender_address() {
        let refused = |change: fn(&mut VmSpec)| {
            let mut spec = lasting_spec();
            change(&mut spec);
            assert!(validate(&spec, Path::new("/private/vm")).is_err());
        };
        fn boot(directory: &str) -> Boot {
            Boot::Lasting(crate::LastingBoot {
                directory: directory.into(),
            })
        }
        fn link(spec: &mut VmSpec) -> &mut crate::NamespaceLink {
            let Network::Namespace(link) = &mut spec.network else {
                unreachable!()
            };
            link
        }
        assert!(validate(&lasting_spec(), Path::new("/private/vm")).is_ok());
        // Destroying the instance would remove the disk.
        refused(|spec| spec.boot = boot("/private/vm/disk"));
        refused(|spec| spec.boot = boot("/private/vm"));
        refused(|spec| spec.boot = boot("/private"));
        refused(|spec| spec.boot = boot("relative"));
        refused(|spec| link(spec).mac = [1, 0, 0, 0, 0, 1]);
        refused(|spec| link(spec).mac = [0; 6]);
        refused(|spec| link(spec).tap = "tap0,script=/bad".into());
        refused(|spec| link(spec).namespace = "../netns".into());
    }

    #[test]
    fn only_a_guest_with_a_screen_needs_room_for_its_socket() {
        // A socket path holds 108 bytes.
        let longest = 108 - "/watch.sock".len();
        let directory = PathBuf::from(format!("/{}", "s".repeat(longest - 1)));
        assert!(validate(&spec(), &directory).is_ok());
        assert!(validate(&lasting_spec(), &directory).is_err());
        assert!(validate(&spec(), &directory.with_extension("s")).is_err());
        let shorter = PathBuf::from(format!("/{}", "s".repeat(longest - 2)));
        assert!(validate(&lasting_spec(), &shorter).is_ok());
    }

    #[test]
    fn rejects_options_and_artifact_collisions() {
        let mut invalid = spec();
        invalid.network = Network::NamedAttachment("tap0,script=/bad".into());
        assert!(build(&invalid, Path::new("/private/vm"), false, None, 3, None).is_err());
        let mut invalid = spec();
        invalid.disk.base = "/private/vm/boot.qcow2".into();
        assert!(build(&invalid, Path::new("/private/vm"), false, None, 3, None).is_err());
    }
}
