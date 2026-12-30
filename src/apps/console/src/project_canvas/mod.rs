//! A project on the canvas: its services, volumes and public addresses as
//! blocks, and the lines between them that exist in Canaveral.
//!
//! [`map`] turns the answers of the API into blocks and lines, [`layout`]
//! gives each block a place, and [`provider`] plugs both into the canvas.
//! [`outline`] tells in short what is in a project, for its card.
//! [`screen`] shows it.

mod adding;
pub(crate) mod addresses;
mod applying;
mod attach;
mod changes;
mod details;
pub mod layout;
pub(crate) mod links;
pub mod map;
pub mod outline;
mod places;
mod presentation;
mod progress;
pub mod provider;
pub(crate) mod removals;
pub mod screen;
pub(crate) mod service_edits;
mod service_links;
pub(crate) mod text;

#[cfg(test)]
mod tests;
