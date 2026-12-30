use canaveral_domain_foundation::Timestamp;
use canaveral_domain_identity::Verifier;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_CLIENT_DEVICES: usize = 32;

/// Public information about a person's device. Credentials never accompany it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientDevice {
    pub id: Uuid,
    pub name: String,
    pub platform: String,
    pub created_at: Timestamp,
    pub last_used_at: Timestamp,
    pub expires_at: Timestamp,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ClientDeviceProof {
    pub id: Uuid,
    pub verifier: Verifier,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ClientDeviceRecord {
    pub device: ClientDevice,
    pub verifier: Verifier,
}

pub const CLIENT_DEVICE_IDLE: u64 = 30 * 24 * 60 * 60;
pub const CLIENT_DEVICE_DAY: u64 = 24 * 60 * 60;

pub(crate) fn valid_records(rows: &[ClientDeviceRecord]) -> bool {
    rows.len() <= MAX_CLIENT_DEVICES
        && rows
            .windows(2)
            .all(|pair| pair[0].device.id < pair[1].device.id)
        && rows.iter().all(|row| {
            let device = &row.device;
            !device.id.is_nil()
                && device.created_at != 0
                && device.last_used_at >= device.created_at
                && device.expires_at == device.last_used_at.saturating_add(CLIENT_DEVICE_IDLE)
                && valid_label(&device.name)
                && valid_label(&device.platform)
        })
}

pub(crate) fn valid_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value.trim() == value
        && !value.chars().any(char::is_control)
}
