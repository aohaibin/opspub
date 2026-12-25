use crate::services::resource_connection::normalize_engine;

pub(crate) fn result_row_limit(engine: &str) -> Option<usize> {
    (normalize_engine(engine) == "tidb").then_some(500)
}

pub(crate) fn collect_rows<T, E>(
    engine: &str,
    rows: impl IntoIterator<Item = Result<T, E>>,
) -> Result<Vec<T>, E> {
    let limit = result_row_limit(engine);
    let mut collected = Vec::new();
    for row in rows {
        if limit.is_some_and(|limit| collected.len() >= limit) {
            break;
        }
        collected.push(row?);
    }
    Ok(collected)
}

#[cfg(test)]
mod tests {
    use super::collect_rows;

    struct SyntheticTransport {
        rows: Vec<Vec<String>>,
    }

    impl SyntheticTransport {
        fn query(&self) -> impl Iterator<Item = Result<Vec<String>, &'static str>> + '_ {
            self.rows.iter().cloned().map(Ok)
        }
    }

    #[test]
    fn tidb_fake_transport_is_bounded_and_mysql_keeps_full_results() {
        let transport = SyntheticTransport {
            rows: (0..750).map(|index| vec![index.to_string()]).collect(),
        };

        let tidb_rows = collect_rows("tidb", transport.query()).expect("bounded TiDB rows");
        let mysql_rows = collect_rows("mysql", transport.query()).expect("legacy MySQL rows");

        assert_eq!(tidb_rows.len(), 500);
        assert_eq!(tidb_rows.first().and_then(|row| row.first()).map(String::as_str), Some("0"));
        assert_eq!(tidb_rows.last().and_then(|row| row.first()).map(String::as_str), Some("499"));
        assert_eq!(mysql_rows.len(), 750);
    }
}
