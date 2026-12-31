//! What the Virtual machines screens say: the permanent virtual machines of a
//! project, one of them, and what the API cannot do with them yet.

use canaveral_sdk::types::{
    PermanentConditionType, PermanentManager, PermanentReplicaReport, PermanentReplicaState,
    PermanentState, PermanentVmConfigArchitecture, PlacementBlockReason, VmResource,
};

use super::permanent;
use crate::model::{
    format,
    look::Tone,
    specs::{self, Platform},
};

pub const LIST: &str = "Virtual machines";
pub const LOADING: &str = "Loading virtual machines…";
pub const EMPTY: &str = "This project has no virtual machine.";
pub const NEW: &str = "New virtual machine";
pub const NEW_INTRO: &str =
    "The virtual machine is permanent: the installation keeps it as described until it is deleted.";
pub const NEW_JSON_TITLE: &str = "New virtual machine from JSON";
pub const EDIT_TITLE: &str = "Edit virtual machine";
pub const EDIT_INTRO: &str = "What this form does not show stays as it is.";
pub const EDIT_JSON_TITLE: &str = "Edit virtual machine as JSON";
pub const DELETE_TITLE: &str = "Delete virtual machine";
pub const DELETE_INTRO: &str = "The virtual machine is marked for deletion, and the installation removes it. Its volumes stay.";

pub const ARCHITECTURE: &str = "Architecture";
pub const PLATFORM: &str = "Platform";
pub const IMAGE: &str = "Image ID";
pub const WINDOWS_MEDIA: &str =
    "Supply your own Windows x64 ISO. Enter its registered install media image ID above.";
pub const WINDOWS_ARCHITECTURE_REQUIRED: &str =
    "Windows needs Intel or AMD, 64-bit. Change the architecture to continue.";
pub const OPEN_WINDOWS_ISO: &str = "Open Microsoft’s Windows 11 ISO page";
pub const SECRETS: &str = "Secret IDs (optional), separated by commas";
pub const VOLUMES: &str = "Volume IDs (optional), separated by commas";

pub const DETAILS_SECTION: &str = "Details";
pub const SETTINGS_SECTION: &str = "Settings";
pub const VM_LOADING: &str = "Loading the virtual machine…";
pub const VM_EMPTY: &str = "There is no virtual machine to show.";
pub const BOOTS: &str = "Starts from";
pub const RESOURCES_LABEL: &str = "Size";
pub const SECRETS_LABEL: &str = "Secrets";
pub const VOLUMES_LABEL: &str = "Volumes";
pub const ADD_VOLUME: &str = "Add a volume";
pub const NONE: &str = "None";
pub const CAPABILITIES: &str =
    "Starting, stopping, the screen, the terminal and the logs are not available here yet.";

/// Said below those of a project while no machine reported any of them.
pub const NONE_RUN: &str = "These are saved, but no machine runs any of them yet.";
/// Said of one that no machine reported.
pub const NOT_RUN: &str = "It is saved, but no machine runs it yet.";

/// Whether any machine ever reported that it runs one of these.
pub fn any_reported(vms: &[VmResource]) -> bool {
    vms.iter().any(|vm| !vm.observed.is_empty())
}

pub fn architecture(architecture: &PermanentVmConfigArchitecture) -> String {
    match architecture {
        PermanentVmConfigArchitecture::X8664 => "Intel or AMD, 64-bit".into(),
        PermanentVmConfigArchitecture::Aarch64 => "ARM, 64-bit".into(),
        PermanentVmConfigArchitecture::Unknown(other) => format!("Other ({other})"),
    }
}

pub fn platform(platform: Platform) -> &'static str {
    match platform {
        Platform::Linux => "Linux",
        Platform::Macos => "macOS",
        Platform::Windows => "Windows",
    }
}

/// The choices of the form, as each option's id and words.
pub fn architecture_options() -> Vec<(String, String)> {
    specs::ARCHITECTURES
        .iter()
        .map(|option| {
            (
                format!("architecture-{}", option.as_str()),
                architecture(option),
            )
        })
        .collect()
}

pub fn platform_options() -> Vec<(String, String)> {
    specs::PLATFORMS
        .iter()
        .map(|option| {
            (
                format!("platform-{}", option.as_str()),
                platform(*option).into(),
            )
        })
        .collect()
}

/// What a virtual machine boots, such as "Linux from image 1a00…".
pub fn boots(vm: &VmResource) -> String {
    let (platform, image) = Platform::of(&vm.spec.workload.config.boot);
    let image = image.to_string();
    format!("{} · Image {}", self::platform(platform), &image[..8])
}

/// How a virtual machine does, in the words that a service has for the same.
pub fn standing(vm: &VmResource) -> (Tone, String) {
    if vm.state == PermanentState::Deleting {
        return (Tone::Busy, "Being removed".into());
    }
    let mut conditions = vm.conditions.iter();
    let blocked =
        conditions.find(|condition| condition.r#type == PermanentConditionType::PlacementBlocked);
    if let Some(blocked) = blocked {
        let reason = PlacementBlockReason::from(blocked.reason.as_str());
        let reason = permanent::block_reason(&reason);
        let mut letters = reason.chars();
        let first = letters.next().into_iter().flat_map(char::to_uppercase);
        return (Tone::Warning, first.chain(letters).collect());
    }
    // An edit leaves the report of the version before it until the new one runs.
    let newest = vm
        .observed
        .iter()
        .max_by_key(|report| (report.generation, report.permit_id, report.sequence));
    let current = newest.filter(|report| report.generation == vm.generation);
    let stopped = |report: &PermanentReplicaReport| report.state == PermanentReplicaState::Stopped;
    let (tone, words) = match current.map(|report| &report.state) {
        None if newest.is_some_and(|report| !stopped(report)) => (Tone::Busy, permanent::REPLACING),
        None => (Tone::Idle, permanent::NOT_REPORTED),
        Some(PermanentReplicaState::Starting) => (Tone::Busy, "Starting"),
        Some(PermanentReplicaState::Ready) => (Tone::Active, "Running"),
        Some(PermanentReplicaState::NotReady) => (Tone::Warning, "Not ready yet"),
        Some(PermanentReplicaState::Stopped) => (Tone::Danger, "Stopped"),
        Some(PermanentReplicaState::Uncertain) => (Tone::Warning, "Its machine does not answer"),
        Some(PermanentReplicaState::Unknown(other)) => {
            return (Tone::Idle, format!("Other state ({other})"));
        }
    };
    (tone, words.into())
}

/// What a virtual machine runs, such as "Linux".
pub fn system(vm: &VmResource) -> &'static str {
    platform(Platform::of(&vm.spec.workload.config.boot).0)
}

/// What it runs and for which processors, such as "Linux, ARM, 64-bit".
pub fn runs(vm: &VmResource) -> String {
    let processors = architecture(&vm.spec.workload.config.architecture);
    format!("{}, {processors}", system(vm))
}

/// How large it is: what each size is of, and the size.
pub fn sizes(vm: &VmResource) -> [(&'static str, String); 3] {
    let size = &vm.spec.workload.config.resources;
    [
        ("Processor", format::cpu(size.cpu_millicores)),
        ("Memory", format::bytes(size.memory_bytes)),
        ("Disk", format::bytes(size.disk_bytes)),
    ]
}

/// Its card, as it is read out.
pub fn card_name(vm: &VmResource) -> String {
    let mut parts = vec![open(vm), standing(vm).1, runs(vm)];
    let sizes = sizes(vm).into_iter();
    parts.extend(sizes.map(|(name, size)| format!("{name} {size}")));
    parts.join(", ")
}

pub fn open(vm: &VmResource) -> String {
    format!("Open virtual machine {}", vm.spec.name)
}

fn items(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}

/// What the installation reports about the virtual machine right now.
pub fn summary(vm: &VmResource, placed: Option<&str>) -> Vec<String> {
    let (tone, standing) = self::standing(vm);
    if let Some(condition) = vm
        .conditions
        .iter()
        .find(|condition| condition.r#type == PermanentConditionType::PlacementBlocked)
    {
        let advice = match PlacementBlockReason::from(condition.reason.as_str()) {
            PlacementBlockReason::InsufficientBudget | PlacementBlockReason::CapacityHeld => {
                "Edit its size or ask an operator to make room on a machine."
            }
            PlacementBlockReason::ArchitectureMismatch => {
                "Edit its processor type or ask an operator for a compatible machine."
            }
            PlacementBlockReason::ImageSourceNotAllowed
            | PlacementBlockReason::ImagesUnresolved => "Check its image in Settings.",
            PlacementBlockReason::VolumeUnavailable | PlacementBlockReason::VolumeHostMismatch => {
                "Check the volumes this virtual machine uses."
            }
            _ => "Ask an operator to check which machines can run it.",
        };
        return vec![advice.into()];
    }
    if !vm.conditions.is_empty() {
        return vec![permanent::conditions(&vm.conditions)];
    }
    if tone != Tone::Active {
        return match tone {
            Tone::Warning | Tone::Danger => {
                vec![format!("{standing}. Look at the machine that runs it.")]
            }
            _ if vm.observed.is_empty() => vec![NOT_RUN.into()],
            _ => Vec::new(),
        };
    }

    let where_it_runs = match placed {
        Some(machine) => format!("Runs on {machine}."),
        None => "The virtual machine is running.".into(),
    };
    let restarts = current_report(vm).map_or(0, |report| report.restarts);
    let restarted = match restarts {
        0 => String::new(),
        1 => " It restarted once.".into(),
        count => format!(" It restarted {count} times."),
    };
    vec![format!("{where_it_runs}{restarted}")]
}

fn current_report(vm: &VmResource) -> Option<&PermanentReplicaReport> {
    vm.observed
        .iter()
        .filter(|report| report.generation == vm.generation)
        .max_by_key(|report| (report.permit_id, report.sequence))
}

pub fn machine(vm: &VmResource) -> Option<canaveral_sdk::types::Id> {
    let current = current_report(vm)?;
    vm.replica_steps.as_ref()?.iter().find_map(|step| {
        if step.replica != current.replica {
            return None;
        }
        match &step.remote_placement {
            canaveral_sdk::types::RemotePlacementStep::Placed(placed) => Some(placed.node_id),
            _ => None,
        }
    })
}

/// The settings that apply to this virtual machine.
pub fn details(vm: &VmResource) -> Vec<(&'static str, String)> {
    let config = &vm.spec.workload.config;
    let size = permanent::size_summary(&permanent::resources(&config.resources));
    let mut details = vec![(BOOTS, boots(vm))];
    details.extend((!size.is_empty()).then_some((RESOURCES_LABEL, size)));
    if config.architecture != PermanentVmConfigArchitecture::X8664 {
        details.push((ARCHITECTURE, architecture(&config.architecture)));
    }
    if !config.volumes.is_empty() {
        details.push((
            VOLUMES_LABEL,
            items(config.volumes.len(), "volume", "volumes"),
        ));
    }
    if !config.secrets.is_empty() {
        details.push((
            SECRETS_LABEL,
            items(config.secrets.len(), "secret", "secrets"),
        ));
    }
    let manager = match &vm.managed_by {
        PermanentManager::Direct(_) => None,
        PermanentManager::Stack(_) => Some("Stack file"),
        PermanentManager::Gitops(_) => Some("GitOps source"),
        PermanentManager::Terraform(_) => Some("Terraform"),
    };
    details.extend(manager.map(|manager| (permanent::MANAGED_BY, manager.into())));
    details
}

pub fn technical(vm: &VmResource) -> Vec<(&'static str, String)> {
    let config = &vm.spec.workload.config;
    let (_, image) = Platform::of(&config.boot);
    let mut rows = vec![
        (permanent::STATE, permanent::state(&vm.state)),
        (permanent::VERSION, vm.version.to_string()),
        (permanent::GENERATION, vm.generation.to_string()),
        (permanent::ID, vm.id.to_string()),
        (ARCHITECTURE, architecture(&config.architecture)),
        (IMAGE, image.to_string()),
    ];
    rows.extend(permanent::management(&vm.managed_by, vm.drift.as_ref()));
    if !config.volumes.is_empty() {
        rows.push((
            VOLUMES_LABEL,
            specs::id_list(config.volumes.iter().map(|item| item.id)),
        ));
    }
    if !config.secrets.is_empty() {
        rows.push((
            SECRETS_LABEL,
            specs::id_list(config.secrets.iter().map(|item| item.id)),
        ));
    }
    if !vm.conditions.is_empty() {
        rows.push((permanent::CONDITIONS, permanent::conditions(&vm.conditions)));
    }
    if !vm.observed.is_empty() {
        rows.push((permanent::REPLICAS, permanent::replicas(&vm.observed)));
    }
    rows
}
