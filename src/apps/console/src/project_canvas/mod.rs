//! A project on the canvas: its services, volumes and public addresses as
//! blocks, and the lines between them that exist in Canaveral.
//!
//! [`map`] turns the answers of the API into blocks and lines, [`layout`]
//! gives each block a place, and [`provider`] plugs both into the canvas.
//! [`outline`] tells in short what is in a project, for its card.
//! [`screen`] shows it.

mod adding;
mod applying;
mod attach;
mod changes;
mod details;
pub mod layout;
pub mod map;
pub mod outline;
mod places;
mod presentation;
pub mod provider;
pub mod screen;
pub(crate) mod text;

#[cfg(test)]
mod tests;
