//! How long an image stays that nothing uses, and which one goes first when
//! a new one needs the room.
use super::*;
use crate::registry::unused;
use canaveral_domain_container::ProjectImage;
use std::time::Duration;

const HOUR: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

impl Machine {
    async fn sweep(&self, passed: Duration) -> usize {
        let reserved = BTreeSet::new();
        let removed = unused::sweep(&self.engine, &self.checks, &reserved, passed).await;
        removed.unwrap()
    }

    /// Makes room until this machine has no more than `images`.
    async fn make_room(&self, images: usize, needed: &[&ProjectImage]) -> usize {
        self.room(images, needed, &BTreeSet::new()).await
    }

    async fn room(
        &self,
        images: usize,
        needed: &[&ProjectImage],
        reserved: &BTreeSet<String>,
    ) -> usize {
        let needed = needed.iter().copied().cloned().collect();
        let enough = || self.engine.kept(|kept| kept.images.len()) <= images;
        let (engine, checks) = (&self.engine, &self.checks);
        let removed = unused::make_room(engine, checks, reserved, &needed, enough).await;
        removed.unwrap()
    }

    async fn unused(&self) -> BTreeSet<ProjectImage> {
        let reserved = BTreeSet::new();
        let images = unused::fetched(&self.engine, &self.checks, &reserved).await;
        images.unwrap()
    }

    async fn has(&self, pin: &ResolvedImage) -> bool {
        matches!(self.find(1, pin).await, LocalImage::Ready(_))
    }

    /// The container of a copy that was started is there.
    fn run(&self, copy: PulledImage) {
        let container = (
            copy.image_digest().as_str().to_owned(),
            copy.layers.last().unwrap().clone(),
        );
        self.engine.kept(|kept| kept.running.push(container));
    }
}

fn fetched(project: u128, pin: &ResolvedImage) -> ProjectImage {
    ProjectImage {
        project_id: scope(project).project.into(),
        digest: pin.root.digest.clone(),
    }
}

#[test]
fn an_image_stays_for_a_week_after_its_last_use() {
    run(async {
        let mut machine = Machine::new(app());
        let pin = machine.pin("v1").await;
        let copy = machine.start(1, &pin).await.unwrap();
        // Being started, then running: in use however long it takes.
        assert_eq!(machine.sweep(30 * DAY).await, 0);
        assert_eq!(machine.sweep(30 * DAY).await, 0);
        machine.run(copy);
        assert_eq!(machine.sweep(30 * DAY).await, 0);
        assert_eq!(machine.sweep(30 * DAY).await, 0);

        // The service stops. The time before that does not count.
        machine.engine.kept(|kept| kept.running.clear());
        assert_eq!(machine.sweep(30 * DAY).await, 0);
        assert_eq!(machine.sweep(7 * DAY - HOUR).await, 0);
        // The count outlives this program.
        machine.restart();
        machine.registry = None;
        assert_eq!(machine.sweep(Duration::ZERO).await, 0);
        assert!(machine.has(&pin).await);

        // One start without the registry, and the week begins again.
        machine.start(1, &pin).await.unwrap();
        for _ in 0..7 {
            assert_eq!(machine.sweep(DAY).await, 0);
        }
        assert!(machine.has(&pin).await);
        assert_eq!(machine.sweep(DAY).await, 1);
        assert!(!machine.has(&pin).await);
        machine.engine.kept(|kept| {
            assert!(kept.layers.is_empty());
            assert!(kept.blobs.is_empty());
        });
    });
}

#[test]
fn room_comes_first_from_images_that_no_service_has() {
    run(async {
        let mut machine = Machine::new(app());
        let [stopped, replaced, running] = [
            machine.pin("v1").await,
            machine.pin("v2").await,
            machine.pin("other").await,
        ];
        for pin in [&stopped, &replaced] {
            machine.start(1, pin).await.unwrap();
            machine.sweep(HOUR).await;
        }
        let copy = machine.start(1, &running).await.unwrap();
        machine.run(copy);
        let needed = fetched(1, &stopped);
        assert_eq!(
            machine.unused().await,
            BTreeSet::from([needed.clone(), fetched(1, &replaced)])
        );

        // The stopped service's image is unused for longer, and still stays.
        // An import that was cut off keeps no layer that has to go.
        machine.engine.kept(|kept| kept.leased = true);
        assert_eq!(machine.make_room(3, &[&needed]).await, 0);
        assert_eq!(machine.make_room(2, &[&needed]).await, 1);
        machine.engine.kept(|kept| assert_eq!(kept.layers.len(), 3));
        machine.registry = None;
        assert!(machine.has(&stopped).await);
        assert!(!machine.has(&replaced).await);

        // It goes when nothing else is left, and a running one never does.
        assert_eq!(machine.make_room(0, &[&needed]).await, 1);
        assert!(!machine.has(&stopped).await);
        assert!(machine.has(&running).await);
        assert_eq!(machine.make_room(0, &[]).await, 0);
    });
}

#[test]
fn room_comes_from_the_image_that_was_unused_for_longest() {
    run(async {
        let machine = Machine::new(app());
        let [first, second] = [machine.pin("v1").await, machine.pin("v2").await];
        // The name of an image says nothing about its age, so try both ways.
        for [older, newer] in [[&first, &second], [&second, &first]] {
            machine.start(1, older).await.unwrap();
            machine.sweep(HOUR).await;
            machine.start(1, newer).await.unwrap();
            machine.sweep(HOUR).await;
            // Another project's service has this digest, but its own image.
            let other = fetched(2, older);
            assert_eq!(machine.make_room(1, &[&other]).await, 1);
            assert!(!machine.has(older).await);
            assert!(machine.has(newer).await);
            assert_eq!(machine.make_room(0, &[]).await, 1);
        }
    });
}

#[test]
fn an_image_a_copy_is_starting_from_stays() {
    run(async {
        let machine = Machine::new(app());
        let pin = machine.pin("v1").await;
        let copy = machine.start(1, &pin).await.unwrap();
        assert!(machine.unused().await.is_empty());
        assert_eq!(machine.make_room(0, &[]).await, 0);
        drop(copy);
        // Found on this machine, and not unpacked or created yet.
        let LocalImage::Ready(copy) = machine.find(1, &pin).await else {
            panic!("the image is gone");
        };
        assert_eq!(machine.make_room(0, &[]).await, 0);
        // The journal still has a replica of it.
        let reserved = BTreeSet::from([copy.image_digest().as_str().to_owned()]);
        drop(copy);
        assert_eq!(machine.room(0, &[], &reserved).await, 0);
        assert_eq!(machine.make_room(0, &[]).await, 1);
    });
}
