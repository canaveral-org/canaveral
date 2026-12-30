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
pub(crate) mod machine_map;
pub(crate) mod machine_panel;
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
pub(crate) mod theme_preview;
#[cfg_attr(target_arch = "wasm32", path = "theme_store_web.rs")]
mod theme_store;
pub mod tile;
pub mod timeline;

use gpui_kit::{base::actions::Cancel, App, KeyBinding, Window};
use std::rc::Rc;

pub(crate) use button::{
    action, action_sized, button, icon_button_sized, main_action, pagination, pressable,
};
pub use button::{
    add_button, button_of, detail_link, icon_button, inline_button, views, ButtonKind, ButtonState,
    Pressable, Tool,
};
pub use caption::caption;
pub(crate) use choice::check;
pub use choice::{choice, choice_check};
pub use clipboard::{copy, copy_button, copy_line, secret_box, SelectableCode};
pub use description::{Description, Identity};
pub(crate) use dialog::{change_footer, open_dialog_with_footer};
pub use dialog::{close_dialog, has_dialog, open_dialog};
pub use field::Field;
pub use layout::{height, is_low, is_narrow};
pub(crate) use message::Removal;
pub use message::{
    badge, health_heading, live, note, note_in_card, nothing_found, page_note, paragraphs,
    retained_read, signed_out, time_label, LiveText,
};
pub(crate) use scroll::{
    focus_frame, indexed_sections, scrollbar, scrolling_gestures, RevealBounds,
};
pub use scroll::{indexed_scroll, scroll_to, scrolling, scrolling_page};
pub use section::{fields, group, section, title, wide_section};
pub(crate) use section::{row, section_with};

pub(crate) use app_tile::app_preview;
pub use app_tile::{open_button, star, AppTile};
pub use arrows::between_cards;
pub use bars::{detail_heading, heading as page_heading, tabs, MainAction, Place};
pub use cards::{
    card, card_head, card_title, empty, grid, most_beside, panel_width, person_head,
    project_picture, quiet, quiet_line, setting_card, side_panel, technical, GridSize,
};
pub(crate) use cards::{
    card_text, disclosure, disclosure_in, facts, named_technical, overview, quiet_name,
    side_panel_of, small_cards, spoken, technical_in, uneven_cards,
};
pub(crate) use charts::chart_grid;
pub use charts::{chart, copies, meter, ring, sparkline};
pub(crate) use charts::{counted, joined, waiting_for_chart};
pub use gpui_kit::component::IconName as Icon;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use layout::form_width;
pub use layout::{bar, column, line, page, split, Gap};
pub(crate) use layout::{column_body, field_columns, inset, panel_slot};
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
