//! The form that creates a service from an image: what it starts with once
//! the image is known, and the checks before anything is sent, by the rules of
//! the contract.

use canaveral_sdk::types::{
    EnvironmentVariable, ImageLookup, ImagePlatform, ImageProblem, ImageProblemCode,
    RegistryImageRef,
};

use super::{
    errors::{self, Wording},
    format,
    service_forms::{self, label, number, ports, CheckEntry, MAX_NAME, MAX_PORTS},
};

/// The most variables of one container, and the most bytes of a name, of a
/// value and of all of them together.
pub const MAX_VARIABLES: usize = 64;
const MAX_VARIABLE_NAME: usize = 128;
const MAX_VARIABLE_VALUE: usize = 4096;
const MAX_VARIABLES_TOTAL: usize = 16384;
/// The most parts of a command.
const MAX_COMMAND: usize = 64;

/// What the form holds when an image has been found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Start {
    pub name: String,
    pub copies: String,
    pub cpu: String,
    pub memory: String,
    pub ports: String,
}

/// A name for a service of `repository`: its last part, as far as the
/// contract takes it.
fn name_of(repository: &str) -> String {
    let last = repository.rsplit('/').next().unwrap_or_default();
    let name: String = last
        .chars()
        .map(|character| match character.to_ascii_lowercase() {
            one if one.is_ascii_lowercase() || one.is_ascii_digit() => one,
            _ => '-',
        })
        .take(MAX_NAME)
        .collect();
    match name.trim_matches('-') {
        "" => "service".into(),
        name => name.into(),
    }
}

/// The ports an image names, each with a name of its own.
fn ports_of(platform: &ImagePlatform) -> String {
    let mut names: Vec<String> = Vec::new();
    let ports = platform.ports.iter().take(MAX_PORTS).map(|port| {
        let name = match port {
            80 | 3000 | 5000 | 8000 | 8080 => "http",
            443 | 8443 => "https",
            _ => "",
        };
        let name = match name {
            "" => format!("port-{port}"),
            name if names.iter().any(|taken| taken == name) => format!("port-{port}"),
            name => name.into(),
        };
        names.push(name.clone());
        format!("{name} {port}")
    });
    ports.collect::<Vec<_>>().join(", ")
}

/// What the form starts with for `platform` of the image that was found.
pub fn start(found: &ImageLookup, platform: &ImagePlatform) -> Start {
    Start {
        name: name_of(&found.image.repository),
        copies: "1".into(),
        cpu: "0.25".into(),
        memory: "256 MiB".into(),
        ports: ports_of(platform),
    }
}

/// The versions of the image to choose from: those that a machine can run
/// now, or every one when none can. The first is chosen.
pub fn offered(found: &ImageLookup) -> Vec<&ImagePlatform> {
    let available: Vec<_> = found.platforms.iter().filter(|one| one.available).collect();
    if available.is_empty() {
        found.platforms.iter().collect()
    } else {
        available
    }
}

/// What stops this version of the image from starting, unless the form can
/// solve it, as with a command.
pub fn blocking(platform: &ImagePlatform) -> Vec<&ImageProblem> {
    let stops = |one: &&ImageProblem| one.blocking && one.code != ImageProblemCode::StartCommand;
    platform.problems.iter().filter(stops).collect()
}

/// What the form holds.
pub struct ServiceForm<'a> {
    pub name: &'a str,
    pub copies: &'a str,
    pub cpu: &'a str,
    pub memory: &'a str,
    /// As the form of a container takes them.
    pub ports: &'a str,
    /// Whether the first port is checked.
    pub check: bool,
    pub command: &'a str,
    /// Each variable's name and value.
    pub variables: &'a [(String, String)],
}

/// A service as the form describes it, checked.
#[derive(Clone, Debug, PartialEq)]
pub struct ServiceEntry {
    pub name: String,
    pub image: RegistryImageRef,
    /// The contract's name of the architecture.
    pub architecture: String,
    pub copies: u64,
    pub cpu_millicores: u64,
    pub memory_bytes: u64,
    pub ports: Vec<(String, u64)>,
    pub check: Option<CheckEntry>,
    pub command: Option<Vec<String>>,
    pub variables: Vec<EnvironmentVariable>,
}

/// CPUs that a person typed, such as "0.25" or "2", in thousandths.
fn millicores(text: &str) -> Option<u64> {
    let text = text.trim();
    let (whole, part) = text.split_once('.').unwrap_or((text, ""));
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if whole.is_empty() || text.ends_with('.') || part.len() > 3 || !digits(whole) || !digits(part)
    {
        return None;
    }
    let part: u64 = format!("{part:0<3}").parse().ok()?;
    let millicores = whole.parse::<u64>().ok()?.checked_mul(1000)? + part;
    (1..=format::MAX_AMOUNT)
        .contains(&millicores)
        .then_some(millicores)
}

/// A command that a person typed: the program and what it gets, separated by
/// spaces, with quotes around a part that has spaces. Nothing typed keeps what
/// the image starts.
fn command(text: &str) -> Result<Option<Vec<String>>, Wording> {
    let mut parts = Vec::new();
    let mut part: Option<String> = None;
    let mut quote = None;
    for character in text.trim().chars() {
        match (quote, character) {
            (Some(open), one) if one == open => quote = None,
            (Some(_), one) => part.get_or_insert_default().push(one),
            (None, '"' | '\'') => {
                quote = Some(character);
                part.get_or_insert_default();
            }
            (None, one) if one.is_whitespace() => parts.extend(part.take()),
            (None, one) => part.get_or_insert_default().push(one),
        }
    }
    parts.extend(part);
    if quote.is_some() {
        return Err(errors::COMMAND_INVALID);
    }
    match parts.first() {
        None => Ok(None),
        Some(program) if program.starts_with('/') && parts.len() <= MAX_COMMAND => Ok(Some(parts)),
        Some(_) => Err(errors::COMMAND_INVALID),
    }
}

/// The variables that a person typed. A row with nothing in it is left out.
fn variables(rows: &[(String, String)]) -> Result<Vec<EnvironmentVariable>, Wording> {
    let mut variables: Vec<EnvironmentVariable> = Vec::new();
    for (name, value) in rows {
        let name = name.trim();
        if name.is_empty() && value.is_empty() {
            continue;
        }
        let mut bytes = name.bytes();
        let valid = bytes
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
            && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        if !valid || name.len() > MAX_VARIABLE_NAME {
            return Err(errors::variable_name(name));
        }
        if variables.iter().any(|known| known.name == name) {
            return Err(errors::variable_twice(name));
        }
        if value.len() > MAX_VARIABLE_VALUE || value.contains('\0') {
            return Err(errors::variable_value(name));
        }
        variables.push(EnvironmentVariable {
            name: name.into(),
            value: value.clone(),
        });
    }
    let size = |one: &EnvironmentVariable| one.name.len() + one.value.len();
    let total: usize = variables.iter().map(size).sum();
    if variables.len() > MAX_VARIABLES || total > MAX_VARIABLES_TOTAL {
        return Err(errors::VARIABLES_TOO_LARGE);
    }
    Ok(variables)
}

/// Checks the form for `platform` of the image that was found.
pub fn service(
    form: &ServiceForm<'_>,
    found: &ImageLookup,
    platform: &ImagePlatform,
) -> Result<ServiceEntry, Wording> {
    let name = form.name.trim();
    if !label(name) {
        return Err(errors::SERVICE_NAME_INVALID);
    }
    let copies = number(form.copies)
        .filter(|copies| (1..=service_forms::MAX_COPIES).contains(copies))
        .ok_or(errors::COPIES_INVALID)?;
    let cpu_millicores = millicores(form.cpu).ok_or(errors::CPUS_INVALID)?;
    let memory_bytes = format::parse_bytes(form.memory)
        .filter(|bytes| *bytes > 0)
        .ok_or(errors::MEMORY_INVALID)?;
    let ports = ports(form.ports)?;
    for (index, (name, port)) in ports.iter().enumerate() {
        let before = &ports[..index];
        if before.iter().any(|(known, at)| known == name || at == port) {
            return Err(errors::PORTS_TWICE);
        }
    }
    let command = command(form.command)?;
    let starts = |one: &ImageProblem| one.blocking && one.code == ImageProblemCode::StartCommand;
    if command.is_none() && platform.problems.iter().any(starts) {
        return Err(errors::COMMAND_MISSING);
    }
    let first = ports.first().filter(|_| form.check);
    let check = first.map(|(port, _)| CheckEntry::usual(port));
    Ok(ServiceEntry {
        name: name.into(),
        image: found.image.clone(),
        architecture: platform.architecture.as_str().into(),
        copies,
        cpu_millicores,
        memory_bytes,
        check,
        ports,
        command,
        variables: variables(form.variables)?,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    fn found(repository: &str, platforms: Value) -> ImageLookup {
        serde_json::from_value(json!({
            "image": { "registry": "docker.io", "repository": repository, "tag": "1.29",
                       "digest": format!("sha256:{}", "ab".repeat(32)) },
            "platforms": platforms,
        }))
        .unwrap()
    }

    fn platform(architecture: &str, available: bool, ports: &[u64], problems: Value) -> Value {
        json!({ "architecture": architecture, "available": available, "downloadBytes": 1024,
                "command": [], "args": [], "ports": ports, "problems": problems })
    }

    fn problem(code: &str, blocking: bool) -> Value {
        json!([{ "code": code, "blocking": blocking, "detail": "Why." }])
    }

    #[test]
    fn a_found_image_fills_in_the_form() {
        let ports = [80, 443, 8080, 6379];
        let web = found(
            "library/nginx",
            json!([platform("x86_64", true, &ports, json!([]))]),
        );
        let start = start(&web, &web.platforms[0]);
        assert_eq!(start.name, "nginx");
        assert_eq!(
            start.ports,
            "http 80, https 443, port-8080 8080, port-6379 6379"
        );
        // What it fills in can be sent as it is.
        let form = form(&start.name, &start.ports, "", &[]);
        assert_eq!(
            service(&form, &web, &web.platforms[0]).unwrap().ports.len(),
            4
        );
        assert_eq!(name_of("acme/My_App.v2"), "my-app-v2");
        assert_eq!(name_of(&"a-".repeat(40)).len(), 63);
        assert_eq!(name_of("acme/__"), "service");
    }

    #[test]
    fn only_versions_that_a_machine_can_run_are_offered() {
        let both = |x86: bool, arm: bool| {
            let platforms = json!([
                platform("x86_64", x86, &[], json!([])),
                platform("aarch64", arm, &[], json!([])),
            ]);
            let found = found("a", platforms);
            offered(&found)
                .iter()
                .map(|one| one.architecture.as_str().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(both(true, true), ["x86_64", "aarch64"]);
        assert_eq!(both(false, true), ["aarch64"]);
        // The service then waits for a machine.
        assert_eq!(both(false, false), ["x86_64", "aarch64"]);
    }

    fn form<'a>(
        name: &'a str,
        ports: &'a str,
        command: &'a str,
        variables: &'a [(String, String)],
    ) -> ServiceForm<'a> {
        ServiceForm {
            name,
            copies: "2",
            cpu: "0.5",
            memory: "128 MiB",
            ports,
            check: true,
            command,
            variables,
        }
    }

    #[test]
    fn a_new_service_is_checked_before_it_is_sent() {
        let web = found("web", json!([platform("aarch64", true, &[], json!([]))]));
        let read = |form: &ServiceForm<'_>| service(form, &web, &web.platforms[0]);
        let entry = read(&form(" web ", "http 8080, admin 9000", "", &[])).unwrap();
        assert_eq!(
            (entry.name.as_str(), entry.architecture.as_str()),
            ("web", "aarch64")
        );
        assert_eq!((entry.cpu_millicores, entry.memory_bytes), (500, 128 << 20));
        assert_eq!(entry.check.unwrap().port, "http");
        assert_eq!(entry.command, None);
        // Without a port there is nothing to check.
        assert_eq!(read(&form("web", "", "", &[])).unwrap().check, None);

        for name in ["", "My web", "-web", "web_1"] {
            assert_eq!(
                read(&form(name, "", "", &[])),
                Err(errors::SERVICE_NAME_INVALID)
            );
        }
        for ports in ["a 1, a 2", "a 1, b 1"] {
            assert_eq!(read(&form("web", ports, "", &[])), Err(errors::PORTS_TWICE));
        }
        let mut wrong = form("web", "", "", &[]);
        wrong.copies = "0";
        assert_eq!(read(&wrong), Err(errors::COPIES_INVALID));
        let mut wrong = form("web", "", "", &[]);
        wrong.memory = "0";
        assert_eq!(read(&wrong), Err(errors::MEMORY_INVALID));
        for cpu in ["", "0", "0.0001", "1.", ".5", "-1", "1,5"] {
            let mut wrong = form("web", "", "", &[]);
            wrong.cpu = cpu;
            assert_eq!(read(&wrong), Err(errors::CPUS_INVALID), "{cpu}");
        }
        assert_eq!(millicores("1.5"), Some(1500));
        assert_eq!(millicores("0.001"), Some(1));
    }

    #[test]
    fn a_command_is_split_as_it_was_typed() {
        let parts = |text: &str| command(text).unwrap().unwrap();
        assert_eq!(command("  "), Ok(None));
        assert_eq!(parts("/bin/app --port  80"), ["/bin/app", "--port", "80"]);
        assert_eq!(
            parts(r#"/bin/sh -c "echo 'a b'" '' x"y z""#),
            ["/bin/sh", "-c", "echo 'a b'", "", "xy z"]
        );
        for wrong in ["app", "/bin/sh -c 'open", "\"\""] {
            assert_eq!(command(wrong), Err(errors::COMMAND_INVALID), "{wrong}");
        }

        // An image that names no program needs one. Another problem that
        // stops it is nothing the form can solve.
        let bare = found(
            "a",
            json!([platform(
                "x86_64",
                true,
                &[],
                problem("start_command", true)
            )]),
        );
        let bare_platform = &bare.platforms[0];
        assert!(blocking(bare_platform).is_empty());
        assert_eq!(
            service(&form("a", "", "", &[]), &bare, bare_platform),
            Err(errors::COMMAND_MISSING)
        );
        assert!(service(&form("a", "", "/bin/app", &[]), &bare, bare_platform).is_ok());
        for (code, blocks, count) in [("later_code", true, 1), ("runs_as_root", false, 0)] {
            let other = found(
                "a",
                json!([platform("x86_64", true, &[], problem(code, blocks))]),
            );
            assert_eq!(blocking(&other.platforms[0]).len(), count);
        }
    }

    #[test]
    fn variables_are_checked_by_the_rules_of_the_contract() {
        let row = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        let read = variables(&[row(" PORT ", "8080"), row("", ""), row("_empty", "")]).unwrap();
        let read: Vec<_> = read
            .iter()
            .map(|one| (one.name.as_str(), one.value.as_str()))
            .collect();
        assert_eq!(read, [("PORT", "8080"), ("_empty", "")]);
        for name in ["", "1A", "A-B", "A B", "É"] {
            assert_eq!(
                variables(&[row(name, "x")]),
                Err(errors::variable_name(name))
            );
        }
        assert_eq!(
            variables(&[row("A", "1"), row("A", "2")]),
            Err(errors::variable_twice("A"))
        );
        let long = "x".repeat(MAX_VARIABLE_VALUE);
        assert!(variables(&[row("A", &long)]).is_ok());
        assert_eq!(
            variables(&[row("A", &format!("{long}x"))]),
            Err(errors::variable_value("A"))
        );
        let several: Vec<_> = ["A", "B", "C", "D"].map(|name| row(name, &long)).into();
        assert_eq!(variables(&several), Err(errors::VARIABLES_TOO_LARGE));
        let many: Vec<_> = (0..=MAX_VARIABLES)
            .map(|index| row(&format!("A{index}"), ""))
            .collect();
        assert_eq!(variables(&many), Err(errors::VARIABLES_TOO_LARGE));
        assert!(variables(&many[1..]).is_ok());
    }
}
