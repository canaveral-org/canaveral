//! A stack against the JSON of the API, in both directions.

use canaveral_domain::{ImageName, PermanentSpec};
use canaveral_stack::{
    change_body, create_body, plan, read, stack_id, Choices, File, Ids, Item, Live, Manager,
    Reason, Support,
};
use serde_json::{json, Value};
use std::slice::from_ref;
use uuid::Uuid;

const PROJECT: Uuid = Uuid::from_u128(1);
const VOLUME: Uuid = Uuid::from_u128(10);
const SERVICE: Uuid = Uuid::from_u128(11);
const ROUTE: Uuid = Uuid::from_u128(12);
const SECRET: Uuid = Uuid::from_u128(13);
const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn shop() -> File {
    read(&format!(
        r#"stack: shop
services:
  web:
    architecture: x86_64
    containers:
      web:
        image: registry.example.com:5000/team/web:1.4@{DIGEST}
        memory: 256MiB
        disk: 1GiB
        command: [/bin/server]
        args: []
        environment: {{ LOG_LEVEL: info, EMPTY: "" }}
        ports: {{ http: 8080, admin: 9090 }}
        clients: [admin]
        health: {{ port: http, successes: 1 }}
        restart: on-failure
        volumes: {{ uploads: /data }}
        secrets: [mail-password]
      helper:
        image: ghcr.io/example/helper@{DIGEST}
        memory: 64MiB
volumes:
  uploads: {{ size: 10GiB }}
routes:
  site: {{ https: shop.example.com, to: web/http, audience: project-members }}
"#
    ))
    .unwrap()
}

fn ids() -> Ids {
    Ids {
        volumes: [("uploads".into(), VOLUME)].into(),
        services: [("web".into(), SERVICE)].into(),
        secrets: [("mail-password".into(), SECRET)].into(),
    }
}

/// The API's list of secrets.
fn secrets() -> [Value; 1] {
    [json!({
        "id": SECRET, "name": "mail-password", "version": 2,
        "project": {"organisationId": PROJECT, "projectId": PROJECT},
    })]
}

fn body(name: &str) -> Value {
    let owner = stack_id(PROJECT, "shop");
    create_body(&shop().stack, owner, &item(name), &ids()).unwrap()
}

fn item(name: &str) -> Item {
    name.parse().unwrap()
}

/// The project after the API took the bodies.
fn stored() -> (Value, Value, Value) {
    let row = |id: Uuid, spec: Value, manager: &Value| {
        json!({
            "id": id, "version": 4, "generation": 1, "state": "desired", "conditions": [],
            "managedBy": manager, "drift": null, "spec": spec,
        })
    };
    let mut volume = body("volume/uploads");
    let manager = volume.as_object_mut().unwrap().remove("manager").unwrap();
    let (service, route) = (body("service/web"), body("route/site"));
    (
        row(VOLUME, volume, &manager),
        row(SERVICE, service["spec"].clone(), &manager),
        row(ROUTE, route["spec"].clone(), &manager),
    )
}

#[test]
fn what_is_sent_reads_back_as_the_same_stack() {
    let (volume, service, route) = stored();
    let live = Live::from_api(&[volume], &[service], &[route], Some(&secrets())).unwrap();
    let stack = shop().stack;
    let owner = Manager::Stack(stack_id(PROJECT, "shop"));
    assert_eq!(live.volumes[0].spec.as_ref(), Ok(&stack.volumes["uploads"]));
    assert_eq!(live.services[0].spec.as_ref(), Ok(&stack.services["web"]));
    assert_eq!(live.routes[0].spec.as_ref(), Ok(&stack.routes["site"]));
    assert_eq!(live.services[0].manager, owner);
    assert_eq!(
        (live.services[0].version, live.services[0].id),
        (4, SERVICE)
    );
    assert_eq!(Ids::of(PROJECT, &stack, &live), ids());
}

/// What an export writes for a volume below a directory and a command by its
/// name is a file that can be applied again.
#[test]
fn a_nested_folder_and_a_named_program_survive_an_export() {
    let (volume, mut service, route) = stored();
    // The one named `web`: containers are sent in the order of their names.
    let container = service
        .pointer_mut("/spec/workload/config/containers/1")
        .unwrap();
    container["volumes"][0]["destination"] = json!("/var/lib/mysql");
    container["command"] = json!(["server", "--quiet"]);
    let live = Live::from_api(&[volume], &[service], &[route], Some(&secrets())).unwrap();
    let mut stack = shop().stack;
    let web = live.services[0].spec.clone().unwrap();
    assert_eq!(web.containers["web"].volumes["uploads"], "/var/lib/mysql");
    stack.services.insert("web".into(), web);
    let text = canaveral_stack::write(&stack);
    assert_eq!(read(&text).unwrap().stack, stack, "{text}");
}

/// Folders and programs pass a file exactly when the API takes them.
#[test]
fn folders_and_programs_follow_the_rules_of_the_api() {
    let mut stack = shop().stack;
    let mut accepted = |change: &dyn Fn(&mut canaveral_stack::Container)| {
        let web = stack.services.get_mut("web").unwrap();
        change(web.containers.get_mut("web").unwrap());
        read(&canaveral_stack::write(&stack)).is_ok()
    };
    let (long, name) = (
        format!("/{}", "a".repeat(64)),
        format!("/{}", "a".repeat(63)),
    );
    let deep = format!("/{}", vec!["a".repeat(50); 5].join("/"));
    let deeper = format!("{deep}/b");
    let folders = [
        "",
        "/",
        "data",
        "/data",
        "/data/",
        "//data",
        "/data//x",
        "/./data",
        "/data/..",
        "/Data",
        "/data/x",
        "/a b",
        "/a:b",
        "/é",
        "/.hidden",
        "/a_b.c-d",
        "/1",
        "/bin",
        "/bin/x",
        "/boot",
        "/dev",
        "/dev/shm",
        "/device",
        "/etc",
        "/etc/app",
        "/etc/hostname",
        "/etc/hosts",
        "/etc/hosts/x",
        "/etc/hosts.d",
        "/etc/resolv.conf",
        "/home",
        "/home/app",
        "/lib",
        "/lib32",
        "/lib64",
        "/libx32",
        "/lost-found",
        "/lost-found/x",
        "/opt",
        "/opt/app",
        "/proc",
        "/proc/1",
        "/root",
        "/root/.config",
        "/run",
        "/run/app",
        "/sbin",
        "/srv",
        "/sys",
        "/sys/fs",
        "/tmp",
        "/tmp/x",
        "/usr",
        "/usr/share/app",
        "/var",
        "/var/lib/mysql",
        "/var/run",
        &long,
        &name,
        &deep,
        &deeper,
    ];
    for folder in folders {
        let api = canaveral_domain::service_volume_destination_valid(folder);
        let file = accepted(&|web| {
            web.volumes.insert("uploads".into(), folder.into());
        });
        assert_eq!(file, api, "{folder}");
    }
    accepted(&|web| {
        web.volumes.insert("uploads".into(), "/data".into());
    });
    let programs = [
        "",
        ".",
        "..",
        "/",
        "server",
        "/bin/server",
        "./server",
        "bin/server",
        "../server",
        "bin/../server",
        "bin//server",
        "bin/",
        "bin/.",
        "/bin/.",
        "/bin/./server",
        "/bin/",
        "a b",
        &deep,
        &deeper,
    ];
    for program in programs {
        let command = vec![program.to_owned()];
        let api = canaveral_domain::start_arguments_valid(&command);
        let file = accepted(&|web| web.command = Some(command.clone()));
        assert_eq!(file, api, "{program}");
    }
}

/// One volume can't hide a part of another one.
#[test]
fn volumes_inside_each_other_follow_the_rule_of_the_api() {
    let text = canaveral_stack::write(&shop().stack);
    let (one, two) = ("uploads: /data", "size: 10GiB");
    assert!(text.contains(one) && text.contains(two), "{text}");
    for (first, second) in [
        ("/data", "/data"),
        ("/data", "/data/x"),
        ("/data/x", "/data"),
        ("/data", "/data-x"),
        ("/var/lib/a", "/var/lib/b"),
    ] {
        let line = text.lines().find(|line| line.contains(one)).unwrap();
        let indent = &line[..line.len() - line.trim_start().len()];
        let mounts = format!("{indent}uploads: {first}\n{indent}zone: {second}");
        let mut text = text.replace(line, &mounts);
        text = text.replacen("\nvolumes:\n", "\nvolumes:\n  zone:\n    size: 1GiB\n", 1);
        let api = canaveral_domain::folders_valid([first, second]);
        assert_eq!(read(&text).is_ok(), api, "{first} {second}: {text}");
    }
}

#[test]
fn a_service_names_its_secrets_by_id() {
    let web = &body("service/web")["spec"]["workload"]["config"]["containers"];
    let secrets = |name: &str| {
        let mut rows = web.as_array().unwrap().iter();
        rows.find(|row| row["name"] == name).unwrap()["secrets"].clone()
    };
    assert_eq!(secrets("web"), json!([{"id": SECRET}]));
    assert_eq!(secrets("helper"), json!([]));

    // Without the names of the secrets the rest of the project is known.
    let (volume, service, route) = stored();
    let live = Live::from_api(&[volume], &[service], &[route], None).unwrap();
    let why = live.services[0].spec.as_ref().unwrap_err();
    assert!(why.contains("you may not see its name"), "{why}");
    assert!(live.volumes[0].spec.is_ok() && live.routes[0].spec.is_ok());
    assert_eq!(live.secrets, None);
}

#[test]
fn a_reference_without_an_id_gives_no_body() {
    let stack = shop().stack;
    let owner = stack_id(PROJECT, "shop");
    let mut unknown = ids();
    unknown.secrets.clear();
    let web = item("service/web");
    assert_eq!(create_body(&stack, owner, &web, &unknown), None);
    for name in ["service/web", "route/site", "service/other"] {
        let owner = stack_id(PROJECT, "shop");
        assert_eq!(
            create_body(&stack, owner, &item(name), &Ids::default()),
            None
        );
    }
}

#[test]
fn what_a_file_cannot_hold_is_kept_with_the_reason() {
    let reason = |change: &dyn Fn(&mut Value, &mut Value)| {
        let (volume, mut service, mut route) = stored();
        change(&mut service, &mut route);
        let live = Live::from_api(&[volume], &[service], &[route], Some(&secrets())).unwrap();
        let service = live.services[0].spec.clone().err();
        service.or(live.routes[0].spec.clone().err()).unwrap()
    };
    let container = "/spec/workload/config/containers/0";
    let set = |field: &'static str, value: Value| {
        move |service: &mut Value, _: &mut Value| {
            service.pointer_mut(container).unwrap()[field] = value.clone();
        }
    };
    let cases = [
        (reason(&set("image", json!({"id": VOLUME}))), "by its ID"),
        (
            reason(&set("secrets", json!([{"id": VOLUME}]))),
            "a secret that is not in this project",
        ),
        (
            reason(&set("secrets", json!([{"id": SECRET, "later": 1}]))),
            "does not know",
        ),
        (reason(&set("later", json!(1))), "does not know"),
        (
            reason(&set(
                "volumes",
                json!([{"id": ROUTE, "destination": "/data"}]),
            )),
            "not in this project",
        ),
        (
            reason(&set("volumes", json!([{"id": VOLUME}]))),
            "without a directory",
        ),
        (
            reason(&|_, route| {
                route["spec"]["workload"]["config"]["backend"] =
                    json!({"kind": "environment", "requestId": VOLUME, "port": 80});
            }),
            "temporary environment",
        ),
        (
            reason(&|_, route| {
                route["spec"]["workload"]["config"]["listener"]["redirectHttp"] = json!(false);
            }),
            "no redirect",
        ),
    ];
    for (found, expected) in cases {
        assert!(found.contains(expected), "{expected}: {found}");
    }
    // An image with an unknown field is not taken for one without it.
    let mut image = body("service/web")
        .pointer("/spec/workload/config/containers/0/image")
        .unwrap()
        .clone();
    image["login"] = json!("somebody");
    assert!(reason(&set("image", image)).contains("does not know"));
}

#[test]
fn a_resource_says_who_has_it_and_whether_it_can_change() {
    let (mut volume, service, mut route) = stored();
    volume["spec"].as_object_mut().unwrap().remove("name");
    volume.as_object_mut().unwrap().remove("managedBy");
    volume["spec"]["placement"] = json!({"kind": "local", "nodeId": SERVICE});
    route["state"] = json!("deleting");
    route["managedBy"] = json!({"kind": "gitops", "id": VOLUME});
    route["drift"] = json!({"kind": "direct"});
    let services = [service];
    let live = Live::from_api(&[volume], &services, &[route], Some(&secrets())).unwrap();
    // Before volumes had names, all of them were a person's.
    assert_eq!(
        live.volumes[0].name,
        "volume-0000000000000000000000000000000a"
    );
    assert_eq!(live.volumes[0].manager, Manager::Direct);
    assert!(live.volumes[0].spec.as_ref().unwrap().fixed);
    let route = &live.routes[0];
    assert!(route.deleting);
    assert_eq!(
        (route.manager, route.drift),
        (Manager::Other, Some(Manager::Direct))
    );
    assert_eq!(Live::from_api(&[], &[], &services, Some(&secrets())), None);
}

/// Names are not unique, so a reference can look right and be wrong.
#[test]
fn a_reference_to_something_else_with_the_same_name_is_not_taken_for_it() {
    let (volume, service, mut route) = stored();
    let mut other = service.clone();
    other["id"] = json!(Uuid::from_u128(99));
    other["managedBy"] = json!({"kind": "direct"});
    let backend = "/spec/workload/config/backend/serviceId";
    let read = |route: &Value| {
        let services = [service.clone(), other.clone()];
        let live = Live::from_api(
            from_ref(&volume),
            &services,
            from_ref(route),
            Some(&secrets()),
        )
        .unwrap();
        live.routes[0].spec.clone()
    };
    assert_eq!(read(&route).unwrap(), shop().stack.routes["site"]);
    *route.pointer_mut(backend).unwrap() = other["id"].clone();
    let why = read(&route).unwrap_err();
    assert!(why.contains("which something else here has too"), "{why}");
    // A person's route says nothing about which one was meant.
    *route.pointer_mut(backend).unwrap() = json!(SERVICE);
    route["managedBy"] = json!({"kind": "direct"});
    assert!(read(&route).is_err());
}

/// A JSON merge patch (RFC 7396), as the API applies it.
fn merge(target: &mut Value, patch: &Value) {
    let Value::Object(fields) = patch else {
        *target = patch.clone();
        return;
    };
    for (name, value) in fields {
        if value.is_null() {
            target.as_object_mut().unwrap().remove(name);
        } else {
            merge(&mut target[name], value);
        }
    }
}

#[test]
fn a_change_takes_away_what_the_new_kind_does_not_have() {
    let owner = stack_id(PROJECT, "shop");
    let change = |stack| change_body(stack, owner, &item("route/site"), &ids()).unwrap();
    let config = "/spec/workload/config";
    let stack = shop().stack;
    let https = change(&stack);
    assert_eq!(
        https.pointer(config).unwrap()["listener"],
        json!({
            "kind": "https", "hostname": "shop.example.com", "port": null, "redirectHttp": null,
        })
    );
    // A route that does not redirect does after this.
    let mut merged = body("route/site")["spec"].clone();
    merged["workload"]["config"]["listener"]["redirectHttp"] = json!(false);
    merge(&mut merged, &https["spec"]);
    assert_eq!(merged, body("route/site")["spec"]);
    let mut stack = shop().stack;
    stack.routes.get_mut("site").unwrap().listener = canaveral_stack::Listener::Tcp(8443);
    let tcp = change(&stack);
    // As the API merges it with the route that has a hostname.
    let mut merged = body("route/site")["spec"].clone();
    merge(&mut merged, &tcp["spec"]);
    let spec = PermanentSpec::decode_write(merged).unwrap();
    assert_eq!(
        serde_json::to_value(spec).unwrap()["workload"]["config"]["listener"],
        json!({"kind": "tcp", "port": 8443})
    );
    let volume = change_body(&shop().stack, owner, &item("volume/uploads"), &ids()).unwrap();
    let mut fields: Vec<_> = volume.as_object().unwrap().keys().collect();
    fields.sort();
    assert_eq!(fields, ["manager", "sizeBytes"]);
}

#[test]
fn a_stopped_service_is_started_only_with_consent() {
    let (volume, mut service, route) = stored();
    service["spec"]["workload"]["config"]["stopped"] = json!(true);
    service["drift"] = json!({"kind": "direct"});
    let live = Live::from_api(&[volume], &[service], &[route], Some(&secrets())).unwrap();
    let support = Support {
        images: true,
        volumes: true,
        environment: true,
        clients: true,
        internet: false,
        secrets: true,
    };
    let plan = plan(&shop(), PROJECT, &live, support, &Choices::default());
    let [change] = plan.steps[0].changes.as_slice() else {
        panic!("{plan:#?}");
    };
    assert_eq!(
        (
            change.setting.as_str(),
            change.from.as_deref(),
            change.to.as_deref()
        ),
        ("stopped", Some("yes"), Some("no"))
    );
    assert_eq!(plan.blockers.len(), 1);
    assert_eq!(plan.blockers[0].reason, Reason::ChangedByHand);

    // The API merges this with what the stopped service has.
    let mut merged = body("service/web")["spec"]["workload"]["config"].clone();
    merged["stopped"] = json!(true);
    let patch = change_body(&shop().stack, plan.stack_id, &item("service/web"), &ids()).unwrap();
    merge(&mut merged, &patch["spec"]["workload"]["config"]);
    assert_eq!(merged.get("stopped"), None);
}

/// A file that leaves internet access out takes it away, as its plan shows.
#[test]
fn internet_access_is_sent_and_read_back_and_taken_away() {
    let owner = stack_id(PROJECT, "shop");
    let web = item("service/web");
    let mut stack = shop().stack;
    let without = body("service/web");
    assert_eq!(
        without.pointer("/spec/workload/config/internetAccess"),
        None
    );
    stack.services.get_mut("web").unwrap().internet = true;
    let with = create_body(&stack, owner, &web, &ids()).unwrap();
    PermanentSpec::decode_write(with["spec"].clone()).unwrap();
    let (volume, mut service, route) = stored();
    service["spec"] = with["spec"].clone();
    let live = Live::from_api(&[volume], &[service], &[route], Some(&secrets())).unwrap();
    assert_eq!(live.services[0].spec.as_ref(), Ok(&stack.services["web"]));

    for (stack, before, after) in [(&stack, &without, &with), (&shop().stack, &with, &without)] {
        let mut merged = before["spec"].clone();
        let patch = change_body(stack, owner, &web, &ids()).unwrap();
        merge(&mut merged, &patch["spec"]);
        assert_eq!(merged, after["spec"]);
    }
}

/// A hostname passes a file exactly when the API takes it as it is.
#[test]
fn hostnames_follow_the_rules_of_the_api() {
    let long = format!("{}.example.com", "a".repeat(63));
    let names = [
        "shop.example.com",
        "example.com",
        "a.b",
        "shop",
        "x.cvl",
        "cvl",
        "x.cnv",
        "x.localhost",
        "x.invalid",
        "x.local",
        "x.internal",
        "x.home.arpa",
        "x.arpa",
        "x.onion",
        "x.test",
        "x.example",
        "1.in-addr.arpa",
        "1.ip6.arpa",
        "x.mycvl",
        "1.2.3.4",
        "1.2.3",
        "0x7f.1",
        "1.2.3.4.5",
        "1.example.com",
        "Shop.example.com",
        "shop.example.com.",
        "-a.example.com",
        "a-.example.com",
        "a..b",
        "a_b.example.com",
        "ab--c.example.com",
        "a--b.example.com",
        "xn--bcher-kva.example.com",
        &long,
    ];
    // Of 251, 253 and 254 characters.
    let long_name = format!("{}example.com", "abcdefg.".repeat(30));
    let sizes = [
        long_name.clone(),
        format!("x.{long_name}"),
        format!("xy.{long_name}"),
    ];
    for name in names
        .iter()
        .copied()
        .chain(sizes.iter().map(String::as_str))
    {
        let text = canaveral_stack::write(&shop().stack).replace("shop.example.com", name);
        let api = canaveral_domain::canonical_hostname(name).is_ok_and(|same| same == name);
        assert_eq!(read(&text).is_ok(), api, "{name}");
    }
}

/// An image passes a file exactly when the API takes it.
#[test]
fn images_follow_the_rules_of_the_api() {
    let names = [
        "ghcr.io/example/web",
        "docker.io/library/nginx",
        "registry.example.com:5000/a/b/c",
        "r.example.x1/web",
        "r.example.1x/web",
        "r.example.com:0/web",
        "r.example.com:080/web",
        "r.example.com:65536/web",
        "127.0.0.1:5000/web",
        "R.example.com/web",
        "-r.example.com/web",
        "ghcr.io/a--b/c__d.e_f",
        "ghcr.io/a..b",
        "ghcr.io/a___b",
        "ghcr.io/a._b",
        "ghcr.io/a-",
        "ghcr.io/A",
        "ghcr.io/a//b",
        "ghcr.io/",
    ]
    .map(str::to_owned);
    let long = |size: usize| format!("ghcr.io/{}", "a".repeat(size - 8));
    let tags = [
        "1.4",
        "_a",
        ".a",
        "-a",
        "a+b",
        &"a".repeat(128),
        &"a".repeat(129),
    ]
    .map(|tag| format!("ghcr.io/example/web:{tag}"));
    for name in names.into_iter().chain([long(255), long(256)]).chain(tags) {
        let text = format!(
            "stack: shop\nservices:\n  web:\n    architecture: x86_64\n    containers:\n      \
             web: {{ image: \"{name}@{DIGEST}\", memory: 64MiB }}\n"
        );
        let api = ImageName::parse(&format!("{name}@{DIGEST}")).is_some();
        assert_eq!(read(&text).is_ok(), api, "{name}");
    }
}

#[test]
fn a_cluster_says_what_it_can_do_in_its_contract() {
    let current = json!({"components": {"schemas": {
        "RegistryImageRef": {},
        "PermanentContainer": {"properties": {"environment": {}}},
        "PermanentServicePort": {"properties": {"clients": {}}},
        "VolumeSpec": {"properties": {"name": {}}},
        "VolumeResource": {"properties": {"managedBy": {}}},
        "SecretResource": {"properties": {"name": {}}},
        "PermanentServiceConfig": {"properties": {"internetAccess": {}}},
    }}});
    let all = Support::of(&current);
    assert!(all.images && all.environment && all.volumes);
    assert!(all.clients && all.internet && all.secrets);
    let older =
        Support::of(&json!({"components": {"schemas": {"VolumeSpec": {"properties": {}}}}}));
    assert!(!older.images && !older.environment && !older.volumes);
    assert!(!older.clients && !older.internet && !older.secrets);
    // The names above are those of the contract that the daemon serves.
    let served = include_str!("../../../api/openapi.json");
    let served = Support::of(&serde_json::from_str(served).unwrap());
    assert!(served.images && served.environment && served.volumes);
    assert!(served.clients && served.internet && served.secrets);
}

/// A port that somebody opened by hand is a change that the plan names, not a
/// reason to replace the whole service.
#[test]
fn a_port_that_is_open_to_clients_is_one_setting() {
    let ports = |service: &Value| {
        let config = &service["spec"]["workload"]["config"];
        config["containers"][1]["ports"].clone()
    };
    let (volume, mut service, route) = stored();
    assert_eq!(
        ports(&service),
        json!([
            {"name": "admin", "port": 9090, "clients": true}, {"name": "http", "port": 8080},
        ])
    );
    let containers = &mut service["spec"]["workload"]["config"]["containers"];
    containers[1]["ports"] = json!([
        {"name": "admin", "port": 9090, "clients": false},
        {"name": "http", "port": 8080, "clients": true},
    ]);
    service["drift"] = json!({"kind": "direct"});
    let live = Live::from_api(&[volume], &[service], &[route], Some(&secrets())).unwrap();
    let support = Support {
        images: true,
        volumes: true,
        environment: true,
        clients: true,
        internet: false,
        secrets: true,
    };
    let plan = plan(&shop(), PROJECT, &live, support, &Choices::default());
    let step = &plan.steps[0];
    assert!(step.replaces.is_none() && !step.stops && step.lost_volumes.is_empty());
    let changes: Vec<_> = step
        .changes
        .iter()
        .map(|change| {
            let setting = change.setting.as_str();
            (setting, change.from.as_deref(), change.to.as_deref())
        })
        .collect();
    assert_eq!(
        changes,
        [
            ("containers.web.clients.admin", None, Some("open")),
            ("containers.web.clients.http", Some("open"), None),
        ]
    );
}
