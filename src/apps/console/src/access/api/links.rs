//! Connection links: reading one that the person pasted, saving its cluster,
//! and making one for someone else. Reading asks the cluster only whether it
//! is there, with the certificate that the link names; nothing is saved before
//! the person has seen what the link leads to.

use std::time::SystemTime;

use canaveral_sdk::{
    stored::{moved_by, ProfileStore},
    ApiOrigin, ConnectionLink, Error,
};
use gpui_kit::Context;

use super::{sign_in::blocking, Clients, Session, Source};
use crate::{
    bridge,
    model::{
        errors::{self, Wording},
        session::{Attempt, LinkKind, LinkReview, MadeLink},
    },
};

/// The profile that the command line tool uses unless it is told another.
const DEFAULT_PROFILE: &str = "default";

/// A link that leads to a cluster, until the person decides about it.
#[derive(Clone)]
pub(super) struct Reviewing {
    link: ConnectionLink,
    origin: ApiOrigin,
    review: LinkReview,
}

impl Session {
    /// What the pasted link leads to, while the person has not decided.
    pub fn link_review(&self) -> Option<&LinkReview> {
        self.reviewing.as_ref().map(|reviewing| &reviewing.review)
    }

    /// The link that the person made for someone else.
    pub fn made_link(&self) -> Option<&MadeLink> {
        self.made_link.as_ref()
    }

    /// Whether the Console only stands at the address it starts with: no saved
    /// cluster is in use, and none was chosen in another way, such as with
    /// `CANAVERAL_CORE_API`. The person then chooses first.
    pub fn needs_a_cluster(&self) -> bool {
        let chosen = match &self.connection.source {
            Source::Settings(settings) => {
                settings.api.is_some()
                    || settings.session_file.is_some()
                    || !self.connection.picked
                        && settings
                            .profile
                            .as_ref()
                            .is_some_and(|profile| profile != DEFAULT_PROFILE)
            }
            Source::Given { .. } => true,
        };
        !chosen
            && self.uses_profiles()
            && !self.rows.iter().any(|row| row.current)
            && self.state.can_sign_in()
    }

    /// Whether the cluster on this computer can still be chosen: the profile
    /// that stands for it is neither saved nor in use.
    pub fn offers_this_computer(&self) -> bool {
        self.uses_profiles()
            && !self.rows.iter().any(|row| row.name == DEFAULT_PROFILE)
            && (self.needs_a_cluster() || !self.stands_here())
    }

    /// Whether the profile in use is the one that stands for this computer's
    /// cluster as long as nothing is saved under it.
    pub fn stands_here(&self) -> bool {
        self.profile() == Some(DEFAULT_PROFILE)
    }

    /// Goes to the cluster on this computer, at the address of the command
    /// line tool.
    pub fn choose_this_computer(&mut self, cx: &mut Context<Self>) {
        if !self.stands_here() {
            self.choose_profile(DEFAULT_PROFILE, cx);
        }
    }

    /// Reads a pasted link and looks for its cluster. Nothing is saved.
    pub fn read_link(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(profiles) = self.profiles.clone() else {
            return;
        };
        if self.attempt.is_sending() {
            return;
        }
        self.reviewing = None;
        self.attempt = Attempt::Sending;
        cx.notify();
        let clients = self.connection.clients.clone();
        let read = bridge::run(cx, async move { read(&text, profiles, &clients).await });
        self.working = Some(cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |this, cx| {
                this.working = None;
                match read {
                    Ok(reviewing) => {
                        this.reviewing = Some(reviewing);
                        this.attempt = Attempt::Idle;
                    }
                    Err(wording) => this.attempt = Attempt::Failed(wording),
                }
                cx.notify();
            });
        }));
    }

    /// Saves the cluster of the link in review, under the person's name for it
    /// if it is new, and switches to it. A saved cluster that the link moves
    /// is signed out here: its session never goes to the new address.
    pub fn accept_link(&mut self, name: String, cx: &mut Context<Self>) {
        let (Some(profiles), Some(reviewing)) = (self.profiles.clone(), self.reviewing.clone())
        else {
            return;
        };
        if self.attempt.is_sending() {
            return;
        }
        self.attempt = Attempt::Sending;
        cx.notify();
        let saving = profiles.clone();
        let saved = bridge::run(cx, async move {
            blocking(move || {
                let Reviewing {
                    link,
                    origin,
                    review,
                } = reviewing;
                let name = (review.kind == LinkKind::New).then_some(name.as_str());
                let moved = matches!(review.kind, LinkKind::Moved { .. });
                saving.connect(&link, &origin, name, moved)
            })
            .await
        });
        self.working = Some(cx.spawn(async move |this, cx| {
            let saved = saved.await;
            let _ = this.update(cx, |this, cx| {
                this.working = None;
                match saved {
                    Ok(connected) => {
                        this.reviewing = None;
                        this.switch(&profiles, connected.name(), cx);
                    }
                    Err(wording) => {
                        this.attempt = Attempt::Failed(wording);
                        cx.notify();
                    }
                }
            });
        }));
    }

    /// Forgets the link in review.
    pub fn drop_link(&mut self, cx: &mut Context<Self>) {
        if self.attempt.is_sending() {
            return;
        }
        self.reviewing = None;
        self.attempt = Attempt::Idle;
        cx.notify();
    }

    /// Makes a link to the cluster in use for someone else, or for another
    /// computer of this person.
    pub fn make_link(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(signing)) = (self.client.clone(), self.signing.clone()) else {
            return;
        };
        if self.attempt.is_sending() {
            return;
        }
        self.made_link = None;
        self.attempt = Attempt::Sending;
        cx.notify();
        let profile = self.profiles.clone().zip(self.profile.clone());
        let clients = self.connection.clients.clone();
        let made = bridge::run(cx, async move {
            let own = client.origin().clone();
            if !own.is_https() || own.is_this_computer() {
                return Err(errors::LINK_LOCAL_ADDRESS);
            }
            let call = client.get_installation();
            let answer = async { Ok::<_, Error>(call.await?.value()?.value) }.await;
            let (id, name) = match answer {
                Ok(installation) => (installation.id, installation.name),
                // Only an operator may read it, but a link told this computer.
                Err(error) if matches!(error.status(), Some(403 | 404)) => {
                    let (profiles, name) = profile.ok_or(errors::LINK_NEEDS_OPERATOR)?;
                    let saved = blocking(move || profiles.get(&name)).await?;
                    saved
                        .filter(|saved| saved.origin == own)
                        .and_then(|saved| Some((saved.installation?, saved.title().to_owned())))
                        .ok_or(errors::LINK_NEEDS_OPERATOR)?
                }
                Err(error) => return Err(errors::describe(&error)),
            };
            let link = ConnectionLink::new(
                id,
                &name,
                vec![own],
                signing.ca_certificate.as_deref(),
                ConnectionLink::DEFAULT_VALIDITY,
                SystemTime::now(),
            )
            .map_err(errors::link)?;
            link.reach(None, |options| clients(options))
                .await
                .map_err(errors::link)?;
            Ok(MadeLink {
                name,
                link: link.to_string(),
            })
        });
        self.working = Some(cx.spawn(async move |this, cx| {
            let made: Result<MadeLink, Wording> = made.await;
            let _ = this.update(cx, |this, cx| {
                this.working = None;
                match made {
                    Ok(link) => {
                        this.made_link = Some(link);
                        this.attempt = Attempt::Idle;
                    }
                    Err(wording) => this.attempt = Attempt::Failed(wording),
                }
                cx.notify();
            });
        }));
    }
}

async fn read(text: &str, profiles: ProfileStore, clients: &Clients) -> Result<Reviewing, Wording> {
    let link = ConnectionLink::parse(text, SystemTime::now()).map_err(errors::link)?;
    let wanted = link.clone();
    let known = blocking(move || profiles.known(&wanted)).await?;
    let origin = link
        .reach(known.first().map(|profile| &profile.origin), |options| {
            clients(options)
        })
        .await
        .map_err(errors::link)?;
    let moved = moved_by(&known, &link, &origin);
    let kind = match (moved.is_empty(), known.first()) {
        // A cluster can be saved under several profiles: all of them change.
        (false, _) => {
            let mut from: Vec<_> = moved.iter().map(|it| it.origin.to_string()).collect();
            from.sort();
            from.dedup();
            let titles: Vec<_> = moved.iter().map(|it| it.title()).collect();
            LinkKind::Moved {
                title: titles.join(" and "),
                from: from.join(" and "),
            }
        }
        (true, Some(profile)) => LinkKind::Saved {
            title: profile.title().to_owned(),
        },
        (true, None) => LinkKind::New,
    };
    let review = LinkReview {
        name: link.name().to_owned(),
        address: origin.to_string(),
        kind,
    };
    Ok(Reviewing {
        link,
        origin,
        review,
    })
}
