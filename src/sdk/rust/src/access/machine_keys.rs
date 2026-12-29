//! What a client needs to reach one machine instead of a cluster.

use zeroize::Zeroizing;

/// Who the machine is and who asks. The installation of a machine makes both.
#[derive(Clone)]
pub struct MachineKeys {
    /// The public key of the machine. Nobody else gets a request.
    pub machine: [u8; 32],
    /// The private key of the operator.
    pub operator: Zeroizing<[u8; 32]>,
}

impl std::fmt::Debug for MachineKeys {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("MachineKeys([redacted])")
    }
}
