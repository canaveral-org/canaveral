//! Appearance is local to the Console and can be used without a pointer.

mod common;

use std::{fs, os::unix::fs::PermissionsExt as _};

use canaveral_console::{
    kit::{self, theme},
    model::{
        palette::{Appearance, Contrast, Rgb},
        route::Route,
        text::{CANCEL, TRY_AGAIN, appearance as words},
        themes::{BuiltIn, Choice, Mode, Theme, Themes},
    },
};
use common::{Fixture, open, press, said_aloud, settle, spoken, visit, walk, walk::Tree};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, TestAppContext, VisualTestContext, test::TestWindowExt as _,
};

fn focus(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    let tree = Tree::read(cx, window);
    let node = tree
        .nodes
        .iter()
        .find(|node| node.name == name && node.is_enabled())
        .unwrap_or_else(|| panic!("no control named {name:?}: {:?}", tree.nodes));
    assert!(walk::go_to(cx, window, node), "Tab did not reach {name:?}");
}

fn choose(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    focus(cx, window, name);
    press(cx, window, &["enter"]);
}

fn enter(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str, value: &str) {
    focus(cx, window, name);
    press(cx, window, &["secondary-a"]);
    cx.update_window(window, |_, window, cx| window.input(value, cx))
        .unwrap();
    settle(cx);
}

fn says(cx: &mut TestAppContext, window: AnyWindowHandle, words: &str) {
    let said = said_aloud(cx, window);
    assert!(
        said.iter().any(|message| message.trim() == words),
        "{words:?} missing in {said:?}"
    );
}

#[gpui_kit::test]
async fn the_keyboard_chooses_a_theme_for_each_system_appearance(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(4);
    let (window, shell) = open(cx, fixture.connection()).await;
    visit(cx, window, &shell, Route::Appearance);
    choose(cx, window, words::CLAY);
    choose(cx, window, words::HARBOUR);
    says(cx, window, &words::chosen(words::HARBOUR));
    choose(cx, window, words::LIGHT);
    says(cx, window, &words::chosen(words::LIGHT));
    cx.update(|cx| {
        assert_eq!(
            kit::palette(cx),
            &theme::derive(&BuiltIn::Clay.theme(), Contrast::Usual).palette
        );
        theme::apply(Appearance::Dark, cx);
        assert_eq!(theme::shown(cx), Appearance::Light);
    });
    choose(cx, window, words::DARK);
    says(cx, window, &words::chosen(words::DARK));
    cx.update(|cx| theme::apply(Appearance::Light, cx));
    assert_eq!(cx.update(|cx| theme::shown(cx)), Appearance::Dark);
    choose(cx, window, words::AS_SYSTEM);
    cx.update(|cx| {
        assert_eq!(theme::shown(cx), Appearance::Light);
        theme::apply(Appearance::Dark, cx);
        assert_eq!(
            kit::palette(cx),
            &theme::derive(&BuiltIn::Harbour.theme(), Contrast::Usual).palette
        );
        kit::system::set_contrast(Contrast::More, cx);
        assert_eq!(
            kit::palette(cx),
            &theme::derive(&BuiltIn::Harbour.theme(), Contrast::More).palette
        );
        theme::apply(Appearance::Light, cx);
        assert_eq!(
            kit::palette(cx),
            &theme::derive(&BuiltIn::Clay.theme(), Contrast::More).palette
        );
    });
}

#[gpui_kit::test]
async fn themes_can_be_made_changed_copied_and_deleted_with_keys(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(4);
    let (window, shell) = open(cx, fixture.connection()).await;
    visit(cx, window, &shell, Route::Appearance);
    VisualTestContext::from_window(window, cx)
        .simulate_resize(canaveral_console::window_options().window_min_size.unwrap());
    cx.update(|cx| kit::text_size::set(200, cx));
    choose(cx, window, words::ADD);
    let shown = spoken(cx, window);
    for label in [words::NAME, words::BACKGROUND, words::TEXT, words::ACCENT] {
        assert!(shown.contains(label), "{label:?} is missing");
    }
    enter(cx, window, words::NAME, "My grey");
    enter(cx, window, words::BACKGROUND, "#777777");
    enter(cx, window, words::TEXT, "#777777");
    says(cx, window, words::MOVED);
    choose(cx, window, words::SAVE);
    says(cx, window, words::SAVED);
    choose(cx, window, words::NEUTRAL_LIGHT);
    choose(cx, window, "My grey");
    says(cx, window, &words::chosen("My grey"));

    choose(cx, window, &words::for_theme(words::EDIT, "My grey"));
    enter(cx, window, words::NAME, "Unkept");
    press(cx, window, &["escape"]);
    assert_eq!(
        cx.update(|cx| theme::choices(cx).own()[0].name().to_owned()),
        "My grey"
    );

    choose(cx, window, &words::for_theme(words::EDIT, "My grey"));
    enter(cx, window, words::NAME, "My theme");
    enter(cx, window, words::ACCENT, "#247584");
    choose(cx, window, words::SAVE);
    choose(cx, window, &words::for_theme(words::COPY_ONE, "My theme"));
    says(cx, window, words::COPIED);
    let text = cx.read_from_clipboard().unwrap().text().unwrap();
    let copied = Theme::from_text(&text).unwrap();
    assert_eq!(copied.name(), "My theme");
    assert_eq!(copied.accent, Some(Rgb(0x0024_7584)));

    let delete = words::for_theme(words::DELETE, "My theme");
    choose(cx, window, &delete);
    assert!(spoken(cx, window).contains(&words::delete("My theme")));
    assert_eq!(Tree::read(cx, window).focused().unwrap().name, CANCEL);
    press(cx, window, &["enter"]);
    assert_eq!(cx.update(|cx| theme::choices(cx).own().len()), 1);
    choose(cx, window, &delete);
    choose(cx, window, words::DELETE);
    says(cx, window, words::DELETED);
    assert!(cx.update(|cx| theme::choices(cx).own().is_empty()));
}

#[gpui_kit::test]
async fn copying_and_pasting_theme_text_validates_before_saving(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(4);
    let (window, shell) = open(cx, fixture.connection()).await;
    visit(cx, window, &shell, Route::Appearance);
    choose(cx, window, words::DARK);
    choose(cx, window, words::COPY);
    says(cx, window, words::COPIED);
    let text = cx.read_from_clipboard().unwrap().text().unwrap();
    assert_eq!(Theme::from_text(&text), Ok(BuiltIn::NeutralDark.theme()));
    choose(cx, window, words::IMPORT);
    enter(
        cx,
        window,
        words::THEME_TEXT,
        r##"{"name":"From text","background":"red","text":"#fff000"}"##,
    );
    choose(cx, window, words::SAVE);
    says(
        cx,
        window,
        words::error(canaveral_console::model::themes::ThemeError::Background),
    );
    assert!(cx.update(|cx| theme::choices(cx).own().is_empty()));
    let pasted = r##"{"name":"From text","background":"#111111","text":"#eeeeee","accent":"#7bcee1","extra":false}"##;
    enter(cx, window, words::THEME_TEXT, pasted);
    press(cx, window, &["secondary-enter"]);
    says(cx, window, words::SAVED);
    cx.update(|cx| {
        assert_eq!(
            theme::choices(cx).own(),
            &[Theme::from_text(pasted).unwrap()]
        );
        assert_eq!(theme::choices(cx).choice(Appearance::Dark), Choice::Own(0));
    });
}

#[gpui_kit::test]
async fn appearance_survives_a_restart_and_recovers_from_a_damaged_file(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(12);
    let file = fixture.connection().appearance_file().unwrap();
    let (window, shell) = open(cx, fixture.connection()).await;
    visit(cx, window, &shell, Route::Appearance);
    choose(cx, window, words::CLAY);
    choose(cx, window, words::MOSS);
    choose(cx, window, words::DARK);
    for (path, expected) in [(file.as_path(), 0o600), (file.parent().unwrap(), 0o700)] {
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            expected
        );
    }
    let mut restarted = cx.new_app();
    let (window, shell) = open(&mut restarted, fixture.connection()).await;
    visit(&mut restarted, window, &shell, Route::Appearance);
    restarted.update(|cx| {
        assert_eq!(theme::choices(cx).mode, Mode::Dark);
        assert_eq!(
            theme::choices(cx).chosen(Appearance::Light),
            BuiltIn::Clay.theme()
        );
        assert_eq!(
            theme::choices(cx).chosen(Appearance::Dark),
            BuiltIn::Moss.theme()
        );
        assert_eq!(
            kit::palette(cx),
            &theme::derive(&BuiltIn::Moss.theme(), Contrast::Usual).palette
        );
    });
    fs::write(&file, "{").unwrap();
    let mut damaged = cx.new_app();
    let (window, shell) = open(&mut damaged, fixture.connection()).await;
    settle(&mut damaged);
    visit(&mut damaged, window, &shell, Route::Appearance);
    assert!(spoken(&mut damaged, window).contains(words::DAMAGED));
    damaged.update(|cx| {
        assert_eq!(theme::choices(cx).mode, Mode::System);
        assert_eq!(
            theme::choices(cx).chosen(Appearance::Light),
            BuiltIn::NeutralLight.theme()
        );
        assert_eq!(
            theme::choices(cx).chosen(Appearance::Dark),
            BuiltIn::NeutralDark.theme()
        );
    });
    choose(&mut damaged, window, words::MOSS);
    let backup = file.with_file_name("themes.damaged.json");
    assert_eq!(fs::read_to_string(&backup).unwrap(), "{");
    assert!(spoken(&mut damaged, window).contains("themes.damaged.json"));
    choose(&mut damaged, window, words::CLAY);
    assert!(spoken(&mut damaged, window).contains("themes.damaged.json"));
    choose(&mut damaged, window, words::DISMISS);
    assert!(damaged.update(|cx| theme::notice(cx).is_none()));

    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(&backup, &file).unwrap();
    choose(&mut damaged, window, words::DARK);
    says(&mut damaged, window, words::WRITE_FAILED);
    choose(&mut damaged, window, words::HARBOUR);
    damaged.update(|cx| {
        assert_eq!(theme::choices(cx).mode, Mode::Dark);
        assert_eq!(
            theme::choices(cx).chosen(Appearance::Dark),
            BuiltIn::Harbour.theme()
        );
    });
    assert_eq!(fs::read_link(&file).unwrap(), backup);
    visit(&mut damaged, window, &shell, Route::Account);
    assert!(damaged.update(|cx| theme::notice(cx).is_none()));
}

#[gpui_kit::test]
async fn a_failed_save_at_the_largest_text_shows_the_error_below_its_field(
    cx: &mut TestAppContext,
) {
    use gpui_kit::test::TestQueryExt as _;

    let fixture = Fixture::signed_in();
    fixture.answer_every_read(4);
    let (window, shell) = open(cx, fixture.connection()).await;
    visit(cx, window, &shell, Route::Appearance);
    VisualTestContext::from_window(window, cx)
        .simulate_resize(canaveral_console::window_options().window_min_size.unwrap());
    cx.update(|cx| kit::text_size::set(200, cx));
    choose(cx, window, words::ADD);
    enter(cx, window, words::NAME, "Test");
    enter(cx, window, words::ACCENT, "#e6501b");
    choose(cx, window, words::SAVE);
    says(cx, window, words::ORANGE);
    assert_eq!(
        Tree::read(cx, window).focused().unwrap().name,
        words::ACCENT
    );
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let elements = window.elements();
        let scroll = window
            .find_all("scroll-area")
            .into_iter()
            .filter(|it| it.visible())
            .min_by(|a, b| {
                a.bounds()
                    .size
                    .height
                    .partial_cmp(&b.bounds().size.height)
                    .unwrap()
            })
            .expect("the form has its own scroll area");
        let error = elements
            .iter()
            .find(|it| it.label() == Some(words::ORANGE) && it.visible())
            .expect("the error is visible");
        let field = elements
            .iter()
            .find(|it| it.label() == Some(words::ACCENT) && it.focused() == Some(true))
            .expect("the accent field has focus");
        assert!(field.bounds().bottom() <= error.bounds().top());
        assert!(error.bounds().bottom() <= scroll.bounds().bottom() + gpui_kit::px(1.));
    })
    .unwrap();
}

#[gpui_kit::test]
async fn a_second_console_sees_choices_after_its_window_becomes_active(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(12);
    let (window, shell) = open(cx, fixture.connection()).await;
    let mut second = cx.new_app();
    let (other, other_shell) = open(&mut second, fixture.connection()).await;
    visit(cx, window, &shell, Route::Appearance);
    visit(&mut second, other, &other_shell, Route::Appearance);
    choose(cx, window, words::CLAY);
    choose(&mut second, other, words::MOSS);
    cx.update(|cx| {
        assert_eq!(
            theme::choices(cx).chosen(Appearance::Dark),
            BuiltIn::NeutralDark.theme()
        );
    });
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    settle(cx);
    cx.update(|cx| {
        assert_eq!(
            theme::choices(cx).chosen(Appearance::Light),
            BuiltIn::Clay.theme()
        );
        assert_eq!(
            theme::choices(cx).chosen(Appearance::Dark),
            BuiltIn::Moss.theme()
        );
    });
}

#[gpui_kit::test]
async fn changes_that_could_not_be_saved_go_along_with_the_next_one(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(8);
    let file = fixture.connection().appearance_file().unwrap();
    let folder = file.parent().unwrap();
    let (window, shell) = open(cx, fixture.connection()).await;
    visit(cx, window, &shell, Route::Appearance);
    choose(cx, window, words::CLAY);

    let writable = |mode| fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();
    writable(0o500);
    choose(cx, window, words::ADD);
    enter(cx, window, words::NAME, "Mine");
    enter(cx, window, words::BACKGROUND, "#101820");
    enter(cx, window, words::TEXT, "#f0f4f8");
    choose(cx, window, words::SAVE);
    says(cx, window, words::WRITE_FAILED);
    choose(cx, window, words::DARK);
    choose(cx, window, TRY_AGAIN);
    // It still says so, and nothing that was made is gone.
    says(cx, window, words::WRITE_FAILED);
    visit(cx, window, &shell, Route::Account);
    visit(cx, window, &shell, Route::Appearance);
    assert!(spoken(cx, window).contains(words::WRITE_FAILED));
    let kept = |themes: &Themes| {
        assert_eq!(themes.mode, Mode::Dark);
        assert_eq!(themes.chosen(Appearance::Light), BuiltIn::Clay.theme());
        assert_eq!(themes.chosen(Appearance::Dark).name(), "Mine");
        assert_eq!(themes.own().len(), 1);
    };
    cx.update(|cx| kept(theme::choices(cx)));
    let (saved, _) = Themes::recovering(&fs::read_to_string(&file).unwrap());
    assert_eq!((saved.mode, saved.own().len()), (Mode::System, 0));

    writable(0o700);
    choose(cx, window, TRY_AGAIN);
    says(cx, window, words::KEPT);
    assert!(!spoken(cx, window).contains(words::WRITE_FAILED));
    cx.update(|cx| kept(theme::choices(cx)));
    kept(&Themes::recovering(&fs::read_to_string(&file).unwrap()).0);
}

#[gpui_kit::test]
async fn an_edit_of_a_theme_that_changed_elsewhere_says_so_on_the_page(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(12);
    let (window, shell) = open(cx, fixture.connection()).await;
    visit(cx, window, &shell, Route::Appearance);
    choose(cx, window, words::ADD);
    enter(cx, window, words::NAME, "Shared");
    enter(cx, window, words::BACKGROUND, "#101820");
    enter(cx, window, words::TEXT, "#f0f4f8");
    choose(cx, window, words::SAVE);
    let mut second = cx.new_app();
    let (other, other_shell) = open(&mut second, fixture.connection()).await;
    visit(&mut second, other, &other_shell, Route::Appearance);

    let change = words::for_theme(words::EDIT, "Shared");
    choose(cx, window, &change);
    choose(&mut second, other, &change);
    enter(&mut second, other, words::NAME, "Renamed");
    choose(&mut second, other, words::SAVE);
    enter(cx, window, words::NAME, "Edited");
    choose(cx, window, words::SAVE);
    let notice = |cx: &mut TestAppContext| cx.update(|cx| theme::notice(cx));
    assert_eq!(notice(cx).as_deref(), Some(words::EDIT_CHANGED));
    assert!(spoken(cx, window).contains(words::EDIT_CHANGED));

    choose(
        &mut second,
        other,
        &words::for_theme(words::DELETE, "Renamed"),
    );
    choose(&mut second, other, words::DELETE);
    choose(cx, window, "Renamed");
    assert_eq!(notice(cx).as_deref(), Some(words::ALREADY_GONE));
    choose(cx, window, words::DARK);
    assert_eq!(notice(cx), None);
}

#[gpui_kit::test]
async fn a_kept_change_that_finds_its_theme_changed_says_so(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(12);
    let file = fixture.connection().appearance_file().unwrap();
    let folder = file.parent().unwrap();
    let writable = |mode| fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();
    let (window, shell) = open(cx, fixture.connection()).await;
    visit(cx, window, &shell, Route::Appearance);
    choose(cx, window, words::ADD);
    enter(cx, window, words::NAME, "Shared");
    enter(cx, window, words::BACKGROUND, "#101820");
    enter(cx, window, words::TEXT, "#f0f4f8");
    choose(cx, window, words::SAVE);
    let mut second = cx.new_app();
    let (other, other_shell) = open(&mut second, fixture.connection()).await;
    visit(&mut second, other, &other_shell, Route::Appearance);

    writable(0o500);
    choose(cx, window, &words::for_theme(words::DELETE, "Shared"));
    choose(cx, window, words::DELETE);
    says(cx, window, words::WRITE_FAILED);
    writable(0o700);
    let change = words::for_theme(words::EDIT, "Shared");
    choose(&mut second, other, &change);
    enter(&mut second, other, words::NAME, "Renamed");
    choose(&mut second, other, words::SAVE);

    choose(cx, window, TRY_AGAIN);
    says(cx, window, words::ALREADY_GONE);
    let shown = spoken(cx, window);
    assert!(shown.contains("Renamed") && shown.contains(words::ALREADY_GONE));
    assert!(!shown.contains(words::WRITE_FAILED));
    assert_eq!(
        cx.update(|cx| theme::notice(cx)).as_deref(),
        Some(words::ALREADY_GONE)
    );
}
