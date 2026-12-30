//! The changes of the Databases screen: create a managed database, start,
//! stop and delete it, and connect it to a service of its project or
//! disconnect it. A connection is
//! `bindDatabase` on the version that was read, with the service's ID, or an
//! explicit null to disconnect.

use canaveral_sdk::{
    types::{DatabaseBinding, DatabaseRunning, DatabaseSpec, Id},
    Uuid,
};
use gpui_kit::App;

use super::{
    changes::{client, send},
    MutationId,
};
use crate::model::{databases::DatabaseEntry, errors::Wording};

/// Creates a database from its form: `createDatabase`, with a new ID. It
/// starts without a connection. Then, or after a lost answer that cannot be
/// tried again, `reload` reads the list again.
pub fn create_database(
    organisation: Id,
    project: Id,
    entry: &DatabaseEntry,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.create_database(
        organisation,
        project,
        Uuid::new_v4(),
        DatabaseSpec {
            engine: entry.engine.clone(),
            name: entry.name.clone(),
            // The control plane chooses the size and the node.
            server: None,
        },
    );
    Ok(send(call, false, reload, cx))
}

/// Saves which service a database is meant for: `bindDatabase` on `version`,
/// with `service` or, for `None`, an explicit null that disconnects it. A
/// version that changed meanwhile reads the list again, as a done change
/// does.
pub fn bind_database(
    (organisation, project, database): (Id, Id, Id),
    version: u64,
    service: Option<Id>,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    use crate::{
        project_canvas::links::BindingEdit, screens::change_dialog::collect_canvas_binding,
    };

    let edit = BindingEdit {
        place: (organisation, project, database),
        version,
        service,
    };
    if collect_canvas_binding(edit, cx) {
        return Err(crate::model::errors::NOTHING_CHANGED);
    }
    let call = client(cx)?.bind_database(
        organisation,
        project,
        database,
        version,
        DatabaseBinding {
            service_id: service,
        },
    );
    Ok(send(call, true, reload, cx))
}

/// Starts or stops the server of a database: `setDatabaseRunning` on
/// `version`. It reads the list again as [`bind_database`] does.
pub fn set_database_running(
    (organisation, project, database): (Id, Id, Id),
    version: u64,
    running: bool,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.set_database_running(
        organisation,
        project,
        database,
        version,
        DatabaseRunning { running },
    );
    Ok(send(call, true, reload, cx))
}

/// Deletes a database and its data: `deleteDatabase` on `version`. It reads
/// the list again as [`bind_database`] does.
pub fn delete_database(
    (organisation, project, database): (Id, Id, Id),
    version: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    use crate::project_canvas::{map::Thing, removals::Removal};
    if crate::screens::change_dialog::collect_canvas_removal(
        Removal {
            place: (organisation, project),
            thing: Thing::Database(database),
            revision: super::Revision::exact(version),
        },
        cx,
    ) {
        return Err(crate::model::errors::NOTHING_CHANGED);
    }
    let call = client(cx)?.delete_database(organisation, project, database, version);
    Ok(send(call, true, reload, cx))
}
