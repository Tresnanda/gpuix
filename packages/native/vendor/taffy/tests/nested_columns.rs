//! Nested columns must cost the same per level: a cache that evicts its own answers measures the leaves 2^depth times.
use std::cell::Cell;
use taffy::prelude::*;

/// Measurements of two texts at the bottom of `depth` boxes, and a checksum of every box's place.
fn measure(depth: usize, style: impl Fn(usize) -> Style) -> (u64, f32) {
    let mut tree: TaffyTree<f32> = TaffyTree::new();
    let mut kids: Vec<NodeId> = [900.0, 300.0].map(|w| tree.new_leaf_with_context(Style::default(), w).unwrap()).to_vec();
    for i in 0..depth {
        kids = vec![tree.new_with_children(style(i), &kids).unwrap()];
    }
    let size = Size { width: length(700.0), height: length(600.0) };
    let root = tree.new_with_children(Style { size, ..column() }, &kids).unwrap();
    let calls = Cell::new(0);
    let space = Size { width: AvailableSpace::Definite(700.0), height: AvailableSpace::Definite(600.0) };
    tree.compute_layout_with_measure(root, space, |known, available, _, text, _| {
        calls.set(calls.get() + 1);
        let natural = text.map_or(0.0, |w| *w);
        let width = known.width.unwrap_or(match available.width {
            AvailableSpace::Definite(w) => natural.min(w),
            AvailableSpace::MinContent => 60.0,
            AvailableSpace::MaxContent => natural,
        });
        Size { width, height: known.height.unwrap_or((natural / width.max(1.0)).ceil() * 20.0) }
    })
    .unwrap();
    (calls.get(), height_of_all(&tree, root))
}

fn height_of_all(tree: &TaffyTree<f32>, node: NodeId) -> f32 {
    tree.layout(node).unwrap().size.height + tree.children(node).unwrap().into_iter().map(|c| height_of_all(tree, c)).sum::<f32>()
}

fn column() -> Style {
    Style { display: Display::Flex, flex_direction: FlexDirection::Column, ..Default::default() }
}

#[test]
fn columns_in_columns() {
    let (calls, heights) = measure(18, |_| column());
    assert!(calls <= 32, "{calls} measurements");
    // 600 for the root, 60 (40 + 20) for every column and for the two texts.
    assert_eq!(heights, 600.0 + 60.0 * 19.0);
}

#[test]
fn rows_of_growing_columns() {
    let grow = |i: usize| match i % 3 {
        0 => Style { display: Display::Flex, ..Default::default() },
        _ => Style { flex_grow: 1.0, flex_basis: length(0.0), min_size: Size { width: length(0.0), height: auto() }, ..column() },
    };
    let (calls, _) = measure(40, grow);
    assert!(calls <= 128, "{calls} measurements");
}
