use super::{Span, block_bounds, nearest, remember_pane, shares, weight};
use crate::layout::property_tests::{layout, pane_ids, size, split_tab};
use crate::layout::{Content, Node};
use gpui::{Bounds, Pixels, Size, point, px};
use proptest::prelude::*;
use proptest::sample::{Index, select};
use std::collections::HashSet;

const WINDOW: Size<Pixels> = Size { width: px(4000.0), height: px(3000.0) };

/// Bounds are sums of `f32` shares, so an edge can be off by a fraction of a pixel.
const ROUNDING: f32 = 0.01;

fn window() -> Bounds<Pixels> {
    Bounds::new(point(px(20.0), px(40.0)), WINDOW)
}

fn drawn(root: &Node) -> Vec<(String, Bounds<Pixels>)> {
    let bounds = |node: &Node| block_bounds(root, window(), &node.id, None, &HashSet::new(), 1.0);
    root.visible_blocks().into_iter().filter_map(|node| Some((node.id.clone(), bounds(node)?))).collect()
}

fn area(bounds: Bounds<Pixels>) -> f32 {
    f32::from(bounds.size.width) * f32::from(bounds.size.height)
}

/// A child of a row, with any size and limits.
fn child() -> impl Strategy<Value = Node> {
    let limit = || prop::option::of(0.0f32..500.0);
    (prop::option::of(size()), limit(), limit()).prop_map(|(size, min, max)| {
        let mut node = Node::block("", Content::Agent { agent: "focused".into() });
        (node.size, node.min, node.max) = (size, min, max);
        node
    })
}

proptest! {
    #[test]
    fn the_panes_of_a_tab_fill_it_and_never_overlap(tab in split_tab(0..8)) {
        // Execute
        let panes = drawn(&tab);

        // Assert
        prop_assert_eq!(panes.len(), tab.panes().len());
        for (i, (a, first)) in panes.iter().enumerate() {
            for (b, second) in &panes[i + 1..] {
                let shared = first.intersect(second);
                prop_assert!(
                    shared.size.width <= px(ROUNDING) || shared.size.height <= px(ROUNDING),
                    "{a} overlaps {b} by {shared:?}"
                );
            }
        }
        let filled: f32 = panes.iter().map(|(_, bounds)| area(*bounds)).sum();
        prop_assert!((filled / area(window()) - 1.0).abs() < 0.0001, "{filled} of {}", area(window()));
    }

    #[test]
    fn no_child_is_drawn_smaller_than_its_minimum_or_larger_than_a_maximum_above_it(
        children in prop::collection::vec(child(), 1..6),
        available in 0.0f32..4000.0,
        zoom in 0.5f32..3.0,
    ) {
        // Execute
        let sizes = shares(&children.iter().collect::<Vec<_>>(), available, zoom);

        // Assert
        for (node, size) in children.iter().zip(sizes) {
            let min = node.min.unwrap_or(0.0) * zoom;
            let max = (node.max.unwrap_or(f32::INFINITY) * zoom).max(min);
            prop_assert!((min..=max).contains(&size), "{size} is outside {min}..={max}");
        }
    }

    #[test]
    fn weighted_children_without_limits_divide_what_the_fixed_ones_leave(
        sizes in prop::collection::vec(size(), 1..6),
        available in 0.0f32..4000.0,
        zoom in 0.5f32..3.0,
    ) {
        // Setup
        let children: Vec<_> = sizes
            .iter()
            .map(|size| {
                let mut node = Node::block("", Content::Agent { agent: "focused".into() });
                node.size = Some(*size);
                node
            })
            .collect();
        let fixed: f32 = sizes.iter().map(|size| if let Span::Px { px } = size { px * zoom } else { 0.0 }).sum();
        let weights: f32 = children.iter().map(weight).sum();

        // Execute
        let shares = shares(&children.iter().collect::<Vec<_>>(), available, zoom);

        // Assert
        for (node, share) in children.iter().zip(shares) {
            let expected = match node.size {
                Some(Span::Px { px }) => px * zoom,
                _ => (available - fixed).max(0.0) * weight(node) / weights,
            };
            prop_assert!((share - expected).abs() < 0.01, "{share} is not {expected}");
        }
    }

    #[test]
    fn every_drawn_block_of_a_layout_lies_inside_the_window(mut layout in layout(), padding in 0.0f32..40.0, gap in 0.0f32..20.0) {
        // Setup
        fn without_sizes(node: &mut Node) {
            node.size = None;
            node.children_mut().into_iter().flatten().for_each(without_sizes);
        }
        without_sizes(&mut layout);
        layout.hidden = false;
        layout.padding = Some(crate::layout::Padding::Axes([padding, padding / 2.0]));
        layout.gap = Some(gap);
        let window = window().dilate(px(ROUNDING));

        // Execute
        let blocks = drawn(&layout);

        // Assert
        prop_assert_eq!(blocks.len(), layout.visible_blocks().len());
        for (id, bounds) in blocks {
            prop_assert!(window.contains(&bounds.origin) && window.contains(&bounds.bottom_right()), "{id}: {bounds:?}");
        }
    }

    #[test]
    fn moving_the_focus_there_and_back_returns_to_the_pane_it_left(
        tab in split_tab(1..8),
        from in any::<Index>(),
        (there, back) in select(vec![("left", "right"), ("right", "left"), ("up", "down"), ("down", "up")]),
    ) {
        // Setup
        let from = from.get(&pane_ids(&tab)).clone();
        let panes = drawn(&tab);
        let bounds = |id: &str| panes.iter().find(|(pane, _)| pane == id).unwrap().1;
        let mut history = pane_ids(&tab);
        let step = |pane: &str, dir: &str, history: &mut Vec<String>| {
            remember_pane(history, pane);
            let others = panes.iter().filter(|(id, _)| id != pane).cloned();
            nearest(bounds(pane), dir, others, history)
        };
        let edge = match there {
            "left" => bounds(&from).left() - window().left(),
            "right" => window().right() - bounds(&from).right(),
            "up" => bounds(&from).top() - window().top(),
            _ => window().bottom() - bounds(&from).bottom(),
        };

        // Execute
        let next = step(&from, there, &mut history);
        let returned = next.as_deref().and_then(|next| step(next, back, &mut history));

        // Assert
        prop_assert_eq!(next.is_some(), edge > px(1.0), "{} lies {} from the window's edge", from, edge);
        prop_assert!(next.is_none() || returned.as_ref() == Some(&from), "{next:?} went back to {returned:?}");
    }
}
