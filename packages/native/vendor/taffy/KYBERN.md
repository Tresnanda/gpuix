# taffy 0.13.0, patched

The crate as published on crates.io (examples and dev-dependencies left out), with one change in `src/tree/cache.rs`.

A node's cached measurements are keyed on its known size, available space and its parent's size, but each of the nine slots held one
entry and the slot ignores the parent's size. A column measures its children both with and without a definite width of its own, so in
nested columns the two answers evict each other at every level and the subtree is measured again each time: two texts in 18 nested
columns took 3,145,724 measurements, now 14. Each slot keeps its last two entries. Keys are compared as before, so no layout changes.

Upstream: DioxusLabs/taffy#1148, fixed there with a clock-evicted cache in a later release. Drop this copy when GPUI moves to it.
`tests/nested_columns.rs` counts the measurements.
