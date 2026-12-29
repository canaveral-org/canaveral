use super::database_tests::Fixture;
use super::*;

fn block(kind: CanvasKind, number: u128, x: i32, y: i32) -> CanvasPlace {
    CanvasPlace {
        kind,
        id: id(number),
        x,
        y,
    }
}

fn database(number: u128, x: i32, y: i32) -> CanvasPlace {
    block(CanvasKind::Database, number, x, y)
}

impl Fixture {
    fn add_databases(&mut self) {
        for number in [770, 771] {
            let create = Mutation::CreateDatabase {
                object: database_object(self.project, id(number)),
                spec: DatabaseSpec {
                    name: format!("database-{number}"),
                    engine: DatabaseEngine::Sqlite,
                    server: None,
                    file: None,
                },
                launch: None,
            };
            assert!(matches!(
                self.send(self.owner, None, create),
                Applied::Resource(_)
            ));
        }
    }

    fn place(&mut self, actor: Actor, places: &[CanvasPlace]) -> Applied {
        self.send(
            actor,
            None,
            Mutation::PlaceCanvasBlocks {
                project: self.project,
                places: places.to_vec(),
            },
        )
    }

    fn places(&self, actor: Actor) -> Result<Vec<CanvasPlace>, ErrorCode> {
        let kind = QueryKind::ProjectCanvas(self.project);
        match read_view(
            &self.tx,
            Query {
                actor,
                at: AT,
                kind,
            },
        )
        .unwrap()?
        .value
        {
            View::ProjectCanvas(canvas) => Ok(canvas.places),
            other => panic!("expected a canvas, got {other:?}"),
        }
    }
}

#[test]
fn a_move_keeps_every_other_block_where_it_is_for_everyone() {
    let mut f = Fixture::new();
    f.add_databases();
    assert_eq!(f.places(f.owner), Ok(vec![]));
    let first = [database(771, 340, 0), database(770, -20, 40)];
    assert_eq!(f.place(f.owner, &first), Applied::Empty);
    assert_eq!(f.place(f.owner, &[database(771, 680, 10)]), Applied::Empty);
    let expected = vec![database(770, -20, 40), database(771, 680, 10)];
    assert_eq!(f.places(f.owner), Ok(expected.clone()));

    // The places name services and databases, which only an admin may see.
    for actor in [f.member, f.viewer] {
        assert_eq!(f.places(actor), Err(ErrorCode::Forbidden));
        assert_eq!(
            f.place(actor, &[database(770, 0, 0)]),
            Applied::Rejected(ErrorCode::Forbidden)
        );
    }
    assert_eq!(
        f.place(f.other, &[database(770, 0, 0)]),
        Applied::Rejected(ErrorCode::NotFound)
    );
    assert_eq!(f.places(f.other), Err(ErrorCode::NotFound));
    assert_eq!(f.places(f.owner), Ok(expected));
}

#[test]
fn only_what_the_project_holds_keeps_a_place() {
    let mut f = Fixture::new();
    f.add_databases();
    // The same ID under another kind is another block, and is not there.
    let moved = [
        database(770, 0, 0),
        database(771, 340, 0),
        block(CanvasKind::Service, 770, 680, 0),
        block(CanvasKind::Vm, 770, 680, 0),
        block(CanvasKind::Route, 770, 680, 0),
        block(CanvasKind::Volume, 770, 680, 0),
        block(CanvasKind::Secret, 770, 680, 0),
    ];
    assert_eq!(f.place(f.owner, &moved), Applied::Empty);
    assert_eq!(f.places(f.owner), Ok(moved[..2].to_vec()));

    f.tx.put(
        RecordKey::Subject(Subject::Object(database_object(f.project, id(770)))),
        Record::Tombstone,
    )
    .unwrap();
    assert_eq!(f.place(f.owner, &[database(771, 0, 0)]), Applied::Empty);
    assert_eq!(f.places(f.owner), Ok(vec![database(771, 0, 0)]));
}

#[test]
fn a_canvas_refuses_places_it_cannot_keep() {
    let mut f = Fixture::new();
    f.add_databases();
    let placed = [database(770, CANVAS_EDGE, -CANVAS_EDGE)];
    assert_eq!(f.place(f.owner, &placed), Applied::Empty);
    let many: Vec<_> = (1..=MAX_CANVAS_PLACES as u128 + 1)
        .map(|number| database(number, 0, 0))
        .collect();
    for refused in [
        vec![],
        vec![database(770, CANVAS_EDGE + 1, 0)],
        vec![database(770, 0, i32::MIN)],
        vec![database(770, 0, 0), database(770, 10, 0)],
        vec![database(0, 0, 0)],
        many,
    ] {
        assert_eq!(
            f.place(f.owner, &refused),
            Applied::Rejected(ErrorCode::InvalidRequest)
        );
    }
    assert_eq!(f.places(f.owner), Ok(placed.to_vec()));
}

#[test]
fn moving_blocks_leaves_room_for_every_other_change() {
    let mut f = Fixture::new();
    f.add_databases();
    let (_, account) = put_person(&mut f.tx, 20, false);
    let owner = ReceiptPrincipal::Account(account);
    let ordinary = ReceiptBudget::Ordinary(owner);
    let used = maintenance::count(&f.tx, ordinary).unwrap();
    assert_eq!(f.place(f.owner, &[database(770, 0, 0)]), Applied::Empty);
    assert_eq!(maintenance::count(&f.tx, ordinary).unwrap(), used);

    fill_budget(&mut f.tx, ReceiptBudget::Canvas(owner), AT);
    assert_eq!(
        f.place(f.owner, &[database(770, 340, 0)]),
        Applied::Rejected(ErrorCode::ReceiptQuotaExceeded)
    );
    let create = Mutation::CreateDatabase {
        object: database_object(f.project, id(772)),
        spec: DatabaseSpec {
            name: "database-772".into(),
            engine: DatabaseEngine::Sqlite,
            server: None,
            file: None,
        },
        launch: None,
    };
    assert!(matches!(
        f.send(f.owner, None, create),
        Applied::Resource(_)
    ));

    let mut later = command(
        f.owner,
        900,
        None,
        Mutation::PlaceCanvasBlocks {
            project: f.project,
            places: vec![database(770, 680, 0)],
        },
    );
    // After the window of the last move that was let in.
    let now = maintenance::clock(&f.tx).unwrap().at;
    later.at = issuer_deadline(now, maintenance::SCHEDULER_RECEIPT_WINDOW).unwrap();
    assert_eq!(run(&mut f.tx, later), Applied::Empty);
    assert_eq!(f.places(f.owner), Ok(vec![database(770, 680, 0)]));
}

#[test]
fn a_removed_project_takes_its_canvas_along() {
    let mut f = Fixture::new();
    let project = f.foreign_project;
    let key = RecordKey::ProjectCanvas(project);
    f.tx.put(
        key.clone(),
        Record::ProjectCanvas(ProjectCanvas {
            places: vec![database(770, 0, 0)],
        }),
    )
    .unwrap();
    let removed = f.send(
        f.other,
        Some(1),
        Mutation::Delete {
            object: project_object(project),
        },
    );
    assert!(!matches!(removed, Applied::Rejected(_)), "{removed:?}");
    assert_eq!(f.tx.get(&key).unwrap(), None);
}

#[test]
fn a_snapshot_with_a_broken_canvas_is_refused() {
    let project = Fixture::new().project;
    let check = |key: &RecordKey, record: &Record| {
        crate::persistence::check_snapshot_row(key, record, id(1))
    };
    let key = RecordKey::ProjectCanvas(project);
    let canvas = |places: &[CanvasPlace]| {
        Record::ProjectCanvas(ProjectCanvas {
            places: places.to_vec(),
        })
    };
    let good = canvas(&[database(770, 0, 0), database(771, 0, 0)]);
    assert_eq!(check(&key, &good), Ok(()));
    let refused = Err("invalid project canvas row in snapshot");
    for record in [
        canvas(&[database(771, 0, 0), database(770, 0, 0)]),
        canvas(&[database(770, 0, 0), database(770, 0, 0)]),
        canvas(&[database(770, CANVAS_EDGE + 1, 0)]),
        Record::Tombstone,
    ] {
        assert_eq!(check(&key, &record), refused);
    }
    assert_eq!(check(&RecordKey::MeshFences, &good), refused);
}
