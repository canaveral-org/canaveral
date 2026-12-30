//! Where a person has been, so Back and Forward return there.

use super::route::Route;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct History {
    entries: Vec<Route>,
    current: usize,
}

impl History {
    pub fn new(start: Route) -> Self {
        Self {
            entries: vec![start],
            current: 0,
        }
    }

    pub fn current(&self) -> Route {
        self.entries[self.current]
    }

    /// Goes to a screen and drops what was ahead. Returns whether the screen
    /// changed: going to the current one adds nothing.
    pub fn visit(&mut self, route: Route) -> bool {
        if route == self.current() {
            return false;
        }
        self.entries.truncate(self.current + 1);
        self.entries.push(route);
        self.current += 1;
        true
    }

    pub fn can_go_back(&self) -> bool {
        self.current > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.current + 1 < self.entries.len()
    }

    pub fn back(&mut self) -> bool {
        let possible = self.can_go_back();
        if possible {
            self.current -= 1;
        }
        possible
    }

    pub fn forward(&mut self) -> bool {
        let possible = self.can_go_forward();
        if possible {
            self.current += 1;
        }
        possible
    }

    /// Goes to `route` the shortest way: one back or one forward when it is
    /// there, as the buttons of a browser do, and otherwise as a new visit.
    pub fn arrive(&mut self, route: Route) -> bool {
        let at = |index: Option<usize>| index.and_then(|index| self.entries.get(index));
        if route == self.current() {
            false
        } else if at(self.current.checked_sub(1)) == Some(&route) {
            self.back()
        } else if at(Some(self.current + 1)) == Some(&route) {
            self.forward()
        } else {
            self.visit(route)
        }
    }

    /// Forgets every screen but those that `keep` allows. Someone who is on
    /// one that goes away starts again at `otherwise`. Returns whether the
    /// current screen changed.
    pub fn retain(&mut self, keep: impl Fn(Route) -> bool, otherwise: Route) -> bool {
        if !keep(self.current()) {
            *self = Self::new(otherwise);
            return true;
        }
        let mut kept = Self::new(self.current());
        kept.entries.clear();
        for (index, route) in self.entries.iter().enumerate() {
            // Two visits with only forgotten ones between them are one.
            if keep(*route) && kept.entries.last() != Some(route) {
                kept.entries.push(*route);
            }
            if index == self.current {
                kept.current = kept.entries.len() - 1;
            }
        }
        *self = kept;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_with_nowhere_to_go() {
        let mut history = History::new(Route::Connection);
        assert!(!history.back());
        assert!(!history.forward());
        assert_eq!(history.current(), Route::Connection);
    }

    #[test]
    fn what_someone_may_no_longer_see_is_not_behind_back() {
        let mut history = History::new(Route::Projects);
        for route in [
            Route::Dashboard,
            Route::Services,
            Route::Dashboard,
            Route::Account,
        ] {
            history.visit(route);
        }
        history.back();
        let allowed = |route| matches!(route, Route::Dashboard | Route::Account);
        assert!(!history.retain(allowed, Route::Dashboard));
        assert_eq!(history.current(), Route::Dashboard);
        assert!(!history.can_go_back());
        assert!(history.forward());
        assert_eq!(history.current(), Route::Account);

        assert!(history.retain(|route| route == Route::Dashboard, Route::Dashboard));
        assert_eq!(history, History::new(Route::Dashboard));
    }

    #[test]
    fn back_and_forward_retrace_the_visits() {
        let mut history = History::new(Route::Connection);
        assert!(history.visit(Route::Nodes));
        assert!(history.visit(Route::Queue));

        assert!(history.back());
        assert_eq!(history.current(), Route::Nodes);
        assert!(history.back());
        assert_eq!(history.current(), Route::Connection);
        assert!(!history.can_go_back());

        assert!(history.forward());
        assert!(history.forward());
        assert_eq!(history.current(), Route::Queue);
        assert!(!history.can_go_forward());
    }

    #[test]
    fn a_new_visit_drops_what_was_ahead() {
        let mut history = History::new(Route::Connection);
        history.visit(Route::Nodes);
        history.visit(Route::Queue);
        history.back();

        assert!(history.visit(Route::Projects));
        assert!(!history.can_go_forward());
        history.back();
        assert_eq!(history.current(), Route::Nodes);
    }

    #[test]
    fn visiting_the_current_screen_changes_nothing() {
        let mut history = History::new(Route::Connection);
        history.visit(Route::Nodes);
        history.back();

        let before = history.clone();
        assert!(!history.visit(Route::Connection));
        assert_eq!(history, before, "what was ahead is still there");
    }

    #[test]
    fn the_buttons_of_a_browser_retrace_the_visits_too() {
        let mut history = History::new(Route::Connection);
        history.visit(Route::Nodes);
        history.visit(Route::Queue);

        assert!(history.arrive(Route::Nodes));
        assert!(history.can_go_forward());
        assert!(!history.arrive(Route::Nodes));
        assert!(history.arrive(Route::Queue));
        assert!(!history.can_go_forward());

        // An address that someone typed or followed is a visit of its own.
        assert!(history.arrive(Route::Projects));
        assert!(history.back());
        assert_eq!(history.current(), Route::Queue);
    }

    #[test]
    fn detail_screens_are_retraced_too() {
        let lab = Route::Organisation("7e000000-0000-4000-8000-000000000001".parse().unwrap());
        let works = Route::Organisation("7e000000-0000-4000-8000-000000000002".parse().unwrap());
        let mut history = History::new(Route::Organisations);
        assert!(history.visit(lab));
        assert!(history.visit(works));
        assert!(!history.visit(works));
        assert!(history.back());
        assert_eq!(history.current(), lab);
        assert!(history.back());
        assert_eq!(history.current(), Route::Organisations);
        assert!(history.forward());
        assert_eq!(history.current(), lab);
    }
}
