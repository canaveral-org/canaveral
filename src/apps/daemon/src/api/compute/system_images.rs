//! `listSystemImages`: the systems a virtual machine can start from, and
//! which machines of the project do.

use crate::api::State;
use crate::ApiResult;
use axum::{
    response::{IntoResponse, Response},
    Json,
};
use canaveral_domain::*;
use canaveral_image_cache::system::listed::{listed, Listed};
use serde::Serialize;
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Serialize)]
struct List {
    images: Vec<Item>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    id: Uuid,
    system: &'static str,
    version: &'static str,
    name: &'static str,
    build: &'static str,
    architecture: &'static str,
    download_bytes: u64,
    source: String,
    checksum: String,
    superseded: bool,
    used_by: Vec<Uuid>,
}

pub(super) async fn get<S: Store>(
    state: &State<S>,
    actor: Actor,
    project: ProjectScope,
) -> ApiResult<Response> {
    let mut users = users(state, actor, project).await?;
    let images = listed()
        .iter()
        .map(|image| item(image, users.remove(&image.id).unwrap_or_default()))
        .collect();
    Ok(Json(List { images }).into_response())
}

fn item(image: &'static Listed, used_by: Vec<Uuid>) -> Item {
    let source = image.source();
    Item {
        id: image.id,
        system: &image.system,
        version: &image.version,
        name: &image.name,
        build: &image.build,
        architecture: &image.architecture,
        download_bytes: image.size,
        source: source.url,
        checksum: source.checksum.to_string(),
        superseded: image.superseded,
        used_by,
    }
}

/// The project's machines by the image they start from. Reading them also
/// checks that the caller may see the project.
async fn users<S: Store>(
    state: &State<S>,
    actor: Actor,
    project: ProjectScope,
) -> ApiResult<BTreeMap<Uuid, Vec<Uuid>>> {
    let mut users = BTreeMap::<Uuid, Vec<Uuid>>::new();
    let mut after = None;
    loop {
        let page = state
            .read(
                actor,
                QueryKind::List {
                    collection: Collection::Permanent {
                        project,
                        resource_kind: PermanentKind::Vm,
                    },
                    after,
                    limit: MAX_PAGE_SIZE,
                },
            )
            .await?;
        let View::Page(page) = page.value else {
            return Err(ErrorCode::Internal.into());
        };
        for resource in &page.items {
            let Resource::Permanent(machine) = resource else {
                return Err(ErrorCode::Internal.into());
            };
            if let PermanentConfig::Vm(vm) = &machine.spec.workload {
                let (VmBoot::Linux { image }
                | VmBoot::Macos { image }
                | VmBoot::Windows {
                    install_media: image,
                    ..
                }) = &vm.boot;
                users.entry(image.id).or_default().push(machine.id);
            }
        }
        after = page.next_after;
        if after.is_none() {
            return Ok(users);
        }
    }
}
