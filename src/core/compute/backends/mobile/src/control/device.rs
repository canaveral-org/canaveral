//! Setting a simulator up for a test: its buttons, its settings, links and push messages.

use super::*;
use crate::host::{Command, CommandRunner};
use canaveral_capability::{
    AppLink, AppMessage, DeviceButton, DeviceControls, DeviceLanguage, DevicePermission,
    DevicePermit, DevicePress, DeviceSetting, DeviceSettingKind, DeviceTheme,
};
use canaveral_capability::{DeviceLocation, DeviceOrientation};

/// Apple delivers no larger message.
const MESSAGE_BYTES: usize = 4096;
const LINK_BYTES: usize = 4096;

/// What a simulator's control needs beside the companion.
pub(crate) struct Tools {
    pub(crate) commands: Arc<dyn CommandRunner>,
    /// `simctl` with the lease's device set. The device and what to do come after it.
    pub(crate) simctl: Command,
    /// Where macOS keeps the reports about crashes.
    pub(crate) home: Option<PathBuf>,
    pub(crate) home_button: bool,
}

impl Tools {
    pub(super) async fn simctl(&self, arguments: Vec<String>) -> Result<String> {
        let (commands, mut command) = (Arc::clone(&self.commands), self.simctl.clone());
        command.argv.extend(arguments);
        let output = tokio::task::spawn_blocking(move || {
            crate::android::text_output(commands.run(&command))
        });
        output.await.map_err(|_| Error::Io)?.map_err(|_| Error::Io)
    }
}

impl SimulatorControl {
    pub(super) fn controls(&self) -> DeviceControls {
        use DevicePermission::*;
        let home = self.tools.home_button.then_some(DeviceButton::Home);
        let others = [
            DeviceButton::Lock,
            DeviceButton::Siri,
            DeviceButton::VolumeUp,
            DeviceButton::VolumeDown,
        ];
        DeviceControls {
            buttons: home.into_iter().chain(others).collect(),
            settings: vec![
                DeviceSettingKind::Rotation,
                DeviceSettingKind::Appearance,
                DeviceSettingKind::Language,
                DeviceSettingKind::Location,
                DeviceSettingKind::Permission,
            ],
            permissions: vec![
                Camera,
                Contacts,
                Location,
                Microphone,
                Notifications,
                Photos,
            ],
        }
    }

    pub(super) async fn press(&self, request: &Request) -> Result<Empty> {
        let args: DevicePress = request.args()?;
        if !self.controls().buttons.contains(&args.button) {
            return Err(Error::CapabilityUnsupported);
        }
        if args.hold_ms > GESTURE_MS {
            return Err(Error::LimitExceeded);
        }
        let button = w::Button {
            button: match args.button {
                DeviceButton::Home => 1,
                DeviceButton::Lock => 2,
                DeviceButton::Siri => 4,
                DeviceButton::VolumeUp => 6,
                DeviceButton::VolumeDown => 7,
                DeviceButton::Unknown => return Err(Error::CapabilityUnsupported),
            },
        };
        let button = |direction| press(w::action::Kind::Button(button), direction);
        let hold = (f64::from(args.hold_ms) / 1000.0).max(TAP);
        self.send(vec![button(DOWN), delay(hold), button(UP)])
            .await?;
        Ok(Empty {})
    }

    pub(super) async fn set(&self, request: &Request) -> Result<Empty> {
        match request.args()? {
            DeviceSetting::Rotation(rotation) => self.rotate(rotation.value).await,
            DeviceSetting::Appearance(appearance) => {
                let theme = match appearance.value {
                    DeviceTheme::Light => "light",
                    DeviceTheme::Dark => "dark",
                    DeviceTheme::Unknown => return Err(Error::CapabilityUnsupported),
                };
                let set = ["ui", &self.udid, "appearance", theme].map(str::to_owned);
                self.tools.simctl(set.into()).await?;
                Ok(Empty {})
            }
            DeviceSetting::Language(language) => self.speak(language).await,
            DeviceSetting::Location(DeviceLocation {
                latitude,
                longitude,
            }) => {
                let location = w::Location {
                    latitude,
                    longitude,
                };
                let locate = w::Locate {
                    location: Some(location),
                };
                self.told("set_location", &locate).await
            }
            DeviceSetting::Permission(permit) => self.permit(permit).await,
            DeviceSetting::Unknown => Err(Error::CapabilityUnsupported),
        }
    }

    /// Something that the companion only confirms.
    pub(super) async fn told(&self, method: &str, message: &impl prost::Message) -> Result<Empty> {
        let _: w::Empty = self.companion.ask(method, message).await?;
        Ok(Empty {})
    }

    async fn rotate(&self, orientation: DeviceOrientation) -> Result<Empty> {
        let orientation = match orientation {
            DeviceOrientation::Portrait => 0,
            DeviceOrientation::PortraitUpsideDown => 1,
            DeviceOrientation::LandscapeLeft => 2,
            DeviceOrientation::LandscapeRight => 3,
            DeviceOrientation::Unknown => return Err(Error::CapabilityUnsupported),
        };
        self.told("set_orientation", &w::Rotate { orientation })
            .await?;
        // The sides of the screen have changed places.
        *lock(&self.screen) = None;
        Ok(Empty {})
    }

    /// Apps read both when they are opened.
    async fn speak(&self, wanted: DeviceLanguage) -> Result<Empty> {
        let tag = |text: &str| {
            let parts = text.split('-');
            (2..=35).contains(&text.len())
                && parts.clone().all(|part| {
                    (1..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
                })
        };
        let region = wanted.region.as_deref();
        let place = |text: &str| {
            (text.len() == 2 && text.bytes().all(|b| b.is_ascii_uppercase()))
                || (text.len() == 3 && text.bytes().all(|b| b.is_ascii_digit()))
        };
        if !tag(&wanted.language) || !region.is_none_or(place) {
            return Err(Error::InvalidRequest);
        }
        let (language, locale) = match region {
            Some(region) => (
                format!("{}-{region}", wanted.language),
                format!("{}_{region}", wanted.language.replace('-', "_")),
            ),
            None => (wanted.language.clone(), wanted.language.replace('-', "_")),
        };
        for (name, kind, value) in [
            ("AppleLanguages", "array", language),
            ("AppleLocale", "string", locale),
        ] {
            let setting = w::Setting {
                text: Some(w::TextSetting {
                    setting: 1,
                    value,
                    name: name.into(),
                    kind: kind.into(),
                }),
            };
            self.told("setting", &setting).await?;
        }
        Ok(Empty {})
    }

    async fn permit(&self, permit: DevicePermit) -> Result<Empty> {
        let permission = match permit.permission {
            DevicePermission::Photos => 0,
            DevicePermission::Camera => 1,
            DevicePermission::Contacts => 2,
            DevicePermission::Location => 4,
            DevicePermission::Notifications => 5,
            DevicePermission::Microphone => 6,
            DevicePermission::Unknown => return Err(Error::CapabilityUnsupported),
        };
        let permissions = w::Permit {
            bundle_id: self.installed(&permit.app).await?.bundle_id,
            permissions: vec![permission],
        };
        let method = if permit.allowed { "approve" } else { "revoke" };
        self.told(method, &permissions).await
    }

    pub(super) async fn open(&self, request: &Request) -> Result<Empty> {
        let args: AppLink = request.args()?;
        let scheme = args.link.split_once(':').map(|(scheme, _)| scheme);
        let known = scheme.is_some_and(|scheme| {
            scheme.starts_with(|first: char| first.is_ascii_alphabetic())
                && scheme
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte))
        });
        if !known || args.link.len() > LINK_BYTES || args.link.contains(char::is_control) {
            return Err(Error::InvalidRequest);
        }
        match self.told("open_url", &w::Link { url: args.link }).await {
            // No app here opens such a link.
            Err(Error::Io) => Err(Error::NotFound),
            opened => opened,
        }
    }

    pub(super) async fn notify(&self, request: &Request) -> Result<Empty> {
        let args: AppMessage = request.args()?;
        if args.payload.len() > MESSAGE_BYTES {
            return Err(Error::LimitExceeded);
        }
        let payload: serde_json::Value =
            serde_json::from_str(&args.payload).map_err(|_| Error::InvalidRequest)?;
        if !payload["aps"].is_object() {
            return Err(Error::InvalidRequest);
        }
        let message = w::Notification {
            bundle_id: self.installed(&args.app).await?.bundle_id,
            json: args.payload,
        };
        self.told("send_notification", &message).await
    }
}
