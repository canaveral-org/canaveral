//! What a plan says for a file and a project, and what it refuses.

use canaveral_stack::{
    Action, Choices, Consent, File, Item, Kind, Live, Manager, Plan, Reason, Resource, Secret,
    Support, export, plan, read, resource_id, stack_id,
};
use uuid::Uuid;

const PROJECT: Uuid = Uuid::from_u128(1);
const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const ALL: Support = Support {
    images: true,
    volumes: true,
    environment: true,
    clients: true,
    internet: true,
    secrets: true,
};

fn shop() -> File {
    file(&format!(
        r#"stack: shop
services:
  web:
    architecture: aarch64
    containers:
      web:
        image: ghcr.io/example/web:1.4@{DIGEST}
        memory: 256MiB
        environment: {{ LOG_LEVEL: info }}
        ports: {{ http: 8080 }}
        volumes: {{ uploads: /data }}
  worker:
    architecture: aarch64
    containers:
      worker:
        image: ghcr.io/example/worker:1.4@{DIGEST}
        memory: 256MiB
volumes:
  uploads: {{ size: 10GiB }}
routes:
  site: {{ tcp: 8443, to: web/http, audience: public }}
"#
    ))
}

fn file(text: &str) -> File {
    read(text).unwrap_or_else(|problems| panic!("{problems:#?}"))
}

fn mine() -> Manager {
    Manager::Stack(stack_id(PROJECT, "shop"))
}

/// A project in which this file was applied.
fn applied(file: &File) -> Live {
    fn rows<T: Clone>(
        kind: Kind,
        specs: &std::collections::BTreeMap<String, T>,
    ) -> Vec<Resource<T>> {
        specs
            .iter()
            .map(|(name, spec)| Resource {
                id: resource_id(stack_id(PROJECT, "shop"), kind, name, 0),
                name: name.clone(),
                version: 3,
                manager: mine(),
                drift: None,
                deleting: false,
                published: false,
                stopped: false,
                spec: Ok(spec.clone()),
            })
            .collect()
    }
    Live {
        volumes: rows(Kind::Volume, &file.stack.volumes),
        services: rows(Kind::Service, &file.stack.services),
        routes: rows(Kind::Route, &file.stack.routes),
        secrets: Some(Vec::new()),
    }
}

fn compare(file: &File, live: &Live) -> Plan {
    plan(file, PROJECT, live, ALL, &Choices::default())
}

fn plan_with(file: &File, live: &Live, choices: &Choices) -> Plan {
    plan(file, PROJECT, live, ALL, choices)
}

fn steps(plan: &Plan) -> Vec<(Action, String)> {
    plan.steps
        .iter()
        .map(|step| (step.action, format!("{}/{}", step.kind, step.name)))
        .collect()
}

fn reasons(plan: &Plan) -> Vec<Reason> {
    plan.blockers.iter().map(|blocker| blocker.reason).collect()
}

fn items<const N: usize>(names: [&str; N]) -> std::collections::BTreeSet<Item> {
    names.map(|name| name.parse().unwrap()).into()
}

#[test]
fn an_empty_project_gets_everything_in_the_order_it_is_needed() {
    let plan = compare(&shop(), &Live::default());
    assert!(plan.ready() && !plan.matches());
    assert_eq!(
        steps(&plan),
        [
            "volume/uploads",
            "service/web",
            "service/worker",
            "route/site"
        ]
        .map(|name| (Action::Create, name.to_owned()))
    );
    assert_eq!(plan.steps[0].changes[0].to.as_deref(), Some("10GiB"));
    // What the file leaves out is not shown, unless it is worth knowing.
    let settings: Vec<_> = plan.steps[2]
        .changes
        .iter()
        .map(|change| (change.setting.as_str(), change.to.as_deref().unwrap()))
        .collect();
    let image = format!("ghcr.io/example/worker@{DIGEST}");
    assert_eq!(
        settings,
        [
            ("architecture", "aarch64"),
            ("containers.worker.cpu", "0.25"),
            ("containers.worker.image", image.as_str()),
            ("containers.worker.memory", "256MiB"),
        ]
    );
}

#[test]
fn applying_the_same_file_again_changes_nothing() {
    let file = shop();
    let plan = compare(&file, &applied(&file));
    assert!(plan.matches() && plan.steps.is_empty(), "{plan:#?}");
    assert_eq!(plan.unchanged.len(), 4);
}

#[test]
fn a_run_that_stopped_halfway_is_finished_by_the_next() {
    let file = shop();
    let mut live = applied(&file);
    live.services.retain(|row| row.name == "web");
    live.routes.clear();
    let plan = compare(&file, &live);
    assert_eq!(
        steps(&plan),
        [
            (Action::Create, "service/worker".into()),
            (Action::Create, "route/site".into())
        ]
    );
}

#[test]
fn a_change_shows_both_values_and_its_line() {
    let wanted = file(
        &canaveral_stack::write(&shop().stack)
            .replacen("memory: 256MiB", "memory: 512MiB", 1)
            .replacen("LOG_LEVEL: info", "LOG_LEVEL: debug", 1),
    );
    let plan = compare(&wanted, &applied(&shop()));
    assert!(plan.ready());
    let [step] = plan.steps.as_slice() else {
        panic!("{plan:#?}");
    };
    assert_eq!((step.action, step.version), (Action::Update, Some(3)));
    assert_eq!(plan.unchanged.len(), 3);
    let changes: Vec<_> = step
        .changes
        .iter()
        .map(|change| {
            let both = [&change.from, &change.to].map(|value| value.as_deref().unwrap());
            (change.setting.as_str(), both)
        })
        .collect();
    assert_eq!(
        changes,
        [
            (
                "containers.web.environment.LOG_LEVEL",
                ["(hidden)", "(hidden)"]
            ),
            ("containers.web.memory", ["256MiB", "512MiB"]),
        ]
    );
    let line = step.changes[1].line.unwrap();
    let written = canaveral_stack::write(&wanted.stack);
    assert_eq!(
        written.lines().nth(line - 1).unwrap().trim(),
        "memory: 512MiB"
    );
    let json = plan.json().to_string();
    assert!(
        json.contains("\"hidden\":true") && !json.contains("debug"),
        "{json}"
    );
}

#[test]
fn a_password_in_the_arguments_of_a_program_is_not_shown() {
    let with = |password: &str| {
        let mut file = shop();
        let web = file.stack.services.get_mut("web").unwrap();
        let web = web.containers.get_mut("web").unwrap();
        web.command = Some(vec!["/bin/server".into(), format!("--key={password}")]);
        web.args = Some(vec![format!("--password={password}")]);
        file
    };
    let created = compare(&with("hunter2"), &Live::default());
    let changed = compare(&with("hunter2"), &applied(&with("hunter1")));
    for plan in [&created, &changed] {
        let shown = format!("{plan:?}") + &plan.json().to_string();
        assert!(!shown.contains("hunter"), "{shown}");
    }
    let changes: Vec<_> = changed.steps[0]
        .changes
        .iter()
        .map(|change| (change.setting.as_str(), change.hidden))
        .collect();
    assert_eq!(
        changes,
        [
            ("containers.web.args", true),
            ("containers.web.command", true)
        ]
    );
}

#[test]
fn a_new_tag_for_the_same_image_is_no_change() {
    let text = canaveral_stack::write(&shop().stack);
    let retagged = file(&text.replace("web:1.4@", "web:latest@"));
    assert!(compare(&retagged, &applied(&shop())).matches());
}

#[test]
fn what_left_the_file_is_removed_last_and_volumes_stay() {
    let file = file(&format!(
        "stack: shop\nservices:\n  worker:\n    architecture: aarch64\n    containers:\n      \
         worker: {{ image: \"ghcr.io/example/worker@{DIGEST}\", memory: 256MiB }}\n  \
         extra:\n    architecture: aarch64\n    containers:\n      extra: {{ image: \
         \"ghcr.io/example/extra@{DIGEST}\", memory: 64MiB }}\n"
    ));
    let live = applied(&shop());
    let kept = compare(&file, &live);
    assert_eq!(
        steps(&kept),
        [
            (Action::Create, "service/extra".into()),
            (Action::Remove, "route/site".into()),
            (Action::Remove, "service/web".into())
        ]
    );
    assert_eq!(kept.kept_volumes, ["uploads"]);

    let choices = Choices {
        delete_volumes: ["uploads".to_owned()].into(),
        ..Choices::default()
    };
    let deleted = plan(&file, PROJECT, &live, ALL, &choices);
    assert!(deleted.ready() && deleted.kept_volumes.is_empty());
    assert_eq!(
        steps(&deleted)[3],
        (Action::Remove, "volume/uploads".into())
    );

    // Naming a volume that the file still has is a contradiction.
    let both = plan(&shop(), PROJECT, &live, ALL, &choices);
    assert_eq!(reasons(&both), [Reason::StillInFile]);
    assert!(both.steps.is_empty());
}

#[test]
fn a_volume_name_that_means_two_volumes_deletes_neither() {
    let file = file(&canaveral_stack::write(&shop().stack).replace("uploads", "other"));
    let mut live = applied(&shop());
    let mut second = live.volumes[0].clone();
    second.id = Uuid::from_u128(5);
    live.volumes.push(second);
    let choices = Choices {
        delete_volumes: ["uploads".to_owned()].into(),
        ..Choices::default()
    };
    // The second one can be anybody's: the name does not say which is meant.
    for manager in [mine(), Manager::Direct, Manager::Other] {
        live.volumes[1].manager = manager;
        let plan = plan(&file, PROJECT, &live, ALL, &choices);
        assert_eq!(reasons(&plan), [Reason::Duplicate], "{plan:#?}");
        assert!(plan.steps.iter().all(|step| step.action != Action::Remove));
    }
    // One that is already going cannot be meant.
    live.volumes[1].manager = mine();
    live.volumes[1].deleting = true;
    let plan = plan(&file, PROJECT, &live, ALL, &choices);
    assert!(plan.ready());
    assert_eq!(
        plan.steps.last().unwrap().id,
        Some(live.volumes[0].id),
        "{plan:#?}"
    );
}

#[test]
fn a_choice_that_names_nothing_blocks_the_plan() {
    let file = shop();
    let live = applied(&file);
    let wrong = Choices {
        overwrite: items(["service/wbe"]),
        take_over: items(["route/siet"]),
        delete_volumes: ["upload".to_owned()].into(),
        ..Choices::default()
    };
    let blocked = plan(&file, PROJECT, &live, ALL, &wrong);
    assert_eq!(reasons(&blocked), [Reason::NothingToChoose; 3]);
    let named: Vec<_> = blocked
        .blockers
        .iter()
        .map(|blocker| (blocker.kind, blocker.name.as_str(), blocker.consent))
        .collect();
    assert_eq!(
        named,
        [
            (Kind::Volume, "upload", None),
            (Kind::Service, "wbe", None),
            (Kind::Route, "siet", None),
        ]
    );
    // The next run after the one that needed them may name them again.
    let again = Choices {
        overwrite: items(["service/web"]),
        take_over: items(["route/site"]),
        ..Choices::default()
    };
    assert!(plan(&file, PROJECT, &live, ALL, &again).matches());

    for wrong in ["web", "servce/web", "service/", ""] {
        let message = wrong.parse::<Item>().unwrap_err();
        assert!(message.ends_with("such as service/web"), "{message}");
    }
    assert_eq!(
        "route/site".parse::<Item>().unwrap().to_string(),
        "route/site"
    );
}

#[test]
fn a_plan_for_programs_says_first_whether_it_is_blocked() {
    let file = shop();
    let mut live = applied(&file);
    assert_eq!(compare(&file, &live).json()["state"], "matches");
    live.routes.clear();
    assert_eq!(compare(&file, &live).json()["state"], "ready");
    live.services[0].manager = Manager::Other;
    let blocked = compare(&file, &live).json();
    assert_eq!(blocked["state"], "blocked");
    assert_eq!(blocked["steps"].as_array().unwrap().len(), 1);
}

#[test]
fn a_change_by_hand_is_shown_and_undone_only_when_asked() {
    let file = shop();
    let mut live = applied(&file);
    live.services[0].drift = Some(Manager::Direct);
    live.services[0].spec.as_mut().unwrap().replicas = 3;
    let plan_with = |overwrite: &str| {
        let choices = Choices {
            overwrite: items([overwrite]),
            ..Choices::default()
        };
        plan(&file, PROJECT, &live, ALL, &choices)
    };
    let plan = plan_with("service/worker");
    assert_eq!(reasons(&plan), [Reason::ChangedByHand]);
    let change = &plan.steps[0].changes[0];
    assert_eq!(change.setting, "replicas");
    assert_eq!(
        (change.from.as_deref(), change.to.as_deref()),
        (Some("3"), Some("1"))
    );
    let blocker = &plan.blockers[0];
    assert_eq!(
        (blocker.line, blocker.consent),
        (Some(3), Some(Consent::Overwrite))
    );
    assert_eq!(
        blocker.message,
        "service \"web\" was changed by hand. The file undoes that"
    );
    let plan = plan_with("service/web");
    assert!(plan.ready() && plan.steps[0].take_over);

    // Changed by hand to what the file says: nothing is lost by taking it back.
    live.services[0].spec.as_mut().unwrap().replicas = 1;
    let plan = compare(&file, &live);
    assert!(plan.ready() && plan.steps[0].take_over && plan.steps[0].changes.is_empty());

    // Removing it would lose the change as well.
    live.services[0].name = "old".into();
    assert_eq!(reasons(&compare(&file, &live)), [Reason::ChangedByHand]);
}

#[test]
fn nothing_of_another_owner_is_taken_over_silently() {
    let file = shop();
    let mut live = applied(&file);
    let renamed = stack_id(PROJECT, "store");
    for row in &mut live.services {
        row.manager = Manager::Stack(renamed);
    }
    live.routes[0].manager = Manager::Direct;
    live.volumes[0].manager = Manager::Direct;
    live.volumes[0].id = Uuid::from_u128(9);
    let plan_with = |choices: &Choices| plan(&file, PROJECT, &live, ALL, choices);
    let refused = plan_with(&Choices::default());
    assert_eq!(
        reasons(&refused),
        [
            Reason::OtherManager,
            Reason::OtherManager,
            Reason::NotManaged,
            Reason::NotManaged
        ]
    );
    assert!(refused.steps.is_empty());
    let consents: Vec<_> = refused.blockers.iter().map(|row| row.consent).collect();
    let adopt = Some(Consent::TakeOver);
    assert_eq!(consents, [None, None, adopt, adopt]);
    assert!(
        refused.blockers[0]
            .message
            .starts_with("service \"web\" belongs to another stack. A stack that got a new name")
    );

    // Another stack's resource cannot be adopted, one that nobody manages can.
    let choices = Choices {
        take_over: items(["service/web", "volume/uploads"]),
        ..Choices::default()
    };
    let adopted = plan_with(&choices);
    assert_eq!(steps(&adopted), [(Action::Update, "volume/uploads".into())]);
    assert!(adopted.steps[0].take_over && adopted.steps[0].changes.is_empty());
    assert_eq!(adopted.blockers.len(), 3);
}

#[test]
fn an_adopted_resource_that_was_changed_by_hand_needs_both_choices() {
    let file = shop();
    let mut live = applied(&file);
    live.services[0].id = Uuid::from_u128(9);
    live.services[0].manager = Manager::Direct;
    live.services[0].drift = Some(Manager::Other);
    live.services[0].spec.as_mut().unwrap().replicas = 3;
    let mut choices = Choices {
        take_over: items(["service/web"]),
        ..Choices::default()
    };
    let refused = plan(&file, PROJECT, &live, ALL, &choices);
    assert_eq!(reasons(&refused), [Reason::ChangedByHand]);
    choices.overwrite = items(["service/web"]);
    assert!(plan(&file, PROJECT, &live, ALL, &choices).ready());
}

#[test]
fn the_same_name_in_another_project_is_another_stack() {
    assert_ne!(
        stack_id(PROJECT, "shop"),
        stack_id(Uuid::from_u128(2), "shop")
    );
    // These are stored in every resource of a stack, so they can never change.
    assert_eq!(
        stack_id(PROJECT, "shop").to_string(),
        "d7e09847-8cd2-52d7-9814-cefb7f32ffe4"
    );
    assert_eq!(
        resource_id(stack_id(PROJECT, "shop"), Kind::Service, "web", 0).to_string(),
        "57b829be-f3d1-57f0-88ae-435296719824"
    );
}

#[test]
fn a_volume_grows_and_never_shrinks() {
    let small = shop();
    let large = file(&canaveral_stack::write(&small.stack).replace("size: 10GiB", "size: 20GiB"));
    let grown = compare(&large, &applied(&small));
    assert!(grown.ready());
    assert_eq!(steps(&grown), [(Action::Update, "volume/uploads".into())]);
    let shrunk = compare(&small, &applied(&large));
    assert_eq!(reasons(&shrunk), [Reason::CannotShrink]);
    assert!(shrunk.steps.is_empty());
    assert!(shrunk.blockers[0].message.contains("Write size: 20GiB"));
}

#[test]
fn a_published_route_must_be_withdrawn_before_it_changes() {
    let file = shop();
    let mut live = applied(&file);
    live.routes[0].published = true;
    assert!(compare(&file, &live).matches());
    live.routes[0].spec.as_mut().unwrap().port = "admin".into();
    assert_eq!(reasons(&compare(&file, &live)), [Reason::Published]);
    live.routes[0].name = "old".into();
    assert_eq!(reasons(&compare(&file, &live)), [Reason::Published]);
}

#[test]
fn what_is_on_its_way_out_is_waited_for_and_named() {
    let file = shop();
    let mut live = applied(&file);
    live.services[0].deleting = true;
    let plan = compare(&file, &live);
    assert_eq!(reasons(&plan), [Reason::BeingRemoved]);

    live.services[0].name = "old".into();
    // Released, but not deleted: by an interrupted run, or by a person. The
    // plan cannot tell, so it is not a step.
    let mut released = live.services[1].clone();
    released.name = "gone".into();
    released.id = resource_id(stack_id(PROJECT, "shop"), Kind::Service, "gone", 2);
    released.manager = Manager::Direct;
    live.services.push(released.clone());
    let mut foreign = released;
    foreign.name = "other".into();
    foreign.id = Uuid::from_u128(77);
    live.services.push(foreign);
    let plan = compare(&file, &live);
    assert_eq!(steps(&plan), [(Action::Create, "service/web".into())]);
    assert_eq!(plan.being_removed[0].name, "old");
    let names: Vec<_> = plan
        .released
        .iter()
        .map(|item| item.name.as_str())
        .collect();
    assert_eq!(names, ["gone"]);

    // Somebody who knows that nobody wanted to keep it can name it.
    let choices = |name: &str| Choices {
        remove: items([name]),
        ..Choices::default()
    };
    let named = |name: &str, live: &Live| plan_with(&file, live, &choices(name));
    let finished = named("service/gone", &live);
    assert!(finished.ready() && finished.released.is_empty());
    assert_eq!(steps(&finished)[1], (Action::Remove, "service/gone".into()));
    for (name, reason) in [
        ("service/other", Reason::NothingToChoose),
        ("service/typo", Reason::NothingToChoose),
        ("volume/uploads", Reason::NothingToChoose),
        ("service/worker", Reason::StillInFile),
    ] {
        assert_eq!(reasons(&named(name, &live)), [reason], "{name}");
    }
    // A second one with this name can be what somebody wants to keep.
    let mut second = live.services[2].clone();
    second.id = Uuid::from_u128(78);
    live.services.push(second);
    let plan = named("service/gone", &live);
    assert_eq!(reasons(&plan), [Reason::Duplicate]);
    assert_eq!(steps(&plan).len(), 1);
}

#[test]
fn a_service_stops_only_for_another_size_or_architecture() {
    let stops = |from: &str, to: &str, change: &dyn Fn(&mut Live)| {
        let text = canaveral_stack::write(&shop().stack);
        assert!(text.contains(from), "{text}");
        let mut live = applied(&shop());
        change(&mut live);
        let plan = compare(&file(&text.replacen(from, to, 1)), &live);
        let services = plan.steps.iter().filter(|step| step.kind == Kind::Service);
        let stops: Vec<_> = services.map(|step| step.stops).collect();
        assert_eq!(stops.len(), 1, "{plan:#?}");
        assert_eq!(plan.interrupts(), stops[0]);
        stops[0]
    };
    let same = &|_: &mut Live| ();
    assert!(stops("memory: 256MiB", "memory: 512MiB", same));
    assert!(stops("cpu: 0.25", "cpu: 0.5", same));
    assert!(stops("architecture: aarch64", "architecture: x86_64", same));
    assert!(!stops("LOG_LEVEL: info", "LOG_LEVEL: debug", same));
    // Nothing runs, so nothing has to stop.
    let stopped = &|live: &mut Live| {
        live.services[0].spec.as_mut().unwrap().stopped = true;
    };
    assert!(!stops("memory: 256MiB", "memory: 512MiB", stopped));
    let unknown = &|live: &mut Live| live.services[0].spec = Err("an image by its ID".into());
    assert!(stops("stack: shop", "stack: shop", unknown));
}

#[test]
fn a_setting_the_cluster_cannot_give_is_refused_with_its_line() {
    let mut text = canaveral_stack::write(&shop().stack);
    text = text.replacen("aarch64\n", "aarch64\n    internet: true\n", 1);
    text = text.replacen("http: 8080\n", "http: 8080\n        clients: [http]\n", 1);
    text = text.replacen("/data\n", "/data\n        secrets: [mail-password]\n", 1);
    let none = Support {
        images: false,
        volumes: false,
        environment: false,
        clients: false,
        internet: false,
        secrets: false,
    };
    let file = file(&text);
    let plan = plan(&file, PROJECT, &Live::default(), none, &Choices::default());
    let said: Vec<_> = plan
        .blockers
        .iter()
        .filter(|blocker| blocker.name != "worker")
        .map(|blocker| (blocker.line.unwrap(), blocker.message.as_str()))
        .collect();
    let line = |start: &str| {
        1 + text
            .lines()
            .position(|row| row.trim().starts_with(start))
            .unwrap()
    };
    let volumes = text.lines().position(|row| row == "volumes:").unwrap();
    assert_eq!(
        said,
        [
            (
                line("internet"),
                "service \"web\" asks for internet access, which this cluster cannot give yet"
            ),
            (
                line("image"),
                "service \"web\" asks for an image from a registry, which this cluster cannot give yet"
            ),
            (
                line("environment"),
                "service \"web\" asks for environment variables, which this cluster cannot give yet"
            ),
            (
                line("clients"),
                "service \"web\" asks for ports that are open to clients, which this cluster cannot give yet"
            ),
            (
                line("secrets"),
                "service \"web\" asks for secrets, which this cluster cannot give yet"
            ),
            (
                volumes + 2,
                "volume \"uploads\" needs a name, which volumes in this cluster cannot have yet"
            )
        ]
    );
}

#[test]
fn the_order_of_the_input_does_not_change_the_plan() {
    let file = shop();
    let mut live = applied(&file);
    live.volumes[0].name = "b".into();
    live.services[0].name = "z".into();
    live.services[1].name = "a".into();
    live.services[1].drift = Some(Manager::Other);
    let forwards = compare(&file, &live);
    live.services.reverse();
    let backwards = compare(&file, &live);
    assert_eq!(forwards.json(), backwards.json());
    assert_eq!(forwards.json()["schemaVersion"], 1);
}

#[test]
fn a_resource_that_a_file_cannot_hold_is_replaced_and_says_so() {
    let file = shop();
    let mut live = applied(&file);
    live.services[1].spec = Err("an image by its ID".into());
    let plan = compare(&file, &live);
    assert_eq!(steps(&plan), [(Action::Update, "service/worker".into())]);
    let step = &plan.steps[0];
    assert_eq!(step.replaces.as_deref(), Some("an image by its ID"));
    assert!(step.changes.is_empty() && !step.take_over);
    // It is a change like any other, so it does not undo one by hand unasked.
    live.services[1].drift = Some(Manager::Direct);
    assert_eq!(reasons(&compare(&file, &live)), [Reason::ChangedByHand]);
}

#[test]
fn an_exported_app_is_adopted_without_changes() {
    let shop = shop();
    let mut live = applied(&shop);
    for row in &mut live.services {
        row.manager = Manager::Direct;
        row.id = Uuid::new_v5(&row.id, b"by hand");
    }
    live.routes.clear();
    live.volumes[0].manager = Manager::Direct;
    let exported = export("mine", stack_id(PROJECT, "mine"), &live, &[]);
    assert!(exported.left_out.is_empty(), "{:?}", exported.left_out);
    let choices = Choices {
        take_over: items(["service/web", "service/worker", "volume/uploads"]),
        ..Choices::default()
    };
    let plan = plan(&file(&exported.text), PROJECT, &live, ALL, &choices);
    assert!(plan.ready());
    assert_eq!(plan.steps.len(), 3);
    assert!(
        plan.steps
            .iter()
            .all(|step| step.take_over && step.changes.is_empty())
    );

    // The file would start a stopped service, so that is said.
    live.services[0].spec.as_mut().unwrap().stopped = true;
    let stopped = export("mine", stack_id(PROJECT, "mine"), &live, &[]);
    assert_eq!(stopped.text, exported.text);
    assert_eq!(
        stopped.left_out,
        ["service \"web\" is stopped now, but in the file it is one that runs"]
    );
    live.services[0].spec.as_mut().unwrap().stopped = false;

    // So is a place that somebody chose for a volume.
    live.volumes[0].spec.as_mut().unwrap().fixed = true;
    let fixed = export("mine", stack_id(PROJECT, "mine"), &live, &[]);
    assert_eq!(fixed.text, exported.text);
    assert_eq!(
        fixed.left_out,
        ["volume \"uploads\" is on a chosen node, which the file does not say"]
    );

    // What a file cannot say is named, also when the rest then misses it.
    live.volumes[0].spec = Err("a size that a file cannot hold".into());
    let exported = export("mine", stack_id(PROJECT, "mine"), &live, &[]);
    assert_eq!(exported.left_out.len(), 2);
    assert_eq!(
        exported.left_out[0],
        format!(
            "volume \"uploads\" with the ID {} is not in the file, because it has a size that a \
             file cannot hold",
            live.volumes[0].id
        )
    );
    assert!(exported.left_out[1].contains("volume \"uploads\", which is not defined"));
}

/// A volume is found by its name, so another name must not quietly leave its
/// data behind and start the app with nothing.
#[test]
fn a_volume_with_another_name_does_not_start_its_service_empty_unasked() {
    let shop = shop();
    let live = |name: &str, drift: Option<Manager>, id: Option<Uuid>| {
        let mut live = applied(&shop);
        let volume = &mut live.volumes[0];
        volume.name = name.into();
        volume.drift = drift;
        volume.id = id.unwrap_or(volume.id);
        let web = live.services[0].spec.as_mut().unwrap();
        let mounts = &mut web.containers.get_mut("web").unwrap().volumes;
        *mounts = [(name.to_owned(), "/data".to_owned())].into();
        live
    };
    let by_hand = Some(Manager::Direct);
    let adopted = Some(Uuid::from_u128(5));
    // Its ID tells the first name, also when the stack took it back since.
    // For an adopted one, that a person changed it does.
    for live in [
        live("archive", by_hand, None),
        live("archive", None, None),
        live("archive", by_hand, adopted),
    ] {
        let blocked = compare(&shop, &live);
        assert_eq!(reasons(&blocked), [Reason::Renamed]);
        let blocker = &blocked.blockers[0];
        assert_eq!((blocker.name.as_str(), blocker.consent), ("uploads", None));
        assert!(blocker.message.contains("called \"archive\" now"));
        // With that name in the file, nothing that runs changes.
        let text = canaveral_stack::write(&shop.stack).replace("uploads", "archive");
        let followed = compare(&file(&text), &live);
        assert!(followed.ready() && !followed.interrupts(), "{followed:#?}");
        assert!(followed.steps.iter().all(|step| step.changes.is_empty()));
    }
    // The service cannot be read, and the volume is still known by its ID.
    let mut unknown = live("archive", None, None);
    unknown.services[0].spec = Err("a setting that this version does not know".into());
    assert_eq!(reasons(&compare(&shop, &unknown)), [Reason::Renamed]);

    // The file has another name. That can be meant, so it is a question.
    let other = file(&canaveral_stack::write(&shop.stack).replace("uploads", "fresh"));
    let mut live = applied(&shop);
    let plan = compare(&other, &live);
    assert!(plan.ready() && plan.interrupts());
    let empty = |plan: &Plan| {
        let steps = plan.steps.iter().filter(|step| step.name == "web");
        steps
            .flat_map(|step| step.empty_volumes.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(empty(&plan), ["fresh"]);
    assert_eq!(plan.kept_volumes, ["uploads"]);
    // Back to the old one, which is still there, or to none.
    let mut both = applied(&other);
    both.volumes.extend(applied(&shop).volumes);
    let mut none = shop.stack.clone();
    none.volumes.clear();
    let web = none.services.get_mut("web").unwrap();
    web.containers.get_mut("web").unwrap().volumes.clear();
    let none = file(&canaveral_stack::write(&none));
    for (file, live, lost) in [(&shop, &both, "fresh"), (&none, &live, "uploads")] {
        let plan = compare(file, live);
        assert!(plan.ready() && plan.interrupts(), "{plan:#?}");
        assert_eq!(plan.steps[0].lost_volumes, [lost]);
        assert!(plan.steps[0].empty_volumes.is_empty());
    }
    live.services[0].spec = Err("a setting that this version does not know".into());
    assert_eq!(empty(&compare(&other, &live)), ["fresh"]);

    // A first volume takes nothing away.
    let mut live = applied(&shop);
    live.volumes.clear();
    let web = live.services[0].spec.as_mut().unwrap();
    web.containers.get_mut("web").unwrap().volumes.clear();
    let first = compare(&shop, &live);
    assert!(first.ready() && !first.interrupts(), "{first:#?}");
}

/// Whoever applies the file has to know what that does to the rest.
#[test]
fn an_export_says_what_applying_it_does_to_what_it_leaves_out() {
    let shop = shop();
    let id = stack_id(PROJECT, "shop");
    let removals = |text: &str, live: &Live| {
        let plan = compare(&file(text), live);
        assert!(plan.ready(), "{plan:#?}");
        let steps = steps(&plan).into_iter();
        let removed = steps.filter(|(action, _)| *action == Action::Remove);
        removed.map(|(_, name)| name).collect::<Vec<_>>()
    };

    // Only a part of the stack.
    let live = applied(&shop);
    let part = export("shop", id, &live, &["service/worker".parse().unwrap()]);
    let why = "is not in the file, because it was not asked for. Applying the file";
    let note = |what: &str, id: Uuid, does: &str| format!("{what} with the ID {id} {why} {does}");
    assert_eq!(
        part.left_out,
        [
            note(
                "volume \"uploads\"",
                live.volumes[0].id,
                "does not delete it"
            ),
            note("service \"web\"", live.services[0].id, "removes it"),
            note("route \"site\"", live.routes[0].id, "removes it"),
        ]
    );
    assert_eq!(removals(&part.text, &live), ["route/site", "service/web"]);

    // A service that a file cannot hold.
    let mut live = applied(&shop);
    live.services[1].spec = Err("an image by its ID".into());
    let rest = export("shop", id, &live, &[]);
    assert_eq!(
        rest.left_out,
        [format!(
            "service \"worker\" with the ID {} is not in the file, because it has an image by its \
             ID. Applying the file removes it",
            live.services[1].id
        )]
    );
    assert_eq!(removals(&rest.text, &live), ["service/worker"]);
}

/// The file has what the stack runs, and not what somebody made beside it.
#[test]
fn an_export_takes_its_own_of_two_with_the_same_name() {
    let shop = shop();
    let id = stack_id(PROJECT, "shop");
    let mut live = applied(&shop);
    let mut beside = live.services[1].clone();
    beside.id = Uuid::nil();
    beside.manager = Manager::Direct;
    beside.spec.as_mut().unwrap().replicas = 7;
    live.services.insert(0, beside);
    let both = export("shop", id, &live, &[]);
    assert!(compare(&file(&both.text), &live).matches());
    let other = "service \"worker\" with the ID 00000000-0000-0000-0000-000000000000 is not in the \
                 file, because there is another service with that name";
    assert_eq!(both.left_out, [other]);

    // It does not take the place of one that a file cannot hold either.
    live.services[2].spec = Err("an image by its ID".into());
    let neither = export("shop", id, &live, &[]);
    assert!(!neither.text.contains("worker"), "{}", neither.text);
    assert_eq!(neither.left_out.len(), 2);
    assert!(neither.left_out[0].ends_with("an image by its ID. Applying the file removes it"));
    assert_eq!(neither.left_out[1], other);

    // The second is of this stack too, and no name in the file keeps it.
    live.services[0].manager = mine();
    live.services[0].spec = Err("an image by its ID".into());
    let neither = export("shop", id, &live, &[]);
    let removed = |note: &String| note.ends_with("Applying the file removes it");
    assert!(neither.left_out.iter().all(removed), "{neither:#?}");
    let plan = compare(&file(&neither.text), &live);
    let gone = steps(&plan).into_iter();
    assert_eq!(gone.filter(|step| step.0 == Action::Remove).count(), 2);
}

/// The file of the shop, in which the worker reads two secrets.
fn with_secrets() -> File {
    let text = canaveral_stack::write(&shop().stack);
    let (before, after) = text.split_once("worker:1.4@").unwrap();
    let after = after.replacen("256MiB\n", "256MiB\n        secrets: [api-key, mail]\n", 1);
    file(&format!("{before}worker:1.4@{after}"))
}

fn stored(names: &[&str]) -> Option<Vec<Secret>> {
    let secrets = names.iter().zip(50..).map(|(name, id)| Secret {
        id: Uuid::from_u128(id),
        name: (*name).into(),
    });
    Some(secrets.collect())
}

#[test]
fn a_secret_that_is_not_stored_yet_blocks_the_plan_at_its_line() {
    let file = with_secrets();
    let mut live = applied(&shop());
    live.secrets = stored(&["mail"]);
    let blocked = compare(&file, &live);
    let [blocker] = blocked.blockers.as_slice() else {
        panic!("{blocked:#?}");
    };
    assert_eq!((blocker.reason, blocker.consent), (Reason::NoSecret, None));
    assert_eq!(
        blocker.message,
        "service \"worker\" names the secret \"api-key\", which this project does not have. Store \
         its value first"
    );
    let row = canaveral_stack::write(&file.stack);
    let row = row.lines().position(|row| row.contains("secrets:"));
    assert_eq!(blocker.line, row.map(|row| row + 1));

    live.secrets = stored(&["mail", "other", "api-key"]);
    let plan = compare(&file, &live);
    assert!(plan.ready() && !plan.interrupts(), "{plan:#?}");
    let changes: Vec<_> = plan.steps[0].changes.iter().collect();
    let settings: Vec<_> = changes.iter().map(|change| &change.setting).collect();
    assert_eq!(
        settings,
        [
            "containers.worker.secrets.api-key",
            "containers.worker.secrets.mail"
        ]
    );
    let mut live = applied(&file);
    live.secrets = stored(&["mail", "api-key"]);
    assert!(compare(&file, &live).matches());
}

/// Somebody who may not see secrets can still use a file without them.
#[test]
fn hidden_secrets_block_only_what_names_one() {
    let mut live = applied(&shop());
    live.secrets = None;
    assert!(compare(&shop(), &live).matches());
    let blocked = compare(&with_secrets(), &live);
    assert_eq!(reasons(&blocked), [Reason::SecretsHidden]);
    assert!(blocked.blockers[0].message.contains("you may not see"));
}

#[test]
fn an_export_names_secrets_and_says_that_their_values_are_not_in_it() {
    let app = with_secrets();
    let mut live = applied(&app);
    live.secrets = stored(&["mail", "api-key"]);
    let exported = export("shop", stack_id(PROJECT, "shop"), &live, &[]);
    assert_eq!(file(&exported.text).stack, app.stack);
    assert_eq!(
        exported.left_out,
        ["service \"worker\" uses secrets, and the file has only their names: api-key, mail"]
    );
}
