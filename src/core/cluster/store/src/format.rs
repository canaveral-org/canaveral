//! Coupled persistent and replication formats.
//!
//! Schema 103 gates executor slot admission and refusal reasons. New log
//! entries carry the slot rule. Earlier entries retain their original decisions.
//!
//! Schema 102 records stack releases and the service versions they retain. An
//! earlier reader cannot decode the release records or their commands.
//!
//! Schema 101 gates priority holds and automatic sandbox resumption.
//!
//! Schema 100 gates the command that moves a hostname's public address.
//!
//! Schema 99 gates provider-managed hostname state and its leader commands.
//!
//! Schema 98 gates replacing the copies of a service one by one. Earlier readers
//! do not know which copies still run earlier settings and would stop them at once.
//! A move records whether it uses rollout rules. A move without that flag keeps
//! the earlier rules even when a new voter replays it. The move and rollout
//! records also keep startup deadlines, confirmed failure streaks, which
//! settings a copy proved, and homes still waiting for their first permit.
//! Execution health keeps timed evidence of continued readiness or failure.
//!
//! Schema 97 gates client devices and durable connection history.
//!
//! Schema 96 records a secrets key replacement separately from the active
//! key. Earlier readers would keep accepting writes under the previous key
//! after the new key starts sealing. Existing commands do not introduce a
//! replacement record and keep their original rules.
//!
//! Schema 95 gates the effective settings and pause start time of paused
//! microVMs. Earlier pause commands keep their original defaults.
//!
//! Schema 92 records microVM start times and returns borrowed environments on
//! forced node removal. Earlier removal commands keep their original rules.
//!
//! Schema 91 gates environments that pause at their end. An earlier reader does
//! not know the field and would wipe their files at the deadline.
//!
//! Schema 90 gates the earlier settings of a service. An earlier reader does
//! not know the record or the command that goes back to one, and would keep
//! none of the settings that an edit replaces.
//!
//! Schema 89 gates databases with a server. An earlier reader would keep only
//! the database's name and start no service for it. A database entry from
//! before carries no server and still only declares one.
//!
//! Schema 88 gates a service's AI model and its HTTP health path. An earlier
//! reader would drop both on a typed create, reject them on a raw edit and
//! place the service on a machine without the model.
//!
//! Schema 87 gates moving a volume to another node. A move holds a
//! second copy of the volume, and an earlier reader neither knows that copy
//! nor that no writer may start while its last part is made.
//!
//! Schema 86 gates starting the copies of a removed host elsewhere: the command
//! that lets go of a copy that is still wanted. An earlier reader cannot decode
//! that log entry.
//!
//! Schema 85 gates paused environments. An earlier reader knows neither the
//! commands nor the marks on a lease, and would run its programs to the end or
//! give its place away.
//!
//! Schema 84 gates the system images a project adds. An earlier reader knows
//! neither the commands nor their records.
//!
//! Schema 83 gates volumes and temporary folders below a directory, and a
//! service's own command given by its name. An earlier reader would refuse
//! them or lose the temporary folders, so its rows would differ.
//!
//! Schema 82 gates stored settings and the record of their changes. An earlier
//! reader knows neither the rows nor the commands.
//!
//! Schema 81 gates priority levels. An earlier reader would refuse a waiting
//! environment that names a level, and would admit another one first.
//!
//! Schema 80 gates the snapshot schedule of a volume. An earlier reader knows
//! neither its commands nor the new fields of a volume and of a snapshot.
//!
//! Schema 79 gates one secrets key for several control nodes. An earlier
//! reader refuses the key's identifier unless there is a single voter.
//!
//! Schema 78 gates the environment variable of a secret. An earlier reader
//! would drop it on a typed create and reject it on a raw edit.
//!
//! Schema 77 gates the clock and placement while several control nodes vote.
//! An earlier reader applies those entries as refused.
//!
//! Schema 76 gates the delivery of secrets to the containers that name them.
//! An earlier reader knows neither the command nor the record of which machine
//! received which revision, and places such a service on a host that cannot
//! deliver them.
//!
//! Schema 75 gates the apps a project shows to its members.
//!
//! Schema 74 gates the report that a node has no room for a volume. An
//! earlier reader cannot decode it and would drop the mark on the copy.
//!
//! Schema 73 gates volume snapshots, volumes restored from one and the writes a
//! snapshot may hold up. An earlier reader knows neither the commands nor the
//! rows, and would create a restored volume empty.
//!
//! Schema 72 gates the internet access of a service. An earlier reader would
//! drop the field on a typed create, reject it on a raw edit and place the
//! service on a host without a checked internet connection.
//!
//! Schema 71 gates moving services off a draining host: the record of extra
//! copies and the drain rule for hosts with services. An earlier voter would
//! refuse that drain and stop a draining host's services at once.
//!
//! Schema 70 gates volume names, managers, reported usage and growing a volume
//! in use. An earlier reader cannot decode those log entries or name rows, and
//! would drop the new fields of a volume.
//!
//! Schema 69 gates a stopped VM and the SSH keys of a VM. An earlier reader
//! would drop them on a typed create, reject them on a raw edit and start the
//! VM again.
//!
//! Schema 68 gates project secrets. An earlier reader knows neither their
//! records nor the check of the secrets a service names.
//!
//! Schema 67 gates service ports that are open to clients and the project key
//! action `client:connect`. An earlier reader would lose the field on a typed
//! create, reject it on a raw edit and fail to read the action.
//!
//! Schema 66 gates hostname backend access, certificate dates against the
//! leader's time of day, and a route's HTTP redirect choice. An earlier reader
//! would drop a hostname's reserved address, refuse a certificate that the
//! leader accepted and reject the choice on a raw edit.
//!
//! Schema 65 gates the places of blocks on a project canvas. An earlier reader
//! does not know the command or the record.
//!
//! Schema 64 gates the records of AI models. An earlier reader knows neither
//! the rows nor the commands.
//!
//! Schema 63 gates operator invitations, the removal of an operator and the
//! password change. An earlier reader knows neither the commands nor their rows.
//!
//! Schema 62 gates stopped services. An earlier reader would drop the field on
//! a typed create, reject it on a raw edit and place the service again.
//!
//! Schema 61 gates service images named by digest, service environment
//! variables and the features a node reports. An earlier reader would refuse
//! the image, and lose the variables and features, so its rows would differ.
//!
//! Schema 60 gates project role changes and their durable history.
//!
//! The store, snapshot and peer gates advance together so older replicas
//! cannot apply a different rule to the same entry.
//!
//! From schema 58 on, a command's log entry names the project rule it was
//! proposed under. An entry without one is from before and keeps the earlier
//! rule: it may have been answered while its rows were still unflushed. The
//! entry alone decides, so voters that applied different prefixes before the
//! upgrade still agree. Older entries are read as they are, so the log keeps
//! its format number.
pub(crate) const SCHEMA_VERSION: u32 = 103;
pub(crate) const RAFT_FORMAT: u32 = 47;
pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP91";
pub(crate) const FRAME_MAGIC: &[u8; 4] = b"CNVV";
pub(crate) const ALPN: &[u8] = b"canaveral-store/79";
/// The same protocol, offered by a peer that supports protected VM dispatch.
pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/79-vm-dispatch";

#[cfg(test)]
pub(crate) mod before_executor_slots {
    pub(crate) const SCHEMA_VERSION: u32 = 102;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP90";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/78";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/78-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_stack_releases {
    pub(crate) const SCHEMA_VERSION: u32 = 101;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP89";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/77";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/77-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_priority_preemption {
    pub(crate) const SCHEMA_VERSION: u32 = 100;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP88";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/76";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/76-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_hostname_address_move {
    pub(crate) const SCHEMA_VERSION: u32 = 99;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP87";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/75";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/75-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_tunnels {
    pub(crate) const SCHEMA_VERSION: u32 = 98;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP86";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/74";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/74-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_service_rollouts {
    pub(crate) const SCHEMA_VERSION: u32 = 97;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP85";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/73";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/73-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_secrets_rotation {
    pub(crate) const SCHEMA_VERSION: u32 = 95;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP83";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/71";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/71-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_client_devices {
    pub(crate) const SCHEMA_VERSION: u32 = 96;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP84";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/72";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/72-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_paused_settings {
    pub(crate) const SCHEMA_VERSION: u32 = 92;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP80";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/68";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/68-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_startup {
    pub(crate) const SCHEMA_VERSION: u32 = 91;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP79";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/67";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/67-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_pause_at_end {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP78";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/66";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/66-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_service_history {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP77";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/65";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/65-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_database_servers {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP76";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/64";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/64-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_service_models {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP75";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/63";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/63-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_volume_moves {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP74";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/62";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/62-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_replaced_copies {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP73";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/61";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/61-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_paused_environments {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP72";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/60";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/60-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_own_images {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP71";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/59";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/59-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_service_folders {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP70";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/58";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/58-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_settings {
    pub(crate) const SCHEMA_VERSION: u32 = 81;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP69";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/57";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/57-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_priority_levels {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP68";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/56";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/56-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_volume_schedule {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP67";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/55";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/55-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_shared_secrets_key {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP66";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/54";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/54-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_secret_variables {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP65";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/53";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/53-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_several_voters {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP64";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/52";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/52-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_secret_files {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP63";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/51";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/51-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_shown_apps {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP62";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/50";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/50-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_node_full {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP61";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/49";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/49-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_volume_snapshots {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP60";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/48";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/48-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_service_internet {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP59";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/47";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/47-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_service_moves {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP58";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/46";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/46-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_volume_names {
    pub(crate) const SCHEMA_VERSION: u32 = 69;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP57";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/45";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/45-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_vm_settings {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP56";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/44";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/44-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_secrets {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP55";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/43";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/43-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_client_ports {
    pub(crate) const SCHEMA_VERSION: u32 = 66;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP54";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/42";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/42-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_hostname_backends {
    pub(crate) const SCHEMA_VERSION: u32 = 65;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP53";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/41";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/41-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_canvas_places {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP52";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/40";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/40-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_models {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP51";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/39";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/39-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_operator_accounts {
    pub(crate) const SCHEMA_VERSION: u32 = 62;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP50";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/38";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/38-vm-dispatch";
}

/// Older formats, to prove that they are still refused or migrated.
#[cfg(test)]
pub(crate) mod before_service_stop {
    pub(crate) const SCHEMA_VERSION: u32 = 61;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP49";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/37";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/37-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_service_inputs {
    pub(crate) const SCHEMA_VERSION: u32 = 60;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP48";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/36";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/36-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_admins_build {
    pub(crate) const SCHEMA_VERSION: u32 = 59;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP47";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/35";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/35-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_volume_destinations {
    pub(crate) const SCHEMA_VERSION: u32 = 58;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP46";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/34";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/34-vm-dispatch";
}

/// The newest formats of binaries that predate the project owner rule. Each
/// accepts only its exact snapshot marker and ALPN and refuses any newer
/// schema.
#[cfg(test)]
pub(crate) mod before_gate {
    pub(crate) const SCHEMA_VERSION: u32 = 57;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP45";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/33";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/33-vm-dispatch";
}
