//! Icons, colours and states, drawn the same way on every screen.

use std::borrow::Cow;

use gpui_kit::{
    assets::{icon_assets, IconName},
    component::{ActiveTheme as _, Icon as Svg},
    div,
    prelude::FluentBuilder as _,
    App, AssetSource, ElementId, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Rems, RenderOnce, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};

use super::{mark::mark, measure};
use crate::model::{
    look::{Kind, Tone},
    palette::{Palette, Rgb},
};

/// The palette in use.
pub fn palette(cx: &App) -> &Palette {
    super::theme::palette_for(super::theme::shown(cx), cx)
}

pub(super) fn hsla(Rgb(value): Rgb) -> Hsla {
    gpui_kit::rgb(value).into()
}

// Only these are put in the application, of the more than a thousand there are.
icon_assets!(
    Pictures,
    [
        House,
        Rocket,
        Network,
        Settings,
        LayoutGrid,
        Server,
        Database,
        CircleUser,
        Box,
        HardDrive,
        Monitor,
        Globe,
        Lock,
        AppWindow,
        Braces,
        Building2,
        Users,
        KeyRound,
        Mail,
        ChartNoAxesColumn,
        Pencil,
        List
    ]
);

#[cfg(target_arch = "wasm32")]
icon_assets!(
    WebControls,
    [
        ArrowDown,
        ArrowLeft,
        ArrowRight,
        ArrowUp,
        Check,
        ChevronDown,
        ChevronLeft,
        ChevronRight,
        ChevronUp,
        ChevronsUpDown,
        CircleAlert,
        CircleCheck,
        CircleX,
        Close,
        Copy,
        Cpu,
        Ellipsis,
        ExternalLink,
        Eye,
        EyeOff,
        Info,
        Loader,
        LoaderCircle,
        Maximize,
        Menu,
        Minus,
        Plus,
        RefreshCw,
        Search,
        Settings,
        Star,
        StarFill,
        TriangleAlert
    ]
);

/// The icons of the application: those of the component library, which are a
/// small part of the set, and the pictures above. An icon that is in neither
/// draws nothing.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        match Pictures.load(path)? {
            Some(picture) => Ok(Some(picture)),
            None => controls().load(path),
        }
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut paths = controls().list(path)?;
        paths.extend(Pictures.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn controls() -> impl AssetSource {
    gpui_kit::assets::Assets
}

#[cfg(target_arch = "wasm32")]
fn controls() -> impl AssetSource {
    WebControls
}

/// A picture for a place, a kind of thing or a way to do something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Symbol {
    Rocket,
    Canvas,
    Charts,
    Logs,
    Settings,
    Home,
    Projects,
    Cluster,
    Storage,
    Apps,
    Account,
    Organisation,
    /// The people of something.
    People,
    /// Something that this person may not look into.
    Locked,
    /// What a program uses to get in.
    Key,
    /// What someone needs to join.
    Invitation,
    /// The text that a resource is written in.
    Json,
    /// A password or a key.
    Secret,
    Kind(Kind),
}

impl Symbol {
    pub(super) fn picture(self) -> IconName {
        match self {
            Symbol::Rocket => IconName::Rocket,
            Symbol::Canvas => IconName::Network,
            Symbol::Charts => IconName::ChartNoAxesColumn,
            Symbol::Logs => IconName::List,
            Symbol::Settings => IconName::Settings,
            Symbol::Home => IconName::House,
            Symbol::Projects => IconName::LayoutGrid,
            Symbol::Cluster => IconName::Server,
            Symbol::Storage | Symbol::Kind(Kind::Database) => IconName::Database,
            Symbol::Apps => IconName::AppWindow,
            Symbol::Account => IconName::CircleUser,
            Symbol::Organisation => IconName::Building2,
            Symbol::People => IconName::Users,
            Symbol::Locked => IconName::Lock,
            Symbol::Key => IconName::KeyRound,
            Symbol::Invitation => IconName::Mail,
            Symbol::Json => IconName::Braces,
            Symbol::Secret | Symbol::Kind(Kind::Secret) => IconName::KeyRound,
            Symbol::Kind(Kind::Service) => IconName::Box,
            Symbol::Kind(Kind::Volume) => IconName::HardDrive,
            Symbol::Kind(Kind::Vm) => IconName::Monitor,
            Symbol::Kind(Kind::Address) => IconName::Globe,
        }
    }

    /// The drawing, for something that paints it itself.
    pub fn svg(self) -> Cow<'static, [u8]> {
        let picture = Pictures.load(&self.picture().path()).ok().flatten();
        picture.expect("every symbol is one of the pictures")
    }

    pub(super) fn icon(self) -> Svg {
        Svg::default().data(&self.svg())
    }
}

/// The colour of a kind, for its icon, meters and lines.
pub fn kind_color(kind: Kind, cx: &App) -> Hsla {
    hsla(kind.color(palette(cx)))
}

/// A symbol on a tile of its own. It is only a picture: the text beside it
/// names the thing.
pub fn symbol_tile(symbol: Symbol, cx: &App) -> impl IntoElement {
    let color = match symbol {
        Symbol::Kind(kind) => kind_color(kind, cx),
        Symbol::Secret => hsla(palette(cx).secret),
        _ => cx.theme().foreground,
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(measure::BAR_BUTTON)
        .rounded(measure::CONTROL_CORNER)
        .bg(hsla(palette(cx).tile))
        .child(symbol.icon().size(measure::ICON).text_color(color))
}

/// How something is doing: a mark in a colour, and always a word. It stays on
/// one line, and is cut off where there is no room.
pub fn status(
    id: impl Into<ElementId>,
    tone: Tone,
    word: impl Into<SharedString>,
    cx: &App,
) -> Status {
    Status {
        id: id.into(),
        tone,
        word: word.into(),
        color: hsla(tone.text(palette(cx))),
        size: measure::DETAIL,
        wraps: false,
    }
}

/// A mark as high as a line of the text around it, so that it stays beside the
/// first of several.
pub(super) fn mark_beside_line(tone: Tone) -> impl IntoElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .child(mark(tone, measure::STATUS_MARK))
        .child(div().w(measure::ORIGIN).overflow_hidden().child(" "))
}

#[derive(IntoElement)]
pub struct Status {
    id: ElementId,
    tone: Tone,
    word: SharedString,
    color: Hsla,
    size: Rems,
    wraps: bool,
}

impl Status {
    /// The words go on below each other, with the mark beside the first line.
    pub fn wraps(self) -> Self {
        Self {
            wraps: true,
            ..self
        }
    }

    pub fn text_size(self, size: Rems) -> Self {
        Self { size, ..self }
    }
}

impl RenderOnce for Status {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let words = div()
            .min_w_0()
            .when(!self.wraps, |words| words.truncate())
            .child(self.word.clone());
        div()
            .id(self.id)
            .test_support()
            .role(Role::Label)
            .aria_label(self.word)
            .flex()
            .items_start()
            .gap(measure::SM)
            .min_w_0()
            .text_size(self.size)
            .text_color(self.color)
            .child(mark_beside_line(self.tone))
            .child(words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_symbol_has_a_picture() {
        use Symbol::*;
        let others = [
            Rocket,
            Canvas,
            Charts,
            Logs,
            Settings,
            Home,
            Projects,
            Cluster,
            Storage,
            Apps,
            Account,
            Organisation,
            People,
            Locked,
            Key,
            Invitation,
            Json,
            Secret,
        ];
        for symbol in others
            .into_iter()
            .chain(crate::model::look::Kind::ALL.map(Symbol::Kind))
        {
            assert!(symbol.svg().starts_with(b"<svg"), "{symbol:?}");
        }
    }
}
