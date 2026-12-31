//! The tile of an app: its picture, name, one sentence and how it does.

use super::measure;
use gpui_kit::{
    AnyElement, App, AssetSource as _, ClickEvent, ElementId, IntoElement, ParentElement as _,
    Styled as _, Window,
    assets::{IconName as Drawing, icon_assets},
    component::{
        ActiveTheme as _, Disableable as _, Icon as Svg, IconName, StyledExt as _,
        button::{Button, ButtonVariants as _},
        label::Label,
    },
    div,
};

use canaveral_sdk::types::AppIcon;

use super::{
    cards::card,
    look::{hsla, palette, status},
};
use crate::model::{errors::Wording, look::Tone};

pub(crate) fn app_preview(tile: impl IntoElement) -> impl IntoElement {
    div().max_w(measure::APP_PREVIEW).child(tile)
}

// Only these are put in the application, of the more than a thousand there are.
icon_assets!(
    Pictures,
    [
        AppWindow,
        BookOpen,
        Calendar,
        Camera,
        ChartColumn,
        Code,
        FileText,
        Folder,
        Gamepad2,
        House,
        ListChecks,
        Mail,
        MessageCircle,
        Music,
        ShoppingBag,
        Video,
    ]
);

/// The picture of an app. One that this Console does not know gets the plain one.
fn picture(icon: &AppIcon) -> Svg {
    let name = match icon {
        AppIcon::Book => Drawing::BookOpen,
        AppIcon::Calendar => Drawing::Calendar,
        AppIcon::Camera => Drawing::Camera,
        AppIcon::Chart => Drawing::ChartColumn,
        AppIcon::Chat => Drawing::MessageCircle,
        AppIcon::Checklist => Drawing::ListChecks,
        AppIcon::Code => Drawing::Code,
        AppIcon::Document => Drawing::FileText,
        AppIcon::Folder => Drawing::Folder,
        AppIcon::Game => Drawing::Gamepad2,
        AppIcon::Home => Drawing::House,
        AppIcon::Mail => Drawing::Mail,
        AppIcon::Music => Drawing::Music,
        AppIcon::Shop => Drawing::ShoppingBag,
        AppIcon::Video => Drawing::Video,
        AppIcon::App | AppIcon::Unknown(_) => Drawing::AppWindow,
    };
    let svg = Pictures.load(&name.path()).ok().flatten();
    Svg::default().data(&svg.expect("every icon is one of the pictures"))
}

/// What a tile shows. The buttons come with [`AppTile::with`].
pub struct AppTile {
    pub icon: AppIcon,
    pub name: String,
    pub description: String,
    pub tone: Tone,
    pub state: String,
    /// The project it belongs to, when the tiles beside it belong to others.
    pub project: Option<String>,
    /// Lines below the state.
    pub notes: Vec<String>,
    /// Why the last thing that was asked of it did not happen.
    pub problem: Option<Wording>,
}

impl AppTile {
    /// The tile, with buttons at its end and one in its corner.
    pub fn with(
        self,
        id: impl Into<ElementId>,
        actions: Vec<AnyElement>,
        corner: Option<AnyElement>,
        cx: &App,
    ) -> impl IntoElement {
        let quiet = cx.theme().muted_foreground;
        let spoken = [Some(&self.name), self.project.as_ref(), Some(&self.state)];
        let spoken: Vec<_> = spoken.into_iter().flatten().cloned().collect();
        let head = div()
            .flex()
            .items_center()
            .gap(measure::MD)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(measure::CONTROL_LARGE)
                    .rounded(measure::BLOCK_CORNER)
                    .bg(hsla(palette(cx).tile))
                    .child(picture(&self.icon).size(measure::ICON_LARGE)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Label::new(self.name).id("name").font_semibold())
                    .children(self.project.map(|project| {
                        Label::new(project)
                            .id("project")
                            .text_size(measure::BODY)
                            .text_color(quiet)
                    })),
            )
            .children(corner);
        let state = status("state", self.tone, self.state, cx)
            .wraps()
            .text_size(measure::BODY);
        let notes = self.notes.into_iter().enumerate().map(|(index, note)| {
            Label::new(note)
                .id(("note", index))
                .text_size(measure::BODY)
                .text_color(quiet)
        });
        let mut parts = vec![
            head.into_any_element(),
            Label::new(self.description)
                .id("description")
                .into_any_element(),
            state.into_any_element(),
        ];
        parts.extend(notes.map(IntoElement::into_any_element));
        let problem = self.problem.as_ref();
        parts.extend(
            problem.map(|wording| super::problem("problem", wording, cx).into_any_element()),
        );
        if !actions.is_empty() {
            // The buttons of tiles beside each other are on one line.
            let actions = div()
                .flex()
                .flex_wrap()
                .gap(measure::SM)
                .mt_auto()
                .children(actions);
            parts.push(actions.into_any_element());
        }
        card(id, spoken.join(", "), None, parts)
    }
}

/// The button that opens an app, which stands out from the others.
pub fn open_button(
    id: impl Into<ElementId>,
    label: &'static str,
    name: String,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    Button::new(id)
        .primary()
        .label(label)
        .accessibility_label(name)
        .on_click(on_click)
}

/// The star in the corner of a tile: filled for a favourite.
pub fn star(
    id: impl Into<ElementId>,
    name: String,
    chosen: bool,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let icon = if chosen {
        IconName::StarFill
    } else {
        IconName::Star
    };
    Button::new(id)
        .ghost()
        .icon(icon)
        .accessibility_label(name.clone())
        .tooltip(name)
        .disabled(!enabled)
        .on_click(on_click)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::apps::ICONS;

    #[test]
    fn every_icon_of_an_app_has_a_picture() {
        for icon in &ICONS {
            // It panics on a picture that the application does not carry.
            let _ = picture(icon);
        }
        let _ = picture(&AppIcon::Unknown("rocket".into()));
    }
}
