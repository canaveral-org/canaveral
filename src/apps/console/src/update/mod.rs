//! The Console's own version.

use std::fmt;

/// Which build of the Console this is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Build {
    pub version: &'static str,
    /// Counts up with every commit of `main`. `None` in a build that
    /// `tools/release/console-app.mjs` did not make.
    pub number: Option<u64>,
    pub commit: Option<&'static str>,
}

impl Build {
    /// The build that is running.
    pub fn current() -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION"),
            number: option_env!("CANAVERAL_CONSOLE_BUILD").and_then(|number| number.parse().ok()),
            commit: option_env!("CANAVERAL_CONSOLE_COMMIT"),
        }
    }
}

/// `0.1.0 (build 1234, commit …)`, which `tools/release/console-app.mjs` reads.
impl fmt::Display for Build {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(self.version)?;
        match (self.number, self.commit) {
            (Some(number), Some(commit)) => write!(out, " (build {number}, commit {commit})"),
            _ => out.write_str(" (built from source)"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_says_its_version_number_and_commit() {
        let packaged = Build {
            version: "1.2.3",
            number: Some(45),
            commit: Some("abc"),
        };
        assert_eq!(packaged.to_string(), "1.2.3 (build 45, commit abc)");
        let source = Build {
            number: None,
            ..packaged
        };
        assert_eq!(source.to_string(), "1.2.3 (built from source)");
    }
}
