//! The last public resolver list accepted by this host's executor.

use super::*;
use canaveral_domain::settings::valid_public_dns_resolvers;
use std::{net::Ipv4Addr, path::Path};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    subject: SubjectId,
    resolvers: Vec<Ipv4Addr>,
}

pub(in crate::node_enrolment) struct ResolverSettings {
    path: PathBuf,
    subject: SubjectId,
    resolvers: Vec<Ipv4Addr>,
}

impl ResolverSettings {
    pub(in crate::node_enrolment) fn open(
        root: &Path,
        subject: SubjectId,
    ) -> Result<Self, Failure> {
        let mut settings = Self::empty(root, subject);
        settings.resolvers = match load::<Saved>(&settings.path)? {
            Some(saved) if saved.subject == subject => {
                if !valid_public_dns_resolvers(&saved.resolvers) {
                    return Err(local("invalid saved public DNS resolvers"));
                }
                saved.resolvers
            }
            _ => Vec::new(),
        };
        Ok(settings)
    }

    pub(in crate::node_enrolment) fn empty(root: &Path, subject: SubjectId) -> Self {
        Self {
            path: root.join("public-dns-resolvers.json"),
            subject,
            resolvers: Vec::new(),
        }
    }

    pub(in crate::node_enrolment) fn resolvers(&self) -> &[Ipv4Addr] {
        &self.resolvers
    }

    /// Keep the previous answer through any failed read or save.
    pub(in crate::node_enrolment) fn refresh(
        &mut self,
        answer: Result<Vec<Ipv4Addr>, Failure>,
    ) -> Result<bool, Failure> {
        let resolvers = answer?;
        if !valid_public_dns_resolvers(&resolvers) {
            return Err(local("invalid public DNS resolvers received from control"));
        }
        if self.resolvers == resolvers {
            return Ok(false);
        }
        let saved = Saved {
            subject: self.subject,
            resolvers,
        };
        save(&self.path, &saved, true)?;
        self.resolvers = saved.resolvers;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_damaged_saved_list_is_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let subject = super::super::tests::fixture().0;
        let mut settings = ResolverSettings::open(directory.path(), subject).unwrap();
        let resolvers = vec![Ipv4Addr::new(8, 8, 8, 8)];

        for invalid in [b"[".as_slice(), b"{}"] {
            private_file::write_durable(&settings.path, invalid, true).unwrap();
            assert!(ResolverSettings::open(directory.path(), subject).is_err());
        }
        let private = Saved {
            subject,
            resolvers: vec![Ipv4Addr::LOCALHOST],
        };
        save(&settings.path, &private, true).unwrap();
        assert!(ResolverSettings::open(directory.path(), subject).is_err());

        assert!(settings.refresh(Ok(resolvers.clone())).unwrap());
        assert_eq!(
            ResolverSettings::open(directory.path(), subject)
                .unwrap()
                .resolvers(),
            resolvers
        );
    }

    #[test]
    fn a_saved_list_with_the_wrong_file_mode_is_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let subject = super::super::tests::fixture().0;
        let mut settings = ResolverSettings::open(directory.path(), subject).unwrap();
        let resolvers = vec![Ipv4Addr::new(8, 8, 8, 8)];
        assert!(settings.refresh(Ok(resolvers.clone())).unwrap());

        for mode in [0o640, 0o400] {
            std::fs::set_permissions(&settings.path, std::fs::Permissions::from_mode(mode))
                .unwrap();
            assert!(ResolverSettings::open(directory.path(), subject).is_err());
        }
        std::fs::set_permissions(&settings.path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            ResolverSettings::open(directory.path(), subject)
                .unwrap()
                .resolvers(),
            resolvers
        );
    }
}
