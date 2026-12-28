//! The places of a project's blocks on its canvas: one record per project,
//! which goes when the project goes.

use super::*;

/// Moves blocks and answers with nothing: the caller knows where it put
/// them. `exists` says whether a block still stands for something. Only the
/// places of what exists are kept, so a removed service leaves its place at
/// the next move, and moving a block while another admin removes what it
/// stands for is not an error.
pub(in crate::apply) fn place(
    reader: &impl Reader,
    project: ProjectScope,
    moved: &[CanvasPlace],
    exists: impl Fn(&CanvasPlace) -> StorageResult<bool>,
) -> Decision<Plan> {
    if !ProjectCanvas::accepts(moved) {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let key = ProjectCanvasKey::new(project);
    let mut canvas = records::get(reader, key)?.unwrap_or_default().with(moved);
    let mut kept = Vec::with_capacity(canvas.places.len());
    for place in canvas.places {
        if exists(&place)? {
            kept.push(place);
        }
    }
    canvas.places = kept;
    if !canvas.valid() {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let mut plan = Plan::new(Applied::Empty);
    records::stage(&mut plan, key, canvas);
    Ok(plan)
}

pub(super) fn read(
    reader: &impl Reader,
    identity: Identity,
    project: ProjectScope,
) -> Decision<ProjectCanvas> {
    // The grant is bound to `reader`, the snapshot the reads below use.
    let _grant: Grant<'_> = authorize(
        reader,
        identity,
        route(OperationId::GetProjectCanvas).action(),
        Target::Project(project),
    )?;
    require_project(reader, project)?;
    Ok(records::get(reader, ProjectCanvasKey::new(project))?.unwrap_or_default())
}

/// Forgets the places of a project that is removed. One without places gets no
/// write, so that an entry from before there were any replays as it did.
pub(super) fn forget(
    reader: &impl Reader,
    plan: &mut Plan,
    project: ProjectScope,
) -> StorageResult<()> {
    let key = ProjectCanvasKey::new(project);
    if records::get(reader, key)?.is_some() {
        records::stage_prune(plan, key);
    }
    Ok(())
}
