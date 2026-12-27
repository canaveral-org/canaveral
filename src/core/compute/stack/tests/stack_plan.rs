//! What a plan says for a file and a project, and what it refuses.

use canaveral_stack::{
    export, plan, read, resource_id, stack_id, Action, Choices, File, Item, Kind, Live, Manager,
    Plan, Reason, Resource, Support, Text,
};
use uuid::Uuid;

const PROJECT: Uuid = Uuid::from_u128(1);
const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const ALL: Support = Support {
    environment: true,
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
                spec: Ok(spec.clone()),
            })
            .collect()
    }
    Live {
        volumes: rows(Kind::Volume, &file.stack.volumes),
        services: rows(Kind::Service, &file.stack.services),
        routes: rows(Kind::Route, &file.stack.routes),
    }
}

fn compare(file: &File, live: &Live) -> Plan {
    plan(file, PROJECT, live, ALL, &Choices::default())
}

fn text(plan: &Plan) -> String {
    Text {
        plan,
        file: "app.yaml",
    }
    .to_string()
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
        text(&plan),
        format!(
            "\
Stack shop: 4 to create, 0 to change, 0 to remove, 0 unchanged.

+ volume uploads
    size: 10GiB

+ service web
    architecture: aarch64
    containers.web.cpu: 0.25
    containers.web.environment.LOG_LEVEL: (hidden)
    containers.web.image: ghcr.io/example/web@{DIGEST}
    containers.web.memory: 256MiB
    containers.web.ports.http: 8080
    containers.web.volumes.uploads: /data

+ service worker
    architecture: aarch64
    containers.worker.cpu: 0.25
    containers.worker.image: ghcr.io/example/worker@{DIGEST}
    containers.worker.memory: 256MiB

+ route site
    audience: public
    tcp: 8443
    to: web/http
"
        )
    );
}

#[test]
fn applying_the_same_file_again_changes_nothing() {
    let file = shop();
    let plan = compare(&file, &applied(&file));
    assert!(plan.matches(), "{}", text(&plan));
    assert_eq!(plan.unchanged.len(), 4);
    assert_eq!(text(&plan), "Stack shop already matches the file.\n");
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
        panic!("{}", text(&plan));
    };
    assert_eq!((step.action, step.version), (Action::Update, Some(3)));
    assert_eq!(
        text(&plan),
        "\
Stack shop: 0 to create, 1 to change, 0 to remove, 3 unchanged.

~ service web
    containers.web.environment.LOG_LEVEL: (hidden) -> (hidden)
    containers.web.memory: 256MiB -> 512MiB
"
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
        let both = text(plan) + &plan.json().to_string();
        assert!(!both.contains("hunter"), "{both}");
    }
    let shown = text(&changed);
    for setting in ["command", "args"] {
        let row = format!("containers.web.{setting}: (hidden) -> (hidden)");
        assert!(shown.contains(&row), "{shown}");
    }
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
    assert!(text(&kept)
        .contains("volume uploads. To delete it and its data, add --delete-volume uploads"));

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
        assert_eq!(reasons(&plan), [Reason::Duplicate], "{}", text(&plan));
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
        "{}",
        text(&plan)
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
    };
    let blocked = plan(&file, PROJECT, &live, ALL, &wrong);
    assert_eq!(reasons(&blocked), [Reason::NothingToChoose; 3]);
    let shown = text(&blocked);
    for (name, flag) in [
        ("volume \"upload\"", "--delete-volume"),
        ("service \"wbe\"", "--overwrite"),
        ("route \"siet\"", "--adopt"),
    ] {
        assert!(
            shown
                .lines()
                .any(|line| line.contains(name) && line.contains(flag)),
            "{shown}"
        );
    }
    // The next run after the one that needed them may name them again.
    let again = Choices {
        overwrite: items(["service/web"]),
        take_over: items(["route/site"]),
        delete_volumes: Default::default(),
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
    let shown = text(&plan);
    assert!(shown.contains("    replicas: 3 -> 1\n"), "{shown}");
    assert!(
        shown.contains("app.yaml:3: service \"web\" was changed by hand. Applying undoes that."),
        "{shown}"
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
    assert!(refused.blockers[0]
        .message
        .starts_with("service \"web\" belongs to another stack. A stack that got a new name"));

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
}

#[test]
fn a_setting_the_cluster_cannot_give_is_refused_with_its_line() {
    let mut text = canaveral_stack::write(&shop().stack);
    text = text.replacen("aarch64\n", "aarch64\n    internet: true\n", 1);
    let none = Support {
        environment: false,
        internet: false,
        secrets: false,
    };
    let file = file(&text);
    let plan = plan(&file, PROJECT, &Live::default(), none, &Choices::default());
    let said: Vec<_> = plan
        .blockers
        .iter()
        .map(|blocker| (blocker.line.unwrap(), blocker.message.as_str()))
        .collect();
    let line = |start: &str| {
        1 + text
            .lines()
            .position(|row| row.trim().starts_with(start))
            .unwrap()
    };
    assert_eq!(
        said,
        [
            (
                line("internet"),
                "service \"web\" asks for internet access, which this cluster cannot give yet"
            ),
            (
                line("environment"),
                "service \"web\" asks for environment variables, which this cluster cannot give yet"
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
    assert_eq!(text(&forwards), text(&backwards));
    assert_eq!(forwards.json(), backwards.json());
    assert_eq!(forwards.json()["schemaVersion"], 1);
}

#[test]
fn text_from_the_cluster_cannot_control_the_terminal() {
    let file = shop();
    let mut live = applied(&file);
    let web = live.services[0].spec.as_mut().unwrap();
    web.containers.get_mut("web").unwrap().image.repository = "\u{1b}[2J".into();
    live.services[1].spec = Err("an image \u{9b}2J".into());
    let shown = text(&compare(&file, &live));
    assert!(!shown.contains(['\u{1b}', '\u{9b}']), "{shown:?}");
    assert!(shown.contains("an image \\u{9b}2J -> the settings in the file"));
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
    let exported = export("mine", &live);
    assert!(exported.left_out.is_empty(), "{:?}", exported.left_out);
    let choices = Choices {
        take_over: items(["service/web", "service/worker", "volume/uploads"]),
        ..Choices::default()
    };
    let plan = plan(&file(&exported.text), PROJECT, &live, ALL, &choices);
    assert!(plan.ready());
    assert_eq!(plan.steps.len(), 3);
    assert!(plan
        .steps
        .iter()
        .all(|step| step.take_over && step.changes.is_empty()));

    // What a file cannot say is named, also when the rest then misses it.
    live.volumes[0].spec = Err("a size that a file cannot hold".into());
    let exported = export("mine", &live);
    assert_eq!(exported.left_out.len(), 2);
    assert_eq!(
        exported.left_out[0],
        "volume \"uploads\" has a size that a file cannot hold"
    );
    assert!(exported.left_out[1].contains("volume \"uploads\", which is not defined"));
}
