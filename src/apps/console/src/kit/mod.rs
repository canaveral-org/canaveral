//! The controls the Console uses, in its own terms. This module is the only
//! one that names GPUI Kit's component library, so the library can be changed
//! here. Everything else uses GPUI, which the Kit re-exports, and this module.

pub mod app_menu;
mod app_tile;
mod arrows;
pub(crate) mod bars;
mod button;
mod caption;
pub mod card;
mod cards;
mod charts;
mod choice;
mod clipboard;
mod colors;
mod description;
mod dialog;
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
pub mod ring;
mod said;
pub mod screen;
mod scroll;
pub mod search;
mod section;
pub mod system;
mod tab;
pub mod text_size;
pub mod theme;
mod theme_store;
pub mod tile;
pub mod timeline;

use gpui_kit::{base::actions::Cancel, App, KeyBinding, Window};
use std::rc::Rc;

pub use button::{
    action, action_sized, button, button_of, danger_action, focus_action, icon_button,
    icon_button_sized, main_action, named_main_action, pressable, quiet_action, views, views_sized,
    ButtonKind, ButtonState, Pressable, Tool,
};
pub use caption::caption;
pub use choice::{check, choice, choice_check};
pub use clipboard::{copy, copy_button, SelectableCode};
pub use description::{Description, Identity};
pub use dialog::{
    close_dialog, has_dialog, open_dialog, open_dialog_while, open_dialog_with_footer,
};
pub use field::Field;
pub use layout::{height, is_low, is_narrow};
pub use message::{
    badge, health_heading, live, note, nothing_found, paragraphs, signed_out, LiveText,
};
pub use scroll::{focus_frame, indexed_scroll, indexed_sections, scroll_to, scrollbar, scrolling, scrolling_page};
pub(crate) use scroll::{scrolling_gestures, RevealBounds};
pub use section::{
    beside, fields, group, list, row, rows, section, section_with, table, title, wide_section,
    ListRow,
};

pub use app_tile::{open_button, star, AppTile};
pub use arrows::between_cards;
pub use bars::{tabs, MainAction, Place};
pub use cards::{
    card, card_head, card_text, card_title, cards, chart_head, columns, details, disclosure, empty,
    facts, large_cards, most_beside, named_technical, overview, person, person_head,
    project_picture, quiet, quiet_line, quiet_name, side_panel, side_panel_of, small_cards, spoken,
    technical, technical_in, ticks, uneven_cards, wide_cards,
};
pub use charts::{chart, copies, count, counted, joined, meter, ring, sparkline};
pub use gpui_kit::component::IconName as Icon;
pub use layout::{bar, column, line, page, split, Gap};
pub use list_row::{items, leading_items, Item};
pub use look::{kind_color, palette, status, symbol_tile, Assets, Symbol};
pub use menu::RowAction;
pub use menu::{more, pick, pick_compact, pick_field, Pick};
pub use miniature::{miniature, Picture};
pub use said::{announce, announced, announcement, problem, Announced};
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
