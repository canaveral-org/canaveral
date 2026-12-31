//! The systems a virtual machine can start from: the ones Canaveral lists, the
//! ones the project added, and which machines of the project use them.

use crate::ApiResult;
use crate::api::{State, body, input::Decoded};
use axum::{
    Json,
    extract::Request,
    http::Method,
    response::{IntoResponse, Response},
};
use canaveral_domain::*;
use canaveral_image_cache::system::listed::{Listed, listed};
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
    own: bool,
    system: &'static str,
    version: Option<&'static str>,
    name: String,
    build: Option<&'static str>,
    architecture: String,
    download_bytes: Option<u64>,
    source: Option<String>,
    checksum: String,
    superseded: bool,
    used_by: Vec<Uuid>,
}

pub(super) async fn get<S: Store>(
    state: &State<S>,
    actor: Actor,
    project: ProjectScope,
) -> ApiResult<Response> {
    // Reading the project also checks that the caller may see it.
    let mut users = users(state, actor, project).await?;
    let mut images = Vec::new();
    for resource in all(state, actor, Collection::OwnImages { project }).await? {
        let Resource::OwnImage(image) = resource else {
            return Err(ErrorCode::Internal.into());
        };
        let used_by = users.remove(&image.id).unwrap_or_default();
        images.push(own(*image, used_by));
    }
    images.extend(
        listed()
            .iter()
            .map(|image| item(image, users.remove(&image.id).unwrap_or_default())),
    );
    Ok(Json(List { images }).into_response())
}

pub(super) async fn mutation(object: Object, method: &Method, request: Request) -> Decoded {
    Ok(match *method {
        Method::PUT => {
            let spec = match body::<OwnImageSpec>(request).await {
                Ok(spec) => spec,
                Err(error) => return Ok(Err(error)),
            };
            // One ID never means two images, whatever a node looks at first.
            if listed().iter().any(|image| image.id == object.id) {
                return Ok(Err(ErrorCode::AlreadyExists.into()));
            }
            Ok(Mutation::AddOwnImage {
                object,
                spec: Box::new(spec),
            })
        }
        Method::DELETE => Ok(Mutation::RemoveOwnImage { object }),
        _ => return Err(Box::new(request)),
    })
}

fn own(image: OwnImage, used_by: Vec<Uuid>) -> Item {
    let spec = image.spec;
    Item {
        id: image.id,
        own: true,
        system: "other",
        version: None,
        name: spec.name,
        build: None,
        architecture: spec.architecture,
        download_bytes: spec.download_bytes,
        source: Some(spec.source),
        checksum: spec.checksum,
        superseded: false,
        used_by,
    }
}

fn item(image: &'static Listed, used_by: Vec<Uuid>) -> Item {
    let source = image.source();
    Item {
        id: image.id,
        own: false,
        system: &image.system,
        version: Some(&image.version),
        name: image.name.clone(),
        build: Some(&image.build),
        architecture: image.architecture.clone(),
        download_bytes: Some(image.size),
        source: Some(source.url),
        checksum: source.checksum.to_string(),
        superseded: image.superseded,
        used_by,
    }
}

/// The project's machines by the image they start from.
async fn users<S: Store>(
    state: &State<S>,
    actor: Actor,
    project: ProjectScope,
) -> ApiResult<BTreeMap<Uuid, Vec<Uuid>>> {
    let mut users = BTreeMap::<Uuid, Vec<Uuid>>::new();
    let machines = Collection::Permanent {
        project,
        resource_kind: PermanentKind::Vm,
    };
    for resource in all(state, actor, machines).await? {
        let Resource::Permanent(machine) = resource else {
            return Err(ErrorCode::Internal.into());
        };
        if let PermanentConfig::Vm(vm) = &machine.spec.workload {
            users
                .entry(vm.boot.image().id)
                .or_default()
                .push(machine.id);
        }
    }
    Ok(users)
}

async fn all<S: Store>(
    state: &State<S>,
    actor: Actor,
    collection: Collection,
) -> ApiResult<Vec<Resource>> {
    let mut items = Vec::new();
    let mut after = None;
    loop {
        let kind = QueryKind::List {
            collection,
            after,
            limit: MAX_PAGE_SIZE,
        };
        let View::Page(page) = state.read(actor, kind).await?.value else {
            return Err(ErrorCode::Internal.into());
        };
        items.extend(page.items);
        after = page.next_after;
        if after.is_none() {
            return Ok(items);
        }
    }
}
