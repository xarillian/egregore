//! Conversions between [`GraphSnapshot`] and the generated `factory_capnp` builders and readers.

use crate::error::Result;
use crate::factory_capnp as fc;
use crate::graph::{
    EdgeCourse, GraphEdge, GraphHold, GraphNode, GraphProgress, GraphSnapshot, NodeMembership, NodePlacement,
};
use crate::wire::{list_len, read_texts, text_str, write_list, write_texts};

/// Writes `snap` into `builder`.
pub fn write_snapshot(mut builder: fc::graph_snapshot::Builder<'_>, snap: &GraphSnapshot) {
    builder.set_project(&snap.project);
    builder.set_finished_note(&snap.finished_note);
    write_list(builder.reborrow().init_nodes(list_len(snap.nodes.len())), &snap.nodes, write_node);
    write_list(builder.init_edges(list_len(snap.edges.len())), &snap.edges, write_edge);
}

fn write_edge(mut builder: fc::graph_edge::Builder<'_>, edge: &GraphEdge) {
    builder.set_from_index(u32::try_from(edge.from_index).unwrap_or(u32::MAX));
    builder.set_to_index(u32::try_from(edge.to_index).unwrap_or(u32::MAX));
    builder.set_cycle(edge.course == EdgeCourse::Cycle);
}

fn write_node(mut builder: fc::graph_node::Builder<'_>, node: &GraphNode) {
    builder.set_key(&node.key);
    builder.set_label(&node.label);
    builder.set_title(&node.title);
    builder.set_status(&node.status);
    builder.set_progress(match node.progress {
        GraphProgress::NotStarted => fc::GraphProgress::NotStarted,
        GraphProgress::Started => fc::GraphProgress::Started,
        GraphProgress::Finished => fc::GraphProgress::Finished,
    });
    builder.set_outside(node.membership == NodeMembership::Outside);
    builder.set_column(u32::try_from(node.column).unwrap_or(u32::MAX));
    builder.set_row(u32::try_from(node.row).unwrap_or(u32::MAX));
    builder.set_loose(node.placement == NodePlacement::Loose);
    let (kind, keys): (fc::GraphHoldKind, &[String]) = match &node.hold {
        GraphHold::Finished => (fc::GraphHoldKind::Finished, &[]),
        GraphHold::Free => (fc::GraphHoldKind::Free, &[]),
        GraphHold::WaitsOn(k) => (fc::GraphHoldKind::WaitsOn, k.as_slice()),
        GraphHold::HeldOutside(k) => (fc::GraphHoldKind::HeldOutside, k.as_slice()),
        GraphHold::InCycle(k) => (fc::GraphHoldKind::InCycle, k.as_slice()),
    };
    builder.set_hold_kind(kind);
    write_texts(builder.reborrow().init_hold_keys(list_len(keys.len())), keys);
    write_texts(builder.reborrow().init_holds_up(list_len(node.holds_up.len())), &node.holds_up);
    if let Some(url) = &node.url {
        builder.set_has_url(true);
        builder.set_url(url);
    }
}

/// Reads a [`GraphSnapshot`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](crate::Error::Ipc) if a field is unreadable or holds a value outside the schema.
pub fn read_snapshot(reader: fc::graph_snapshot::Reader<'_>) -> Result<GraphSnapshot> {
    let project = text_str(reader.get_project()?)?.to_owned();
    let finished_note = text_str(reader.get_finished_note()?)?.to_owned();
    let nodes = reader.get_nodes()?.iter().map(read_node).collect::<Result<_>>()?;
    let edges = reader
        .get_edges()?
        .iter()
        .map(|e| GraphEdge {
            from_index: usize::try_from(e.get_from_index()).unwrap_or(usize::MAX),
            to_index: usize::try_from(e.get_to_index()).unwrap_or(usize::MAX),
            course: if e.get_cycle() { EdgeCourse::Cycle } else { EdgeCourse::Forward },
        })
        .collect();
    Ok(GraphSnapshot { project, nodes, edges, finished_note })
}

fn read_node(reader: fc::graph_node::Reader<'_>) -> Result<GraphNode> {
    let progress = match reader.get_progress()? {
        fc::GraphProgress::NotStarted => GraphProgress::NotStarted,
        fc::GraphProgress::Started => GraphProgress::Started,
        fc::GraphProgress::Finished => GraphProgress::Finished,
    };
    let hold_keys = read_texts(reader.get_hold_keys()?)?;
    let hold = match reader.get_hold_kind()? {
        fc::GraphHoldKind::Finished => GraphHold::Finished,
        fc::GraphHoldKind::Free => GraphHold::Free,
        fc::GraphHoldKind::WaitsOn => GraphHold::WaitsOn(hold_keys),
        fc::GraphHoldKind::HeldOutside => GraphHold::HeldOutside(hold_keys),
        fc::GraphHoldKind::InCycle => GraphHold::InCycle(hold_keys),
    };
    Ok(GraphNode {
        key: text_str(reader.get_key()?)?.to_owned(),
        label: text_str(reader.get_label()?)?.to_owned(),
        title: text_str(reader.get_title()?)?.to_owned(),
        status: text_str(reader.get_status()?)?.to_owned(),
        progress,
        membership: if reader.get_outside() { NodeMembership::Outside } else { NodeMembership::Inside },
        column: usize::try_from(reader.get_column()).unwrap_or(usize::MAX),
        row: usize::try_from(reader.get_row()).unwrap_or(usize::MAX),
        placement: if reader.get_loose() { NodePlacement::Loose } else { NodePlacement::Graph },
        hold,
        holds_up: read_texts(reader.get_holds_up()?)?,
        url: if reader.get_has_url() { Some(text_str(reader.get_url()?)?.to_owned()) } else { None },
    })
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    fn keys() -> impl Strategy<Value = Vec<String>> {
        prop::collection::vec(any::<String>(), 0..3)
    }

    fn hold() -> impl Strategy<Value = GraphHold> {
        prop_oneof![
            Just(GraphHold::Finished),
            Just(GraphHold::Free),
            keys().prop_map(GraphHold::WaitsOn),
            keys().prop_map(GraphHold::HeldOutside),
            keys().prop_map(GraphHold::InCycle),
        ]
    }

    /// A grid position that the wire, which counts in `u32`, can hold.
    fn position() -> impl Strategy<Value = usize> {
        any::<u32>().prop_map(|raw| usize::try_from(raw).expect("u32 fits usize"))
    }

    fn node() -> impl Strategy<Value = GraphNode> {
        let progress = vec![GraphProgress::NotStarted, GraphProgress::Started, GraphProgress::Finished];
        (
            any::<[String; 4]>(),
            prop::sample::select(progress),
            prop::sample::select(vec![NodeMembership::Inside, NodeMembership::Outside]),
            (position(), position()),
            prop::sample::select(vec![NodePlacement::Graph, NodePlacement::Loose]),
            (hold(), keys(), any::<Option<String>>()),
        )
            .prop_map(
                |(
                    [key, label, title, status],
                    progress,
                    membership,
                    (column, row),
                    placement,
                    (hold, holds_up, url),
                )| {
                    GraphNode {
                        key,
                        label,
                        title,
                        status,
                        progress,
                        membership,
                        column,
                        row,
                        placement,
                        hold,
                        holds_up,
                        url,
                    }
                },
            )
    }

    fn snapshot() -> impl Strategy<Value = GraphSnapshot> {
        let course = prop::sample::select(vec![EdgeCourse::Forward, EdgeCourse::Cycle]);
        let edge = (position(), position(), course).prop_map(|(from_index, to_index, course)| GraphEdge {
            from_index,
            to_index,
            course,
        });
        (any::<[String; 2]>(), prop::collection::vec(node(), 0..4), prop::collection::vec(edge, 0..4))
            .prop_map(|([project, finished_note], nodes, edges)| GraphSnapshot { project, nodes, edges, finished_note })
    }

    proptest! {
        #[test]
        fn a_graph_snapshot_survives_the_wire(sent in snapshot()) {
            // Setup
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_snapshot(message.init_root(), &sent);
            let received = read_snapshot(message.get_root_as_reader().expect("root")).expect("snapshot");

            // Assert
            prop_assert_eq!(received, sent);
        }
    }
}
