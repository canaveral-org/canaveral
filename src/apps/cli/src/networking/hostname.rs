//! What a hostname waits for, in words.

use canaveral_sdk::types::{
    HostnameCertificateStatusFailureReason as Failure,
    HostnameCertificateStatusState as Certificate, HostnameNodeStatusReason as Node, HostnameState,
    HostnameStatus, HostnameVerificationResult as Proof,
};

/// One sentence for the proof, one for the certificate and one for each node.
/// `now` is in Unix seconds.
pub(super) fn explain(status: &HostnameStatus, now: u64) -> Vec<String> {
    match status.state {
        HostnameState::Released => return vec!["The hostname is withdrawn.".into()],
        HostnameState::Withdrawing => {
            return vec!["The hostname is being withdrawn. Nodes still have to close it.".into()]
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
    let found = match status.verification.as_ref().map(|proof| &proof.result) {
        None => return format!("The hostname is not verified yet. {add}."),
        Some(Proof::Matched) => return "The TXT record is right. Run verify again.".into(),
        Some(Proof::TokenMissing) => "DNS does not have the TXT record yet.",
        Some(Proof::LookupFailed) => "The DNS lookup of the TXT record failed.",
        Some(Proof::LookupTimedOut) => "The DNS server did not answer in time.",
        Some(Proof::AnswerLimitExceeded) => "DNS has too many TXT records at this name.",
        Some(Proof::InvalidAnswer) => {
            "DNS answered with an alias or another record instead of the TXT record itself."
        }
        Some(Proof::HostnameUnavailable) => {
            return "Another route already holds this hostname.".into()
        }
        Some(Proof::Unknown(_)) => "The last verification failed.",
    };
    format!("{found} {add} again.")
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
    if let Some(reason) = certificate.failure_reason.as_ref() {
        line.push(' ');
        line.push_str(refusal(reason));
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
        Failure::ProofRecheckFailed => "The TXT record was gone when it was checked again.",
        Failure::CreationUncertain => "It is not known whether the last request was accepted.",
        Failure::OrderRejected => "The certificate authority refused the request.",
        Failure::ChallengeTimedOut => "The certificate authority did not finish its check in time.",
        Failure::ValidationRejected => "The certificate authority's check of the hostname failed.",
        Failure::FinalisationRejected => "The certificate authority did not sign the certificate.",
        Failure::CertificateRejected => "The certificate authority sent a certificate that does not fit.",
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
            "has no public address and ports. An operator sets them with set-shared-web-listeners."
        }
        Node::NodeUpgradeRequired => "runs a version that cannot serve HTTPS. Update it.",
        Node::NetworkAddressUnavailable => "has no free address in the project network.",
        Node::NetworkPending => "is still connecting to the project network.",
        Node::CertificatePending => "is still fetching the certificate.",
        Node::ListenerPending => "is still opening its port.",
        Node::ListenerAddressInUse => {
            "cannot open its port, because another program uses it."
        }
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
    use serde_json::{json, Value};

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
        let pending = explain(
            &status(json!({
                "state": "pending",
                "nodeStatus": [{ "nodeId": NODE, "reason": "verification_required" }],
            })),
            0,
        );
        assert_eq!(
            pending,
            ["The hostname is not verified yet. Add a TXT record _canaveral.www.example.com with the value canaveral-v1=example, then run verify."]
        );

        let failed = explain(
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
            ["The certificate could not be requested. The certificate authority could not reach port 80 of the hostname. Check the address in DNS, the router and the firewall. The next attempt starts in about 5 minutes."]
        );

        assert_eq!(
            explain(&status(json!({})), 0),
            [
                "The certificate is ready.".to_owned(),
                format!("Node {NODE}: serves the hostname."),
            ]
        );
        assert_eq!(
            explain(&status(json!({ "state": "released" })), 0),
            ["The hostname is withdrawn."]
        );
    }
}
