//! Routes, view state and wording. Nothing here depends on GPUI, so it can be
//! tested, and reused, without a window.

#[path = "../access/model/account.rs"]
pub mod account;
#[path = "../storage/model/databases.rs"]
pub mod databases;
pub mod errors;
pub mod format;
pub mod forms;
pub mod history;
#[path = "../networking/model/ingress.rs"]
pub mod ingress;
pub mod live;
pub mod look;
#[path = "../cluster/model/map.rs"]
pub mod map;
pub mod palette;
pub mod route;
#[path = "../compute/model/screen_keys.rs"]
pub mod screen_keys;
#[path = "../compute/model/service_create.rs"]
pub mod service_create;
#[path = "../compute/model/service_forms.rs"]
pub mod service_forms;
#[path = "../compute/model/services.rs"]
pub mod services;
pub mod session;
#[path = "../compute/model/simulator_keys.rs"]
pub mod simulator_keys;
pub mod specs;
pub mod text;
pub mod tone;
pub mod usage;
#[path = "../storage/model/volumes.rs"]
pub mod volumes;
