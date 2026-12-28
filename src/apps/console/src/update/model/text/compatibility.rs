//! The words for an installation of another version than the Console.

use crate::model::{compatibility::Compatibility, route::Route};

/// What the Connection screen says, one paragraph each. Nothing when the
/// installation and the Console know the same operations.
pub fn difference(compatibility: &Compatibility) -> Vec<String> {
    let mut texts = Vec::new();
    if compatibility.older() {
        texts.push("This installation is older than the Console.".into());
        let screens: Vec<_> = compatibility.missing_screens().map(Route::title).collect();
        texts.push(if screens.is_empty() {
            "Some actions do not work with it.".into()
        } else {
            format!(
                "These screens do not work with it: {}. Some other actions may not work either.",
                screens.join(", ")
            )
        });
        texts.push("Ask the operator to update the installation.".into());
    }
    if compatibility.newer {
        texts.push("This installation can do more than the Console knows.".into());
        texts.push("Update the Console to see all of it.".into());
    }
    texts
}

/// What a screen says instead of its content when the installation lacks it.
pub fn missing_screen(route: Route) -> Vec<String> {
    vec![
        format!(
            "This installation is older than the Console and does not have {} yet.",
            route.parent().title()
        ),
        "Ask the operator to update the installation. The other screens keep working.".into(),
    ]
}
