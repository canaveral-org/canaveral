//! The arrow keys between things that are next to each other.

use gpui_kit::{App, FocusHandle, KeyDownEvent, Window};

/// Moves the focus from one of `handles` to the one that `step` names for a
/// key and the place it is pressed at. Other keys are for what is around them.
pub(super) fn walk(
    handles: Vec<FocusHandle>,
    step: impl Fn(&str, usize) -> Option<usize> + 'static,
) -> impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static {
    move |event, window, cx| {
        let Some(at) = handles.iter().position(|handle| handle.is_focused(window)) else {
            return;
        };
        let keystroke = &event.keystroke;
        if keystroke.modifiers.modified() {
            return;
        }
        if let Some(next) = step(&keystroke.key, at) {
            window.focus(&handles[next], cx);
            cx.stop_propagation();
        }
    }
}

/// The same between cards in rows of `columns`, in the order they are drawn.
pub fn between_cards(
    handles: Vec<FocusHandle>,
    columns: usize,
) -> impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static {
    let count = handles.len();
    walk(handles, move |key, at| step(key, at, count, columns))
}

/// Which of `count` cards a key moves to from the one at `at`. At an edge
/// there is none, and the key can scroll what is around the cards.
fn step(key: &str, at: usize, count: usize, columns: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    let columns = columns.max(1);
    let next = match key {
        "left" => at.checked_sub(1)?,
        "right" => at + 1,
        "up" => at.checked_sub(columns)?,
        // The last row can be shorter than the one above it.
        "down" if at / columns < last / columns => (at + columns).min(last),
        "home" => 0,
        "end" => last,
        _ => return None,
    };
    (next != at && next <= last).then_some(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keys_go_to_the_card_that_is_next_to_it() {
        // Three rows: 0 to 2, 3 to 5, and 6 with 7.
        for (key, at, expected) in [
            ("right", 0, Some(1)),
            ("right", 2, Some(3)),
            ("right", 7, None),
            ("left", 3, Some(2)),
            ("left", 0, None),
            ("down", 1, Some(4)),
            ("down", 5, Some(7)),
            ("down", 6, None),
            ("up", 4, Some(1)),
            ("up", 2, None),
            ("home", 5, Some(0)),
            ("home", 0, None),
            ("end", 0, Some(7)),
            ("enter", 0, None),
        ] {
            assert_eq!(step(key, at, 8, 3), expected, "{key} from {at}");
        }
        assert_eq!(step("down", 0, 0, 0), None);
    }
}
