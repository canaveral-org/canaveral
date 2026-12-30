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
