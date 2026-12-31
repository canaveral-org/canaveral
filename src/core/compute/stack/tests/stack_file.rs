//! Reading a stack file: what it means, and what it says about mistakes.

use canaveral_stack::{Audience, Bytes, Cpu, Listener, Restart, read, write};

const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A web page, a worker and saved data.
fn shop() -> String {
    format!(
        r#"stack: shop
services:
  web:
    architecture: aarch64
    containers:
      web:
        image: ghcr.io/example/web:1.4@{DIGEST}
        cpu: 0.5
        memory: 256MiB
        environment:
          LOG_LEVEL: info
          WORKERS: 4
        ports: {{ http: 8080, admin: 9090 }}
        clients: [admin]
        health: {{ port: http }}
        volumes: {{ uploads: /data }}
  worker:
    architecture: aarch64
    replicas: 2
    internet: true
    containers:
      worker:
        image: ghcr.io/example/worker@{DIGEST}
        memory: 1GiB
        command: [/usr/bin/node, worker.js]
        restart: on-failure
        secrets: [mail-password]
volumes:
  uploads: {{ size: 10GiB }}
routes:
  site: {{ tcp: 8443, to: web/http, audience: public }}
"#
    )
}

/// The messages for `text`, each as `line: message`.
fn problems(text: &str) -> Vec<String> {
    read(text)
        .expect_err("the file has a mistake")
        .iter()
        .map(|problem| format!("{}: {}", problem.line, problem.message))
        .collect()
}

/// The one message after `from` in the example becomes `to`.
fn mistake(from: &str, to: &str) -> String {
    let text = shop();
    assert!(text.contains(from), "{from:?} is not in the example");
    let mut found = problems(&text.replacen(from, to, 1));
    assert_eq!(found.len(), 1, "{found:#?}");
    found.remove(0)
}

#[test]
fn a_whole_app_is_read_with_its_defaults() {
    let file = read(&shop()).unwrap();
    let stack = &file.stack;
    assert_eq!(stack.name, "shop");
    assert_eq!(stack.volumes["uploads"].size, Bytes(10 << 30));

    let web = &stack.services["web"];
    assert_eq!((web.replicas, web.internet), (1, false));
    let container = &web.containers["web"];
    assert_eq!(container.image.tag.as_deref(), Some("1.4"));
    assert_eq!(
        container.image.pinned(),
        format!("ghcr.io/example/web@{DIGEST}")
    );
    assert_eq!(container.cpu, Cpu(500));
    assert_eq!(container.memory, Bytes(256 << 20));
    // A number is a fine value for a variable: it stays the text it was.
    assert_eq!(container.environment["WORKERS"], "4");
    assert_eq!(container.volumes["uploads"], "/data");
    assert_eq!(container.restart, Restart::Always);
    assert_eq!(container.clients, ["admin".to_owned()].into());
    let health = container.health.as_ref().unwrap();
    assert_eq!((health.interval_seconds, health.timeout_seconds), (10, 2));
    assert_eq!((health.failures, health.successes), (3, 2));

    let worker = &stack.services["worker"];
    assert_eq!((worker.replicas, worker.internet), (2, true));
    assert_eq!(worker.containers["worker"].cpu, Cpu(250));
    assert_eq!(worker.containers["worker"].restart, Restart::OnFailure);
    assert!(
        worker.containers["worker"]
            .secrets
            .contains("mail-password")
    );

    let site = &stack.routes["site"];
    assert_eq!(site.listener, Listener::Tcp(8443));
    assert_eq!(site.target(), "web/http");
    assert_eq!(site.audience, Audience::Public);

    assert_eq!(file.line("services.web.containers.web.memory"), 9);
    // A default is at the closest thing that is in the file.
    assert_eq!(file.line("services.web.containers.web.restart"), 6);
}

#[test]
fn a_written_stack_reads_back_the_same() {
    let mut stack = read(&shop()).unwrap().stack;
    let container = stack
        .services
        .get_mut("web")
        .and_then(|web| web.containers.get_mut("web"))
        .unwrap();
    let awkward = [
        "",
        " ",
        "null",
        "~",
        "yes",
        "1e3",
        "0x10",
        "a: b # c",
        "\"quoted\\\"",
        "first\nsecond\r\n\tthird",
        "\u{1b}[2J\u{85}\u{2028}\u{feff}",
        "naïve ☃ 日本",
        "- item",
        "{x}",
        "*alias",
        "%",
    ];
    for (index, value) in awkward.iter().enumerate() {
        container
            .environment
            .insert(format!("V{index}"), (*value).to_owned());
    }
    container.args = Some(awkward.iter().map(|&value| value.to_owned()).collect());
    container.disk = Bytes(1_000_001);
    container.cpu = Cpu(1);
    container.ports.insert("null".into(), 1);
    container.ports.insert("8".into(), 2);
    container.command = Some(vec!["server".into()]);
    container
        .volumes
        .insert("uploads".into(), "/var/lib/App_1.0/data".into());
    // An empty list is not the same as none: it drops what the image has.
    stack
        .services
        .get_mut("worker")
        .and_then(|worker| worker.containers.get_mut("worker"))
        .unwrap()
        .args = Some(Vec::new());

    let text = write(&stack);
    assert_eq!(read(&text).unwrap().stack, stack, "{text}");
    assert_eq!(write(&read(&text).unwrap().stack), text);
}

#[test]
fn every_mistake_is_reported_at_once_in_the_order_of_the_file() {
    let text = "\
stack: Shop
services:
  web:
    replicas: 40
    containers:
      web:
        imgae: x
        memory: 256MB
        volumes:
          upload: /data
routes:
  site: { tcp: 0, to: wbe/http, audience: everyone }
";
    let found = problems(text);
    let lines: Vec<_> = found
        .iter()
        .map(|row| row.split(':').next().unwrap())
        .collect();
    assert_eq!(
        lines,
        ["1", "3", "4", "6", "7", "8", "12", "12"],
        "{found:#?}"
    );
    assert!(found[1].contains("service \"web\" needs \"architecture\", such as aarch64 or x86_64"));
    assert!(found[4].contains("container \"web\" has no setting \"imgae\". It has: image, cpu"));
    assert!(found[5].contains("such as 256MiB, not \"256MB\""));
}

#[test]
fn a_reference_to_something_undefined_names_it_and_its_line() {
    assert_eq!(
        mistake("{ uploads: /data }", "{ upload: /data }"),
        "16: service \"web\" uses volume \"upload\", which is not defined"
    );
    assert_eq!(
        mistake("to: web/http", "to: wbe/http"),
        "31: route \"site\" goes to service \"wbe\", which is not defined"
    );
    assert_eq!(
        mistake("to: web/http", "to: web/https"),
        "31: route \"site\" goes to port \"https\", which service \"web\" does not have"
    );
    assert_eq!(
        mistake("[admin]", "[http, admn]"),
        "14: container \"web\" has no port \"admn\""
    );
    assert_eq!(
        mistake("[admin]", "[admin, admin]"),
        "14: port \"admin\" is listed twice"
    );
    assert_eq!(
        mistake("{ port: http }", "{ port: web }"),
        "15: container \"web\" has no port \"web\""
    );
}

#[test]
fn a_tag_alone_is_refused_with_the_line_to_write() {
    let pinned = format!("ghcr.io/example/web:1.4@{DIGEST}");
    let said = |image: &str| mistake(&pinned, image);
    assert_eq!(
        said("ghcr.io/example/web:1.4"),
        "7: \"ghcr.io/example/web:1.4\" can point to another image tomorrow. Add the digest and \
         write: image: ghcr.io/example/web:1.4@sha256:<digest>"
    );
    assert!(said("nginx").ends_with("write: image: docker.io/library/nginx@sha256:<digest>"));
    assert!(said(&format!("example/web:1@{DIGEST}")).ends_with(&format!(
        "does not name its registry. Write: image: docker.io/example/web:1@{DIGEST}"
    )));
    assert!(said("ghcr.io/example/web@sha256:123").contains("its digest: sha256: and 64 digits"));
    for wrong in [
        "Web",
        "ghcr.io/",
        "localhost:5000/web",
        "127.0.0.1/web",
        "ghcr.io/a//b",
    ] {
        assert!(!said(wrong).is_empty());
        assert!(read(&shop().replace(&pinned, &format!("{wrong}@{DIGEST}"))).is_err());
    }
}

#[test]
fn limits_of_the_api_are_checked_before_anything_is_sent() {
    let cases = [
        ("cpu: 0.5", "cpu: 0", "\"cpu\" must be a number of cores"),
        (
            "cpu: 0.5",
            "cpu: 0.0005",
            "\"cpu\" must be a number of cores",
        ),
        ("memory: 1GiB", "memory: 1", "whole number with KiB"),
        ("memory: 1GiB", "memory: 1KiB", "must be from 1MiB to 1TiB"),
        ("size: 10GiB", "size: 5KiB", "multiple of 4KiB"),
        (
            "size: 10GiB",
            "size: 99999999999TiB",
            "whole number with KiB",
        ),
        ("replicas: 2", "replicas: +2", "number from 1 to 32"),
        ("internet: true", "internet: yes", "must be true or false"),
        ("/usr/bin/node", "../node", "must start with a program"),
        ("uploads: /data", "uploads: /etc", "belongs to the system"),
        ("uploads: /data", "uploads: /run/x", "belongs to the system"),
        (
            "uploads: /data",
            "uploads: data",
            "full path of a directory",
        ),
        ("http: 8080", "http: 70000", "number from 1 to 65535"),
        (
            "tcp: 8443",
            "https: Shop.example.com",
            "hostname in lowercase",
        ),
        ("tcp: 8443, ", "", "either \"tcp\" with a port or \"https\""),
        ("LOG_LEVEL:", "LOG-LEVEL:", "written as NAME: value"),
        ("tcp: 8443", "https: 1.2.3.4", "not the address 1.2.3.4"),
        ("tcp: 8443", "https: 0x7f.1", "not the address"),
        (
            "tcp: 8443",
            "https: x.localhost",
            "end in localhost are reserved",
        ),
        ("tcp: 8443", "https: x.cvl", "end in cvl are reserved"),
        (
            "tcp: 8443",
            "https: ab--c.example.com",
            "must be a full hostname",
        ),
        (
            "{ port: http }",
            "{ port: http, timeout: 20s }",
            "longer than",
        ),
        (
            "restart: on-failure",
            "restart: sometimes",
            "always or on-failure or never",
        ),
    ];
    for (from, to, expected) in cases {
        let found = mistake(from, to);
        assert!(found.contains(expected), "{to}: {found}");
    }
    // Two copies cannot write to one volume, and neither can two services.
    assert_eq!(
        mistake(
            "  web:\n    architecture: aarch64",
            "  web:\n    architecture: aarch64\n    replicas: 2"
        ),
        "5: service \"web\" uses a volume, so it can have only one replica"
    );
    let shared = shop()
        .replace("replicas: 2\n", "replicas: 1\n")
        .replace("secrets: [mail-password]", "volumes: { uploads: /data }");
    assert_eq!(
        problems(&shared),
        [
            "27: volume \"uploads\" is already used by service \"web\". Only one container can use a volume"
        ]
    );
}

#[test]
fn two_routes_cannot_share_an_address() {
    let second = |first: &str, second: &str| {
        let text = shop().replace("tcp: 8443", first)
            + &format!("  again: {{ {second}, to: web/http, audience: public }}\n");
        read(&text).map(|_| ()).map_err(|_| problems(&text))
    };
    assert_eq!(
        second("tcp: 8443", "tcp: 8443"),
        Err(vec![
            "32: route \"again\" uses port 8443, which route \"site\" already uses".into()
        ])
    );
    let name = "https: shop.example.com";
    assert_eq!(
        second(name, name),
        Err(vec![
            "32: route \"again\" uses shop.example.com, which route \"site\" already uses".into()
        ])
    );
    // Close to a reserved name is not reserved.
    assert_eq!(second("https: x.mycvl", "https: 1.2.3.4.5"), Ok(()));
}

#[test]
fn too_many_routes_are_refused_without_checking_each() {
    let routes = |count: u16| {
        let row = |port| format!("  r{port}: {{ tcp: {port}, to: web/none, audience: public }}\n");
        shop() + &(1..count).map(row).collect::<String>()
    };
    assert_eq!(
        problems(&routes(4000)),
        ["31: a stack can have at most 256 routes"]
    );
    // One less than too many, so each is checked.
    assert_eq!(problems(&routes(256)).len(), 255);
}

#[test]
fn a_value_that_can_be_secret_is_never_repeated() {
    let secret = "hunter2 correct horse";
    let image = format!("ghcr.io/example/web:1.4@{DIGEST}");
    let cases = [
        ("LOG_LEVEL: info", format!("LOG_LEVEL: [\"{secret}\"]")),
        ("LOG_LEVEL: info", format!("LOG_LEVEL: \"{secret}\\0\"")),
        ("[mail-password]", format!("[\"{secret}\"]")),
        ("[admin]", format!("[\"{secret}\"]")),
        // A line of a .env file is read as one long name.
        ("LOG_LEVEL: info", "DB_PASS=hunter2:".into()),
        ("LOG_LEVEL: info", "DB=postgres://u:hunter2@h/x: 1".into()),
        ("LOG_LEVEL: info", "hunter2: 1\n          hunter2: 2".into()),
        // The same line one level too high, or below the wrong setting.
        ("cpu: 0.5", "DB_PASS=hunter2:".into()),
        (
            "{ http: 8080, admin: 9090 }",
            "{ http: 8080, admin: 9090, DB_PASS=hunter2: 1 }".into(),
        ),
        (image.as_str(), "user:hunter2@ghcr.io/example/web".into()),
        (image.as_str(), "https://user:hunter2@ghcr.io".into()),
        (
            image.as_str(),
            format!("user:hunter2@ghcr.io/example/web:1.4@{DIGEST}"),
        ),
        ("tcp: 8443", "https: user:hunter2@shop.example.com".into()),
    ];
    for (from, to) in cases {
        let found = mistake(from, &to);
        assert!(!found.contains("hunter2"), "{found}");
    }
    // Between braces the usual slip has no value at all, and a comma ends the
    // value, so that the rest of a password is read as a name.
    let braces = |inside: &str| {
        problems(&shop().replace(
            "environment:\n          LOG_LEVEL: info\n          WORKERS: 4",
            &format!("environment: {{ {inside} }}"),
        ))
    };
    for inside in [
        "DB_PASS: abc,hunter2",
        "DB_PASS: abc,hunter2: [x]",
        "DB_PASS: abc,hunter2: \"\\0\"",
    ] {
        let found = braces(inside);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(!found[0].contains("hunter2"), "{found:?}");
    }
    assert_eq!(
        braces("DB_PASS=hunter2"),
        [
            "10: an environment variable is written as NAME: value. The name has letters, digits \
             and underscores, and no digit in front"
        ]
    );
    assert!(mistake("LOG_LEVEL: info", "LOG_LEVEL:").contains("Write \"\" for an empty one"));
}

#[test]
fn yaml_that_hides_what_a_file_says_is_refused() {
    let cases = [
        ("stack: shop", "stack: &name shop", "1: YAML anchors"),
        ("memory: 1GiB", "memory: !!str 1GiB", "24: YAML tags"),
        (
            "stack: shop",
            "stack: shop\nstack: other",
            "2: the name here is written twice, first on line 1",
        ),
        ("routes:", "---\nroutes:", "31: a file describes one stack"),
    ];
    for (from, to, expected) in cases {
        let found = problems(&shop().replacen(from, to, 1));
        assert!(
            found.iter().any(|row| row.starts_with(expected)),
            "{to}: {found:#?}"
        );
    }
    assert!(problems("stack: [shop\n")[0].contains("this is not valid YAML"));
    assert_eq!(problems(""), ["1: the file is empty"]);
    assert_eq!(
        problems("stack: shop"),
        ["1: a stack needs at least one service"]
    );
    let nested = |depth| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    assert!(problems(&nested(20))[0].contains("nested too deeply"));
    assert!(read(&nested(5000)).is_err());
    assert!(problems(&" ".repeat(300_000))[0].contains("larger than 256 KiB"));
}
