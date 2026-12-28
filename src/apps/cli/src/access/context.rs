//! The organisation and project that commands use when none is named, which
//! `canaveral use` remembers per profile, and finding either by its name.

use super::{render, Api, Failure};
use canaveral_sdk::{
    collect_pages,
    stored::{ProfileName, ProfileStore},
    ApiOrigin, ListOptions,
};
use clap::Args;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    convert::Infallible,
    io::{self, Write},
    path::PathBuf,
    str::FromStr,
};
use uuid::Uuid;

/// An organisation or a project as a person names it: its ID or its name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Reference {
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
pub struct Place {
    /// Organisation, by name or ID [default: the one set with `use`]
    #[arg(long, short, value_name = "ORGANISATION")]
    pub organisation: Option<Reference>,
    /// Project, by name or ID [default: the one set with `use`]
    #[arg(long, short, value_name = "PROJECT")]
    pub project: Option<Reference>,
}

/// The project that a command works in.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Scope {
    pub organisation: Uuid,
    pub project: Uuid,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Named {
    pub id: Uuid,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Context {
    /// The installation that the IDs belong to.
    origin: String,
    pub organisation: Named,
    pub project: Option<Named>,
}

impl Api {
    fn remembered(&self) -> Option<Context> {
        self.context.as_ref()?.load(self.client.origin())
    }
}

/// Where a profile keeps its context. It holds no secret.
#[derive(Clone)]
pub struct ContextFile {
    path: PathBuf,
}

impl ContextFile {
    pub fn new(profiles: &ProfileStore, name: &ProfileName) -> Self {
        Self {
            path: profiles.root().join(name.as_str()).join("context.json"),
        }
    }

    /// The context for this installation, if there is a readable one.
    fn load(&self, origin: &ApiOrigin) -> Option<Context> {
        let text = std::fs::read(&self.path).ok()?;
        serde_json::from_slice::<Context>(&text)
            .ok()
            .filter(|context| context.origin == origin.to_string())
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
pub struct Use {
    /// Organisation, by name or ID. Without one, print the current choice.
    organisation: Option<Reference>,
    /// Project, by name or ID.
    project: Option<Reference>,
    /// Forget the current choice.
    #[arg(long, conflicts_with = "organisation")]
    clear: bool,
}

impl Use {
    pub async fn run(self, api: &Api) -> Result<Value, Failure> {
        let file = api.context.as_ref().ok_or(crate::local(
            "use remembers its choice in a profile, so it does not work with --session-file",
        ))?;
        if self.clear {
            file.clear()?;
            return Ok(json!({"organisation": null, "project": null}));
        }
        let Some(organisation) = self.organisation else {
            let context = file.load(api.client.origin());
            return Ok(json!({
                "organisation": context.as_ref().map(|context| &context.organisation),
                "project": context.as_ref().and_then(|context| context.project.as_ref()),
            }));
        };
        let organisation = find_organisation(api, &organisation).await?;
        let project = match &self.project {
            Some(project) => Some(find_project(api, organisation.id, project).await?),
            None => None,
        };
        let context = Context {
            origin: api.client.origin().to_string(),
            organisation,
            project,
        };
        file.save(&context)?;
        Ok(json!({"organisation": context.organisation, "project": context.project}))
    }
}

/// The choice in one line, for a person.
pub fn sentence(value: &Value) -> Option<String> {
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
    pub async fn resolve(&self, api: &Api) -> Result<Scope, Failure> {
        let organisation = organisation(api, self.organisation.as_ref()).await?;
        if let Some(project) = &self.project {
            let project = project_id(api, organisation, project).await?;
            return Ok(Scope {
                organisation,
                project,
            });
        }
        // A remembered project belongs to the remembered organisation only.
        api.remembered()
            .filter(|context| context.organisation.id == organisation)
            .and_then(|context| context.project)
            .map(|project| Scope {
                organisation,
                project: project.id,
            })
            .ok_or(crate::local(
                "no project chosen. Add --project NAME, or choose one for every command with: \
                 canaveral use ORGANISATION PROJECT",
            ))
    }
}

/// The organisation of a command, by its ID or name or as remembered.
pub async fn organisation(api: &Api, named: Option<&Reference>) -> Result<Uuid, Failure> {
    match named {
        Some(Reference::Id(id)) => Ok(*id),
        Some(name) => Ok(find_organisation(api, name).await?.id),
        None => api
            .remembered()
            .map(|context| context.organisation.id)
            .ok_or(crate::local(
                "no organisation chosen. Add --organisation NAME, or choose one for every \
                 command with: canaveral use ORGANISATION PROJECT",
            )),
    }
}

/// The ID of a project. An ID is not looked up, so it costs no request.
pub async fn project_id(
    api: &Api,
    organisation: Uuid,
    project: &Reference,
) -> Result<Uuid, Failure> {
    match project {
        Reference::Id(id) => Ok(*id),
        name => Ok(find_project(api, organisation, name).await?.id),
    }
}

/// Every organisation that the account can see.
pub async fn organisations(api: &Api) -> Result<Vec<Named>, Failure> {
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
pub async fn projects(api: &Api, organisation: Uuid) -> Result<Vec<Named>, Failure> {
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
