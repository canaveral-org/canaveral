//! Coupled persistent and replication formats.
//!
//! Schema 78 gates replacing the copies of a service one by one. An earlier
//! reader does not know which copies still run earlier settings, and would stop
//! them all at once.
//!
//! Schema 77 gates the earlier settings of a service. An earlier reader does
//! not know the record or the command that goes back to one, and would keep
//! none of the settings that an edit replaces.
//!
//! Schema 76 gates moving a volume to another node. A move holds a
//! second copy of the volume, and an earlier reader neither knows that copy
//! nor that no writer may start while its last part is made.
//!
//! Schema 75 gates volumes and temporary folders below a directory, and a
//! service's own command given by its name. An earlier reader would refuse
//! them or lose the temporary folders, so its rows would differ.
//!
//! Schema 74 gates priority levels. An earlier reader would refuse a waiting
//! environment that names a level, and would admit another one first.
//!
//! Schema 73 gates volume snapshots, volumes restored from one and the writes a
//! snapshot may hold up. An earlier reader knows neither the commands nor the
//! rows, and would create a restored volume empty.
//!
//! Schema 72 gates volume names, managers, reported usage and growing a volume
//! in use. An earlier reader cannot decode those log entries or name rows, and
//! would drop the new fields of a volume.
//!
//! Schema 71 gates moving services off a draining host: the record of extra
//! copies and the drain rule for hosts with services. An earlier voter would
//! refuse that drain and stop a draining host's services at once.
//!
//! Schema 70 gates a stopped VM and the SSH keys of a VM. An earlier reader
//! would drop them on a typed create, reject them on a raw edit and start the
//! VM again.
//!
//! Schema 69 gates databases with a server. An earlier reader would keep only
//! the database's name and start no service for it. A database entry from
//! before carries no server and still only declares one.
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
pub(crate) const SCHEMA_VERSION: u32 = 78;
pub(crate) const RAFT_FORMAT: u32 = 47;
pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP66";
pub(crate) const FRAME_MAGIC: &[u8; 4] = b"CNVV";
pub(crate) const ALPN: &[u8] = b"canaveral-store/54";
/// The same protocol, offered by a peer that supports protected VM dispatch.
pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/54-vm-dispatch";

#[cfg(test)]
pub(crate) mod before_service_steps {
    pub(crate) const SCHEMA_VERSION: u32 = 77;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP65";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/53";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/53-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_service_history {
    pub(crate) const SCHEMA_VERSION: u32 = 76;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP64";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/52";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/52-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_volume_moves {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP63";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/51";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/51-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_service_folders {
    pub(crate) const SCHEMA_VERSION: u32 = 74;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP62";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/50";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/50-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_priority_levels {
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
pub(crate) mod before_volume_names {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP59";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/47";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/47-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_service_moves {
    pub(crate) const SCHEMA_VERSION: u32 = 70;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP58";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/46";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/46-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_vm_settings {
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP57";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/45";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/45-vm-dispatch";
}

#[cfg(test)]
pub(crate) mod before_database_servers {
    pub(crate) const SCHEMA_VERSION: u32 = 68;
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
