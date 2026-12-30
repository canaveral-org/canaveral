use super::*;
use canaveral_domain_cluster::{PermanentObservation, PermanentObservationState};
use canaveral_domain_foundation::ImageRef;

fn service() -> ServiceSpec {
    ServiceSpec {
        architecture: "aarch64".into(),
        replicas: 1,
        engine: None,
        containers: vec![ServiceContainer {
            name: "web".into(),
            image: ImageRef {
                id: Uuid::from_u128(1),
            }
            .into(),
            resources: Resources {
                cpu_millicores: 100,
                ..Resources::default()
            },
            ports: vec![ServicePort {
                name: "http".into(),
                port: 80,
                clients: None,
            }],
            health_check: Some(HealthCheck {
                start_period_seconds: 0,
                port: "http".into(),
                interval_seconds: 1,
                timeout_seconds: 1,
                failure_threshold: 2,
                success_threshold: 2,
                path: None,
            }),
            restart_policy: RestartPolicy::OnFailure,
            volumes: Vec::new(),
            secrets: Vec::new(),
            command: None,
            args: None,
            environment: None,
            model: None,
            temporary_folders: None,
        }],
        stopped: false,
        internet_access: false,
    }
}

#[test]
fn readiness_requires_fresh_running_and_threshold_probe_evidence() {
    let service = service();
    let mut health = Health::default();
    let running = PermanentObservation {
        sequence: 1,
        exits: 0,
        restarts: 0,
        state: PermanentObservationState::Running { ready: true },
        uncertain_if_live: true,
    };
    assert_eq!(
        health.observe(Some(&service), true, running, 10, false),
        Some((false, false))
    );
    let probe = |health: &mut Health, sequence, passed, at| {
        let report = ServiceProbeReport {
            version: 1,
            container: 0,
            sequence,
            passed,
        };
        health.report(&service, probe_check(&service, report).unwrap(), report, at)
    };
    assert_eq!(probe(&mut health, 1, true, 10), Ok((false, false)));
    assert_eq!(
        probe(&mut health, 2, true, 10),
        Err(ErrorCode::PermanentReportStale)
    );
    assert_eq!(probe(&mut health, 2, true, 11), Ok((true, true)));
    assert_eq!(valid_until(&service, &health, 11), Some(36));
    assert_eq!(probe(&mut health, 3, false, 11), Ok((true, false)));
    assert_eq!(probe(&mut health, 4, false, 11), Ok((false, true)));
    assert_eq!(
        probe(&mut health, 5, true, 36),
        Err(ErrorCode::PermanentReportStale)
    );
}

#[test]
fn a_remote_replica_restart_accounts_for_each_member_policy() {
    let mut service = service();
    assert_eq!(service.exit_restarts(0, true, false), Ok(true));
    assert_eq!(service.exit_restarts(0, false, false), Ok(false));

    let mut peer = service.containers[0].clone();
    peer.name = "worker".into();
    peer.restart_policy = RestartPolicy::Always;
    service.containers.push(peer);
    assert_eq!(service.exit_restarts(0, false, true), Ok(true));
    assert_eq!(service.exit_restarts(0, false, false), Ok(false));
    assert_eq!(
        service.exit_restarts(2, false, true),
        Err(ErrorCode::InvalidRequest)
    );
}

fn registry_image() -> RegistryImageRef {
    RegistryImageRef {
        registry: "docker.io".into(),
        repository: "library/nginx".into(),
        digest: format!("sha256:{}", "a".repeat(64)),
        tag: Some("1.29".into()),
    }
}

fn accepts(change: impl FnOnce(&mut ServiceContainer)) -> bool {
    let mut service = service();
    change(&mut service.containers[0]);
    service.valid_workload() == Ok(true)
}

#[test]
fn a_registry_image_is_pinned_by_digest_on_a_public_dns_name() {
    let with = |change: fn(&mut RegistryImageRef)| {
        let mut image = registry_image();
        change(&mut image);
        accepts(|container| container.image = ServiceImage::Registry(image))
    };
    let valid: [fn(&mut RegistryImageRef); 5] = [
        |_| {},
        |image| image.tag = None,
        |image| image.registry = "registry.example:5000".into(),
        |image| image.registry = "ghcr.io".into(),
        |image| image.repository = "a/b__c/d.e/f--g_h".into(),
    ];
    for (index, change) in valid.into_iter().enumerate() {
        assert!(with(change), "valid image {index}");
    }
    let invalid: [fn(&mut RegistryImageRef); 21] = [
        |image| image.registry = "localhost".into(),
        |image| image.registry = "127.0.0.1".into(),
        |image| image.registry = "[::1]".into(),
        |image| image.registry = "192.0.2.1:5000".into(),
        |image| image.registry = "registry.0x7f".into(),
        |image| image.registry = "Registry.example".into(),
        |image| image.registry = "https://registry.example".into(),
        |image| image.registry = "user@registry.example".into(),
        |image| image.registry = "registry.example:0".into(),
        |image| image.registry = "registry.example.".into(),
        |image| image.registry = format!("{}.example", "a".repeat(250)),
        |image| image.repository = String::new(),
        |image| image.repository = "../nginx".into(),
        |image| image.repository = "library/nginx:1.29".into(),
        |image| image.repository = "library//nginx".into(),
        |image| image.repository = "a..b".into(),
        |image| image.digest = "1.29".into(),
        |image| image.digest = format!("sha256:{}", "A".repeat(64)),
        |image| image.digest = format!("sha512:{}", "a".repeat(64)),
        |image| image.tag = Some(String::new()),
        |image| image.tag = Some("-1".into()),
    ];
    for (index, change) in invalid.into_iter().enumerate() {
        assert!(!with(change), "invalid image {index}");
    }
}

#[test]
fn a_registry_image_keys_and_checks_its_own_pin() {
    let image = registry_image();
    let service_image = ServiceImage::Registry(image.clone());
    // The key is stored with every pin, so it never changes.
    assert_eq!(
        service_image.key(),
        ServiceImage::Registry(RegistryImageRef {
            tag: None,
            ..image.clone()
        })
        .key()
    );
    assert_eq!(service_image.key().get_version_num(), 8);
    let other = RegistryImageRef {
        digest: format!("sha256:{}", "b".repeat(64)),
        ..image.clone()
    };
    assert_ne!(ServiceImage::Registry(other).key(), service_image.key());

    let blob = |digest: &str| RegistryBlob {
        digest: digest.into(),
        size: 1,
        media_type: "application/vnd.oci.image.index.v1+json".into(),
    };
    let pin = RegistryImageDescriptor {
        name: RegistryRepository {
            registry: "registry-1.docker.io".into(),
            repository: image.repository.clone(),
        },
        root: blob(&image.digest),
        manifest: blob(&format!("sha256:{}", "c".repeat(64))),
        platform: RegistryPlatform::Arm64,
    };
    assert!(service_image.is_pinned_by(&pin));
    let changes: [fn(&mut RegistryImageDescriptor); 3] = [
        |pin| pin.name.registry = "registry.example".into(),
        |pin| pin.name.repository = "library/other".into(),
        |pin| pin.root.digest = pin.manifest.digest.clone(),
    ];
    for change in changes {
        let mut wrong = pin.clone();
        change(&mut wrong);
        assert!(!service_image.is_pinned_by(&wrong));
    }
}

#[test]
fn an_image_is_named_in_exactly_one_way() {
    let read = |image: serde_json::Value| serde_json::from_value::<ServiceImage>(image);
    let id = Uuid::from_u128(1);
    let digest = registry_image().digest;
    assert_eq!(
        read(serde_json::json!({"id": id})).unwrap(),
        ImageRef { id }.into()
    );
    assert_eq!(
        read(serde_json::json!({
            "registry": "docker.io", "repository": "library/nginx",
            "digest": digest, "tag": "1.29",
        }))
        .unwrap(),
        ServiceImage::Registry(registry_image())
    );
    for refused in [
        serde_json::json!({"registry": "docker.io", "repository": "library/nginx", "tag": "1.29"}),
        serde_json::json!("docker.io/library/nginx:1.29"),
        serde_json::json!({}),
    ] {
        assert!(read(refused.clone()).is_err(), "{refused}");
    }
}

#[test]
fn environment_variables_are_unique_and_bounded() {
    let variable = |name: &str, value: &str| EnvironmentVariable {
        name: name.into(),
        value: value.into(),
    };
    let with = |variables: Vec<EnvironmentVariable>| {
        accepts(|container| container.environment = Some(variables))
    };
    assert!(with(Vec::new()));
    assert!(with(vec![
        variable("_LOG_LEVEL2", "info"),
        variable("empty", ""),
        variable("TEXT", "two lines\nand = signs"),
    ]));
    let numbered = |count: usize, value: &str| {
        (0..count)
            .map(|index| variable(&format!("NAME_{index:02}"), value))
            .collect::<Vec<_>>()
    };
    assert!(with(numbered(MAX_ENVIRONMENT_VARIABLES, "")));
    assert!(!with(numbered(MAX_ENVIRONMENT_VARIABLES + 1, "")));
    // Seven bytes of name and 4089 of value: four fill the budget exactly.
    assert!(with(numbered(4, &"v".repeat(4089))));
    assert!(!with(numbered(4, &"v".repeat(4090))));
    for refused in [
        vec![variable("", "x")],
        vec![variable("1ST", "x")],
        vec![variable("WITH-DASH", "x")],
        vec![variable("A=B", "x")],
        vec![variable(&"N".repeat(129), "x")],
        vec![variable("NUL", "a\0b")],
        vec![variable("LONG", &"v".repeat(4097))],
        vec![variable("TWICE", "1"), variable("TWICE", "2")],
    ] {
        assert!(!with(refused.clone()), "{refused:?}");
    }
}

fn volume(path: &str) -> ServiceVolumeRef {
    ServiceVolumeRef {
        id: Uuid::from_u128(77),
        destination: Some(path.into()),
    }
}

#[test]
fn folders_are_apart_and_outside_what_the_system_provides() {
    for path in [
        "/data",
        "/var/lib/mysql",
        "/var/lib/database/data",
        "/home/node/.n8n",
        "/etc/caddy",
        "/etc/hosts.d",
        "/usr/share/App_1",
        "/processes",
        "/runner",
    ] {
        assert!(service_volume_destination_valid(path), "{path}");
        assert!(accepts(
            |container| container.temporary_folders = Some(vec![path.into()])
        ));
    }
    let long = format!("/{}", "a".repeat(64));
    let deep = "/abc".repeat(65);
    for path in [
        "",
        "/",
        "data",
        "/data/",
        "/a//b",
        "/a/./b",
        "/a/../b",
        "/a b",
        "/a\n",
        "/a:b",
        "/a,b",
        "/var",
        "/usr",
        "/etc",
        "/lib64",
        "/proc/x",
        "/proc",
        "/sys/fs",
        "/dev/shm",
        "/run",
        "/run/secrets",
        "/run/app",
        "/tmp",
        "/tmp/x",
        "/etc/hosts",
        "/etc/resolv.conf",
        &long,
        &deep,
    ] {
        assert!(!service_volume_destination_valid(path), "{path}");
        assert!(!accepts(
            |container| container.temporary_folders = Some(vec![path.into()])
        ));
    }
    for (volumes, temporary, valid) in [
        (
            vec!["/var/lib/app"],
            vec!["/var/cache/app", "/var/lib/app2"],
            true,
        ),
        (vec!["/data"], vec!["/data"], false),
        (vec!["/data"], vec!["/data/cache"], false),
        (vec!["/data/files"], vec!["/data"], false),
        (vec![], vec!["/a", "/b", "/a/c"], false),
    ] {
        let accepted = accepts(|container| {
            container.volumes = volumes.iter().map(|path| volume(path)).collect();
            container.temporary_folders = Some(temporary.iter().map(|&path| path.into()).collect());
        });
        assert_eq!(accepted, valid, "{volumes:?} {temporary:?}");
    }
    let many = |count: usize| {
        accepts(|container| {
            container.temporary_folders = Some((0..count).map(|n| format!("/t{n}")).collect());
        })
    };
    assert!(many(MAX_TEMPORARY_FOLDERS) && !many(MAX_TEMPORARY_FOLDERS + 1));
}

#[test]
fn a_health_path_is_one_request_line_and_a_model_has_an_id() {
    let with = |change: &dyn Fn(&mut ServiceContainer)| {
        let mut service = service();
        change(&mut service.containers[0]);
        service.valid_workload() == Ok(true)
    };
    let path = |path: &str| {
        with(&|container| container.health_check.as_mut().unwrap().path = Some(path.into()))
    };
    for good in ["/", "/health", "/v1/health?full=1&x=%20"] {
        assert!(path(good), "{good:?}");
    }
    for bad in [
        "",
        "health",
        "/a b",
        "/a\r\nHost: other",
        "/a#b",
        "/\u{e9}",
        &format!("/{}", "a".repeat(256)),
    ] {
        assert!(!path(bad), "{bad:?}");
    }
    let model = |id| with(&|container| container.model = Some(ServiceModelRef { id }));
    assert!(model(Uuid::from_u128(1)) && !model(Uuid::nil()));
}

#[test]
fn a_secret_variable_has_one_source_and_needs_a_newer_host() {
    let secret = |variable: Option<&str>| ServiceSecretRef {
        id: Uuid::from_u128(4),
        environment_variable: variable.map(Into::into),
    };
    let with = |variables: &[Option<&str>]| {
        let secrets = variables.iter().map(|name| secret(*name)).collect();
        move |container: &mut ServiceContainer| container.secrets = secrets
    };
    assert!(accepts(with(&[None, Some("TOKEN"), Some("_other2")])));
    let longest = "A".repeat(128);
    assert!(accepts(with(&[Some(&longest)])));
    let longer = "A".repeat(129);
    for refused in ["", "2ND", "TO-KEN", "A=B", "A B", "A\0", &longer] {
        assert!(!accepts(with(&[Some(refused)])), "{refused:?}");
    }
    assert!(!accepts(with(&[Some("TOKEN"), Some("TOKEN")])));
    // Nor twice over the plain settings and the secrets.
    let plain = |name: &'static str| {
        move |container: &mut ServiceContainer| {
            container.secrets = vec![secret(Some("TOKEN"))];
            container.environment = Some(vec![EnvironmentVariable {
                name: name.into(),
                value: "plain".into(),
            }]);
        }
    };
    assert!(accepts(plain("OTHER")));
    assert!(!accepts(plain("TOKEN")));

    let mut service = service();
    service.containers[0].secrets = vec![secret(None)];
    let files = BTreeSet::from([SERVICE_SECRETS_FEATURE.to_owned()]);
    assert!(service.supported_by(&files));
    // A service that does not use it is stored and compared as before.
    assert_eq!(
        serde_json::to_value(&service.containers[0].secrets).unwrap(),
        serde_json::json!([{"id": Uuid::from_u128(4)}])
    );
    service.containers[0].secrets = vec![secret(Some("TOKEN"))];
    assert!(!service.supported_by(&files));
    assert!(service.supported_by(&SERVICE_FEATURES.map(Into::into).into()));
}

#[test]
fn only_the_new_inputs_need_a_newer_host() {
    let none = BTreeSet::new();
    let feature = |name: &str| BTreeSet::from([name.to_owned()]);
    let plain = service();
    assert!(plain.required_features().is_empty() && plain.supported_by(&none));

    let mut named = service();
    named.containers[0].image = ServiceImage::Registry(registry_image());
    assert!(named.supported_by(&feature(SERVICE_IMAGE_FEATURE)));
    assert!(!named.supported_by(&none) && !named.supported_by(&feature("other")));

    // An earlier host drops even an empty list, and its launch then differs.
    let mut configured = service();
    configured.containers[0].environment = Some(Vec::new());
    assert!(configured.supported_by(&feature(SERVICE_ENVIRONMENT_FEATURE)));
    assert!(!configured.supported_by(&feature(SERVICE_IMAGE_FEATURE)));

    // So are a place for files that it would refuse, and a bare program name.
    let changes: [fn(&mut ServiceContainer); 3] = [
        |container| container.temporary_folders = Some(vec!["/cache".into()]),
        |container| container.command = Some(vec!["server".into()]),
        |container| container.volumes = vec![volume("/var/lib/mysql")],
    ];
    for change in changes {
        let mut service = service();
        change(&mut service.containers[0]);
        assert_eq!(service.valid_workload(), Ok(true));
        assert!(service.supported_by(&feature(SERVICE_FOLDERS_FEATURE)));
        assert!(!service.supported_by(&feature(SERVICE_ENVIRONMENT_FEATURE)));
        assert!(service.for_earlier_host().supported_by(&none));
    }
    let mut known = service();
    known.containers[0].volumes = vec![volume("/data")];
    known.containers[0].command = Some(vec!["/bin/server".into()]);
    assert!(known.supported_by(&none));
    assert_eq!(
        known.for_earlier_host().containers[0].volumes,
        known.containers[0].volumes
    );

    let mut modelled = service();
    let model = Uuid::from_u128(9);
    modelled.containers[0].model = Some(ServiceModelRef { id: model });
    assert_eq!(modelled.model_ids(), BTreeSet::from([model]));
    assert!(modelled.supported_by(&feature(SERVICE_MODEL_FEATURE)));
    assert!(!modelled.supported_by(&none));

    let mut asked = service();
    asked.containers[0].health_check.as_mut().unwrap().path = Some("/health".into());
    assert!(asked.supported_by(&feature(SERVICE_HTTP_CHECK_FEATURE)));
    assert!(!asked.supported_by(&none));

    named.containers[0].model = modelled.containers[0].model;
    named.containers[0].health_check = asked.containers[0].health_check.clone();
    named.containers[0].environment = configured.containers[0].environment.clone();
    assert!(!named.supported_by(&feature(SERVICE_IMAGE_FEATURE)));
    assert!(named.supported_by(&SERVICE_FEATURES.map(Into::into).into()));
    // A host without a connection now is not outdated, so only the setting counts.
    named.internet_access = true;
    let older = [SERVICE_ENVIRONMENT_FEATURE, SERVICE_IMAGE_FEATURE];
    assert!(!named.supported_by(&older.map(Into::into).into()));
    assert!(named.supported_by(&SERVICE_FEATURES.map(Into::into).into()));

    let mut database = service();
    database.engine = Some(PluginName::new("test_queue").unwrap());
    assert!(database.supported_by(&feature("test_queue")));
    assert!(!database.supported_by(&feature(SERVICE_IMAGE_FEATURE)));
    assert_eq!(database.for_earlier_host(), service());

    let earlier = named.for_earlier_host();
    assert!(earlier.supported_by(&none));
    assert_eq!(
        earlier.containers[0].image,
        ImageRef {
            id: named.containers[0].image.key()
        }
        .into()
    );
}

#[test]
fn image_names_read_as_people_type_them() {
    let digest = format!("sha256:{}", "a".repeat(64));
    let pinned = format!("ghcr.io/acme/app@{digest}");
    let both = format!("nginx:1.29@{digest}");
    for (text, registry, repository, tag, reference) in [
        (
            "nginx",
            "docker.io",
            "library/nginx",
            Some("latest"),
            "registry-1.docker.io/library/nginx:latest".to_owned(),
        ),
        (
            " grafana/grafana:12.1 ",
            "docker.io",
            "grafana/grafana",
            Some("12.1"),
            "registry-1.docker.io/grafana/grafana:12.1".into(),
        ),
        (
            "registry.example:5000/a/b/c",
            "registry.example:5000",
            "a/b/c",
            Some("latest"),
            "registry.example:5000/a/b/c:latest".into(),
        ),
        (&pinned, "ghcr.io", "acme/app", None, pinned.clone()),
        (
            &both,
            "docker.io",
            "library/nginx",
            Some("1.29"),
            format!("registry-1.docker.io/library/nginx@{digest}"),
        ),
    ] {
        let name = ImageName::parse(text).unwrap_or_else(|| panic!("{text}"));
        assert_eq!(
            (&*name.registry, &*name.repository, name.tag.as_deref()),
            (registry, repository, tag),
            "{text}"
        );
        assert_eq!(name.reference(), reference);
        assert!(ServiceImage::Registry(name.pinned(digest.clone())).valid());
    }
    let long = "a".repeat(600);
    for text in [
        "",
        ":",
        "@",
        "/",
        "Nginx",
        "nginx:",
        "nginx@sha256:12",
        "nginx:a b",
        "localhost/app",
        "127.0.0.1/app",
        "[::1]:5000/app",
        "2130706433.1/app",
        "https://ghcr.io/acme/app",
        "user:pass@ghcr.io/acme/app",
        "ghcr.io/../app",
        "ghcr.io/acme/app?x=1",
        "ghcr.io/",
        &long,
    ] {
        assert_eq!(ImageName::parse(text), None, "{text}");
    }
}
