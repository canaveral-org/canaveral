//! Linux kernel WireGuard and the managed transport boundary.
#[cfg(any(target_os = "linux", test))]
mod program;
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "only Linux uses it")
)]
mod wire;

#[cfg(target_os = "linux")]
mod gate;
#[cfg(target_os = "linux")]
mod host_link;
#[cfg(target_os = "linux")]
mod host_namespace;
#[cfg(target_os = "linux")]
mod native;
#[cfg(target_os = "linux")]
mod netlink;

#[cfg(target_os = "linux")]
pub use host_link::{close_host_link, host_link_mark, prepare_host_link, remove_host_link};
#[cfg(target_os = "linux")]
pub use host_namespace::{
    lock_namespaces, missing_kernel_features, namespace_exists, prepare_namespace,
    remove_namespace, restore_bridge_filter,
};
#[cfg(target_os = "linux")]
pub use native::{
    LinuxAdapter, LinuxClock, LinuxConfig, Transport, check_namespace_routes, host_route,
    ownership_marker,
};
#[cfg(target_os = "linux")]
pub use netlink::RouteChanges;
#[cfg(target_os = "linux")]
pub use wire::{MatchedRoute, OWNED_ROUTE_PROTOCOL};

#[cfg(target_os = "linux")]
fn context<T>(result: std::io::Result<T>, operation: impl std::fmt::Display) -> std::io::Result<T> {
    result.map_err(|error| std::io::Error::new(error.kind(), format!("{operation}: {error}")))
}
