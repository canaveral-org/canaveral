//! What the form that creates a service from an image says.

use canaveral_sdk::types::{ImageLookup, ImagePlatform, PermanentServiceConfigArchitecture};

use super::services;
use crate::model::{format, service_create as form};

pub const IMAGE_FIELD: &str = "Image";
pub const LOOK_UP: &str = "Look up";
pub const LOOKING: &str = "Asking the registry for the image…";
pub const MACHINES: &str = "Runs on";
pub const SETTINGS_SECTION: &str = "Settings";
pub const NAME_FIELD: &str = "Name: small letters, digits and hyphens";
pub const COPIES_FIELD: &str = services::COPIES_FIELD;
pub const CPU_FIELD: &str = "CPUs for each copy, such as 0.25 or 2";
pub const MEMORY_FIELD: &str = "Memory for each copy, such as 256 MiB";
pub const PORTS_FIELD: &str = services::PORTS_FIELD;
pub const CHECK_FIELD: &str = "Send traffic to a copy only while its first port answers";
pub const COMMAND_FIELD: &str = "Command, or empty for what the image starts";
pub const VARIABLES_SECTION: &str = "Environment variables";
pub const VARIABLE_NAME: &str = "Name";
pub const VARIABLE_VALUE: &str = "Value";
pub const ADD_VARIABLE: &str = "Add variable";
pub const REMOVE_VARIABLE: &str = "Remove";
pub const CREATE: &str = "Create service";

pub fn intro() -> Vec<String> {
    vec![
        "Which image should the service run?".into(),
        "Such as nginx:1.29 or ghcr.io/acme/app:v2. Only public images that need no login work for now.".into(),
    ]
}

pub fn variables_intro() -> Vec<String> {
    vec![
        "Do not put passwords or keys here.".into(),
        "Everyone who may read this service can read these values. A variable replaces the image's own one with the same name.".into(),
    ]
}

pub fn variable(number: usize) -> String {
    format!("Variable {number}")
}

pub fn remove_variable(number: usize) -> String {
    format!("{REMOVE_VARIABLE} variable {number}")
}

fn architecture(platform: &ImagePlatform) -> String {
    let name = platform.architecture.as_str();
    services::architecture(&PermanentServiceConfigArchitecture::from(name))
}

/// A version of the image to choose.
pub fn version(platform: &ImagePlatform) -> String {
    format!(
        "{}, {} to download",
        architecture(platform),
        format::bytes(platform.download_bytes)
    )
}

/// Which image was found, and for which machines.
pub fn found(found: &ImageLookup) -> Vec<(&'static str, String)> {
    let mut fields = vec![
        (services::IMAGE, services::image_name(&found.image)),
        ("Digest", services::short_digest(&found.image.digest)),
    ];
    let offered = form::offered(found);
    if let [only] = offered.as_slice() {
        fields.push((MACHINES, version(only)));
    }
    let others: Vec<_> = found
        .platforms
        .iter()
        .filter(|one| !one.available)
        .map(architecture)
        .collect();
    let others = others.join(" and ");
    if !offered.iter().any(|one| one.available) {
        let text = format!("No machine for {others} can run it now. The service waits for one.");
        fields.push(("Machines", text));
    } else if !others.is_empty() {
        let text = format!("The image is also for {others}, but no such machine can run it now.");
        fields.push(("Machines", text));
    }
    fields
}

/// What may go wrong with this version of the image: first what stops it.
pub fn problems(platform: &ImagePlatform) -> Vec<String> {
    let blocking = form::blocking(platform);
    let details = |blocks: bool| {
        let problems = platform.problems.iter();
        problems
            .filter(move |one| blocking_is(platform, one) == blocks)
            .map(|one| one.detail.clone())
    };
    let mut texts = Vec::new();
    if !blocking.is_empty() {
        texts.push("This image cannot start with this form.".into());
        texts.extend(details(true));
        texts.push("Choose another image, or create the service from JSON.".into());
    } else if !platform.problems.is_empty() {
        texts.push("This image may not work as it is.".into());
    }
    texts.extend(details(false));
    texts
}

fn blocking_is(platform: &ImagePlatform, problem: &canaveral_sdk::types::ImageProblem) -> bool {
    form::blocking(platform).contains(&problem)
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
