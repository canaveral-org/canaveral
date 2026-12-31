//! `service create --image`: a service from an image name alone.

use super::{Api, Failure};
use canaveral_sdk::{
    LookupImageOptions,
    types::{ImageLookup, ImagePlatform},
};
use clap::Args;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Args)]
pub(super) struct Options {
    /// Run this public image, such as nginx:1.29, instead of a spec file.
    /// Canaveral looks its digest up now and keeps running that version.
    #[arg(long, conflicts_with = "spec")]
    image: Option<String>,
    /// The service's name. Without it, the last part of the image's name.
    #[arg(long, conflicts_with = "spec")]
    name: Option<String>,
    /// aarch64 or x86_64. Needed only when both would work.
    #[arg(long, conflicts_with = "spec")]
    arch: Option<String>,
    /// A TCP port the container listens on. Repeat for more.
    #[arg(long = "port", conflicts_with = "spec")]
    ports: Vec<u16>,
    /// A setting as NAME=VALUE. Repeat for more. Everyone who can see the
    /// service can read it, so it is not for passwords.
    #[arg(long = "env", conflicts_with = "spec", value_parser = variable)]
    environment: Vec<(String, String)>,
    /// Memory in MiB.
    #[arg(long, conflicts_with = "spec", default_value_t = 256)]
    memory: u32,
    /// CPU in thousandths of a core.
    #[arg(long, conflicts_with = "spec", default_value_t = 250)]
    cpu: u32,
    #[arg(long, conflicts_with = "spec", default_value_t = 1)]
    replicas: u32,
    /// Let it open connections to the internet. Without this it reaches only
    /// its own project.
    #[arg(long, conflicts_with = "spec")]
    internet_access: bool,
    /// A folder in memory, for an image that writes outside its volumes. Its
    /// content is lost when the container stops. Repeat for more.
    #[arg(long = "temporary-folder", conflicts_with = "spec")]
    temporary_folders: Vec<String>,
    /// The program to start instead of the image's own.
    #[arg(long, conflicts_with = "spec")]
    command: Option<String>,
    /// Arguments for the program, after --.
    #[arg(last = true, conflicts_with = "spec")]
    args: Vec<String>,
}

/// The value is left out of the message: it can be a password by mistake.
fn variable(text: &str) -> Result<(String, String), &'static str> {
    text.split_once('=')
        .filter(|(name, _)| !name.is_empty())
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .ok_or("a setting is NAME=VALUE")
}

impl Options {
    /// Looks the image up, says which version it pins and writes the spec.
    pub(super) async fn spec(
        &self,
        api: &Api,
        organisation: Uuid,
        project: Uuid,
    ) -> Result<Value, Failure> {
        let image = self.image.clone().unwrap_or_default();
        let call = api
            .client
            .lookup_image(organisation, project, LookupImageOptions { image });
        let found: ImageLookup =
            serde_json::from_value(api.send(call).await?).map_err(|_| Failure::Network)?;
        let platform = self.platform(&found)?;
        let mut notes = vec![pinned(&found, platform)];
        for problem in &platform.problems {
            let solved = problem.code.as_str() == "start_command" && self.names_program(platform);
            if problem.blocking && !solved {
                return Err(Failure::Image(format!(
                    "{}. {} To change more than these options do, use --spec.",
                    notes[0], problem.detail
                )));
            }
            if !solved {
                notes.push(problem.detail.clone());
            }
        }
        // The answer goes to standard output, so scripts still get only JSON.
        for note in notes {
            eprintln!("{}", printable(&note));
        }
        self.write(&found, platform)
    }

    /// Whether the service itself says what to start: with `--command`, or
    /// with the arguments when the image has no command of its own to put
    /// before them.
    fn names_program(&self, platform: &ImagePlatform) -> bool {
        self.command.is_some() || platform.command.is_empty() && !self.args.is_empty()
    }

    fn platform<'a>(&self, found: &'a ImageLookup) -> Result<&'a ImagePlatform, Failure> {
        let names = |platforms: &[&ImagePlatform]| {
            let names: Vec<_> = platforms.iter().map(|p| p.architecture.as_str()).collect();
            names.join(" and ")
        };
        let all: Vec<_> = found.platforms.iter().collect();
        if let Some(arch) = &self.arch {
            return all
                .iter()
                .find(|platform| platform.architecture.as_str() == arch)
                .copied()
                .ok_or_else(|| {
                    Failure::Image(format!(
                        "This image has no version for {}. It has one for {}.",
                        printable(arch),
                        names(&all)
                    ))
                });
        }
        let usable: Vec<_> = all.iter().copied().filter(|p| p.available).collect();
        match usable[..] {
            [platform] => Ok(platform),
            [] => Err(Failure::Image(format!(
                "None of your machines can run this image. It has a version for {}. \
                 To create the service anyway, choose one with --arch.",
                names(&all)
            ))),
            _ => Err(Failure::Image(format!(
                "This image and your machines work with {}. Choose one with --arch.",
                names(&usable)
            ))),
        }
    }

    fn write(&self, found: &ImageLookup, platform: &ImagePlatform) -> Result<Value, Failure> {
        let name = match &self.name {
            Some(name) => name.clone(),
            None => default_name(&found.image.repository)
                .ok_or(crate::local("choose the service's name with --name"))?,
        };
        let mut container = json!({
            "name": name,
            "image": found.image,
            "resources": {
                "cpuMillicores": self.cpu,
                "memoryBytes": u64::from(self.memory) << 20,
                "diskBytes": 0,
                "gpuMemoryBytes": 0,
            },
            "ports": self.ports.iter()
                .map(|port| json!({"name": format!("tcp-{port}"), "port": port}))
                .collect::<Vec<_>>(),
            "healthCheck": null,
            "restartPolicy": "always",
            "volumes": [],
            "secrets": [],
        });
        if !self.environment.is_empty() {
            container["environment"] = self
                .environment
                .iter()
                .map(|(name, value)| json!({"name": name, "value": value}))
                .collect();
        }
        if !self.temporary_folders.is_empty() {
            container["temporaryFolders"] = json!(self.temporary_folders);
        }
        if let Some(command) = &self.command {
            container["command"] = json!([command]);
        }
        if !self.args.is_empty() {
            container["args"] = json!(self.args);
        }
        let mut config = json!({
            "architecture": platform.architecture,
            "replicas": self.replicas,
            "containers": [container],
        });
        if self.internet_access {
            config["internetAccess"] = json!(true);
        }
        Ok(json!({
            "schemaVersion": 1,
            "name": name,
            "workload": {"kind": "service", "config": config},
        }))
    }
}

fn pinned(found: &ImageLookup, platform: &ImagePlatform) -> String {
    let image = &found.image;
    let tag = image
        .tag
        .as_ref()
        .map_or_else(String::new, |tag| format!(":{tag}"));
    format!(
        "Using {}/{}{tag} for {}, pinned to {}",
        image.registry,
        image.repository,
        platform.architecture.as_str(),
        image.digest
    )
}

/// The last part of the repository as a service name, if it makes one.
fn default_name(repository: &str) -> Option<String> {
    let last = repository.rsplit('/').next()?;
    let name = last.replace(['.', '_'], "-");
    let name = name.trim_matches('-');
    (1..=63).contains(&name.len()).then(|| name.to_owned())
}

/// An image can put anything in its configuration, and the sentences about
/// it are shown in a terminal.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Create {
        #[arg(long, required_unless_present = "image")]
        spec: Option<std::path::PathBuf>,
        #[command(flatten)]
        options: Options,
    }

    fn options(args: &[&str]) -> Options {
        Create::try_parse_from([&["create"], args].concat())
            .unwrap()
            .options
    }

    fn found(available: [bool; 2]) -> ImageLookup {
        let platform = |architecture: &str, available: bool| {
            json!({"architecture": architecture, "available": available, "downloadBytes": 9,
                "command": ["/app"], "args": [], "ports": [8080], "problems": []})
        };
        serde_json::from_value(json!({
            "image": {"registry": "docker.io", "repository": "acme/my_app.web",
                "digest": format!("sha256:{}", "a".repeat(64)), "tag": "1.2"},
            "platforms": [platform("x86_64", available[0]), platform("aarch64", available[1])],
        }))
        .unwrap()
    }

    #[test]
    fn image_options_need_an_image_and_exclude_a_spec() {
        for refused in [
            &[][..],
            &["--image", "nginx", "--spec", "a.json"],
            &["--spec", "a.json", "--port", "8080"],
            &["--spec", "a.json", "--", "x"],
            &["--image", "nginx", "--env", "NAME"],
            &["--image", "nginx", "--env", "=x"],
        ] {
            assert!(
                Create::try_parse_from([&["create"], refused].concat()).is_err(),
                "{refused:?}"
            );
        }
        let spec = Create::try_parse_from(["create", "--spec", "a.json"]).unwrap();
        assert!(spec.spec.is_some());
        let Err(error) = Create::try_parse_from(["create", "--image", "a", "--env", "hunter2"])
        else {
            panic!("a setting without a name")
        };
        assert!(error.to_string().contains("NAME=VALUE"));
    }

    #[test]
    fn the_architecture_is_chosen_only_when_one_works() {
        let image = options(&["--image", "app"]);
        for (available, architecture) in [([true, false], "x86_64"), ([false, true], "aarch64")] {
            let found = found(available);
            let platform = image.platform(&found).unwrap();
            assert_eq!(platform.architecture.as_str(), architecture);
        }
        let refusal = |options: &Options, available| {
            options.platform(&found(available)).unwrap_err().to_string()
        };
        assert!(refusal(&image, [true, true]).contains("x86_64 and aarch64. Choose one"));
        assert!(refusal(&image, [false, false]).contains("None of your machines"));
        let chosen = options(&["--image", "app", "--arch", "aarch64"]);
        let both = found([true, true]);
        let platform = chosen.platform(&both).unwrap();
        assert_eq!(platform.architecture.as_str(), "aarch64");
        let unknown = options(&["--image", "app", "--arch", "riscv64"]);
        assert!(refusal(&unknown, [true, true]).contains("no version for riscv64"));
    }

    #[test]
    fn arguments_name_the_program_only_for_an_image_without_a_command() {
        let mut found = found([true, false]);
        let start = |args: &[&str], found: &ImageLookup| {
            options(&[&["--image", "base:3"], args].concat()).names_program(&found.platforms[0])
        };
        assert!(!start(&["--", "/usr/bin/app"], &found));
        assert!(start(&["--command", "/usr/bin/app"], &found));
        found.platforms[0].command.clear();
        assert!(start(&["--", "/usr/bin/app", "-V"], &found));
        assert!(start(&["--", "app"], &found));
        assert!(!start(&[], &found));
    }

    #[test]
    fn the_written_spec_pins_the_digest_and_keeps_every_option() {
        let options = options(&[
            "--image",
            "acme/my_app.web:1.2",
            "--port",
            "8080",
            "--env",
            "GREETING=a=b",
            "--memory",
            "64",
            "--temporary-folder",
            "/var/cache/app",
            "--command",
            "/bin/app",
            "--",
            "-v",
        ]);
        let found = found([true, false]);
        let platform = options.platform(&found).unwrap();
        let spec = options.write(&found, platform).unwrap();
        let known: canaveral_sdk::types::ServiceSpec = super::super::decode_known(&spec).unwrap();
        assert_eq!(known.name, "my-app-web");
        let container = &spec["workload"]["config"]["containers"][0];
        assert_eq!(
            container["image"],
            serde_json::to_value(&found.image).unwrap()
        );
        assert_eq!(
            container["environment"],
            json!([{"name": "GREETING", "value": "a=b"}])
        );
        assert_eq!(container["resources"]["memoryBytes"], 64 << 20);
        assert_eq!(
            container["ports"],
            json!([{"name": "tcp-8080", "port": 8080}])
        );
        assert_eq!(container["command"], json!(["/bin/app"]));
        assert_eq!(container["args"], json!(["-v"]));
        assert_eq!(container["temporaryFolders"], json!(["/var/cache/app"]));
        // Internet access is only there when it was asked for.
        let config = &spec["workload"]["config"];
        assert_eq!(config.get("internetAccess"), None);
        let open = Options {
            internet_access: true,
            ..options
        };
        let spec = open.write(&found, platform).unwrap();
        assert_eq!(spec["workload"]["config"]["internetAccess"], json!(true));
        assert!(super::super::decode_known::<canaveral_sdk::types::ServiceSpec>(&spec).is_some());
        assert!(pinned(&found, platform).ends_with(&found.image.digest));
        assert_eq!(printable("a\u{1b}[2J\n"), "a?[2J?");
    }
}
