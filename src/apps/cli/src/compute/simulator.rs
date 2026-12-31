//! Borrow an iPhone or iPad simulator from a Mac whose owner allowed it. A
//! simulator is an ephemeral environment; this finds the image and the request
//! that fit what the borrower named.

use super::{
    Api, Failure,
    render::{Cell, Listing},
};
use canaveral_sdk::Body;
use clap::Subcommand;
use serde_json::{Value, json};
use std::{cmp::Reverse, fmt::Write, time::Duration};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

const POLL: Duration = Duration::from_secs(1);

// `canaveral simulator -o ORGANISATION -p PROJECT ...`
#[derive(Subcommand)]
pub(super) enum Simulator {
    /// List the devices and iOS versions that Macs lend to this project.
    List,
    /// Borrow a simulator and wait until it is ready.
    ///
    /// It is new and empty, and it goes away with its apps and data when you
    /// give it back or its time is up.
    Borrow {
        /// "iPhone", "iPad" or a device from the list, such as "iPhone 17e".
        #[arg(default_value = "iPhone")]
        device: String,
        /// The iOS version, such as 27 or 27.3 [default: the newest there is]
        #[arg(long)]
        ios: Option<String>,
        /// How long you keep it.
        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u32).range(1..=1440))]
        minutes: u32,
        /// The ID of the request [default: a new one]
        #[arg(long)]
        id: Option<Uuid>,
        /// How many seconds to wait for it. The request stays when they end.
        #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u32).range(0..=3600))]
        wait: u32,
    },
    /// Give a simulator back, or withdraw a request that still waits.
    Return { id: Uuid },
}

static SIMULATORS: Listing = Listing {
    columns: &[
        ("DEVICE", |one| Cell::of(&one["device"])),
        ("IOS", |one| Cell::of(&one["ios"])),
    ],
    empty: "No Mac lends a simulator to this project now. The owner of a Mac allows it there with \
            canaverald simulators enable",
};

impl Simulator {
    pub(super) fn listing(&self) -> Option<&'static Listing> {
        matches!(self, Self::List).then_some(&SIMULATORS)
    }

    pub(super) async fn run(self, api: &Api, org: Uuid, project: Uuid) -> Result<Value, Failure> {
        let client = &api.client;
        let choices = || api.send(client.list_ephemeral_choices(org, project).untyped());
        let read = |id| api.send(client.get_ephemeral(org, project, id).untyped());
        match self {
            Self::List => Ok(json!({"items": list(&offered(&choices().await?))})),
            Self::Borrow {
                device,
                ios,
                minutes,
                id,
                wait,
            } => {
                let offered = offered(&choices().await?);
                let chosen =
                    choose(&offered, &device, ios.as_deref()).map_err(Failure::Simulator)?;
                let id = id.unwrap_or_else(Uuid::new_v4);
                let body = Body::raw(chosen.request(minutes));
                let mut state = api
                    .send(client.submit_ephemeral(org, project, id, body).untyped())
                    .await?;
                let ready = async {
                    while matches!(state["state"].as_str(), Some("waiting" | "admitted")) {
                        sleep(POLL).await;
                        state = read(id).await?;
                    }
                    Ok(())
                };
                match timeout(Duration::from_secs(wait.into()), ready).await {
                    Ok(Err(failure)) => Err(failure),
                    Ok(Ok(())) | Err(_) => Ok(state),
                }
            }
            Self::Return { id } => {
                let state = read(id).await?;
                let generation = state["generation"].as_u64().ok_or(Failure::Network)?;
                let body = Body::raw(json!({ "generation": generation }));
                let call = if state["state"] == "waiting" {
                    client.cancel_ephemeral(org, project, id, body).untyped()
                } else {
                    client.release_ephemeral(org, project, id, body).untyped()
                };
                api.send(call).await
            }
        }
    }
}

/// One device with one iOS version that a Mac lends.
pub(super) struct Offered {
    device: String,
    ios: Vec<u32>,
    choice: Value,
}

/// The simulators among what a project can ask for, newest iOS first.
pub(super) fn offered(choices: &Value) -> Vec<Offered> {
    let mut offered: Vec<_> = choices["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|choice| choice["workloadKind"] == "ios_simulator")
        .filter_map(|choice| {
            let (device, runtime) = choice["image"].as_str()?.split_once("@iOS-")?;
            let words = device.split('-').filter(|word| !word.is_empty());
            Some(Offered {
                device: words.collect::<Vec<_>>().join(" "),
                ios: version(runtime, '-'),
                choice: choice.clone(),
            })
        })
        .collect();
    offered.sort_by(|a, b| (&b.ios, &a.device).cmp(&(&a.ios, &b.device)));
    offered
}

/// The numbers a version starts with. A runtime for one device has its name
/// behind them.
fn version(text: &str, separator: char) -> Vec<u32> {
    text.split(separator)
        .map_while(|part| part.parse().ok())
        .collect()
}

/// A name without the spaces, signs and capitals that people write in
/// different ways.
fn plain(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

pub(super) fn list(offered: &[Offered]) -> Value {
    offered
        .iter()
        .map(
            |one| json!({"device": one.device, "ios": one.version(), "image": one.choice["image"]}),
        )
        .collect()
}

/// The simulator that fits, or an answer that says what there is. "iPhone" and
/// "iPad" stand for the newest plain model; any other name has to be exact, so
/// nobody gets another device than the one they named.
pub(super) fn choose<'a>(
    offered: &'a [Offered],
    device: &str,
    ios: Option<&str>,
) -> Result<&'a Offered, String> {
    if offered.is_empty() {
        return Err(
            "No Mac lends a simulator to this project now. The owner of a Mac allows it \
                    there with canaverald simulators enable"
                .into(),
        );
    }
    let wanted = plain(device);
    let family = matches!(wanted.as_str(), "iphone" | "ipad");
    let named = |one: &&Offered| {
        let name = plain(&one.device);
        name == wanted || family && name.starts_with(&wanted)
    };
    let numbers = ios.map(|text| (text, version(text.trim_start_matches("iOS").trim(), '.')));
    let runs = |one: &&Offered| match &numbers {
        Some((_, numbers)) => !numbers.is_empty() && one.ios.starts_with(numbers),
        None => true,
    };
    let best = offered.iter().filter(named).filter(runs).min_by_key(|one| {
        let name = plain(&one.device);
        (Reverse(&one.ios), name.len(), Reverse(name))
    });
    best.ok_or_else(|| {
        let mut answer = format!("No Mac lends {device}");
        if let Some((text, _)) = &numbers {
            write!(answer, " with iOS {text}").expect("a string takes all text");
        }
        let devices: Vec<_> = offered.iter().filter(named).collect();
        if devices.is_empty() {
            let mut names: Vec<_> = offered
                .iter()
                .filter(runs)
                .map(|one| &*one.device)
                .collect();
            if names.is_empty() {
                names = offered.iter().map(|one| &*one.device).collect();
            }
            names.sort_unstable();
            names.dedup();
            write!(answer, ". There is: {}", names.join(", "))
        } else {
            let mut versions: Vec<_> = devices.iter().map(|one| one.version()).collect();
            versions.dedup();
            write!(answer, ". It is there with iOS {}", versions.join(", "))
        }
        .expect("a string takes all text");
        answer
    })
}

impl Offered {
    fn version(&self) -> String {
        let numbers: Vec<_> = self.ios.iter().map(u32::to_string).collect();
        numbers.join(".")
    }

    /// The request for this simulator, in the EphemeralSubmit shape.
    pub(super) fn request(&self, minutes: u32) -> Value {
        json!({
            "kind": self.choice["kind"],
            "image": self.choice["image"],
            "imageSource": "installation",
            "architecture": self.choice["architecture"],
            "workloadKind": self.choice["workloadKind"],
            "resources": self.choice["minimum"],
            "durationSeconds": minutes * 60,
            "access": self.choice["access"],
            "priority": 1,
            "preemptible": false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::render::{Format, Style, View};
    use super::*;

    fn mac(images: &[&str]) -> Vec<Offered> {
        let simulator = |image: &&str| {
            json!({"kind": "mobile_device", "workloadKind": "ios_simulator", "image": image,
                "architecture": "aarch64", "access": ["internet"],
                "minimum": {"cpuMillicores": 2000, "memoryBytes": 3, "diskBytes": 8, "gpuMemoryBytes": 0}})
        };
        let mut items: Vec<_> = images.iter().map(simulator).collect();
        items.push(
            json!({"kind": "linux_sandbox", "workloadKind": "general", "image": "iPhone",
            "architecture": "aarch64", "access": [], "minimum": {}}),
        );
        offered(&json!({ "items": items }))
    }

    fn lent() -> Vec<Offered> {
        mac(&[
            "iPhone-16@iOS-27-2",
            "iPhone-17@iOS-27-2",
            "iPhone-17@iOS-27-10",
            "iPhone-16@iOS-27-10",
            "iPhone-17e@iOS-27-10",
            "iPhone-17-Pro@iOS-27-10",
            "iPhone-Duo@iOS-27-2-iPhone19-4",
            "iPad-Pro-13-inch-M5-12GB@iOS-27-2",
            "iPad-A16@iOS-27-2",
            "iPhone-SE--2nd-generation-@iOS-27-2",
        ])
    }

    fn image(device: &str, ios: Option<&str>) -> String {
        let lent = lent();
        let chosen = choose(&lent, device, ios).unwrap_or_else(|answer| panic!("{answer}"));
        chosen.choice["image"].as_str().unwrap().into()
    }

    #[test]
    fn a_family_is_its_newest_plain_model_and_a_name_is_exact() {
        assert_eq!(image("iPhone", None), "iPhone-17@iOS-27-10");
        assert_eq!(image("ipad", None), "iPad-A16@iOS-27-2");
        assert_eq!(image("iPhone", Some("27.2")), "iPhone-17@iOS-27-2");
        assert_eq!(image("iPhone 17e", None), "iPhone-17e@iOS-27-10");
        assert_eq!(image("iphone-16", Some("iOS 27")), "iPhone-16@iOS-27-10");
        assert_eq!(
            image("iPhone SE (2nd generation)", None),
            "iPhone-SE--2nd-generation-@iOS-27-2"
        );
        assert_eq!(
            image("iPhone Duo", Some("27.2")),
            "iPhone-Duo@iOS-27-2-iPhone19-4"
        );
    }

    #[test]
    fn an_absent_simulator_is_answered_with_what_there_is() {
        let lent = lent();
        let answer = |device, ios| choose(&lent, device, ios).err().unwrap();
        assert_eq!(
            answer("iPhone 17", Some("26.4")),
            "No Mac lends iPhone 17 with iOS 26.4. It is there with iOS 27.10, 27.2"
        );
        // 27.1 is not the start of 27.10.
        assert_eq!(
            answer("iPhone 17", Some("27.1")),
            "No Mac lends iPhone 17 with iOS 27.1. It is there with iOS 27.10, 27.2"
        );
        assert_eq!(
            answer("iPad Pro 13", None),
            "No Mac lends iPad Pro 13. There is: iPad A16, iPad Pro 13 inch M5 12GB, iPhone 16, \
             iPhone 17, iPhone 17 Pro, iPhone 17e, iPhone Duo, iPhone SE 2nd generation"
        );
        assert_eq!(
            answer("iPhone 18", Some("27.10")),
            "No Mac lends iPhone 18 with iOS 27.10. There is: iPhone 16, iPhone 17, \
             iPhone 17 Pro, iPhone 17e"
        );
        assert_eq!(
            answer("iPhone", Some("newest")),
            "No Mac lends iPhone with iOS newest. It is there with iOS 27.10, 27.2"
        );
        assert!(
            choose(&mac(&[]), "iPhone", None)
                .err()
                .unwrap()
                .starts_with("No Mac lends a simulator")
        );
    }

    #[test]
    fn a_request_asks_for_what_the_choice_says() {
        let lent = lent();
        let chosen = choose(&lent, "iPad", None).unwrap();
        assert_eq!(
            chosen.request(30),
            json!({"kind": "mobile_device", "image": "iPad-A16@iOS-27-2",
                "imageSource": "installation", "architecture": "aarch64",
                "workloadKind": "ios_simulator",
                "resources": {"cpuMillicores": 2000, "memoryBytes": 3, "diskBytes": 8, "gpuMemoryBytes": 0},
                "durationSeconds": 1800, "access": ["internet"], "priority": 1, "preemptible": false})
        );
        assert_eq!(
            list(&lent)[0],
            json!({"device": "iPhone 16", "ios": "27.10", "image": "iPhone-16@iOS-27-10"})
        );
        let shown = View::Listing(&SIMULATORS).render(
            &json!({"items": list(&mac(&["iPhone-16@iOS-27-10"]))}),
            Format::Person(Style::default()),
        );
        assert_eq!(shown, "DEVICE     IOS\niPhone 16  27.10\n");
    }
}
