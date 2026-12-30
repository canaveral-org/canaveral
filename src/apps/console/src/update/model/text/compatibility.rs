//! The words for an installation of another version than the Console.

use crate::model::{compatibility::Compatibility, route::Route};

/// What the Connection screen says, one paragraph each. Nothing when the
/// installation and the Console know the same operations.
pub fn difference(compatibility: &Compatibility) -> Vec<String> {
    if !compatibility.differs() {
        return Vec::new();
    }
    if !compatibility.lacks_something() {
        return vec![
            "This installation can do more than the Console knows.".into(),
            "Update the Console to see all of it.".into(),
        ];
    }
    let missing: Vec<_> = compatibility.missing_screens().collect();
    let mut screens = Vec::new();
    for route in &missing {
        let area = route.area();
        let same_place = missing.iter().filter(|other| other.area() == area).count();
        let name = if same_place > 1 && missing.contains(&area.main()) {
            area.title
        } else {
            route.title()
        };
        if !screens.contains(&name) {
            screens.push(name);
        }
    }
    vec![
        if compatibility.older() {
            "This installation is older than the Console.".into()
        } else {
            "This installation is another version than the Console.".into()
        },
        if screens.is_empty() {
            "Some actions do not work with it.".into()
        } else {
            format!(
                "These screens do not work with it: {}. Some other actions may not work either.",
                screens.join(", ")
            )
        },
        advice(compatibility).into(),
    ]
}

/// What a screen says instead of its content when the installation lacks it.
pub fn missing_screen(route: Route, compatibility: &Compatibility) -> Vec<String> {
    let title = route.parent().title();
    vec![
        if compatibility.older() {
            format!("This installation is older than the Console and does not have {title} yet.")
        } else {
            format!(
                "This installation is another version than the Console and does not have {title}."
            )
        },
        format!("{} The other screens keep working.", advice(compatibility)),
    ]
}

fn advice(compatibility: &Compatibility) -> &'static str {
    if compatibility.older() {
        "Ask the operator to update the installation."
    } else {
        "Update the Console, or ask the operator which version to use."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_screens_do_not_invalidate_their_whole_sidebar_place() {
        let compatibility = Compatibility::compare(
            ["listProjects", "listVms", "listRoutes"],
            &["listProjects".into()].into_iter().collect(),
            |route| match route {
                Route::Projects => Some("listProjects"),
                Route::VirtualMachines => Some("listVms"),
                Route::Routes => Some("listRoutes"),
                _ => None,
            },
        );
        let wording = difference(&compatibility).join(" ");
        assert!(wording.contains("Virtual machines, Routes."), "{wording}");
        assert!(!wording.contains("Projects"), "{wording}");
    }
}
