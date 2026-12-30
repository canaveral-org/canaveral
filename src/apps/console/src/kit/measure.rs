//! The Console's sizes at 100%. Space and type grow with the text. Edges and
//! corners belong to the surface and keep their size.

use gpui_kit::{px, rems, App, Pixels, Rems};

pub(super) const REM: f32 = 16.;
pub(super) const MONOSPACE: f32 = 12.5;

pub(super) const fn scaled(points: f32) -> Rems {
    rems(points / REM)
}

pub(super) fn centred(space: Rems, size: Rems) -> Rems {
    rems((space.0 - size.0) / 2.)
}

pub const NONE: Rems = scaled(0.);
pub const XS: Rems = scaled(4.);
pub const SM: Rems = scaled(8.);
pub const MD: Rems = scaled(12.);
pub const LG: Rems = scaled(16.);
pub const XL: Rems = scaled(24.);

pub const BAR: Rems = scaled(48.);
pub const BAR_BUTTON: Rems = scaled(32.);
pub const ICON: Rems = scaled(16.);
pub const ICON_SMALL: Rems = scaled(12.);
pub const ICON_LARGE: Rems = scaled(20.);
pub const SIDEBAR: Rems = scaled(208.);
pub const PANEL: Rems = scaled(520.);
pub(super) const PANEL_HEAD_TOP: Rems = scaled(20.);
pub(super) const PANEL_HEAD_BOTTOM: Rems = scaled(14.);
pub(super) fn rem_size(cx: &App) -> Pixels {
    px(REM * f32::from(super::text_size::percent(cx)) / 100.)
}
pub(super) const VERSION_BADGE: Rems = scaled(68.);
pub(super) const VERSION_EDGE_TINT: f32 = 0.35;
pub(super) const VERSION_BADGE_TINT: f32 = 0.4;
pub(super) const VERSION_GROUND_TINT: f32 = 0.065;
pub(super) const HIDDEN: f32 = 0.;
pub(super) const VISIBLE: f32 = 1.;
pub const CANVAS_BLOCK: f32 = 208.;
pub const CANVAS_GRID: f32 = 16.;
pub const CANVAS_ROOMY_WIDTH: f32 = 1600.;
pub const CANVAS_ROOMY_HEIGHT: f32 = 900.;
pub const CANVAS_START: f32 = 4. * CANVAS_GRID;
pub const CANVAS_HEAD: f32 = 56.;
pub const CANVAS_STATE: f32 = 56.;
pub const CANVAS_PART_ROW: f32 = 32.;
pub const CANVAS_DETAIL_STEP: f32 = 17.7;
pub const CANVAS_TEXT_SIZE: f32 = 12.5;
pub const CANVAS_TEXT_START: f32 = 48.;
pub const CANVAS_ICON_CENTRE: f32 = 26.;
pub const CANVAS_ICON: f32 = 20.;
pub const CANVAS_CHANGE_ICON: f32 = 16.;
pub const CANVAS_ARROW: f32 = 8.;
pub const CANVAS_MAP_HEIGHT: f32 = 72.;
pub const CANVAS_FACT_MIN: f32 = 140.;
pub const CANVAS_MAP_WIDTH: f32 = 120.;
pub(super) const SHORT_RAIL_TARGET: Rems = scaled(24.);
pub const BLOCK: Rems = scaled(CANVAS_BLOCK);
pub const GRID: Rems = scaled(CANVAS_GRID);
pub const ROW: Rems = scaled(56.);
pub const MENU: Rems = scaled(320.);
pub(super) const RAIL_CARET: Rems = scaled(14.);
pub(super) const COUNT_ICON: Rems = scaled(14.);
pub(super) const METER_HEIGHT: Rems = scaled(4.);
pub(super) const RESERVATION_HEIGHT: Rems = scaled(6.);
pub(super) const LIMIT_DASHES: [Pixels; 2] = [px(4.), px(3.)];

pub const PAGE_TITLE: Rems = scaled(23.);
pub const PANEL_TITLE: Rems = scaled(21.);
pub const HEADING: Rems = scaled(14.5);
pub const BODY: Rems = scaled(14.);
pub const DETAIL: Rems = scaled(12.5);
pub const MONO: Rems = scaled(MONOSPACE);

pub const MARK_CORNER: Pixels = px(2.);
pub(super) const CONTROL_RADIUS: usize = 7;
pub const CONTROL_CORNER: Pixels = px(CONTROL_RADIUS as f32);
pub const CARD_CORNER: Pixels = px(9.);
pub(super) const BLOCK_RADIUS: f32 = 10.;
pub const BLOCK_CORNER: Pixels = px(BLOCK_RADIUS);
pub const FRAME_CORNER: Pixels = px(11.);
pub(super) const DIALOG_RADIUS: usize = 14;
pub const DIALOG_CORNER: Pixels = px(DIALOG_RADIUS as f32);
pub const ROUND: Pixels = px(9999.);
pub const EDGE: Pixels = px(1.);

pub const CARD_PADDING: Rems = LG;
pub(super) const PREVIEW_HEIGHT: Rems = scaled(160.);
pub(super) const PREVIEW_CAUSE: Rems = scaled(80.);
pub(super) const THEME_TILE_WIDTH: Rems = scaled(152.);
pub(super) const APP_PREVIEW: Rems = scaled(320.);
pub(super) const PREVIEW_TILE: Rems = scaled(24.);
pub(super) const PREVIEW_TILE_MIN: Rems = scaled(12.);
pub(super) const PREVIEW_ICON_MIN: Rems = SM;
pub(super) const PREVIEW_GAP: Rems = scaled(4.);
pub(super) const PREVIEW_MARK: f32 = 4.;
pub(super) const PREVIEW_MARK_SURROUND: f32 = 6.;
pub(super) const STATUS_MARK: f32 = 8.;
pub(super) const SETTING_ROWS: Rems = scaled(720.);
pub(super) const SETTING_CARD: Rems = scaled(560.);
pub(super) const SETTING_NAME: Rems = scaled(120.);
pub(super) const SETTING_NAME_WIDE: Rems = scaled(200.);
pub(super) const SETTING_WRAP: Rems = scaled(480.);
pub(super) const SETTING_CONTENT: Rems = Rems(SETTING_WRAP.0 - SETTING_NAME_WIDE.0);
pub(super) const SETTING_MIN: Rems = scaled(280.);
pub(super) const SETTING_LINE: Rems = scaled(24.);
pub(super) const SETTING_NOTE_LINE: Rems = scaled(18.);
pub(super) const FIELD_NAME: Rems = scaled(128.);
pub(super) const PARAGRAPH: Rems = scaled(512.);
pub(super) const DIALOG_WIDTH: Rems = scaled(448.);
pub(super) const REVIEW_SENTENCE: Rems = scaled(200.);
pub(super) const FORM_COLUMNS: u16 = 2;
pub(super) const INDEX_WINDOW: f32 = 720.;
pub(super) const CHART_WIDTH: Rems = scaled(220.);
pub(super) const HEADING_GROW: f32 = 4096.;
pub(super) const CHART_LABEL_LINES: usize = 2;
pub(super) const CHART_LABEL_LINE: Rems = scaled(18.);
pub(super) const CHART_LABEL: Rems = Rems(CHART_LABEL_LINE.0 * CHART_LABEL_LINES as f32);
pub(super) const CHART_VALUE_LINE: Rems = scaled(20.);
pub(super) const CHART_CAPTION: Rems = Rems(CHART_LABEL.0 + CHART_VALUE_LINE.0);
pub(super) const CHART_SCALE_LINE: Rems = scaled(18.);
pub(super) const SECRET_BOX: Rems = scaled(64.);

pub(super) const WIDE_WINDOW: f32 = 900.;
pub(super) const LOW_WINDOW: f32 = 400.;
pub(super) const PANEL_WINDOW: f32 = 640.;

// Small offsets that sit inside a control or against a painted line.
pub(super) const ORIGIN: Pixels = px(0.);
pub(super) const MAP_FALLBACK_INSET: Pixels = px(260.);
pub(super) const DOUBLE_EDGE: Pixels = px(2.);
pub(super) const STROKE: Pixels = px(1.5);
pub(super) const DOT_CORNER: Pixels = px(2.5);
pub(super) const DASH: Pixels = px(3.);
pub(super) const DASH_SPACE: Pixels = px(4.);
pub(super) const WINDOW_MARGIN: Pixels = px(8.);
pub(super) const OUTER_INSET: Pixels = px(16.);
/// The track lies over the row, alongside its contents.
pub(super) const ROW_SCROLLBAR_WIDTH: Pixels = px(16.);
pub(super) const EDGE_INSET: Rems = scaled(1.);
pub(super) const XXS: Rems = scaled(2.);
pub(super) const DENSE_INSET: Rems = scaled(6.);
/// Beside the words of a menu without an edge.
pub(super) const PICK_INSET: Rems = scaled(10.);
pub(super) const INDEX_INSET: Rems = scaled(5.);
pub(super) const HINT: Rems = scaled(11.);

pub(super) const GAUGE_MARK: Rems = scaled(1.5);
pub(super) const GAUGE_MIN: Rems = scaled(3.);
pub(super) const COPY_DOT: Rems = scaled(9.);
pub(super) const TICK_HEIGHT: Rems = scaled(10.);
pub(super) const AXIS_TICK: Rems = scaled(18.);
pub(super) const PLOT_HEIGHT: Rems = scaled(56.);
pub(super) const CHART_HEIGHT: Rems =
    Rems(CHART_CAPTION.0 + PLOT_HEIGHT.0 + CHART_SCALE_LINE.0 + 2. * SM.0);
pub(super) const HISTORY_MARK_WIDTH: Rems = scaled(36.);
pub(super) const OUTLINE_HEIGHT: Rems = scaled(88.);
pub(super) const OUTLINE_WIDTH: Rems = scaled(232.);

pub(super) const CANVAS_CHANGE_BAR: Rems = scaled(320.);
pub(super) const CANVAS_ACTION_LABEL_MIN: f32 = 200.;
pub(super) const CANVAS_ACTION_LABEL_WITH_BAR_MIN: f32 = 720.;
pub(super) const CANVAS_ACTION_BESIDE_BAR_MIN: f32 = 560.;
pub(super) const CANVAS_ACTION_ICON_SPACE: Rems = scaled(136.);
pub(super) const CANVAS_ACTION_LABEL_SPACE: Rems = scaled(192.);
pub(super) const CANVAS_CHANGE_LINE: Rems = scaled(20.);
pub(super) const CANVAS_CHANGE_LINES: usize = 2;
pub(super) const CANVAS_CHANGE_ICON_INSET: Rems = scaled(2.);
pub(super) const CANVAS_TOOL_COMPACT: Rems = scaled(22.);
pub(super) const CANVAS_CHANGE_BUTTON: Rems = scaled(28.);
pub(super) fn canvas_change_inset(text_scale: f32) -> Pixels {
    px(CANVAS_GRID * text_scale) - EDGE
}

pub(super) const CONTROL_LARGE: Rems = scaled(40.);
pub(super) const WIDE_CONTROL: Rems = scaled(192.);
pub(super) const ACCOUNT_MENU_ROW: Rems = scaled(34.);
pub(super) const MENU_TIP_ANCHOR: Rems = scaled(44.);
pub(super) const MENU_MIN: Rems = scaled(180.);
pub(super) const MENU_MAX_PIXELS: Pixels = px(320.);
pub(super) const SHORT_MENU: Rems = scaled(248.);
pub(super) const INDEX_WIDTH: Rems = scaled(120.);
pub(crate) const PANEL_INDEX: Rems = scaled(128.);
pub(super) const VARIABLE_NAME: Rems = scaled(144.);
pub(super) const NARROW_CONTENT: Rems = scaled(256.);
pub(super) const EDIT_CONTENT: Rems = scaled(384.);
pub(super) const FIND_HEIGHT: Rems = scaled(300.);
pub(super) const LOG_TIME: Rems = scaled(60.);
pub(super) const LOG_FILTER: Rems = scaled(110.);
pub(super) const LOG_BODY_MIN: Rems = scaled(170.);
pub(super) const LOG_MESSAGE_INSET: Rems = scaled(14.);
pub(super) const LOG_SEARCH: Rems = scaled(280.);
pub(super) const LOG_KEY_STEP: Pixels = px(36.);
pub(super) const LOG_TOOLBAR_WIDE: f32 = 640.;
pub(super) const LOG_FIRST_ESTIMATE: Rems = scaled(42.);
pub(super) const LOG_LATER_ESTIMATE: Rems = scaled(38.);
pub(super) const LOG_FRAME_COMPACT_GAP: Pixels = px(2.);
pub(super) const LOG_TOOLBAR_COMPACT_GAP: Pixels = px(4.);
pub(super) const LOG_OVERSCAN: Pixels = px(280.);
pub(super) const LOG_LINE: Rems = scaled(17.);
pub(super) const LOG_SPACE: Rems = Rems(DETAIL.0 * 0.6);
pub(super) const HEALTH_MARK: f32 = 14.;
/// A diamond of this size is as wide as a small icon.
pub(super) const FOLD_MARK: f32 = 9.6;
/// What the text area of the toolkit keeps free beside its text.
pub(super) const TEXT_AREA_INSET: Pixels = px(10.);
pub(super) const MACHINE_DRAWING: f32 = 54.;
pub(super) const MACHINE_DRAWING_HEIGHT: f32 = 38.;
pub(super) const MACHINE_GRID: Rems = scaled(420.);
pub(super) const MAP_SUMMARY_MIN: f32 = 280.;
pub(super) const MAP_SUMMARY_GAP: f32 = 16.;
pub(super) const MAP_KEY_WIDTH: f32 = 210.;
pub(super) const MAP_DENSE_DRAWING: f32 = 34.;
pub(super) const MAP_DENSE_GAUGE_POINTS: f32 = 18.;
pub(super) const MAP_DENSE_GAUGE: Rems = scaled(MAP_DENSE_GAUGE_POINTS);
pub(super) const MAP_ADD_HEIGHT: Rems = scaled(120.);
pub(super) const MACHINE_PANEL_DRAWING: f32 = 64.;
pub(super) const MACHINE_PANEL_GAUGE: f32 = 56.;
pub(super) const MACHINE_PANEL_BAR: Rems = scaled(92.);
pub(super) const MACHINE_BAR_NUMBER: Rems = scaled(32.);
pub(super) const MACHINE_MIN: Rems = scaled(188.);
pub(super) const MACHINE_MAX: Rems = scaled(280.);
pub(super) const GRID_MIN: Rems = scaled(260.);
pub(super) const GRID_MAX: Rems = scaled(400.);
pub(super) const PREVIEW_CARD_MIN: Rems = scaled(224.);
pub(super) const SAMPLE_CARD_MIN: Rems = scaled(360.);
pub(super) const SAMPLE_CARD_MAX: Rems = scaled(460.);

// What lies under a line or an opaque mark.
pub(super) const MACHINE_CASE: f32 = 0.07;
pub(super) const MACHINE_DETAIL: f32 = 0.32;
pub(super) const MACHINE_PORT: f32 = 0.8;
pub(super) const MACHINE_BOARD: f32 = 0.22;
pub(super) const MACHINE_METAL: f32 = 0.5;
pub(super) const DISABLED_CONTROL: f32 = 0.5;
pub(super) const CHART_FILL: f32 = 0.14;
pub(super) const TIMELINE_FILL: f32 = 0.16;
pub(super) const TILE_FILL: f32 = 0.06;
pub(super) const RESERVATION_MARK: f32 = 0.75;

// The service checklist and the rules between log lines.
pub(super) const CHECKLIST_WIDTH: Rems = scaled(280.);
pub(super) const CHECKLIST_HEIGHT_SHARE: f32 = 0.44;
pub(super) const LOG_NOTICE_INSET: Pixels = px(14.);
pub(super) const LOG_DIVIDER_START: Pixels = px(10.);
pub(super) const LOG_DIVIDER_END: Pixels = px(12.);
