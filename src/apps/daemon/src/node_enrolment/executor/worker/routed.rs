use super::*;

pub(super) type Prefixes = BTreeSet<(NodeActor, canaveral_mesh::ProjectPrefix)>;
pub(super) type Installed = Arc<threads::Fresh<Prefixes>>;

/// On a routed host, re-read the prefixes the mesh reports installed on a
/// thread of its own, never behind DNS polling or a cleanup sweep. The read
/// re-checks the report's freshness, gate and kernel deadline against the
/// live clock; the daemon refreshes the report every half second.
pub(super) fn prefix_refresh(host: &Host) -> Result<Option<threads::Polling>, Failure> {
    let Some(settings) = host.settings.routed_network.as_ref() else {
        return Ok(None);
    };
    let (runtime, state) = (settings.mesh_runtime.clone(), host.state_dir.clone());
    let daemon = host.daemon_uid();
    threads::refreshing(
        &threads::MESH_PREFIXES,
        host.mesh_prefixes.clone(),
        move || mesh::installed_project_prefixes(&runtime, &state, daemon),
    )
    .map(Some)
    .map_err(engine_unavailable)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Settings {
    namespace: PathBuf,
    pub(super) interface: String,
    pub(super) mesh_runtime: PathBuf,
    pub(super) project_guard: PathBuf,
}

impl Settings {
    /// `daemon` is set when the daemon has an account of its own. Its mesh
    /// report is then read as a claim, and the guard goes in a directory
    /// that only the executor can change.
    pub(super) fn namespace(
        &self,
        daemon: Option<socket::Daemon>,
    ) -> Result<network::NetNamespace, Failure> {
        if !self.namespace.is_absolute()
            || !self.mesh_runtime.is_absolute()
            || !self.project_guard.is_absolute()
        {
            return Err(local("host_executor_network_namespace_invalid"));
        }
        if daemon.is_some() {
            socket::own_directory(&self.project_guard)
                .map_err(|_| local("host_executor_project_guard_directory_unsafe"))?;
        } else {
            private_file::private_state_dir(&self.mesh_runtime).map_err(engine_unavailable)?;
            let parent = self.project_guard.parent().ok_or_else(crypto_error)?;
            private_file::private_state_dir(parent).map_err(engine_unavailable)?;
        }
        // The engine refuses filtered bridges, and Docker may have turned the
        // filter on after the network was prepared.
        restore_bridge_filter(&self.namespace);
        network::NetNamespace::new(File::open(&self.namespace).map_err(engine_unavailable)?)
            .map_err(engine_unavailable)
    }
}

/// Another program on this machine can turn the filter on at any moment, and
/// project containers on one bridge then lose each other.
const BRIDGE_FILTER_CHECK: std::time::Duration = std::time::Duration::from_secs(5);

fn restore_bridge_filter(namespace: &std::path::Path) {
    match canaveral_mesh::linux::restore_bridge_filter(namespace) {
        Ok(true) => tracing::warn!(
            condition = "host_executor_bridge_filter_restored",
            "another program turned on filtering for project bridges; it is off again"
        ),
        Ok(false) => {}
        Err(error) => tracing::warn!(
            condition = "host_executor_bridge_filter_unknown",
            %error,
            "cannot check the filter for project bridges"
        ),
    }
}

impl Host {
    /// Where this host's side of the project networks is, if not in the
    /// executor's own namespace.
    pub(super) fn bridges(&self) -> Result<Option<Arc<File>>, Failure> {
        let Some(settings) = &self.settings.routed_network else {
            return Ok(None);
        };
        let namespace = File::open(&settings.namespace).map_err(engine_unavailable)?;
        Ok(Some(Arc::new(namespace)))
    }
}

impl Settings {
    pub(super) fn keep_bridges_unfiltered(&self) -> Result<(), Failure> {
        let namespace = self.namespace.clone();
        std::thread::Builder::new()
            .name("bridge-filter".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(BRIDGE_FILTER_CHECK);
                    restore_bridge_filter(&namespace);
                }
            })
            .map(|_| ())
            .map_err(engine_unavailable)
    }
}

pub(super) struct Binding {
    pub(super) network: network::Network,
    pub(super) subnet: network::Subnet,
    pub(super) address: Ipv4Addr,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct Retirement {
    project: ProjectScope,
    generation: Version,
    retirement: Option<Version>,
}

/// What to clean, and since when.
#[derive(Default)]
struct Pending {
    retired: BTreeMap<Retirement, std::time::Instant>,
    /// Empty networks that control did not list.
    unlisted: BTreeMap<network::Network, std::time::Instant>,
}

/// Every old remote result expires within three seconds of its request
/// send time. Starting the wait after seeing the commit is conservative,
/// and a process crash restarts that wait.
const SETTLE: Duration = Duration::from_secs(3);

/// The networks among `empty` that control has not listed for a while. It
/// lists a network before this host installs it and until this host removed
/// it, so such a network belongs to a control node that a restore replaced.
fn left_over(
    unlisted: &mut BTreeMap<network::Network, std::time::Instant>,
    empty: &[(network::Network, network::Subnet)],
    listed: &BTreeSet<(Uuid, Version)>,
    now: std::time::Instant,
) -> Vec<(network::Network, network::Subnet)> {
    let missing = |network: &network::Network| {
        !listed.contains(&(network.project.into(), network.generation.get()))
    };
    unlisted.retain(|network, _| {
        missing(network) && empty.iter().any(|(installed, _)| installed == network)
    });
    empty
        .iter()
        .filter(|(network, _)| missing(network))
        .filter(|(network, _)| {
            now.duration_since(*unlisted.entry(*network).or_insert(now)) >= SETTLE
        })
        .copied()
        .collect()
}

#[derive(Default)]
pub(super) struct Sweep {
    job: Option<std::thread::JoinHandle<Option<Pending>>>,
    next: Option<std::time::Instant>,
    pending: Pending,
}

impl Sweep {
    pub(super) fn poll(&mut self, host: &Host, stopping: bool) -> Result<(), Failure> {
        if self.job.as_ref().is_some_and(|job| job.is_finished()) {
            self.pending = self
                .job
                .take()
                .unwrap()
                .join()
                .ok()
                .flatten()
                .unwrap_or_default();
        }
        let now = std::time::Instant::now();
        if stopping || self.job.is_some() || self.next.is_some_and(|next| now < next) {
            return Ok(());
        }
        self.next = Some(now + Duration::from_secs(2));
        let host = host.clone();
        let mut pending = std::mem::take(&mut self.pending);
        self.job = Some(
            threads::spawn("host-project-cleanup", move || {
                if let Err(error) = host.sweep_networks(&mut pending) {
                    tracing::debug!(%error, "project network cleanup deferred");
                }
                pending
            })
            .map_err(engine_unavailable)?,
        );
        Ok(())
    }

    pub(super) fn idle(&self) -> bool {
        self.job.is_none()
    }
}

impl Host {
    /// The daemon, when it has an account of its own.
    pub(super) fn daemon(&self) -> Option<socket::Daemon> {
        self.offers.served.as_ref().map(|served| served.daemon)
    }

    /// The account that writes the mesh report.
    pub(super) fn daemon_uid(&self) -> u32 {
        self.daemon().map_or_else(
            || rustix::process::geteuid().as_raw(),
            |daemon| daemon.account,
        )
    }

    /// Tell the mesh worker that this namespace keeps projects apart.
    pub(super) fn publish_guard(
        &self,
        settings: &Settings,
        guard: &mesh::ProjectGuard,
    ) -> Result<(), Failure> {
        guard.publish(
            &settings.project_guard,
            self.daemon().map(|daemon| daemon.group),
        )
    }

    pub(super) fn network_sync(
        &self,
        change: Option<placement::NetworkChange>,
        work: Option<PermanentWork>,
    ) -> Result<(Vec<HostProjectNetwork>, Option<Ipv4Addr>), Failure> {
        let member = self.member()?;
        let (subject, key) = member.local_identity()?;
        if subject != self.queue.subject {
            return Err(local("host_executor_enrolment_changed"));
        }
        let request = placement::Request::NetworkSync {
            nonce: Uuid::new_v4(),
            change,
            member: work,
        };
        let (probe, _unused) = mesh::probe_channel();
        let reply = threads::bounded(
            &self.io,
            Duration::from_secs(2),
            member::contact_placement(&member, &key, request, probe),
        )?;
        let placement::Reply::NetworkSync {
            networks,
            member_address,
            ..
        } = reply
        else {
            return Err(crypto_error());
        };
        Ok((networks, member_address))
    }

    pub(super) fn routed_binding(
        &self,
        work: PermanentWork,
        project_id: network::ProjectId,
    ) -> Result<Binding, Failure> {
        let project = work.object.collection.project().ok_or_else(crypto_error)?;
        let (networks, address) = self.network_sync(None, Some(work))?;
        let address = address.ok_or_else(|| local("host_executor_network_binding_unconfirmed"))?;
        let slice = networks
            .into_iter()
            .find(|network| network.project == project && !network.slice.empty)
            .map(|network| network.slice)
            .ok_or_else(|| local("host_executor_network_binding_unconfirmed"))?;
        if slice.node != work.node() {
            return Err(crypto_error());
        }
        let subnet = network::Subnet {
            base: slice.base,
            prefix: slice.prefix,
        };
        if !subnet.routed() || !subnet.usable(address) {
            return Err(crypto_error());
        }
        Ok(Binding {
            network: network::Network {
                project: project_id,
                generation: NonZeroU64::new(slice.generation).ok_or_else(crypto_error)?,
            },
            subnet,
            address,
        })
    }

    pub(super) fn activate_routed(
        &self,
        work: PermanentWork,
        binding: &Binding,
    ) -> Result<(), Failure> {
        let settings = self
            .settings
            .routed_network
            .as_ref()
            .ok_or_else(crypto_error)?;
        let (boot, identity) = self
            .networks()?
            .controller
            .routed_boundary(binding.subnet)
            .map_err(|_| local("host_executor_project_network_range_conflict"))?;
        self.publish_guard(
            settings,
            &mesh::ProjectGuard {
                boot,
                device: identity.device,
                inode: identity.inode,
            },
        )?;
        let generation = binding.network.generation.get();
        let project = work.object.collection.project().ok_or_else(crypto_error)?;
        self.network_sync(
            Some(placement::NetworkChange::Activate {
                project,
                generation,
                range_base: self.settings.range.base,
                range_prefix: self.settings.range.prefix,
            }),
            None,
        )?;
        Ok(())
    }

    fn sweep_networks(&self, pending: &mut Pending) -> Result<(), Failure> {
        // Read before asking, so that nothing installed since can be missing
        // from the answer.
        let empty = self.networks()?.controller.empty_networks();
        let (networks, _) = self.network_sync(None, None)?;
        let now = std::time::Instant::now();
        let listed = networks
            .iter()
            .map(|entry| (entry.project.project_id, entry.slice.generation))
            .collect();
        for (network, subnet) in left_over(&mut pending.unlisted, &empty, &listed, now) {
            let mut managed = self.networks()?;
            let Networks { controller, floors } = &mut *managed;
            if controller
                .cleanup_slice(network, subnet, None, floors)
                .map_err(engine_unavailable)?
            {
                tracing::info!(
                    condition = "host_executor_network_left_over",
                    generation = network.generation.get(),
                    "removed a project network that control does not list"
                );
            }
        }
        let pending = &mut pending.retired;
        let mut visible = BTreeMap::new();
        for entry in networks {
            let subnet = network::Subnet {
                base: entry.slice.base,
                prefix: entry.slice.prefix,
            };
            if !subnet.routed() || entry.slice.generation == 0 {
                return Err(crypto_error());
            }
            let key = Retirement {
                project: entry.project,
                generation: entry.slice.generation,
                retirement: None,
            };
            if entry.slice.empty {
                visible.insert(key, (subnet, None));
                continue;
            }
            for retired in entry.retired {
                if retired.generation != key.generation || !subnet.usable(retired.address) {
                    return Err(crypto_error());
                }
                visible.insert(
                    Retirement {
                        retirement: Some(retired.retirement),
                        ..key
                    },
                    (subnet, Some(retired.address)),
                );
            }
        }
        pending.retain(|key, _| visible.contains_key(key));
        for key in visible.keys() {
            pending.entry(*key).or_insert(now);
        }
        let mut due: Vec<_> = pending
            .iter()
            .filter(|(_, observed)| now.duration_since(**observed) >= SETTLE)
            .map(|(&key, &observed)| (key, observed))
            .collect();
        due.sort_unstable_by_key(|(_, observed)| *observed);
        for (key, _) in due.into_iter().take(4) {
            let project = key
                .project
                .project_id
                .try_into()
                .map_err(engine_unavailable)?;
            // Both modes name a host network by its slice generation, so
            // the journal record, not the current mode, decides the cleanup.
            let id = network::Network {
                project,
                generation: NonZeroU64::new(key.generation).ok_or_else(crypto_error)?,
            };
            let (subnet, address) = visible[&key];
            let clean = {
                let mut managed = self.networks()?;
                let Networks { controller, floors } = &mut *managed;
                controller
                    .cleanup_slice(id, subnet, address, floors)
                    .map_err(engine_unavailable)?
            };
            if clean {
                self.network_sync(
                    Some(placement::NetworkChange::Cleanup {
                        project: key.project,
                        generation: key.generation,
                        retirement: key.retirement,
                    }),
                    None,
                )?;
                pending.remove(&key);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_network_that_stays_unlisted_is_left_over() {
        let project = Uuid::from_u128(1);
        let named = |generation| network::Network {
            project: project.try_into().unwrap(),
            generation: NonZeroU64::new(generation).unwrap(),
        };
        let subnet = network::Subnet {
            base: Ipv4Addr::new(10, 128, 0, 64),
            prefix: 26,
        };
        let (empty, start) = ([(named(9), subnet)], std::time::Instant::now());
        let mut unlisted = BTreeMap::new();
        let mut left = |empty: &[_], listed: u64, seconds| {
            let now = start + Duration::from_secs(seconds);
            left_over(&mut unlisted, empty, &[(project, listed)].into(), now)
        };
        assert_eq!(left(&empty, 9, 0), []);
        assert_eq!(left(&empty, 9, 10), []);
        // Another generation of the project is another network.
        assert_eq!(left(&empty, 4, 11), []);
        assert_eq!(left(&empty, 4, 13), []);
        // Listed or in use once, the wait starts again.
        assert_eq!(left(&empty, 9, 14), []);
        assert_eq!(left(&empty, 4, 15), []);
        assert_eq!(left(&[], 4, 16), []);
        assert_eq!(left(&empty, 4, 17), []);
        assert_eq!(left(&empty, 4, 20), empty);
    }
}
