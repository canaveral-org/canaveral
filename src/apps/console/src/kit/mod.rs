//! The controls the Console uses, in its own terms. This module is the only
//! one that names GPUI Kit's component library, so the library can be changed
//! here. Everything else uses GPUI, which the Kit re-exports, and this module.

pub mod app_menu;
mod app_tile;
mod arrows;
pub(crate) mod bars;
mod button;
pub mod canvas_controls;
mod caption;
pub mod card;
mod cards;
mod charts;
mod choice;
mod clipboard;
mod colors;
mod description;
pub(crate) mod detail_panel;
mod dialog;
pub use dialog::open_centered_dialog;
mod field;
pub(crate) mod find;
pub mod gauge;
pub mod hue;
mod layout;
mod list_row;
pub mod log_view;
mod look;
pub mod machine;
pub mod mark;
pub mod measure;
pub mod menu;
mod message;
pub mod meter;
mod miniature;
mod paint;
pub mod panel_navigation;
mod portrait;
pub mod review;
pub mod ring;
mod said;
pub mod screen;
mod scroll;
pub mod search;
mod section;
mod setting_row;
pub mod system;
mod tab;
pub mod text_size;
pub mod theme;
mod theme_store;
pub mod tile;
pub mod timeline;

use gpui_kit::{base::actions::Cancel, App, KeyBinding, Window};
use std::rc::Rc;

pub(crate) use button::{
    action, action_sized, button, icon_button_sized, main_action, pagination, pressable,
};
pub use button::{button_of, icon_button, views, ButtonKind, ButtonState, Pressable, Tool};
pub use caption::caption;
pub(crate) use choice::check;
pub use choice::{choice, choice_check};
pub(crate) use clipboard::once_secret;
pub use clipboard::{copy, copy_button, SelectableCode};
pub use description::{Description, Identity};
pub(crate) use dialog::open_dialog_with_footer;
pub use dialog::{close_dialog, has_dialog, open_dialog};
pub use field::Field;
pub use layout::{height, is_low, is_narrow};
pub(crate) use message::Removal;
pub use message::{
    badge, health_heading, live, note, nothing_found, paragraphs, signed_out, LiveText,
};
pub(crate) use scroll::scrolling_gestures;
pub(crate) use scroll::{focus_frame, indexed_sections, scrollbar};
pub use scroll::{indexed_scroll, scroll_to, scrolling, scrolling_page};
pub use section::{fields, group, section, table, title, wide_section};
pub(crate) use section::{row, section_with};

pub use app_tile::{open_button, star, AppTile};
pub use arrows::between_cards;
pub use bars::{tabs, MainAction, Place};
pub use cards::{
    card, card_head, card_title, cards, empty, most_beside, panel_width, person_head,
    project_picture, quiet, quiet_line, side_panel, technical, wide_cards,
};
pub(crate) use cards::{
    card_text, columns, details, disclosure, facts, large_cards, named_technical, overview, person,
    quiet_name, side_panel_of, small_cards, spoken, technical_in, uneven_cards,
};
pub(crate) use charts::chart_grid;
pub use charts::{chart, copies, meter, ring, sparkline};
pub(crate) use charts::{counted, joined, waiting_for_chart};
pub use gpui_kit::component::IconName as Icon;
pub use layout::{bar, column, line, page, split, Gap};
pub(crate) use list_row::leading_items;
pub use list_row::{items, Item};
pub use look::{kind_color, palette, status, symbol_tile, Assets, Symbol};
pub use menu::RowAction;
pub use menu::{more, pick, Pick};
pub(crate) use menu::{pick_compact, pick_field};
pub use miniature::Picture;
pub use said::{announce, announced, announcement, problem, Announced};
pub use setting_row::{setting_rows, SettingRow};
pub use tab::TabSpace;
pub use text_size::{in_points, points};

pub use colors::colors;

/// Prepares the component library and its theme.
pub fn init(cx: &mut App) {
    gpui_kit::init(cx);
    menu::init(cx);
    // Tab would leave a menu open behind it, where Escape no longer closes it.
    cx.bind_keys(["tab", "shift-tab"].map(|key| KeyBinding::new(key, Cancel, Some("PopupMenu"))));
    theme::init(cx);
}

pub type OnSelect = Rc<dyn Fn(&mut Window, &mut App)>;
