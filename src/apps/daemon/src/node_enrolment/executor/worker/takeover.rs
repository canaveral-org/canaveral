//! What a restarted executor goes on with. Its predecessor started these
//! containers, and the keeper has held their deadlines since it ended. Every
//! container this host cannot fully account for is ended instead.
use super::*;
use canaveral_container::keeper::{Client, Registration, State};

/// One replica that goes on. Dropping it ends the replica.
pub(super) struct Takeover {
    pub(super) guard: Arc<containers::StopWatchdog>,
    /// The last one that both the keeper and the earlier executor counted on.
    pub(super) deadline: u64,
    pub(super) endpoint: network::Endpoint,
}

/// By the generation of their intent, until each has a thread of its own.
pub(super) type Takeovers = BTreeMap<Uuid, Takeover>;

/// What the keeper still lets run in this boot.
pub(super) fn left(keeper: &Client, boot: Option<(Uuid, Instant)>) -> Vec<Registration> {
    held(keeper, boot).unwrap_or_else(|error| {
        tracing::warn!(
            condition = "host_executor_keeper_list_unavailable",
            %error,
            "the keeper did not say what it holds; every container is ended"
        );
        Vec::new()
    })
}

/// The same, for a caller that can ask again before it ends anything.
pub(super) fn held(
    keeper: &Client,
    boot: Option<(Uuid, Instant)>,
) -> Result<Vec<Registration>, Failure> {
    let (held, entries) = keeper
        .list()
        .map_err(|failure| Failure::Startup(format!("the keeper: {failure:?}")))?;
    if boot.is_none_or(|(boot, _)| boot != held) {
        return Ok(Vec::new());
    }
    Ok(entries
        .into_iter()
        .filter(|entry| entry.state == State::Running)
        .map(|entry| entry.registration)
        .collect())
}

/// The groups that containment leaves alone, by name and number.
pub(super) fn groups(registrations: &[Registration]) -> BTreeMap<String, u64> {
    registrations
        .iter()
        .map(|held| (held.group.clone(), held.inode))
        .collect()
}

/// The parts that together know all about a container on this host.
pub(super) struct Records<'a> {
    pub(super) boot: Uuid,
    pub(super) keeper: &'a Client,
    pub(super) queue: &'a Queue,
    pub(super) runtime: &'a mut containers::Runtime,
    pub(super) networks: &'a mut Networks,
}

impl Records<'_> {
    /// Takes over each replica on which all records agree. The rest is named
    /// here, and the caller ends it.
    pub(super) fn account(mut self, left: Vec<Registration>) -> (Takeovers, Vec<Registration>) {
        let intents = self.queue.queued_intents().unwrap_or_default();
        let mut takeovers = Takeovers::new();
        let mut kept = Vec::new();
        for held in left {
            let permit = Uuid::from(held.execution.permit);
            let intent = intents
                .iter()
                .find(|intent| intent.generation == held.generation);
            match intent
                .ok_or_else(|| local("host_executor_resume_work_unknown"))
                .and_then(|intent| self.take(&held, intent))
            {
                Ok(takeover) => {
                    tracing::info!(
                        condition = "host_executor_container_resumed",
                        %permit,
                        "a container of the previous executor goes on"
                    );
                    takeovers.insert(held.generation, takeover);
                    kept.push(held);
                }
                Err(error) => tracing::warn!(
                    condition = "host_executor_container_not_resumed",
                    %permit,
                    %error,
                    "a container of the previous executor is ended"
                ),
            }
        }
        self.runtime.discard_output_left();
        (takeovers, kept)
    }

    fn take(&mut self, held: &Registration, intent: &Intent) -> Result<Takeover, Failure> {
        let work = intent.dispatch.work;
        let unknown = || local("host_executor_resume_work_unknown");
        let cut = load::<Cut>(&self.queue.path(work, "execution"))?.ok_or_else(unknown)?;
        let receipt = load::<Receipt>(&self.queue.path(work, "receipt"))?.ok_or_else(unknown)?;
        let (network, handle) = accounted(held, intent, &cut, &receipt, self.boot)?;
        // Once the supervisor's record had to move to the disk, the one in
        // memory is older than what the supervisor last decided.
        let moved = self.queue.root.join(intent.generation.to_string());
        if moved.join("authority").symlink_metadata().is_ok() {
            return Err(local("host_executor_resume_authority_moved"));
        }
        let floors = &self.networks.floors;
        if floors
            .fenced_assignments
            .contains(&intent.generation.try_into().map_err(engine_unavailable)?)
        {
            return Err(local("host_executor_assignment_fenced"));
        }
        let endpoint = self
            .networks
            .controller
            .live_attachment(network, handle, floors)
            .ok()
            .flatten()
            .ok_or_else(|| local("host_executor_resume_network_unconfirmed"))?;
        let guard = self
            .runtime
            .resume_stop_watchdog(
                held.execution,
                held.inode,
                held.deadline,
                &container_floors(),
            )
            .map_err(|_| local("host_executor_resume_container_unconfirmed"))?;
        // Last: from here the keeper answers only to this process.
        let adopted = self
            .keeper
            .adopt(&held.group)
            .map_err(|_| local("host_executor_resume_keeper_unconfirmed"))?;
        if adopted.state != State::Running || adopted.registration != *held {
            return Err(local("host_executor_resume_keeper_unconfirmed"));
        }
        Ok(Takeover {
            guard: Arc::new(guard),
            deadline: held.deadline,
            endpoint,
        })
    }
}

/// Whether the queue says of this replica exactly what the keeper says, and
/// that it runs. Returns the network attachment it runs with.
fn accounted(
    held: &Registration,
    intent: &Intent,
    cut: &Cut,
    receipt: &Receipt,
    boot: Uuid,
) -> Result<(network::Network, network::AttachmentHandle), Failure> {
    let RemoteDispatch {
        work,
        assignment_id,
        spec,
        images,
        ..
    } = &intent.dispatch;
    if held.generation != intent.generation
        || held.execution != settled::execution(*work, *assignment_id)?
        || held.service != work.object.id
        || held.launch != container_launch_digest(spec, images).bytes()
    {
        return Err(local("host_executor_resume_launch_differs"));
    }
    let started = cut.generation == held.generation
        && cut.may_have_started
        && cut.start_confirmed
        && !cut.done
        && cut.refusal.is_none()
        && cut.natural_exit.is_none();
    // A replica that had begun to end no longer says that it started.
    let reported = receipt.work == *work
        && receipt.generation == held.generation
        && receipt.boot == boot
        && receipt.result == RemoteResult::Started;
    let project = work.object.collection.project();
    let attached = cut
        .attachment
        .zip(cut.network_generation)
        .zip(project.and_then(|project| project.project_id.try_into().ok()));
    match attached {
        Some(((handle, generation), project)) if started && reported => Ok((
            network::Network {
                project,
                generation,
            },
            handle,
        )),
        _ => Err(local("host_executor_resume_not_running")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GENERATION: Uuid = Uuid::from_u128(77);
    const BOOT: Uuid = Uuid::from_u128(78);

    struct Facts {
        held: Registration,
        intent: Intent,
        cut: Cut,
        receipt: Receipt,
    }

    impl Facts {
        fn agree() -> Self {
            let (subject, dispatch) = super::super::super::tests::fixture();
            let work = dispatch.work;
            let project = work.object.collection.project().unwrap().project_id;
            let handle = serde_json::json!({
                "network": {"project": project, "generation": 3},
                "attachment": GENERATION,
                "assignment": GENERATION,
                "token": Uuid::from_u128(79),
            });
            let mut cut = Cut::new(GENERATION);
            cut.attachment = Some(serde_json::from_value(handle).unwrap());
            cut.network_generation = NonZeroU64::new(3);
            cut.attach_issued = true;
            cut.may_have_started = true;
            cut.start_confirmed = true;
            Self {
                held: Registration {
                    group: "r-1".into(),
                    inode: 5,
                    deadline: 9,
                    execution: settled::execution(work, dispatch.assignment_id).unwrap(),
                    generation: GENERATION,
                    service: work.object.id,
                    launch: container_launch_digest(&dispatch.spec, &dispatch.images).bytes(),
                },
                receipt: Receipt {
                    work,
                    generation: GENERATION,
                    boot: BOOT,
                    valid_through: Instant(9),
                    result: RemoteResult::Started,
                    condition: None,
                },
                intent: Intent {
                    installation: subject.installation_id,
                    generation: GENERATION,
                    dispatch,
                    requires: BTreeSet::new(),
                },
                cut,
            }
        }

        fn accounted(&self) -> bool {
            accounted(&self.held, &self.intent, &self.cut, &self.receipt, BOOT).is_ok()
        }
    }

    /// Only a replica that every record describes in the same way, and as
    /// running, goes on. One difference is enough to end it.
    #[test]
    fn a_container_goes_on_only_when_every_record_agrees() {
        let facts = Facts::agree();
        assert!(facts.accounted());
        let (network, _) =
            accounted(&facts.held, &facts.intent, &facts.cut, &facts.receipt, BOOT).unwrap();
        assert_eq!(network.generation.get(), 3);

        type Change = fn(&mut Facts);
        let changes: [(&str, Change); 17] = [
            ("another run", |facts| facts.held.generation = BOOT),
            ("another service", |facts| facts.held.service = BOOT),
            ("another launch", |facts| facts.held.launch[0] ^= 1),
            ("another slot", |facts| facts.held.execution.slot += 1),
            ("another permit", |facts| {
                facts.intent.dispatch.work.permit.id += 1;
            }),
            ("another cut", |facts| facts.cut.generation = BOOT),
            ("a start nobody confirmed", |facts| {
                facts.cut.start_confirmed = false;
            }),
            ("no start", |facts| facts.cut.may_have_started = false),
            ("a finished end", |facts| facts.cut.done = true),
            ("a refusal", |facts| facts.cut.refusal = Some("x".into())),
            ("an exit", |facts| facts.cut.natural_exit = Some((0, 0))),
            ("no attachment", |facts| facts.cut.attachment = None),
            ("no network", |facts| facts.cut.network_generation = None),
            ("an earlier boot", |facts| facts.receipt.boot = GENERATION),
            ("another receipt", |facts| facts.receipt.generation = BOOT),
            ("a lost authority", |facts| {
                facts.receipt.result = RemoteResult::Unknown;
            }),
            ("a receipt of another permit", |facts| {
                facts.receipt.work.permit.id += 1;
            }),
        ];
        for (what, change) in changes {
            let mut facts = Facts::agree();
            change(&mut facts);
            assert!(!facts.accounted(), "{what}");
        }
    }
}
