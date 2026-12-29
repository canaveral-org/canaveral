//! What the form that creates a service from an image says.

use canaveral_sdk::types::{ImageLookup, ImagePlatform, ImageProblem};

use super::services;
use crate::model::{
    format,
    look::Tone,
    service_create::{Port, Size, Verdict},
};

pub const IMAGE_FIELD: &str = "Image";
pub const HINT: &str = "Such as nginx:1.29 or ghcr.io/acme/app:v2. Only public images that need no login work for now.";
pub const LOOK_UP: &str = "Look up";
pub const LOOKING: &str = "Asking the registry for the image…";
pub const MACHINES: &str = "Kind of machine";
pub const NO_MACHINE: &str = "No machine here can run it";
pub const WAITS: &str = "No machine here can run this image now. The service waits for one.";
pub const NAME_FIELD: &str = "Name of the service";
pub const SIZE: &str = "Size";
pub const COPIES: &str = "Copies";
pub const FEWER: &str = "One copy less";
pub const MORE: &str = "One copy more";
pub const PROCESSOR: &str = "Processor";
pub const MEMORY: &str = "Memory";
pub const ONE_COPY: &str = "It uses a volume, and only one copy can write to that.";
pub const OWN_SIZE: &str = "You say how much";
pub const TOO_LARGE: &str = "Fits on no machine here";
pub const CPU_FIELD: &str = "CPUs";
pub const MEMORY_FIELD: &str = "Memory";
pub const PORTS: &str = "Ports";
pub const PORT_NUMBER: &str = "Port";
pub const PORT_NAME: &str = "Name, if you want one";
pub const ADD_PORT: &str = "Add port";
pub const NO_PORTS: &str = "None. Nothing can reach this service.";
pub const CHECK_FIELD: &str = "Send traffic only while the first port answers";
pub const INTERNET: &str = "Internet access";
pub const INTERNET_FIELD: &str = "Let it open connections to the internet";
pub const INTERNET_HELP: &str = "For example to send mail or fetch data. It still cannot reach the machines, your local network or other projects, and this lets nobody in from the internet.";
pub const INTERNET_WAITS: &str =
    "It runs only on a machine whose internet connection was checked, and waits for one if there is none.";
pub const COMMAND: &str = "Command";
pub const COMMAND_FIELD: &str =
    "Program name or path and arguments. Leave empty to use the image command.";
pub const VARIABLES: &str = "Environment variables";
pub const VARIABLES_WARNING: &str =
    "Everyone who may read this service can read these, so no passwords or keys.";
pub const VARIABLE_NAME: &str = "Name";
pub const VARIABLE_VALUE: &str = "Value";
pub const ADD_VARIABLE: &str = "Add variable";
pub const REMOVE_VARIABLE: &str = "Remove";
pub const CREATE: &str = "Create service";
/// Beside a canvas, where nothing is made before the changes are applied.
pub const ADD_TO_CANVAS: &str = "Add to the canvas";
pub const DONE: &str = "Done";
pub const NOT_WANTED: &str = "Take back";
/// The name of the picture of the block, and of a block without a name.
pub const PREVIEW: &str = "On the canvas";
pub const NAMELESS: &str = "New service";
pub const SET_COMMAND: &str = "Set the command";
pub const ADD_CHECK: &str = "Add a health check";

pub fn variable(number: usize) -> String {
    format!("Variable {number}")
}

pub fn remove_variable(number: usize) -> String {
    format!("{REMOVE_VARIABLE} variable {number}")
}

pub fn port((name, port): &Port) -> String {
    format!("{name} {port}")
}

pub fn remove_port(one: &Port) -> String {
    format!("Remove port {}", port(one))
}

/// How many copies there will be.
pub fn copies(copies: u64) -> String {
    services::count(usize::try_from(copies).unwrap_or(usize::MAX))
}

/// The value of the size card, such as "1 copy, 0.25 CPU, 256 MB each".
pub fn size(count: u64, cpu: &str, memory: &str) -> String {
    let each = if count == 1 { "" } else { " each" };
    let (cpu, memory) = (cpus(cpu), memory.trim());
    format!("{}, {cpu}, {memory}{each}", copies(count))
}

/// An amount of processor as it was typed, such as "0.25 CPU" or "2 CPUs".
fn cpus(typed: &str) -> String {
    let typed = typed.trim();
    let several = typed.parse::<f64>().is_ok_and(|cpus| cpus > 1.);
    format!("{typed} CPU{}", if several { "s" } else { "" })
}

/// What the sizes are of: a copy, or one container of it.
pub fn each(container: Option<&str>) -> String {
    match container {
        Some(name) => format!("{} gets in each copy", self::container(name)),
        None => "Each copy gets".into(),
    }
}

/// What tells the fields of several containers apart.
pub fn container(name: &str) -> String {
    format!("Container {name}")
}

/// A step of the size to choose.
pub fn step(size: Size) -> &'static str {
    match size {
        Size::Small => "Small",
        Size::Medium => "Medium",
        Size::Large => "Large",
        Size::Own => "Another size",
    }
}

/// What a step gives each copy.
pub fn amounts(size: Size) -> Option<[String; 2]> {
    let [cpu, memory] = size.amounts()?;
    Some([cpus(cpu), memory.into()])
}

/// A size in bytes, in the units that a machine has on the map of the cluster.
pub fn amount(bytes: u64) -> String {
    const MIB: f64 = (1_u64 << 20) as f64;
    let mib = (bytes as f64 / MIB).round().max(1.);
    if mib < 1024. {
        return format!("{mib} MB");
    }
    let gib = format!("{:.1}", mib / 1024.);
    format!("{} GB", gib.trim_end_matches(".0"))
}

/// What the bars of the sizes are held against. They are those of a container
/// when a copy has `several`.
pub fn largest((cpu, memory): (u64, u64), several: bool) -> String {
    let what = if several { "a container" } else { "a copy" };
    format!(
        "The bars show how much of the largest machine {what} takes: {} and {}.",
        format::cpu(cpu),
        amount(memory)
    )
}

/// The value of the card with the variables.
pub fn variables(count: usize) -> String {
    match count {
        0 => "None".into(),
        1 => "1 variable".into(),
        count => format!("{count} variables"),
    }
}

/// Whether a service may open connections to the internet.
pub fn internet(on: bool) -> &'static str {
    match on {
        true => "On",
        false => "Off. It reaches only its own project.",
    }
}

/// The name of a kind of machine.
pub fn architecture(name: &str) -> String {
    match name {
        "x86_64" => "Intel or AMD, 64-bit".into(),
        "aarch64" => "ARM, 64-bit".into(),
        other => format!("Other ({other})"),
    }
}

pub fn download(platform: &ImagePlatform) -> String {
    format!("{} to download", amount(platform.download_bytes))
}

/// How many machines of a kind there are.
pub fn machines(count: usize) -> String {
    match count {
        1 => "1 machine".into(),
        count => format!("{count} machines"),
    }
}

/// An image as people know it, such as "nginx:1.29", and where it is from.
pub fn image(found: &ImageLookup) -> (String, String) {
    let image = &found.image;
    let (place, name) = match image.repository.rsplit_once('/') {
        Some((folder, name)) => (format!("{}/{folder}", image.registry), name),
        None => (image.registry.clone(), image.repository.as_str()),
    };
    let tag = image.tag.iter().map(|tag| format!(":{tag}"));
    (format!("{name}{}", tag.collect::<String>()), place)
}

/// An image and where it is from, for who cannot see the card.
pub fn from(name: &str, place: &str) -> String {
    format!("{name} from {place}")
}

/// What names the image exactly.
pub fn technical(found: &ImageLookup) -> Vec<(&'static str, String)> {
    vec![
        (services::IMAGE, services::image_name(&found.image)),
        ("Digest", services::short_digest(&found.image.digest)),
    ]
}

/// How an image does, in a word and a colour.
pub fn verdict(verdict: Verdict) -> (Tone, &'static str) {
    match verdict {
        Verdict::Ready => (Tone::Active, "Ready to run"),
        Verdict::Waits => (Tone::Warning, "Waits for a machine"),
        Verdict::NeedsCommand => (Tone::Warning, "Needs a command"),
        Verdict::Doubtful => (Tone::Warning, "May not work as it is"),
        Verdict::Blocked => (Tone::Danger, "Cannot start with this form"),
    }
}

/// Why, a line for each problem, and what to do when the form cannot help.
pub fn why(verdict: Verdict, left: &[&ImageProblem]) -> Vec<String> {
    let mut lines: Vec<_> = left.iter().map(|one| one.detail.clone()).collect();
    if verdict == Verdict::Blocked {
        lines.push("Choose another image, or create the service from JSON.".into());
    }
    lines
}

/// The picture of the block, for who cannot see it.
pub fn preview(name: &str, image: Option<&str>, count: u64) -> String {
    let image = image.map(|image| format!(", {image}")).unwrap_or_default();
    format!(
        "{PREVIEW}: {name}{image}, {}, not created yet",
        copies(count)
    )
}

/// What the image starts when the form has no command.
pub fn command_default(platform: &ImagePlatform) -> String {
    let parts: Vec<_> = platform.command.iter().chain(&platform.args).collect();
    if parts.is_empty() {
        return "The image does not say what it starts.".into();
    }
    let parts: Vec<_> = parts
        .into_iter()
        .map(
            |part| match part.is_empty() || part.contains(char::is_whitespace) {
                true => format!("\"{part}\""),
                false => part.clone(),
            },
        )
        .collect();
    format!("The image starts: {}", parts.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_said_as_the_map_of_the_cluster_says_them() {
        let said = [1, 256 << 20, 69 << 20, 1 << 30, 1536 << 20, 16 << 30].map(amount);
        assert_eq!(said, ["1 MB", "256 MB", "69 MB", "1 GB", "1.5 GB", "16 GB"]);
    }
}
