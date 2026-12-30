//! Conversions between the [`crate::metrics`] types and the generated `factory_capnp` builders and readers.

use crate::error::{Error, Result};
use crate::factory_capnp as fc;
use crate::metrics::{MetricsAnswer, MetricsQuery, MetricsValue};
use crate::wire::{list_len, read_optional, read_text, write_list};

/// Writes `query` into `builder`.
pub fn write_query(mut builder: fc::metrics_query::Builder<'_>, query: &MetricsQuery) {
    builder.set_sql(&query.sql);
    if let Some(since) = &query.since {
        builder.set_has_since(true);
        builder.set_since(since);
    }
    if let Some(project) = &query.project {
        builder.set_has_project(true);
        builder.set_project(project);
    }
}

/// Reads a [`MetricsQuery`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if a field is unreadable.
pub fn read_query(reader: fc::metrics_query::Reader<'_>) -> Result<MetricsQuery> {
    Ok(MetricsQuery {
        sql: read_text(reader.get_sql())?,
        since: read_optional(reader.get_has_since().then(|| reader.get_since()))?,
        project: read_optional(reader.get_has_project().then(|| reader.get_project()))?,
    })
}

/// Writes `answer` into `builder`.
pub fn write_answer(mut builder: fc::metrics_answer::Builder<'_>, answer: &MetricsAnswer) {
    let mut columns = builder.reborrow().init_columns(list_len(answer.columns.len()));
    for (index, column) in (0..).zip(&answer.columns) {
        columns.set(index, column);
    }
    write_list(builder.reborrow().init_rows(list_len(answer.rows.len())), &answer.rows, |row, values| {
        write_list(row.init_values(list_len(values.len())), values, write_value);
    });
    builder.set_cut_short(answer.cut_short);
}

fn write_value(mut builder: fc::metrics_value::Builder<'_>, value: &MetricsValue) {
    match value {
        MetricsValue::Null => builder.set_null(()),
        MetricsValue::Integer(number) => builder.set_integer(*number),
        MetricsValue::Real(number) => builder.set_real(*number),
        MetricsValue::Text(text) => builder.set_text(text),
    }
}

/// Reads a [`MetricsAnswer`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if a field is unreadable or holds a value outside the schema.
pub fn read_answer(reader: fc::metrics_answer::Reader<'_>) -> Result<MetricsAnswer> {
    let rows = reader.get_rows()?.iter().map(|row| row.get_values()?.iter().map(read_value).collect());
    Ok(MetricsAnswer {
        columns: reader.get_columns()?.iter().map(read_text).collect::<Result<_>>()?,
        rows: rows.collect::<Result<_>>()?,
        cut_short: reader.get_cut_short(),
    })
}

fn read_value(reader: fc::metrics_value::Reader<'_>) -> Result<MetricsValue> {
    Ok(match reader.which().map_err(|err| Error::Ipc(err.to_string()))? {
        fc::metrics_value::Null(()) => MetricsValue::Null,
        fc::metrics_value::Integer(number) => MetricsValue::Integer(number),
        fc::metrics_value::Real(number) => MetricsValue::Real(number),
        fc::metrics_value::Text(text) => MetricsValue::Text(read_text(text)?),
    })
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    fn value() -> impl Strategy<Value = MetricsValue> {
        prop_oneof![
            Just(MetricsValue::Null),
            any::<i64>().prop_map(MetricsValue::Integer),
            any::<f64>().prop_map(MetricsValue::Real),
            any::<String>().prop_map(MetricsValue::Text),
        ]
    }

    fn answer() -> impl Strategy<Value = MetricsAnswer> {
        let rows = prop::collection::vec(prop::collection::vec(value(), 0..4), 0..4);
        (any::<Vec<String>>(), rows, any::<bool>()).prop_map(|(columns, rows, cut_short)| MetricsAnswer {
            columns,
            rows,
            cut_short,
        })
    }

    proptest! {
        #[test]
        fn a_metrics_query_survives_the_wire(
            (sql, since, project) in any::<(String, Option<String>, Option<String>)>()
        ) {
            // Setup
            let sent = MetricsQuery { sql, since, project };
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_query(message.init_root(), &sent);
            let received = read_query(message.get_root_as_reader().expect("root")).expect("query");

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn a_metrics_answer_survives_the_wire(sent in answer()) {
            // Setup
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_answer(message.init_root(), &sent);
            let received = read_answer(message.get_root_as_reader().expect("root")).expect("answer");

            // Assert
            prop_assert_eq!(received, sent);
        }
    }
}
