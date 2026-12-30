//! How this node learns that it may serve HTTPS, and gets each certificate.

use super::*;
use canaveral_domain::HostnameHttpsGrant;
use canaverald::ingress::Certificates;
use std::{future::Future, pin::Pin};
use tokio::time::Instant;

/// How long to serve without HTTPS after a controller refused to hear of it.
const RETRY_ANNOUNCEMENT: Duration = Duration::from_secs(30);
/// Lost answers in a row after which the controller is taken for an earlier
/// one again. By then nothing this node serves has a fresh grant.
const LOST_ANSWERS: u8 = 3;
const RETRY_FETCH: Duration = Duration::from_secs(2);
const MAX_RETRY_FETCH: Duration = Duration::from_secs(60);

/// A controller from before HTTPS closes the connection on a request that
/// announces it. Until one accepts the announcement, fall back to the earlier
/// request so that TCP publications keep working during an upgrade. The same
/// happens when an earlier version leads again.
#[derive(Default)]
pub(super) struct Announcement {
    accepted: bool,
    unanswered: u8,
    retry_at: Option<Instant>,
}

impl Announcement {
    pub(super) fn made(&self) -> bool {
        self.accepted || self.retry_at.is_none_or(|retry| retry <= Instant::now())
    }

    pub(super) fn answered(&mut self, made: bool, result: &Result<Reply, Failure>) {
        if !made {
            return;
        }
        match result {
            Ok(_) => {
                self.accepted = true;
                self.unanswered = 0;
            }
            Err(Failure::Local(UNANSWERED)) => {
                self.unanswered = self.unanswered.saturating_add(1);
                if !self.accepted || self.unanswered >= LOST_ANSWERS {
                    self.accepted = false;
                    self.retry_at = Some(Instant::now() + RETRY_ANNOUNCEMENT);
                }
            }
            Err(_) => {}
        }
    }
}

/// Fetches missing certificates between refreshes, one at a time. A slow or
/// failing one never delays a refresh or keeps the others waiting for good.
pub(super) struct Fetcher<Fut> {
    store: Arc<Certificates>,
    queue: Vec<HostnameHttpsGrant>,
    active: Option<(HostnameHttpsGrant, Pin<Box<Fut>>)>,
    failed: BTreeMap<IngressRetirement, (Instant, Duration)>,
}

impl<Fut: Future<Output = Result<Reply, Failure>>> Fetcher<Fut> {
    pub(super) fn new(store: Arc<Certificates>) -> Self {
        Self {
            store,
            queue: Vec::new(),
            active: None,
            failed: BTreeMap::new(),
        }
    }

    /// Take the hostnames of the latest projection.
    pub(super) fn want(&mut self, grants: &[HostnameHttpsGrant]) {
        self.store.retain(grants);
        self.failed
            .retain(|listener, _| grants.iter().any(|grant| grant.listener == *listener));
        self.active.take_if(|(active, _)| {
            !grants.iter().any(|grant| {
                grant.listener == active.listener && grant.certificate == active.certificate
            })
        });
        let now = Instant::now();
        self.queue = grants
            .iter()
            .filter(|grant| {
                !self.store.holds(grant)
                    && self
                        .active
                        .as_ref()
                        .is_none_or(|(active, _)| active.listener != grant.listener)
                    && self
                        .failed
                        .get(&grant.listener)
                        .is_none_or(|(retry, _)| *retry <= now)
            })
            .cloned()
            .collect();
    }

    /// Fetch until `until`. A fetch that is not finished continues next time.
    pub(super) async fn run(&mut self, until: Instant, contact: &mut impl FnMut(Request) -> Fut) {
        loop {
            if self.active.is_none() {
                self.active = self.queue.pop().map(|grant| {
                    let request = Request::Certificate {
                        nonce: Uuid::new_v4(),
                        listener: grant.listener,
                    };
                    (grant, Box::pin(contact(request)))
                });
            }
            let Some((grant, fetch)) = &mut self.active else {
                return tokio::time::sleep_until(until).await;
            };
            let reply = tokio::select! {
                biased;
                reply = fetch => reply,
                () = tokio::time::sleep_until(until) => return,
            };
            let listener = grant.listener;
            if install(&self.store, grant, reply).is_ok() {
                self.failed.remove(&listener);
            } else {
                let delay = self
                    .failed
                    .get(&listener)
                    .map_or(RETRY_FETCH, |(_, delay)| (*delay * 2).min(MAX_RETRY_FETCH));
                self.failed
                    .insert(listener, (Instant::now() + delay, delay));
            }
            self.active = None;
        }
    }
}

fn install(
    store: &Certificates,
    grant: &HostnameHttpsGrant,
    reply: Result<Reply, Failure>,
) -> Result<(), Failure> {
    let delivery = reply
        .inspect_err(|error| {
            tracing::debug!(condition = "hostname_certificate_fetch_failed", %error, "hostname certificate not delivered");
        })?
        .certificate
        .filter(|delivery| {
            delivery.listener == grant.listener
                && delivery.hostname == grant.hostname
                && delivery.certificate == grant.certificate
        })
        .ok_or_else(|| local("hostname certificate does not match its grant"))?;
    store
        .deliver(grant, &delivery.chain_pem, &delivery.private_key)
        .map_err(|_| {
            tracing::warn!(
                condition = "hostname_certificate_invalid",
                "delivered hostname certificate refused"
            );
            local("hostname certificate is invalid")
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn grant(id: u128) -> HostnameHttpsGrant {
        HostnameHttpsGrant {
            listener: IngressRetirement {
                route: Object {
                    id: Uuid::from_u128(id),
                    collection: Collection::Permanent {
                        project: ProjectScope {
                            organisation_id: Uuid::from_u128(5),
                            project_id: Uuid::from_u128(6),
                        },
                        resource_kind: PermanentKind::Route,
                    },
                },
                generation: 1,
            },
            hostname: format!("app{id}.example.com"),
            addresses: vec!["192.0.2.1".parse().unwrap()],
            certificate: HostnameCertificate {
                attempt_id: Uuid::from_u128(id),
                lifetime: canaveral_domain::HostnameCertificateLifetime {
                    not_before: 1,
                    expires_at: 1_000,
                },
            },
            hostname_connections: 1,
            project_connections: 1,
        }
    }

    fn delivery(grant: &HostnameHttpsGrant) -> Reply {
        let signed = rcgen::generate_simple_self_signed([grant.hostname.clone()]).unwrap();
        let node = NodeActor {
            node_id: Uuid::from_u128(1),
            incarnation: 1,
        };
        Reply {
            nonce: Uuid::nil(),
            recipient: SubjectId {
                installation_id: Uuid::from_u128(1),
                node_id: node.node_id,
                incarnation: 1,
            },
            controller: node,
            projection: None,
            mesh_revision: None,
            certificate: Some(CertificateDelivery {
                listener: grant.listener,
                hostname: grant.hostname.clone(),
                certificate: grant.certificate,
                chain_pem: signed.cert.pem(),
                private_key: signed.signing_key.serialize_der().into(),
            }),
            tunnel_token: None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_controller_from_before_https_is_asked_the_earlier_way_and_tried_again() {
        let refused = Err(Failure::Local(UNANSWERED));
        let mut announcement = Announcement::default();
        assert!(announcement.made());
        // Another failure says nothing about the controller's version.
        announcement.answered(true, &Err(Failure::Network));
        assert!(announcement.made());
        announcement.answered(true, &refused);
        assert!(!announcement.made());
        // A plain answer does not prove that it knows HTTPS now.
        announcement.answered(false, &Ok(delivery(&grant(1))));
        assert!(!announcement.made());
        tokio::time::advance(RETRY_ANNOUNCEMENT).await;
        assert!(announcement.made());
        announcement.answered(true, &Ok(delivery(&grant(1))));
        // From then on a lost connection does not take HTTPS away.
        for _ in 0..2 {
            announcement.answered(true, &refused);
            assert!(announcement.made());
        }
        announcement.answered(true, &Ok(delivery(&grant(1))));
        // An earlier controller that leads again never answers.
        for _ in 0..3 {
            assert!(announcement.made());
            announcement.answered(true, &refused);
        }
        assert!(!announcement.made());
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_fetch_continues_across_refreshes_and_a_failing_one_waits_longer() {
        let store = Arc::new(Certificates::default());
        let (slow, broken) = (grant(1), grant(2));
        let asked = RefCell::new(Vec::new());
        let mut contact = |request: Request| {
            let Request::Certificate { listener, .. } = request else {
                panic!("only certificates are fetched")
            };
            asked.borrow_mut().push(listener.route.id.as_u128());
            let is_slow = listener == slow.listener;
            // Both get the first one's certificate, which is wrong for the other.
            let reply = delivery(&slow);
            async move {
                if is_slow {
                    tokio::time::sleep(Duration::from_millis(1_500)).await;
                }
                Ok(reply)
            }
        };
        let mut fetcher = Fetcher::new(store.clone());
        let grants = [slow.clone(), broken.clone()];
        for refresh in 1..=10 {
            fetcher.want(&grants);
            let before = Instant::now();
            fetcher
                .run(before + Duration::from_secs(1), &mut contact)
                .await;
            // Fetching never delays the refresh.
            assert_eq!(before.elapsed(), Duration::from_secs(1));
            assert_eq!(store.holds(&slow), refresh >= 2);
        }
        assert!(!store.holds(&broken));
        let asked = asked.borrow();
        assert_eq!(asked.iter().filter(|id| **id == 1).count(), 1);
        // At 0, 2 and 6 seconds, and next at 14.
        assert_eq!(asked.iter().filter(|id| **id == 2).count(), 3);

        // A hostname that is no longer granted is forgotten.
        fetcher.want(&[]);
        assert!(!store.holds(&slow));
    }
}
