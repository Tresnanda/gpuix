//! Kybern: how far a virtual list scrolls so a focused row is fully visible.
//!
//! Focus used to scroll the row's list item to the top of the list every time,
//! even when the row was already on screen: a click on a visible row (the focus
//! comes on mouse-down) moved the list before the mouse-up, which then landed on
//! another row. Focus now behaves like `scrollIntoView({ block: "nearest" })`:
//! a fully visible row never moves the list; any other row moves it only until
//! the nearest edge is reached. Pure geometry, so it is unit tested on its own
//! (`update.sh` compiles this file with `rustc --test`).

/// Where to put a list item's top relative to the viewport's top, in pixels,
/// for `ListOffset { item_ix, offset_in_item: -top }`; `None` when the list
/// must not move.
///
/// `item_top` / `item_bottom` and `view_top` / `view_bottom` are in the same
/// coordinates (window pixels, as `ListState::bounds_for_item` and
/// `viewport_bounds` report them).
pub(crate) fn nearest_item_top(item_top: f32, item_bottom: f32, view_top: f32, view_bottom: f32) -> Option<f32> {
    let height = item_bottom - item_top;
    let view = view_bottom - view_top;
    if view <= 0.0 {
        return Some(0.0);
    }
    let above = item_top < view_top;
    let below = item_bottom > view_bottom;
    if !above && !below {
        return None;
    }
    if height > view {
        // A row taller than the list: one that already fills part of it stays put
        // (scrolling it would hide what the reader sees); one off screen shows its
        // edge nearest to the viewport.
        if item_top < view_bottom && item_bottom > view_top {
            return None;
        }
        return Some(if above { view - height } else { 0.0 });
    }
    Some(if above { 0.0 } else { view - height })
}

#[cfg(test)]
mod tests {
    use super::nearest_item_top;

    #[test]
    fn a_fully_visible_row_does_not_move_the_list() {
        assert_eq!(nearest_item_top(100.0, 140.0, 0.0, 400.0), None);
        assert_eq!(nearest_item_top(0.0, 40.0, 0.0, 400.0), None);
        assert_eq!(nearest_item_top(360.0, 400.0, 0.0, 400.0), None);
    }

    #[test]
    fn a_row_below_comes_up_to_the_bottom_edge() {
        assert_eq!(nearest_item_top(380.0, 420.0, 0.0, 400.0), Some(360.0));
        assert_eq!(nearest_item_top(900.0, 940.0, 0.0, 400.0), Some(360.0));
    }

    #[test]
    fn a_row_above_comes_down_to_the_top_edge() {
        assert_eq!(nearest_item_top(-20.0, 20.0, 0.0, 400.0), Some(0.0));
        assert_eq!(nearest_item_top(-900.0, -860.0, 0.0, 400.0), Some(0.0));
    }

    #[test]
    fn a_row_taller_than_the_list() {
        assert_eq!(nearest_item_top(-100.0, 600.0, 0.0, 400.0), None);
        assert_eq!(nearest_item_top(300.0, 1000.0, 0.0, 400.0), None);
        assert_eq!(nearest_item_top(500.0, 1200.0, 0.0, 400.0), Some(0.0));
        assert_eq!(nearest_item_top(-1200.0, -500.0, 0.0, 400.0), Some(-300.0));
    }

    #[test]
    fn an_unmeasured_viewport_falls_back_to_the_top() {
        assert_eq!(nearest_item_top(10.0, 20.0, 0.0, 0.0), Some(0.0));
    }
}
