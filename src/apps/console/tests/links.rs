//! Connecting with a link, making one and the choice on the first screen,
//! against a fake API and profiles in a folder of their own.

mod common;

use std::time::{Duration, SystemTime};

use canaveral_console::{
    api::{Connection, Session, Settings},
    model::{errors, session as model, text},
    shell::Shell,
};
use canaveral_sdk::{
    ApiOrigin, CertificateProblem, ConnectionLink, LinkError, Uuid,
    stored::{ProfileName, StoreError},
    testing::FakeResponse,
};
use common::{
    Fixture, click, field, open, operations, profiles, retype, settle, spoken, state, value,
};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};
use serde_json::json;

const HOME: &str = "https://192.0.2.1:8443";
const CA: &[u8] = b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";

fn link(address: &str) -> String {
    let address = ApiOrigin::new(address.parse().unwrap()).unwrap();
    ConnectionLink::new(
        Uuid::from_u128(1),
        "Home lab",
        vec![address],
        Some(CA),
        ConnectionLink::DEFAULT_VALIDITY,
        SystemTime::now(),
    )
    .unwrap()
    .to_string()
}

/// The Console as it starts without any setting.
async fn first_start(
    cx: &mut TestAppContext,
    fixture: &Fixture,
) -> (AnyWindowHandle, Entity<Shell>) {
    start_with(cx, fixture, None).await
}

/// The Console as it starts with `CANAVERAL_CORE_PROFILE`, if that is set.
async fn start_with(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    profile: Option<&str>,
) -> (AnyWindowHandle, Entity<Shell>) {
    let api = fixture.api.clone();
    let connection = Connection::from_settings(Settings {
        profile: profile.map(Into::into),
        profiles_root: Some(fixture.profiles.root().to_owned()),
        ..Settings::default()
    })
    .with_clients(move |options| Ok(api.client_with(options)));
    let opened = open(cx, connection).await;
    settle(cx);
    opened
}

fn paste(cx: &mut TestAppContext, window: AnyWindowHandle, shell: &Entity<Shell>, link: &str) {
    let pasted = cx.update(|cx| shell.read(cx).connection().read(cx).link_fields(cx)[0].clone());
    retype(cx, window, &pasted, link);
    click(cx, window, "read-link");
}

fn attempt(cx: &mut TestAppContext) -> model::Attempt {
    cx.update(|cx| Session::global(cx).read(cx).attempt().clone())
}

/// The API at an address says that nobody is signed in.
fn answer(fixture: &Fixture) {
    let refusal = FakeResponse::problem(401, "unauthenticated");
    fixture.api.reply("getMe", refusal);
}

#[gpui_kit::test]
async fn a_new_computer_connects_with_a_link(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = first_start(cx, &fixture).await;
    let tree = spoken(cx, window);
    for choice in [
        text::start::CREATE,
        text::start::CONNECT,
        text::start::THIS_COMPUTER,
    ] {
        assert!(tree.contains(choice), "{tree}");
    }
    assert!(!tree.contains(text::PASSWORD), "no form before the choice");
    // The Console can be updated before there is a cluster.
    assert!(tree.contains(text::update::SECTION), "{tree}");

    click(cx, window, "connect-cluster");
    assert!(!spoken(cx, window).contains(text::update::SECTION));
    paste(cx, window, &shell, "https://192.0.2.1:8443");
    let wording = errors::link(LinkError::NotALink);
    assert_eq!(attempt(cx), model::Attempt::Failed(wording.clone()));
    assert!(spoken(cx, window).contains(wording.what.as_ref()));

    answer(&fixture);
    paste(cx, window, &shell, &link(HOME));
    let tree = spoken(cx, window);
    assert!(tree.contains(HOME), "the address is shown first: {tree}");
    assert_eq!(fixture.profiles.list().unwrap(), Vec::new());

    let name = cx.update(|cx| shell.read(cx).connection().read(cx).link_fields(cx)[1].clone());
    assert_eq!(value(cx, &name), "Home lab");
    retype(cx, window, &name, "At home");
    click(cx, window, "accept-link");
    let saved = fixture.profiles.list().unwrap();
    assert_eq!(saved[0].title(), "At home");
    assert_eq!(saved[0].ca_certificate.as_deref(), Some(CA));
    let tree = spoken(cx, window);
    let title = text::sign_in_to("At home");
    assert!(tree.contains(&title), "now the sign-in: {tree}");
    assert!(tree.contains(text::PASSWORD), "{tree}");
    // The cluster was only asked whether it is there.
    assert_eq!(operations(&fixture), ["getMe"]);
}

#[gpui_kit::test]
async fn a_false_cluster_is_noticed_before_the_sign_in(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = first_start(cx, &fixture).await;
    click(cx, window, "connect-cluster");
    fixture
        .api
        .refuse_certificate("getMe", CertificateProblem::Untrusted);
    paste(cx, window, &shell, &link(HOME));
    let wording = errors::certificate(CertificateProblem::Untrusted);
    assert!(spoken(cx, window).contains(wording.what.as_ref()));
    assert_eq!(attempt(cx), model::Attempt::Failed(wording));
    assert_eq!(fixture.profiles.list().unwrap(), Vec::new());
    assert!(!spoken(cx, window).contains(text::PASSWORD));
}

/// What a form refused before does not hide what is wrong with the link.
#[gpui_kit::test]
async fn an_earlier_refusal_does_not_hide_a_false_cluster(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = first_start(cx, &fixture).await;
    click(cx, window, "this-computer");
    click(cx, window, "sign-in");
    let refused = errors::ACCOUNT_ID_INVALID.what;
    assert!(spoken(cx, window).contains(refused.as_ref()));

    click(cx, window, "connect-cluster");
    assert!(!spoken(cx, window).contains(refused.as_ref()));
    fixture
        .api
        .refuse_certificate("getMe", CertificateProblem::Untrusted);
    paste(cx, window, &shell, &link(HOME));
    let tree = spoken(cx, window);
    let wording = errors::certificate(CertificateProblem::Untrusted);
    assert!(tree.contains(wording.what.as_ref()), "{tree}");
    assert!(!tree.contains(refused.as_ref()), "{tree}");
}

/// Every profile that the link changes is named before the person agrees.
#[gpui_kit::test]
async fn a_link_names_every_saved_cluster_that_it_moves(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let first = ConnectionLink::parse(&link(HOME), SystemTime::now()).unwrap();
    let origin = first.addresses()[0].clone();
    let connected = fixture.profiles.connect(&first, &origin, None, false);
    let mut second = fixture
        .profiles
        .get(connected.unwrap().name())
        .unwrap()
        .unwrap();
    second.name = ProfileName::new("second").unwrap();
    second.cluster_name = Some("As operator".into());
    fixture.profiles.save(&second).unwrap();
    let (window, shell) = first_start(cx, &fixture).await;
    click(cx, window, "connect-cluster");
    answer(&fixture);
    paste(cx, window, &shell, &link("https://192.0.2.9:8443"));
    let review = cx.update(|cx| Session::global(cx).read(cx).link_review().cloned());
    let model::LinkKind::Moved { title, from } = review.unwrap().kind else {
        panic!("the link moves both");
    };
    assert!(title.contains("Home lab") && title.contains("As operator"));
    assert_eq!(from, HOME);
}

#[gpui_kit::test]
async fn a_link_that_moves_a_cluster_asks_first_and_signs_out(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let first = ConnectionLink::parse(&link(HOME), SystemTime::now()).unwrap();
    let origin = first.addresses()[0].clone();
    fixture
        .profiles
        .connect(&first, &origin, None, false)
        .unwrap();
    fixture.sign_in_profile("home-lab", &origin);
    fixture.answer_me();
    let (window, shell) = first_start(cx, &fixture).await;

    click(cx, window, "connect-cluster");
    answer(&fixture);
    let moved = "https://192.0.2.9:8443";
    paste(cx, window, &shell, &link(moved));
    let tree = spoken(cx, window);
    assert!(tree.contains(HOME) && tree.contains(moved), "{tree}");
    let name = ProfileName::new("home-lab").unwrap();
    assert!(fixture.profiles.session(&name).load(&origin).is_ok());

    click(cx, window, "accept-link");
    let saved = fixture.profiles.get(&name).unwrap().unwrap();
    assert_eq!(saved.origin.to_string(), moved);
    assert!(!fixture.profiles.session(&name).path().exists());
    assert!(profiles(cx).iter().any(|row| row.current && !row.signed_in));
    // The start asked who it is, and then the link whether the cluster is there.
    assert_eq!(operations(&fixture), ["getMe", "getMe"]);
}

#[gpui_kit::test]
async fn a_link_offers_the_address_that_still_answers(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let first = ConnectionLink::parse(&link(HOME), SystemTime::now()).unwrap();
    let origin = first.addresses()[0].clone();
    fixture
        .profiles
        .connect(&first, &origin, None, false)
        .unwrap();
    let (window, shell) = first_start(cx, &fixture).await;
    click(cx, window, "connect-cluster");
    // The saved address is asked first and is gone, though the link lists it.
    fixture.api.disconnect("getMe");
    answer(&fixture);
    let second = "https://192.0.2.2:8443";
    let both = link(HOME).replace("&ca=", "&at=https%3A%2F%2F192.0.2.2%3A8443&ca=");
    paste(cx, window, &shell, &both);
    let tree = spoken(cx, window);
    assert!(tree.contains(text::start::REPLACE), "{tree}");
    assert!(tree.contains(second), "{tree}");
    click(cx, window, "accept-link");
    let saved = fixture.profiles.list().unwrap();
    assert_eq!(saved[0].origin.to_string(), second);
}

#[gpui_kit::test]
async fn an_operator_makes_a_link_for_someone_else(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let made = ConnectionLink::parse(&link(HOME), SystemTime::now()).unwrap();
    let origin = made.addresses()[0].clone();
    fixture
        .profiles
        .connect(&made, &origin, None, false)
        .unwrap();
    fixture.sign_in_profile("home-lab", &origin);
    fixture.answer_me();
    let (window, _) = first_start(cx, &fixture).await;
    assert!(matches!(state(cx), model::Session::SignedIn(_)));

    let installation = json!({
        "id": Uuid::from_u128(1), "name": "Home lab", "version": 1, "createdAt": 1_765_756_800,
    });
    fixture
        .api
        .reply("getInstallation", FakeResponse::new(200, installation));
    answer(&fixture);
    click(cx, window, "make-link");
    let tree = spoken(cx, window);
    assert!(
        tree.contains(&text::start::made_link("Home lab")[0]),
        "{tree}"
    );
    click(cx, window, "copy-link");
    let copied = cx.read_from_clipboard().unwrap().text().unwrap();
    let link = ConnectionLink::parse(&copied, SystemTime::now()).unwrap();
    assert_eq!(link.addresses(), made.addresses());
    assert_eq!(link.ca_certificate().as_deref(), Some(CA));
}

#[gpui_kit::test]
async fn the_cluster_on_this_computer_stays_one_step_away(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = first_start(cx, &fixture).await;
    click(cx, window, "create-cluster");
    assert!(spoken(cx, window).contains(&text::start::create_steps()[1]));
    click(cx, window, "this-computer");
    let id = field(cx, &shell, |screen| screen.sign_in_fields()[0].clone());
    assert_eq!(value(cx, &id), "");
    let tree = spoken(cx, window);
    assert!(tree.contains(text::SETUP_SECTION));
    // What the person chose already is not offered again.
    assert!(!tree.contains(text::start::THIS_COMPUTER), "{tree}");
}

/// With a saved cluster nobody is asked to sign in to an address that they
/// did not choose.
#[gpui_kit::test]
async fn a_saved_cluster_comes_before_the_ways_to_another(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    fixture.save_profile("lab", "https://canaveral.example");
    fixture.save_profile("work", "https://192.0.2.7:8443");
    let (window, _) = first_start(cx, &fixture).await;
    let tree = spoken(cx, window);
    let place = |words: &str| {
        let found = tree.find(&format!(r#""label": "{words}""#));
        found.unwrap_or_else(|| panic!("lacks {words}: {tree}"))
    };
    let order = [
        text::use_profile("lab"),
        text::start::THIS_COMPUTER.into(),
        text::start::CREATE.into(),
        text::start::CONNECT.into(),
    ]
    .map(|words| place(&words));
    assert!(order.is_sorted(), "{order:?}: {tree}");
    assert!(!tree.contains(text::PASSWORD), "{tree}");

    click(cx, window, "this-computer");
    let title = text::sign_in_to(model::THIS_COMPUTER);
    assert!(spoken(cx, window).contains(&title));
    click(cx, window, ("use", 0_usize));
    let tree = spoken(cx, window);
    assert!(tree.contains(&text::sign_in_to("lab")), "{tree}");
    // From a cluster in use the one on this computer is one step away too.
    click(cx, window, "this-computer");
    assert!(spoken(cx, window).contains(&title));
    assert!(fixture.api.requests().is_empty());
}

fn in_use(cx: &mut TestAppContext) -> Option<String> {
    cx.update(|cx| {
        let session = Session::global(cx).read(cx);
        let row = session.profiles().iter().find(|row| row.current);
        row.map(|row| row.name.clone())
    })
}

/// The Console starts where the person left it, on the only saved cluster if
/// it never ran before, and otherwise asks.
#[gpui_kit::test]
async fn the_last_used_cluster_opens_at_the_next_start(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    fixture.save_profile("lab", "https://canaveral.example");
    first_start(cx, &fixture).await;
    assert_eq!(in_use(cx).as_deref(), Some("lab"));

    fixture.save_profile("work", "https://192.0.2.7:8443");
    let (window, _) = first_start(cx, &fixture).await;
    assert_eq!(in_use(cx).as_deref(), Some("lab"));
    let index = profiles(cx).iter().position(|row| row.name == "work");
    click(cx, window, ("use", index.unwrap()));
    first_start(cx, &fixture).await;
    assert_eq!(in_use(cx).as_deref(), Some("work"));

    // It is gone, and two others are left: nobody chose between them.
    fixture.save_profile("home", "https://192.0.2.8:8443");
    let work = ProfileName::new("work").unwrap();
    fixture.profiles.remove(&work).unwrap();
    let (window, _) = first_start(cx, &fixture).await;
    assert_eq!(in_use(cx), None);
    let tree = spoken(cx, window);
    assert!(tree.contains(text::start::THIS_COMPUTER), "{tree}");
    assert!(!tree.contains(text::PASSWORD), "{tree}");
    assert!(fixture.api.requests().is_empty());
}

/// A last used cluster that cannot be read is named, with the reason. Another
/// one never takes its place, and it opens again once it can be read.
#[gpui_kit::test]
async fn a_damaged_last_used_cluster_does_not_open_another(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    fixture.save_profile("default", "https://canaveral.example");
    fixture.save_profile("work", "https://192.0.2.7:8443");
    let work = ProfileName::new("work").unwrap();
    fixture.profiles.set_last_used(&work).unwrap();
    let record = fixture.profiles.root().join("work/profile.json");
    let saved = std::fs::read(&record).unwrap();
    std::fs::write(&record, "{").unwrap();

    let (window, _) = first_start(cx, &fixture).await;
    assert_eq!(in_use(cx), None);
    let tree = spoken(cx, window);
    let wording = errors::store(StoreError::UnreadableProfile).unwrap();
    assert!(tree.contains(wording.what.as_ref()), "{tree}");
    let card = format!("work, {}", text::ADDRESS_LOST);
    assert!(tree.contains(&card), "{tree}");
    assert!(!tree.contains(text::PASSWORD), "{tree}");
    assert!(tree.contains(&text::use_profile("default")), "{tree}");
    assert_eq!(fixture.profiles.last_used(), Some(work));

    std::fs::write(&record, saved).unwrap();
    first_start(cx, &fixture).await;
    assert_eq!(in_use(cx).as_deref(), Some("work"));
}

/// A setting is for one start: it wins, and the next start without it opens
/// the cluster from before.
#[gpui_kit::test]
async fn a_set_profile_is_not_remembered(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    fixture.save_profile("lab", "https://canaveral.example");
    let origin = fixture.save_profile("work", "https://192.0.2.7:8443");
    fixture.sign_in_profile("work", &origin);
    fixture.answer_me();
    let lab = ProfileName::new("lab").unwrap();
    fixture.profiles.set_last_used(&lab).unwrap();

    start_with(cx, &fixture, Some("work")).await;
    assert_eq!(in_use(cx).as_deref(), Some("work"));
    assert_eq!(fixture.profiles.last_used(), Some(lab));
    first_start(cx, &fixture).await;
    assert_eq!(in_use(cx).as_deref(), Some("lab"));
}

/// Another program that removes the cluster in use, or another window that
/// uses another one, never moves this window to a cluster nobody chose here.
#[gpui_kit::test]
async fn an_open_console_stays_with_its_cluster(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    fixture.save_profile("lab", "https://canaveral.example");
    let (window, _) = first_start(cx, &fixture).await;
    fixture.save_profile("work", "https://192.0.2.7:8443");
    let [lab, work] = ["lab", "work"].map(|name| ProfileName::new(name).unwrap());
    fixture.profiles.set_last_used(&work).unwrap();
    cx.executor().advance_clock(Duration::from_secs(1));
    settle(cx);
    assert_eq!(in_use(cx).as_deref(), Some("lab"));

    fixture.profiles.remove(&lab).unwrap();
    cx.executor().advance_clock(Duration::from_secs(1));
    settle(cx);
    assert_eq!(in_use(cx), None);
    let tree = spoken(cx, window);
    assert!(!tree.contains(text::PASSWORD), "{tree}");
    click(cx, window, "this-computer");
    let title = text::sign_in_to(model::THIS_COMPUTER);
    assert!(spoken(cx, window).contains(&title));
    let profile = cx.update(|cx| Session::global(cx).read(cx).profile().map(str::to_owned));
    assert_eq!(profile.as_deref(), Some("default"));
}

/// A setting that gives the profile another address leads to another place,
/// which never carries the saved cluster's name.
#[gpui_kit::test]
async fn a_set_address_does_not_get_the_name_of_a_saved_cluster(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    fixture.save_profile("lab", "https://canaveral.example");
    // Another profile that cannot be read does not take the question away.
    fixture.save_profile("broken", "https://192.0.2.8:8443");
    let broken = fixture.profiles.root().join("broken/profile.json");
    std::fs::write(broken, "{").unwrap();
    let api = fixture.api.clone();
    let connection = Connection::from_settings(Settings {
        api: Some("https://192.0.2.7:8443".into()),
        profile: Some("lab".into()),
        profiles_root: Some(fixture.profiles.root().to_owned()),
        ..Settings::default()
    })
    .with_clients(move |options| Ok(api.client_with(options)));
    let (window, _) = open(cx, connection).await;
    settle(cx);
    let tree = spoken(cx, window);
    assert!(!tree.contains(&text::sign_in_to("lab")), "{tree}");
    assert!(tree.contains(&text::use_profile("lab")), "{tree}");
    // Signing in would replace the saved cluster, so the person agrees first.
    let row = profiles(cx).remove(0);
    assert!(tree.contains(&text::replaced(&row)[0]), "{tree}");
    assert!(!tree.contains(text::PASSWORD), "{tree}");
    assert!(!tree.contains(text::SETUP_SECTION), "{tree}");
    click(cx, window, "replace-saved");
    let tree = spoken(cx, window);
    let title = text::sign_in_to("https://192.0.2.7:8443");
    assert!(tree.contains(&title), "{tree}");
    let saved = fixture.profiles.readable();
    assert_eq!(saved[0].origin.to_string(), "https://canaveral.example");
}

#[gpui_kit::test]
async fn an_address_with_a_public_certificate_needs_no_file(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = first_start(cx, &fixture).await;
    click(cx, window, "this-computer");
    click(cx, window, "add-profile");
    let [name, address, _] = cx.update(|cx| shell.read(cx).connection().read(cx).profile_fields());
    retype(cx, window, &name, "lab");
    retype(cx, window, &address, "https://canaveral.example");
    click(cx, window, "save-profile");
    let saved = fixture.profiles.list().unwrap();
    assert_eq!(saved[0].origin.to_string(), "https://canaveral.example");
    assert_eq!(saved[0].ca_certificate, None);
}

/// The form for an address by hand is open below the ways to another cluster.
#[gpui_kit::test]
async fn a_way_to_another_cluster_opens_over_the_form_by_hand(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    fixture.save_profile("lab", "https://canaveral.example");
    let (window, shell) = first_start(cx, &fixture).await;
    click(cx, window, "add-profile");
    let [name, ..] = cx.update(|cx| shell.read(cx).connection().read(cx).profile_fields());
    retype(cx, window, &name, "work");

    click(cx, window, "connect-cluster");
    assert_eq!(common::focused(cx, window), text::start::LINK);
    let tree = spoken(cx, window);
    assert!(tree.contains(&text::start::link_intro()[0]), "{tree}");
    assert!(!tree.contains(text::SAVE_PROFILE), "{tree}");

    // What was typed is still there.
    click(cx, window, "start-back");
    click(cx, window, "add-profile");
    assert_eq!(value(cx, &name), "work");

    click(cx, window, "create-cluster");
    let tree = spoken(cx, window);
    assert!(tree.contains(&text::start::create_steps()[1]), "{tree}");
    assert!(!tree.contains(text::SAVE_PROFILE), "{tree}");
}
