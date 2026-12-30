use crate::{
    HealthCheck, ServiceProbeReport, ServiceSpec, MAX_SERVICE_CONTAINERS,
    SERVICE_OBSERVATION_STALE_SECONDS, SETTLE_SECONDS,
};
use canaveral_domain_cluster::{
    PermanentObservation, PermanentObservationState, PermanentRun, MAX_API_INTEGER,
};
use canaveral_domain_foundation::{issuer_deadline, ErrorCode, Timestamp, Version};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Health {
    observed_at: Timestamp,
    probes: [Probe; MAX_SERVICE_CONTAINERS],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rollout: Option<RolloutHealth>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
struct RolloutHealth {
    ready: bool,
    since: Timestamp,
    observed_at: Timestamp,
    until: Timestamp,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
struct Probe {
    sequence: Version,
    at: Timestamp,
    passes: u8,
    failures: u8,
    ready: bool,
}

/// Probe results travel on the same per-execution report channel as running
/// samples, so missing probe evidence cannot be detected faster than missing
/// running evidence. A shorter lifetime would only let a healthy replica
/// with a short interval lapse between reports. Failed probes still withdraw
/// readiness as soon as they reach the failure threshold.
fn probe_lifetime(check: &HealthCheck) -> Timestamp {
    (3 * Timestamp::from(check.interval_seconds) + Timestamp::from(check.timeout_seconds))
        .max(SERVICE_OBSERVATION_STALE_SECONDS)
}

/// How long a host's word counts that something without probes runs.
pub fn observed_until(health: &Health, now: Timestamp) -> Option<Timestamp> {
    observation_deadline(health.observed_at).filter(|deadline| *deadline > now)
}

fn observation_deadline(at: Timestamp) -> Option<Timestamp> {
    issuer_deadline(at, SERVICE_OBSERVATION_STALE_SECONDS)
}

fn probe_deadline(at: Timestamp, check: &HealthCheck) -> Option<Timestamp> {
    issuer_deadline(at, probe_lifetime(check))
}

pub fn valid_until(service: &ServiceSpec, health: &Health, now: Timestamp) -> Option<Timestamp> {
    let mut deadline = observation_deadline(health.observed_at)?;
    for (container, probe) in service.containers.iter().zip(&health.probes) {
        if let Some(check) = &container.health_check {
            if !probe.ready {
                return None;
            }
            deadline = deadline.min(probe_deadline(probe.at, check)?);
        }
    }
    (deadline > now).then_some(deadline)
}

/// Whether a host still says that the execution runs. For a copy of an
/// earlier generation, whose checks are no longer known.
pub fn observed(health: &Health, now: Timestamp) -> bool {
    observation_deadline(health.observed_at).is_some_and(|deadline| deadline > now)
}

/// When the evidence that `valid_until` judges was last complete, or the one
/// that `observed` judges without a service.
pub fn last_seen(service: Option<&ServiceSpec>, health: &Health) -> Timestamp {
    let containers = service.map_or(&[][..], |service| &service.containers);
    let probes = containers.iter().zip(&health.probes);
    probes
        .filter(|(container, _)| container.health_check.is_some())
        .map(|(_, probe)| probe.at)
        .fold(health.observed_at, Timestamp::min)
}

pub fn healthy(service: &ServiceSpec, health: &Health, now: Timestamp) -> bool {
    valid_until(service, health, now).is_some()
}

pub fn running(run: &PermanentRun) -> bool {
    run.first_dispatch.is_some()
        && !run.retiring
        && run.hold.is_none()
        && run.sample.is_some_and(|sample| {
            sample.state == (PermanentObservationState::Running { ready: true })
        })
}

fn reset_probes(state: &mut Health) {
    for probe in &mut state.probes {
        *probe = Probe {
            sequence: probe.sequence,
            at: probe.at,
            ..Probe::default()
        };
    }
}

pub fn probe_check(
    service: &ServiceSpec,
    report: ServiceProbeReport,
) -> Result<&HealthCheck, ErrorCode> {
    let index = usize::from(report.container);
    let check = service
        .containers
        .get(index)
        .and_then(|container| container.health_check.as_ref())
        .ok_or(ErrorCode::InvalidRequest)?;
    if report.version != 1 || !(1..=MAX_API_INTEGER).contains(&report.sequence) {
        return Err(ErrorCode::InvalidRequest);
    }
    Ok(check)
}

impl Health {
    /// When a host last vouched for the execution, if one ever did.
    pub fn observed_at(&self) -> Option<Timestamp> {
        (self.observed_at != 0).then_some(self.observed_at)
    }

    /// Records continuous evidence for rollout decisions. Missing reports
    /// and probes below their failure threshold do not establish failure.
    pub fn track_rollout(&mut self, service: &ServiceSpec, now: Timestamp, running: bool) {
        let evidence = if !running {
            None
        } else if let Some(until) = valid_until(service, self, now) {
            Some((true, now, until))
        } else if let Some(observed_until) = observed_until(self, now) {
            service
                .containers
                .iter()
                .zip(&self.probes)
                .filter_map(|(container, probe)| {
                    let check = container.health_check.as_ref()?;
                    let until = probe_deadline(probe.at, check)?.min(observed_until);
                    (until > now && !probe.ready && probe.failures >= check.failure_threshold)
                        .then_some((false, probe.at, until))
                })
                .max_by_key(|(_, at, _)| *at)
        } else {
            None
        };
        self.rollout = evidence.map(|(ready, observed_at, until)| {
            let since = self
                .rollout
                .filter(|previous| previous.ready == ready && now < previous.until)
                .map_or(observed_at, |previous| previous.since);
            RolloutHealth {
                ready,
                since,
                observed_at,
                until,
            }
        });
    }

    /// Length of the last continuously observed healthy run.
    pub fn rollout_ready_for(&self) -> Timestamp {
        self.rollout
            .filter(|record| record.ready)
            .map_or(0, |record| record.observed_at.saturating_sub(record.since))
    }

    /// A proof window of explicit failures, with evidence that is still fresh.
    pub fn rollout_failing(&self, now: Timestamp) -> bool {
        self.rollout.is_some_and(|record| {
            !record.ready
                && now < record.until
                && record.observed_at.saturating_sub(record.since) >= SETTLE_SECONDS
        })
    }

    /// Record a lifecycle sample and project service readiness.
    pub fn observe(
        &mut self,
        service: Option<&ServiceSpec>,
        resource_exists: bool,
        sample: PermanentObservation,
        now: Timestamp,
        repeated: bool,
    ) -> Option<(bool, bool)> {
        let running = sample.state == (PermanentObservationState::Running { ready: true });
        let state = self;
        // Repeated samples refresh a permit at most once in a committed second.
        if repeated && state.observed_at == now {
            return None;
        }
        let Some(service) = service else {
            state.observed_at = now;
            return Some((running && resource_exists, false));
        };
        let before = healthy(service, state, now);
        if !running
            || observation_deadline(state.observed_at).is_none_or(|deadline| now >= deadline)
        {
            reset_probes(state);
        }
        state.observed_at = now;
        let after = running && healthy(service, state, now);
        Some((after, running && before != after))
    }

    /// Apply a probe for a permit whose execution was checked by composition.
    pub fn report(
        &mut self,
        service: &ServiceSpec,
        check: &HealthCheck,
        report: ServiceProbeReport,
        now: Timestamp,
    ) -> Result<(bool, bool), ErrorCode> {
        let state = self;
        let index = usize::from(report.container);
        if observation_deadline(state.observed_at).is_none_or(|deadline| now >= deadline) {
            return Err(ErrorCode::PermanentReportStale);
        }
        let before = healthy(service, state, now);
        let probe = state
            .probes
            .get_mut(index)
            .ok_or(ErrorCode::InvalidRequest)?;
        // A ready probe can accumulate failures until it withdraws readiness.
        // Once unready, it cannot recover or spend more of this tick's budget.
        let withdrawal = !report.passed && probe.ready && probe.failures < check.failure_threshold;
        if report.sequence <= probe.sequence
            || (probe.sequence != 0 && probe.at >= now && !withdrawal)
        {
            return Err(ErrorCode::PermanentReportStale);
        }
        if probe_deadline(probe.at, check).is_none_or(|deadline| now >= deadline) {
            *probe = Probe::default();
        }
        probe.sequence = report.sequence;
        probe.at = now;
        if report.passed {
            probe.passes = probe.passes.saturating_add(1).min(check.success_threshold);
            probe.failures = 0;
            probe.ready |= probe.passes >= check.success_threshold;
        } else {
            probe.passes = 0;
            probe.failures = probe
                .failures
                .saturating_add(1)
                .min(check.failure_threshold);
            probe.ready &= probe.failures < check.failure_threshold;
        }
        // A host sends a probe result in place of a running sample, only while
        // its running receipt for this exact execution is current. The result
        // therefore also refreshes the running observation. It cannot revive a
        // lapsed one: that was refused above and needs a running sample first.
        state.observed_at = now;
        let after = healthy(service, state, now);

        Ok((after, before != after))
    }
}
