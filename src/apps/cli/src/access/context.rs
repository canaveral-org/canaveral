//! The organisation and project that commands use when none is named, which
//! `canaveral use` remembers per profile, and finding either by its name.

use super::{Api, Failure, completion, render};
use canaveral_sdk::{
    ApiOrigin, ListOptions, collect_pages,
    stored::{ProfileName, ProfileStore},
};
use clap::Args;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    io::{self, Write},
    path::PathBuf,
    str::FromStr,
    sync::PoisonError,
};
use uuid::Uuid;

/// An organisation or a project as a person names it: its ID or its name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Reference {
    Id(Uuid),
    Name(String),
}

impl FromStr for Reference {
    type Err = Infallible;

    fn from_str(text: &str) -> Result<Self, Infallible> {
        Ok(text
            .parse()
            .map_or_else(|_| Self::Name(text.to_owned()), Self::Id))
    }
}

// Where a command works. Both fall back to what `canaveral use` remembers. This
// is no doc comment: clap would show it as the help of each command.
#[derive(Args, Clone, Default)]
pub(super) struct Place {
    /// Organisation, by name or ID [default: the one set with `use`]
    #[arg(long, short, value_name = "ORGANISATION", add = completion::organisations())]
    pub organisation: Option<Reference>,
    /// Project, by name or ID [default: the one set with `use`]
    #[arg(long, short, value_name = "PROJECT", add = completion::projects())]
    pub project: Option<Reference>,
}

/// The project that a command works in.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Scope {
    pub organisation: Uuid,
    pub project: Uuid,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Named {
    pub id: Uuid,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Context {
    /// The installation that the IDs belong to.
    origin: String,
    /// The account that chose it. Another one starts without a choice.
    #[serde(default)]
    account: Option<Uuid>,
    pub organisation: Named,
    pub project: Option<Named>,
}

/// The organisation and project that a command did not give by their ID.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Led {
    pub organisation: Option<Uuid>,
    pub project: Option<Uuid>,
}

impl Api {
    fn remembered(&self) -> Option<Context> {
        self.context.as_ref()?.load(self.client.origin())
    }

    /// Where names and the remembered choice led this command so far.
    pub(super) fn led(&self) -> Led {
        *self.led.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lead(&self, to: impl FnOnce(&mut Led)) {
        to(&mut self.led.lock().unwrap_or_else(PoisonError::into_inner));
    }

    /// The API knows a repeated operation by the IDs in its path. A name, or
    /// the choice of `use`, can lead elsewhere by then, and the repeat would
    /// be a new change there.
    fn may_look_up(&self) -> Result<(), Failure> {
        if self.operation_id.is_none() {
            return Ok(());
        }
        Err(crate::local(
            "--operation-id needs the IDs of the organisation and the project: a name, or the \
             choice of `canaveral use`, can lead to another one by now",
        ))
    }
}

/// Where a profile keeps its context. It holds no secret.
#[derive(Clone)]
pub(super) struct ContextFile {
    path: PathBuf,
    /// The account that the profile is signed in to.
    account: Option<Uuid>,
}

impl ContextFile {
    pub(super) fn new(profiles: &ProfileStore, name: &ProfileName) -> Self {
        Self {
            path: profiles.root().join(name.as_str()).join("context.json"),
            account: profiles.get(name).ok().flatten().and_then(|it| it.account),
        }
    }

    /// What this account chose on this installation, if that is readable.
    fn load(&self, origin: &ApiOrigin) -> Option<Context> {
        let text = std::fs::read(&self.path).ok()?;
        serde_json::from_slice::<Context>(&text)
            .ok()
            .filter(|context| context.origin == origin.to_string())
            .filter(|context| context.account == self.account)
    }

    fn save(&self, context: &Context) -> Result<(), Failure> {
        let write = || -> io::Result<()> {
            let directory = self.path.parent().ok_or(io::ErrorKind::NotFound)?;
            let new = directory.join(format!(".context-{}", Uuid::new_v4()));
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let written = options
                .open(&new)
                .and_then(|mut file| file.write_all(json!(context).to_string().as_bytes()))
                .and_then(|()| std::fs::rename(&new, &self.path));
            if written.is_err() {
                let _ = std::fs::remove_file(&new);
            }
            written
        };
        write().map_err(|_| crate::local("could not remember the organisation and project"))
    }

    fn clear(&self) -> Result<(), Failure> {
        match std::fs::remove_file(&self.path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(crate::local(
                "could not forget the organisation and project",
            )),
            _ => Ok(()),
        }
    }
}

/// `canaveral use`
#[derive(Args)]
pub(super) struct Use {
    /// Organisation, by name or ID. Without one, print the current choice.
    #[arg(add = completion::organisations())]
    organisation: Option<Reference>,
    /// Project, by name or ID.
    #[arg(add = completion::projects())]
    project: Option<Reference>,
    /// Forget the current choice.
    #[arg(long, conflicts_with = "organisation")]
    clear: bool,
}

impl Use {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let file = api.context.as_ref().ok_or(crate::local(
            "use remembers its choice in a profile, so it does not work with --session-file",
        ))?;
        if self.clear {
            file.clear()?;
            return Ok(json!({"organisation": null, "project": null}));
        }
        let Some(organisation) = self.organisation else {
            let Some(context) = file.load(api.client.origin()) else {
                return Ok(json!({"organisation": null, "project": null}));
            };
            return current(api, context).await;
        };
        let organisation = find_organisation(api, &organisation).await?;
        let project = match &self.project {
            Some(project) => Some(find_project(api, organisation.id, project).await?),
            None => None,
        };
        let context = Context {
            origin: api.client.origin().to_string(),
            account: file.account,
            organisation,
            project,
        };
        file.save(&context)?;
        Ok(json!({"organisation": context.organisation, "project": context.project}))
    }
}

/// The choice with the names of today. A command goes where the IDs lead, so
/// after a rename the old name would point at the wrong thing. Without an
/// answer, such as offline or signed out, it is the choice as it was made.
async fn current(api: &Api, context: Context) -> Result<Value, Failure> {
    let read = api.client.get_organisation(context.organisation.id);
    let read = api.send(read).await;
    let organisation = named_now(read, context.organisation, "organisation")?;
    let project = match context.project {
        Some(project) => {
            let read = api.client.get_project(organisation.id, project.id);
            Some(named_now(api.send(read).await, project, "project")?)
        }
        None => None,
    };
    Ok(json!({"organisation": organisation, "project": project}))
}

fn named_now(read: Result<Value, Failure>, chosen: Named, what: &str) -> Result<Named, Failure> {
    match read {
        Ok(value) => serde_json::from_value(value).map_err(|_| Failure::Network),
        Err(Failure::Api(refusal)) if matches!(refusal.status, 403 | 404) => {
            Err(Failure::Guide(format!(
                "the chosen {what} is gone, or you can't see it any more. Choose again with: \
                 canaveral use ORGANISATION PROJECT"
            )))
        }
        Err(_) => Ok(chosen),
    }
}

/// The choice in one line, for a person.
pub(super) fn sentence(value: &Value) -> Option<String> {
    let name = |what: &str| value[what]["name"].as_str();
    Some(match (name("organisation"), name("project")) {
        (Some(organisation), Some(project)) => {
            format!("Using project {project} in organisation {organisation}.")
        }
        (Some(organisation), None) => format!(
            "Using organisation {organisation}, without a project. Choose one with: canaveral use \
             ORGANISATION PROJECT"
        ),
        _ => "No organisation chosen. Choose one with: canaveral use ORGANISATION PROJECT".into(),
    })
}

impl Place {
    /// The organisation and project of a command, or how to choose them.
    pub(super) async fn resolve(&self, api: &Api) -> Result<Scope, Failure> {
        let organisation = organisation(api, self.organisation.as_ref()).await?;
        if let Some(project) = &self.project {
            let project = project_id(api, organisation, project).await?;
            return Ok(Scope {
                organisation,
                project,
            });
        }
        api.may_look_up()?;
        // A remembered project belongs to the remembered organisation only.
        let scope = api
            .remembered()
            .filter(|context| context.organisation.id == organisation)
            .and_then(|context| context.project)
            .map(|project| Scope {
                organisation,
                project: project.id,
            })
            .ok_or(crate::local(
                "no project chosen. Add --project NAME, or choose one for every command with: \
                 canaveral use ORGANISATION PROJECT",
            ))?;
        api.lead(|led| led.project = Some(scope.project));
        Ok(scope)
    }
}

/// The organisation of a command, by its ID or name or as remembered.
pub(super) async fn organisation(api: &Api, named: Option<&Reference>) -> Result<Uuid, Failure> {
    if let Some(Reference::Id(id)) = named {
        return Ok(*id);
    }
    api.may_look_up()?;
    let id = match named {
        Some(name) => find_organisation(api, name).await?.id,
        None => api
            .remembered()
            .map(|context| context.organisation.id)
            .ok_or(crate::local(
                "no organisation chosen. Add --organisation NAME, or choose one for every \
                 command with: canaveral use ORGANISATION PROJECT",
            ))?,
    };
    api.lead(|led| led.organisation = Some(id));
    Ok(id)
}

/// A project as a person knows it, with an ID for a name that cannot be read.
pub(super) async fn describe(api: &Api, organisation: Uuid, project: Uuid) -> String {
    let (of, name) = tokio::join!(
        api.send(api.client.get_organisation(organisation)),
        api.send(api.client.get_project(organisation, project)),
    );
    let label = |read: Result<Value, Failure>, id: Uuid| {
        let name = read
            .ok()
            .and_then(|item| Some(render::safe(item["name"].as_str()?)));
        name.unwrap_or_else(|| id.to_string())
    };
    format!(
        "project {} of organisation {}",
        label(name, project),
        label(of, organisation)
    )
}

/// The ID of a project. An ID is not looked up, so it costs no request.
pub(super) async fn project_id(
    api: &Api,
    organisation: Uuid,
    project: &Reference,
) -> Result<Uuid, Failure> {
    if let Reference::Id(id) = project {
        return Ok(*id);
    }
    api.may_look_up()?;
    let id = find_project(api, organisation, project).await?.id;
    api.lead(|led| led.project = Some(id));
    Ok(id)
}

/// Every organisation that the account can see.
pub(super) async fn organisations(api: &Api) -> Result<Vec<Named>, Failure> {
    let client = api.client.with_credentials(api.session()?);
    let all = collect_pages(move |cursor| {
        client.list_organisations(ListOptions {
            cursor,
            limit: None,
        })
    })
    .await?;
    named(all.items)
}

/// Every project of an organisation that the account can see.
pub(super) async fn projects(api: &Api, organisation: Uuid) -> Result<Vec<Named>, Failure> {
    let client = api.client.with_credentials(api.session()?);
    let all = collect_pages(move |cursor| {
        client.list_projects(
            organisation,
            ListOptions {
                cursor,
                limit: None,
            },
        )
    })
    .await?;
    named(all.items)
}

fn named(items: Vec<Value>) -> Result<Vec<Named>, Failure> {
    let items = items.into_iter().map(serde_json::from_value);
    items
        .collect::<Result<_, _>>()
        .map_err(|_| Failure::Network)
}

async fn find_organisation(api: &Api, wanted: &Reference) -> Result<Named, Failure> {
    let all = organisations(api).await?;
    pick("organisation", "canaveral org list", &all, wanted)
}

async fn find_project(api: &Api, organisation: Uuid, wanted: &Reference) -> Result<Named, Failure> {
    let all = projects(api, organisation).await?;
    pick("project", "canaveral project list", &all, wanted)
}

/// The one item with this ID or name. An exact name wins over one that
/// differs in upper and lower case only. Two that match are never guessed.
fn pick(what: &str, list: &str, items: &[Named], wanted: &Reference) -> Result<Named, Failure> {
    let matching = |test: &dyn Fn(&Named) -> bool| -> Vec<Named> {
        items.iter().filter(|item| test(item)).cloned().collect()
    };
    let (mut found, wanted) = match wanted {
        Reference::Id(id) => (matching(&|item| item.id == *id), id.to_string()),
        Reference::Name(name) => {
            let exact = matching(&|item| item.name == *name);
            let found = if exact.is_empty() {
                matching(&|item| item.name.to_lowercase() == name.to_lowercase())
            } else {
                exact
            };
            (found, name.clone())
        }
    };
    let wanted = render::safe(&wanted);
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(Failure::Guide(format!(
            "there is no {what} {wanted} that you can see. List them with: {list}"
        ))),
        _ => {
            let ids: Vec<_> = found.iter().map(|item| item.id.to_string()).collect();
            Err(Failure::Guide(format!(
                "more than one {what} is called {wanted}. Use one of these IDs: {}",
                ids.join(", ")
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};

    fn id(number: u128) -> Uuid {
        Uuid::from_u128(number)
    }

    fn page(items: &[(u128, &str)]) -> FakeResponse {
        let items: Vec<_> = items
            .iter()
            .map(|(number, name)| json!({"id": id(*number), "name": name}))
            .collect();
        FakeResponse::new(
            200,
            json!({"items": items, "nextCursor": null, "watchCursor": null}),
        )
    }

    fn place(organisation: Option<&str>, project: Option<&str>) -> Place {
        let parse = |text: &str| text.parse().unwrap();
        Place {
            organisation: organisation.map(parse),
            project: project.map(parse),
        }
    }

    fn choose(organisation: &str, project: Option<&str>) -> Use {
        let place = place(Some(organisation), project);
        Use {
            organisation: place.organisation,
            project: place.project,
            clear: false,
        }
    }

    #[tokio::test]
    async fn a_remembered_project_is_used_only_in_its_own_organisation() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let mut api = super::super::fake_api(&fake, directory.path());
        let file = ContextFile {
            path: directory.path().join("context.json"),
            account: Some(id(5)),
        };
        api.context = Some(file.clone());

        // Nothing chosen: the refusal says how to choose, and asks the API nothing.
        let failure = place(None, None).resolve(&api).await.unwrap_err();
        assert_eq!(failure.exit_code(), 2);
        assert!(failure.to_string().contains("canaveral use"), "{failure}");
        assert!(fake.requests().is_empty());

        fake.reply("listOrganisations", page(&[(1, "Acme"), (2, "Other")]));
        fake.reply("listProjects", page(&[(11, "Shop"), (12, "Blog")]));
        choose("acme", Some("Shop")).run(&api).await.unwrap();
        let shop = Scope {
            organisation: id(1),
            project: id(11),
        };
        let asked = fake.requests().len();
        assert_eq!(place(None, None).resolve(&api).await.unwrap(), shop);
        assert_eq!(
            fake.requests().len(),
            asked,
            "a remembered ID needs no look-up"
        );

        // Another project of the remembered organisation, by its name.
        fake.reply("listProjects", page(&[(11, "Shop"), (12, "Blog")]));
        let blog = place(None, Some("Blog")).resolve(&api).await.unwrap();
        assert_eq!((blog.organisation, blog.project), (id(1), id(12)));

        // The remembered project is never used in another organisation, nor
        // on another installation.
        let other = id(2).to_string();
        let failure = place(Some(&other), None).resolve(&api).await.unwrap_err();
        assert!(failure.to_string().contains("--project"), "{failure}");
        let elsewhere = ApiOrigin::new("https://canaveral.example".parse().unwrap()).unwrap();
        assert!(file.load(&elsewhere).is_none());

        // Nor by another account that signs in to the same profile.
        let another = ContextFile {
            account: Some(id(6)),
            ..file.clone()
        };
        assert!(another.load(api.client.origin()).is_none());

        // `use` tells the names of today, because the IDs decide.
        let show = || Use {
            organisation: None,
            project: None,
            clear: false,
        };
        let item = |number, name| FakeResponse::new(200, json!({"id": id(number), "name": name}));
        fake.reply("getOrganisation", item(1, "Acme"));
        fake.reply("getProject", item(11, "Shop-old"));
        let shown = show().run(&api).await.unwrap();
        assert_eq!(shown["project"]["name"], "Shop-old");
        fake.reply("getOrganisation", item(1, "Acme"));
        fake.reply("getProject", FakeResponse::problem(404, "not_found"));
        let failure = show().run(&api).await.unwrap_err();
        assert!(failure.to_string().contains("the chosen project is gone"));
        // Signed out, or without an answer, it still tells what was chosen.
        fake.reply(
            "getOrganisation",
            FakeResponse::problem(401, "unauthenticated"),
        );
        fake.reply(
            "getProject",
            FakeResponse::problem(503, "unavailable").header("retry-after", "60"),
        );
        let shown = show().run(&api).await.unwrap();
        assert_eq!(shown["organisation"]["name"], "Acme");
        assert_eq!(shown["project"]["name"], "Shop");

        // IDs work as before, without a request.
        let asked = fake.requests().len();
        let ids = place(Some(&other), Some(&id(9).to_string()));
        assert_eq!(ids.resolve(&api).await.unwrap().project, id(9));
        assert_eq!(fake.requests().len(), asked);

        let clear = Use {
            organisation: None,
            project: None,
            clear: true,
        };
        clear.run(&api).await.unwrap();
        assert!(place(None, None).resolve(&api).await.is_err());
    }

    #[tokio::test]
    async fn a_repeat_reaches_the_same_organisation_and_project_or_none() {
        use super::super::resources::Project;
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let mut api = super::super::fake_api(&fake, directory.path());
        api.context = Some(ContextFile {
            path: directory.path().join("context.json"),
            account: None,
        });
        let delete = |project: &str| Project::Delete {
            id: project.parse().unwrap(),
            version: 1,
        };
        let lost = || FakeResponse::problem(503, "unavailable").header("retry-after", "60");

        // The answer is lost: the message gives the ID that the name led to.
        fake.reply("listProjects", page(&[(11, "shop"), (12, "Shop")]));
        fake.reply("deleteProject", lost());
        let failure = delete("shop").run(&api, id(1)).await.unwrap_err();
        assert_eq!(failure.exit_code(), 8);
        assert_eq!(failure.json()["projectId"], json!(id(11)));
        assert!(failure.json().get("organisationId").is_none());
        assert!(failure.to_string().contains(&id(11).to_string()));

        // So does it for the choice of `use`.
        fake.reply("listOrganisations", page(&[(1, "Acme")]));
        fake.reply("listProjects", page(&[(11, "shop")]));
        choose("Acme", Some("shop")).run(&api).await.unwrap();
        let scope = place(None, None).resolve(&api).await.unwrap();
        fake.reply("deleteProject", lost());
        let call = api
            .client
            .delete_project(scope.organisation, scope.project, 1);
        let failure = api.send(call).await.unwrap_err();
        assert_eq!(failure.json()["organisationId"], json!(id(1)));
        assert_eq!(failure.json()["projectId"], json!(id(11)));

        // `shop` is gone now, and its name would lead to `Shop`. A repeat by
        // name or by that choice sends nothing, not even a look-up.
        api.operation_id = Some(id(7));
        let asked = fake.requests().len();
        let acme = id(1).to_string();
        let shop = id(11).to_string();
        for failure in [
            delete("shop").run(&api, id(1)).await.unwrap_err(),
            place(Some("Acme"), Some(&shop))
                .resolve(&api)
                .await
                .unwrap_err(),
            place(Some(&acme), Some("shop"))
                .resolve(&api)
                .await
                .unwrap_err(),
            place(Some(&acme), None).resolve(&api).await.unwrap_err(),
            place(None, Some(&shop)).resolve(&api).await.unwrap_err(),
        ] {
            assert_eq!(failure.exit_code(), 2);
            assert!(failure.to_string().contains("--operation-id needs the IDs"));
        }
        assert_eq!(fake.requests().len(), asked);

        // By ID it goes to that project with the operation ID.
        fake.reply("deleteProject", lost());
        delete(&shop).run(&api, id(1)).await.unwrap_err();
        let request = fake.requests().pop().unwrap();
        assert_eq!(request.operation_id, api.operation_id);
        assert!(request.path.contains(&shop));
    }

    #[tokio::test]
    async fn a_project_is_described_by_name_or_else_by_id() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = super::super::fake_api(&fake, directory.path());
        fake.reply(
            "getOrganisation",
            FakeResponse::new(200, json!({"id": id(1), "name": "Acme"})),
        );
        fake.reply("getProject", FakeResponse::problem(403, "access_denied"));
        assert_eq!(
            describe(&api, id(1), id(11)).await,
            format!("project {} of organisation Acme", id(11))
        );
    }

    #[test]
    fn a_name_that_fits_two_things_is_never_guessed() {
        let items = |named: &[(u128, &str)]| -> Vec<Named> {
            let named = named.iter().map(|(number, name)| Named {
                id: id(*number),
                name: (*name).into(),
            });
            named.collect()
        };
        let find = |named: &[(u128, &str)], wanted: &str| {
            pick(
                "project",
                "canaveral project list",
                &items(named),
                &wanted.parse().unwrap(),
            )
        };
        assert_eq!(find(&[(1, "shop"), (2, "Shop")], "Shop").unwrap().id, id(2));
        assert_eq!(find(&[(1, "Shop")], "shop").unwrap().id, id(1));
        let twice = find(&[(1, "Shop"), (2, "Shop")], "Shop")
            .unwrap_err()
            .to_string();
        assert!(twice.contains(&id(1).to_string()) && twice.contains(&id(2).to_string()));
        let missing = find(&[(1, "Shop")], "x\u{1b}[2J").unwrap_err().to_string();
        assert!(missing.contains("canaveral project list") && !missing.contains('\u{1b}'));
    }
}
