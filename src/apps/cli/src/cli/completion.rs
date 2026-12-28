//! `completion`: the Tab key in bash, zsh and fish. The script that a shell
//! loads asks this program again for each Tab, so names come from the cluster.

use super::{
    context::{self, Place, Reference},
    permanent::Kind,
    reference, render, Api, Args, Failure,
};
use canaveral_sdk::Url;
use clap::{builder::StyledStr, ArgMatches, Command, CommandFactory, ValueEnum};
use clap_complete::{
    engine::{ArgValueCandidates, CompletionCandidate},
    env::{CompleteEnv, Shells},
};
use std::{collections::BTreeMap, ffi::OsString, io::Write, path::PathBuf, time::Duration};
use uuid::Uuid;

/// Set by the script of a shell when it asks for suggestions.
const VARIABLE: &str = "CANAVERAL_COMPLETE";
/// A Tab that waits longer feels broken. Without an answer it suggests nothing.
const PATIENCE: Duration = Duration::from_millis(1500);
/// The names that the install script gives this program.
const PROGRAMS: [&str; 2] = ["canaveral", "cvl"];

#[derive(Clone, Copy, ValueEnum)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
}

impl Shell {
    fn name(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Zsh => "zsh",
            Self::Fish => "fish",
        }
    }

    /// Print what the shell has to load.
    pub(super) fn print(self) -> Result<(), Failure> {
        let mut script = Vec::new();
        let shells = Shells::builtins();
        let shell = shells.completer(self.name()).expect("a built-in shell");
        PROGRAMS
            .iter()
            .try_for_each(|it| shell.write_registration(VARIABLE, it, it, it, &mut script))
            .and_then(|()| std::io::stdout().write_all(&script))
            .map_err(|_| crate::local("could not print the script"))
    }
}

/// Answer a shell that asks for suggestions, and end. Any other start of the
/// program goes on. Call it before there are threads: it changes the
/// environment.
pub fn answer() {
    CompleteEnv::with_factory(|| {
        let (words, at) = asked();
        match words.get(at).is_none_or(|word| word.is_empty()) {
            true => quiet(Args::command()),
            false => Args::command(),
        }
    })
    .var(VARIABLE)
    .complete();
}

/// The words of the command line, and which one the cursor is at. Without an
/// index it is the last one, as in fish.
fn asked() -> (Vec<OsString>, usize) {
    let words = std::env::args_os().skip_while(|word| word != "--").skip(1);
    let words: Vec<_> = words.collect();
    let index = std::env::var("_CLAP_COMPLETE_INDEX").ok();
    let index = index.and_then(|index| index.parse().ok());
    let last = words.len().saturating_sub(1);
    (words, index.unwrap_or(last))
}

/// The command with its options hidden, for an empty word. Beside every option
/// a shell cannot fill in the only name. After a dash they are suggested.
fn quiet(command: Command) -> Command {
    command
        .disable_help_flag(true)
        .disable_version_flag(true)
        .mut_args(|arg| {
            let option = !arg.is_positional();
            arg.hide(option)
        })
        .mut_subcommands(quiet)
}

/// What an argument names.
#[derive(Clone, Copy)]
enum Names {
    Organisations,
    Projects,
    /// Of this kind, or of the one that `permanent` got.
    Resources(Kind),
}

pub(super) fn organisations() -> ArgValueCandidates {
    ArgValueCandidates::new(|| suggest(Names::Organisations))
}

pub(super) fn projects() -> ArgValueCandidates {
    ArgValueCandidates::new(|| suggest(Names::Projects))
}

pub(super) fn resources() -> ArgValueCandidates {
    ArgValueCandidates::new(|| suggest(Names::Resources(Kind::Service)))
}

/// Suggestions are a help, so a failure is silent: the command that the person
/// runs next explains it.
fn suggest(names: Names) -> Vec<CompletionCandidate> {
    let (words, at) = asked();
    let find = || {
        let typed = Typed::read(words, at)?;
        let api = typed.api()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?;
        let found = runtime
            .block_on(async { tokio::time::timeout(PATIENCE, typed.find(&api, names)).await });
        // A slow name server must not hold up the end either.
        runtime.shutdown_background();
        found.ok()?.ok()
    };
    find().map(candidates).unwrap_or_default()
}

/// The words before the cursor, as the command itself would read them.
struct Typed(ArgMatches);

impl Typed {
    fn read(mut words: Vec<OsString>, at: usize) -> Option<Self> {
        words.truncate(at);
        let mut words = joined(words);
        // The option that the cursor gives a value to has none yet.
        if words.last()?.to_string_lossy().starts_with('-') {
            words.pop();
        }
        let command = Args::command().ignore_errors(true);
        command.try_get_matches_from(words).ok().map(Self)
    }

    /// The value nearest to the cursor.
    fn value<T: Clone + Send + Sync + 'static>(&self, id: &str) -> Option<T> {
        let mut found = None;
        let mut level = Some(&self.0);
        while let Some(matches) = level {
            if let Ok(Some(value)) = matches.try_get_one::<T>(id) {
                found = Some(value.clone());
            }
            level = matches.subcommand().map(|(_, matches)| matches);
        }
        found
    }

    /// `connect` takes only IDs.
    fn place(&self) -> Place {
        let named = |id: &str| self.value(id).or_else(|| self.value(id).map(Reference::Id));
        Place {
            organisation: named("organisation"),
            project: named("project"),
        }
    }

    fn api(&self) -> Option<Api> {
        let (api, _) = super::open(
            self.value::<Url>("api"),
            self.value::<PathBuf>("session_file"),
            self.value::<String>("profile").as_deref(),
            self.value::<PathBuf>("ca_cert").as_deref(),
            None,
        )
        .ok()?;
        Some(api)
    }

    async fn find(&self, api: &Api, names: Names) -> Result<Vec<(Uuid, String)>, Failure> {
        let place = self.place();
        let named = match names {
            Names::Organisations => context::organisations(api).await?,
            Names::Projects => {
                let organisation = context::organisation(api, place.organisation.as_ref()).await?;
                context::projects(api, organisation).await?
            }
            Names::Resources(kind) => {
                let kind = self.value("kind").unwrap_or(kind);
                let scope = place.resolve(api).await?;
                return reference::names(api, scope.organisation, scope.project, kind).await;
            }
        };
        Ok(named.into_iter().map(|it| (it.id, it.name)).collect())
    }
}

/// Bash splits `--api=http://host:1` at each `=` and `:`.
fn joined(words: Vec<OsString>) -> Vec<OsString> {
    let mut whole: Vec<OsString> = Vec::new();
    let mut open = false;
    for word in words {
        let split = word == "=" || word == ":";
        match whole.last_mut() {
            Some(last) if split || open => last.push(&word),
            _ => whole.push(word),
        }
        open = split;
    }
    whole
}

/// Other people choose names, and bash puts a suggestion on the command line
/// as it is, where `$(...)` runs. So only a plain name is suggested. Any other,
/// and one that several things share, is suggested by its ID.
fn candidates(found: Vec<(Uuid, String)>) -> Vec<CompletionCandidate> {
    let mut by_name = BTreeMap::<String, Vec<Uuid>>::new();
    for (id, name) in found {
        by_name.entry(name).or_default().push(id);
    }
    let mut candidates = Vec::new();
    for (name, ids) in by_name {
        if ids.len() == 1 && is_plain(&name) {
            candidates.push(CompletionCandidate::new(name));
            continue;
        }
        let help = StyledStr::from(render::safe(&name));
        candidates.extend(
            ids.iter()
                .map(|id| CompletionCandidate::new(id.to_string()).help(Some(help.clone()))),
        );
    }
    candidates
}

/// Whether every shell reads the name as one word, and the CLI as a name.
fn is_plain(name: &str) -> bool {
    let plain = |ch: char| ch.is_alphanumeric() || matches!(ch, '.' | '_' | '-');
    !name.is_empty()
        && !name.starts_with('-')
        && name.chars().all(plain)
        && name.parse::<Uuid>().is_err()
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};
    use serde_json::{json, Value};

    fn typed(line: &str) -> Typed {
        let words: Vec<_> = line.split(' ').map(OsString::from).collect();
        let last = words.len() - 1;
        Typed::read(words, last).unwrap()
    }

    fn id(number: u128) -> Uuid {
        Uuid::from_u128(number)
    }

    fn page(items: &[Value]) -> FakeResponse {
        let body = json!({"items": items, "nextCursor": null, "watchCursor": null});
        FakeResponse::new(200, body)
    }

    #[test]
    fn only_plain_names_are_suggested_and_the_rest_by_id() {
        let names = [
            "web",
            "café-2",
            "$(touch /tmp/x)",
            "`id`",
            "a;b",
            "My Shop",
            "--force",
            "*",
            "",
            "00000000-0000-0000-0000-0000000000aa",
            "twin",
            "twin",
            "red\u{1b}[31m",
        ];
        let found = names.iter().enumerate();
        let found = found.map(|(at, name)| (id(at as u128 + 1), name.to_string()));
        let suggested = candidates(found.collect());
        let value = |it: &CompletionCandidate| it.get_value().to_str().unwrap().to_owned();
        let (ids, plain): (Vec<_>, Vec<_>) = suggested
            .iter()
            .partition(|it| value(it).parse::<Uuid>().is_ok());
        assert_eq!(
            plain.into_iter().map(value).collect::<Vec<_>>(),
            ["café-2", "web"]
        );
        assert_eq!(ids.len(), names.len() - 2);
        let help = |number| {
            let of = |it: &&&CompletionCandidate| value(it) == id(number).to_string();
            ids.iter().find(of).unwrap().get_help().unwrap().to_string()
        };
        assert_eq!(help(6), "My Shop");
        assert!(!help(13).contains('\u{1b}'), "{:?}", help(13));
    }

    #[test]
    fn words_are_read_as_the_command_reads_them() {
        let place = |line| {
            let place = typed(line).place();
            (place.organisation, place.project)
        };
        let name = |text: &str| Some(Reference::Name(text.into()));
        for (line, organisation, project) in [
            ("cvl service delete ", None, None),
            (
                "cvl service -o acme -p shop delete ",
                name("acme"),
                name("shop"),
            ),
            (
                "cvl service --organisation acme --project ",
                name("acme"),
                None,
            ),
            ("cvl service --organisation = acme -p ", name("acme"), None),
            ("cvl member -o acme list -p ", name("acme"), None),
            ("cvl use acme ", name("acme"), None),
            // A command that is not complete, or wrong elsewhere.
            (
                "cvl permanent -o acme -p shop vm show ",
                name("acme"),
                name("shop"),
            ),
            (
                "cvl project -o acme update shop --version x ",
                name("acme"),
                None,
            ),
        ] {
            assert_eq!(place(line), (organisation, project), "{line}");
        }
        let ids = format!("cvl connect --organisation {} --project {} ", id(1), id(2));
        let expected = |number| Some(Reference::Id(id(number)));
        assert_eq!(place(&ids), (expected(1), expected(2)));

        // Bash splits the address.
        let split = typed("cvl --api http : //localhost : 81 --profile lab use ");
        assert_eq!(split.value::<Url>("api").unwrap().port(), Some(81));
        assert_eq!(split.value::<String>("profile").unwrap(), "lab");
        // What stands behind the cursor does not count.
        let words = ["cvl", "service", "-o", "", "delete", "web"].map(OsString::from);
        let before = Typed::read(words.into(), 3).unwrap();
        assert_eq!(before.place().organisation, None);
    }

    #[tokio::test]
    async fn names_come_from_the_place_and_kind_that_were_typed() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = crate::cli::fake_api(&fake, directory.path());
        let named = |number, name: &str| json!({"id": id(number), "name": name});
        let stored = |number, name: &str, state: &str| json!({"id": id(number), "state": state, "spec": {"name": name}});
        let found = async |line: &str, names| {
            let found = typed(line).find(&api, names).await.unwrap();
            found.into_iter().map(|(_, name)| name).collect::<Vec<_>>()
        };

        fake.reply("listOrganisations", page(&[named(1, "acme")]));
        assert_eq!(found("cvl use ", Names::Organisations).await, ["acme"]);

        fake.reply("listOrganisations", page(&[named(1, "acme")]));
        fake.reply("listProjects", page(&[named(2, "shop")]));
        assert_eq!(found("cvl use acme ", Names::Projects).await, ["shop"]);

        let place = format!("-o {} -p {}", id(1), id(2));
        let services = Names::Resources(Kind::Service);
        let old = stored(4, "old", "deleting");
        fake.reply("listServices", page(&[stored(3, "web", "desired"), old]));
        let line = format!("cvl service {place} delete ");
        assert_eq!(found(&line, services).await, ["web"]);

        fake.reply("listVms", page(&[stored(5, "build", "desired")]));
        let line = format!("cvl permanent {place} vm show ");
        assert_eq!(found(&line, services).await, ["build"]);

        // Nothing chosen and signed out both end without a suggestion.
        let failure = typed("cvl service show ").find(&api, services).await;
        assert!(failure.is_err());
    }
}
