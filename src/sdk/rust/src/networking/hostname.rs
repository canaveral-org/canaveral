//! What a hostname waits for, in words.

use crate::types::{
    HostnameCertificateStatusFailureReason as Failure,
    HostnameCertificateStatusState as Certificate, HostnameNodeStatusReason as Node, HostnameState,
    HostnameStatus, HostnameVerificationResult as Proof,
};

/// One sentence for the proof, one for the certificate and one for each node.
/// `now` is in Unix seconds.
pub fn explain_hostname(status: &HostnameStatus, now: u64) -> Vec<String> {
    match status.state {
        HostnameState::Released => return vec!["The hostname is withdrawn.".into()],
        HostnameState::Withdrawing => {
            return vec!["The hostname is being withdrawn. Nodes still have to close it.".into()];
        }
        _ => {}
    }
    let mut lines = Vec::new();
    if status.state == HostnameState::Pending {
        lines.push(proof(status));
    } else {
        lines.push(certificate(status, now));
    }
    for node in status.node_status.iter().flatten() {
        if let Some(reason) = waits(&node.reason) {
            lines.push(format!("Node {}: {reason}", node.node_id));
        }
    }
    lines
}

fn proof(status: &HostnameStatus) -> String {
    let add = format!(
        "Add a TXT record {} with the value {}, then run verify",
        status.txt_name, status.txt_value
    );
    match status.verification.as_ref().map(|proof| &proof.result) {
        None => format!("The hostname is not verified yet. {add}."),
        Some(Proof::Matched) => "The TXT record is right. Run verify again.".into(),
        Some(Proof::TokenMissing) => format!("DNS does not have the TXT record yet. {add} again."),
        Some(Proof::HostnameUnavailable) => HELD.into(),
        Some(result) => format!("{} {add} again.", lookup(result)),
    }
}

const HELD: &str = "Another route already holds this hostname.";

/// Why DNS gave no usable answer about the TXT record.
fn lookup(result: &Proof) -> &'static str {
    match result {
        Proof::LookupFailed => "The DNS lookup of the TXT record failed.",
        Proof::LookupTimedOut => "The DNS server did not answer in time.",
        Proof::AnswerLimitExceeded => "DNS has too many TXT records at this name.",
        Proof::InvalidAnswer => {
            "DNS answered with an alias or another record instead of the TXT record itself."
        }
        Proof::Matched | Proof::TokenMissing | Proof::HostnameUnavailable | Proof::Unknown(_) => {
            "The last verification failed."
        }
    }
}

/// Why the check that comes before each certificate request did not pass.
/// Canaveral repeats that check by itself.
fn recheck(status: &HostnameStatus) -> String {
    let again = "Canaveral checks again by itself.";
    match status.verification.as_ref().map(|proof| &proof.result) {
        None | Some(Proof::Matched) => {
            format!("The TXT record could not be confirmed at the last check. {again}")
        }
        Some(Proof::TokenMissing) => format!(
            "The TXT record was gone when it was checked again. Put back the TXT record {} with the value {}. {again}",
            status.txt_name, status.txt_value
        ),
        Some(Proof::HostnameUnavailable) => HELD.into(),
        Some(result @ (Proof::LookupFailed | Proof::LookupTimedOut)) => format!(
            "{} {again} If it stays, check the DNS servers of the domain and of the control node.",
            lookup(result)
        ),
        Some(result) => format!(
            "{} Only the TXT record {} with the value {} belongs there. {again}",
            lookup(result),
            status.txt_name,
            status.txt_value
        ),
    }
}

fn certificate(status: &HostnameStatus, now: u64) -> String {
    let certificate = &status.certificate;
    let mut line = match &certificate.state {
        Certificate::NotRequested => "No certificate has been requested yet.".to_owned(),
        Certificate::Issuing => "The certificate is being requested.".to_owned(),
        Certificate::Ready => "The certificate is ready.".to_owned(),
        Certificate::Renewing => {
            "The certificate is being renewed. The current one still works.".to_owned()
        }
        Certificate::Expired => "The certificate has expired.".to_owned(),
        Certificate::Failed => "The certificate could not be requested.".to_owned(),
        Certificate::Withdrawing => "The certificate is being withdrawn.".to_owned(),
        Certificate::Unknown(state) => format!("The certificate state is {state}."),
    };
    match certificate.failure_reason.as_ref() {
        None => {}
        Some(Failure::ProofRecheckFailed) => {
            line.push(' ');
            line.push_str(&recheck(status));
        }
        Some(reason) => {
            line.push(' ');
            line.push_str(refusal(reason));
        }
    }
    if certificate.wrapping_key_issue.is_some() {
        line.push_str(" The control node lacks the right wrapping key for certificates.");
    }
    if let Some(next) = certificate.next_attempt_at {
        let minutes = next.saturating_sub(now).div_ceil(60);
        line.push_str(&match minutes {
            0 => " The next attempt starts now.".to_owned(),
            1 => " The next attempt starts within a minute.".to_owned(),
            2..=119 => format!(" The next attempt starts in about {minutes} minutes."),
            _ => format!(
                " The next attempt starts in about {} hours.",
                minutes.div_ceil(60)
            ),
        });
    }
    line
}

fn refusal(reason: &Failure) -> &'static str {
    match reason {
        Failure::Cancelled => "The last request was cancelled.",
        Failure::ProofRecheckFailed => "The TXT record could not be confirmed.",
        Failure::CreationUncertain => "It is not known whether the last request was accepted.",
        Failure::OrderRejected => "The certificate authority refused the request.",
        Failure::ChallengeTimedOut => "The certificate authority did not finish its check in time.",
        Failure::ValidationRejected => "The certificate authority's check of the hostname failed.",
        Failure::FinalisationRejected => "The certificate authority did not sign the certificate.",
        Failure::CertificateRejected => {
            "The certificate authority sent a certificate that does not fit."
        }
        Failure::HostnameWrappingKeyUnavailable => {
            "The control node could not read its wrapping key for certificates."
        }
        Failure::AddressNotFound => {
            "DNS has no address for the hostname. Add an A or AAAA record with the public address of the node."
        }
        Failure::PortUnreachable => {
            "The certificate authority could not reach port 80 of the hostname. Check the address in DNS, the router and the firewall."
        }
        Failure::WrongAnswer => {
            "Something else answered on port 80 of the hostname. Check that its DNS address is that of the node."
        }
        Failure::AuthorityLimited => {
            "The certificate authority limits how many certificates it gives for this domain. Canaveral tries again later."
        }
        Failure::OrderLimitReached => {
            "The daily limit for certificate requests is reached. An operator can raise it with set-hostname-limits."
        }
        Failure::ControlClockWrong => {
            "The date and time on the control node are wrong, so it can't use the new certificate yet. Set the clock right, or let the machine reach its time server. Canaveral then goes on by itself."
        }
        Failure::Unknown(_) => "The last request failed for a reason this version does not know.",
    }
}

fn waits(reason: &Node) -> Option<&'static str> {
    Some(match reason {
        // The first line already says it.
        Node::VerificationRequired | Node::CertificateRequired => return None,
        Node::Serving => "serves the hostname.",
        Node::NodeUnavailable => {
            "is not available for ingress. If it joined again, withdraw the hostname and claim it again."
        }
        Node::ListenerRequired => {
            "does not have both port 80 and port 443 on a public address. A certificate needs port 80, HTTPS needs port 443. An operator reserves both with set-shared-web-listeners."
        }
        Node::NodeUpgradeRequired => "runs a version that cannot serve HTTPS. Update it.",
        Node::NetworkAddressUnavailable => "has no free address in the project network.",
        Node::NetworkPending => "is still connecting to the project network.",
        Node::CertificatePending => "is still fetching the certificate.",
        Node::ListenerPending => "is still opening its port.",
        Node::ListenerAddressInUse => "cannot open its port, because another program uses it.",
        Node::DescriptorLimitInsufficient => {
            "cannot open enough connections. Raise its limit for open files."
        }
        Node::NoReadyReplica => "is ready, but no copy of the service is.",
        Node::WithdrawalPending => "still has to close the hostname.",
        Node::Unknown(_) => "waits for a reason this version does not know.",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const NODE: &str = "00000000-0000-0000-0000-000000000004";

    fn status(change: Value) -> HostnameStatus {
        let mut value = json!({
            "routeId": "00000000-0000-0000-0000-000000000003",
            "hostname": "www.example.com",
            "generation": 2,
            "state": "active",
            "verification": null,
            "txtName": "_canaveral.www.example.com",
            "txtValue": "canaveral-v1=example",
            "nodes": [NODE],
            "readyNodes": [],
            "certificate": {
                "state": "ready", "expiresAt": 9000, "lastAttemptAt": 100, "failureReason": null
            },
            "nodeStatus": [{ "nodeId": NODE, "reason": "serving" }],
        });
        for (key, part) in change.as_object().unwrap() {
            value[key] = part.clone();
        }
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn hostname_status_says_what_it_waits_for_and_what_to_do() {
        let pending = explain_hostname(
            &status(json!({
                "state": "pending",
                "nodeStatus": [{ "nodeId": NODE, "reason": "verification_required" }],
            })),
            0,
        );
        assert_eq!(
            pending,
            [
                "The hostname is not verified yet. Add a TXT record _canaveral.www.example.com with the value canaveral-v1=example, then run verify."
            ]
        );

        let failed = explain_hostname(
            &status(json!({
                "state": "verified",
                "certificate": {
                    "state": "failed", "expiresAt": null, "lastAttemptAt": 100,
                    "failureReason": "port_unreachable", "nextAttemptAt": 400,
                },
                "nodeStatus": [{ "nodeId": NODE, "reason": "certificate_required" }],
            })),
            130,
        );
        assert_eq!(
            failed,
            [
                "The certificate could not be requested. The certificate authority could not reach port 80 of the hostname. Check the address in DNS, the router and the firewall. The next attempt starts in about 5 minutes."
            ]
        );

        let rechecked = |result: &str| {
            explain_hostname(
                &status(json!({
                    "verification": {
                        "result": result, "observedAt": 100, "generation": 2,
                        "verifier": { "nodeId": NODE, "incarnation": 1 },
                    },
                    "certificate": {
                        "state": "ready", "expiresAt": 9000, "lastAttemptAt": 100,
                        "failureReason": "proof_recheck_failed",
                    },
                    "nodeStatus": [{ "nodeId": NODE, "reason": "listener_required" }],
                })),
                130,
            )
        };
        // The record may still be there when nobody could look.
        assert_eq!(
            rechecked("lookup_timed_out"),
            [
                "The certificate is ready. The DNS server did not answer in time. Canaveral checks again by itself. If it stays, check the DNS servers of the domain and of the control node.".to_owned(),
                format!("Node {NODE}: does not have both port 80 and port 443 on a public address. A certificate needs port 80, HTTPS needs port 443. An operator reserves both with set-shared-web-listeners."),
            ]
        );
        assert_eq!(
            rechecked("token_missing")[0],
            "The certificate is ready. The TXT record was gone when it was checked again. Put back the TXT record _canaveral.www.example.com with the value canaveral-v1=example. Canaveral checks again by itself."
        );

        assert_eq!(
            explain_hostname(&status(json!({})), 0),
            [
                "The certificate is ready.".to_owned(),
                format!("Node {NODE}: serves the hostname."),
            ]
        );
        assert_eq!(
            explain_hostname(&status(json!({ "state": "released" })), 0),
            ["The hostname is withdrawn."]
        );
    }
}
