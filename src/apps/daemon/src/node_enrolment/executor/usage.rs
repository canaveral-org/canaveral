//! Measures the copies that run on this host.
//!
//! It only knows which copies run. It takes no lock that starting, stopping or
//! renewing a copy waits for, and a copy that it cannot read has a gap.

use super::output::HostOutput;
use crate::node_enrolment::{member::host_trust::Identity, SubjectId};
use canaveral_container::{NetworkTotals, UsageReader};
use canaverald::metrics::{next_round, Local, Meter, Part, Reading};
use std::{sync::Arc, time::Instant};

pub(super) async fn run(
    identity: Identity,
    subject: SubjectId,
    reader: UsageReader,
    output: Arc<HostOutput>,
) {
    let local = Local::default();
    // The daemon's file is only a claim when it has an account of its own.
    let member = || {
        let member = identity.member().ok()?;
        (member.local_identity().ok()?.0 == subject).then_some(member)
    };
    tokio::join!(
        measure(reader, &output, &local),
        crate::node_enrolment::metrics::send(member, &local, Part::Copies),
    );
}

async fn measure(reader: UsageReader, output: &HostOutput, local: &Local) {
    let mut meter = Meter::default();
    loop {
        let at = next_round().await;
        let running = output.running();
        let reader = reader.clone();
        let Ok(readings) = tokio::task::spawn_blocking(move || {
            running
                .into_iter()
                .map(|(slot, execution)| {
                    let usage = reader.read(execution);
                    let (received_bytes, sent_bytes) = usage
                        .network
                        .map(
                            |NetworkTotals {
                                 received_bytes,
                                 sent_bytes,
                             }| (received_bytes, sent_bytes),
                        )
                        .unzip();
                    let reading = Reading {
                        cpu_micros: usage.cpu_micros,
                        memory_bytes: usage.memory_bytes,
                        disk_bytes: None,
                        received_bytes,
                        sent_bytes,
                    };
                    (slot, reading)
                })
                .collect()
        })
        .await
        else {
            continue;
        };
        local.record(None, meter.measure(readings, Instant::now(), at), at);
    }
}
