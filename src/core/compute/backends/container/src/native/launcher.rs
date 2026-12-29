/// The program in `launcher/main.rs`, for the architecture of this host.
pub const LAUNCHER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/launch"));

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::{ErrorKind, Write},
        os::unix::fs::OpenOptionsExt,
        path::Path,
        process::{Command, Output},
    };

    fn install(directory: &Path) {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(directory.join("launch"))
            .unwrap()
            .write_all(LAUNCHER)
            .unwrap();
    }

    fn launch(directory: &Path, secrets: &[(&str, &str)], program: &[&str]) -> Output {
        let mut command = Command::new(directory.join("launch"));
        for (name, file) in secrets {
            command.arg(format!("{name}={}", directory.join(file).display()));
        }
        command
            .arg("--")
            .args(program)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TOKEN", "from the image");
        loop {
            match command.output() {
                // Another test starts a process while it still has the open
                // file from `install`. That ends when its program starts.
                Err(error) if error.kind() == ErrorKind::ExecutableFileBusy => {
                    std::thread::yield_now();
                }
                output => return output.unwrap(),
            }
        }
    }

    #[test]
    fn a_program_starts_with_its_secrets_as_variables() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        install(path);
        fs::write(path.join("token"), "synthetic value\n").unwrap();
        fs::write(path.join("empty"), "").unwrap();
        fs::write(path.join("largest"), "x".repeat(32 * 1024)).unwrap();

        // It replaces the variable of the image and keeps every byte.
        let shell = r#"printf '%s|' "$TOKEN" "${EMPTY-unset}" "$1" "$PATH""#;
        let secrets = [("TOKEN", "token"), ("EMPTY", "empty")];
        let output = launch(path, &secrets, &["sh", "-c", shell, "sh", "an argument"]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            output.stdout,
            b"synthetic value\n||an argument|/usr/bin:/bin|"
        );
        assert!(output.stderr.is_empty());

        // As many and as large as a container can name.
        let names = ["A", "B", "C", "D", "E", "F", "G", "H"];
        let shell = "printf %s ${#A} ${#B} ${#C} ${#D} ${#E} ${#F} ${#G} ${#H}";
        let output = launch(
            path,
            &names.map(|name| (name, "largest")),
            &["/bin/sh", "-c", shell],
        );
        assert_eq!(output.stdout, "32768".repeat(8).as_bytes());
    }

    #[test]
    fn a_launch_that_fails_says_why_and_never_repeats_a_value() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        install(path);
        fs::write(path.join("token"), "synthetic value").unwrap();
        fs::write(path.join("zero"), b"synthetic\0value").unwrap();
        std::os::unix::fs::symlink(path.join("token"), path.join("link")).unwrap();
        let data = path.join("token").display().to_string();
        for (file, program, code) in [
            ("zero", "sh", 125),
            ("missing", "sh", 125),
            ("link", "sh", 125),
            ("token", data.as_str(), 126),
            ("token", "not-a-program", 127),
            ("token", "/not/a/program", 127),
        ] {
            let output = launch(path, &[("TOKEN", file)], &[program, "-c", "echo started"]);
            assert_eq!(output.status.code(), Some(code), "{file} {program}");
            assert!(output.stdout.is_empty(), "{file} {program}");
            let message = String::from_utf8(output.stderr).unwrap();
            assert!(message.starts_with("canaveral: ") && !message.contains("synthetic"));
        }
        assert_eq!(launch(path, &[], &[]).status.code(), Some(127));
    }
}
