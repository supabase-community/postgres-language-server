use crate::protobuf::FetchStmt;

impl FetchStmt {
    /// The count of `FETCH ALL` and `MOVE ALL` (`how_many`), also in PL/pgSQL
    /// (`PLpgSQL_stmt_fetch.how_many`): `FETCH_ALL`, which is `LONG_MAX` of the platform
    /// libpg_query is built for, `i64::MAX` on Linux and macOS but `i32::MAX` on Windows.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/include/nodes/parsenodes.h#L3425
    #[allow(
        clippy::unnecessary_cast,
        reason = "`c_long` is `i64` on Linux and macOS but `i32` on Windows"
    )]
    pub const ALL: i64 = std::ffi::c_long::MAX as i64;
}

#[cfg(test)]
mod tests {
    use crate::{
        NodeEnum,
        protobuf::{FetchStmt, p_lpg_sql_stmt::Node},
    };

    /// `FETCH ALL` has the platform's `FETCH_ALL` in both trees, which on Windows isn't
    /// `i64::MAX`.
    #[test]
    fn fetch_all_has_the_count_of_the_platform() {
        let Some(NodeEnum::FetchStmt(fetch)) =
            crate::parse("fetch all from c").unwrap().into_root()
        else {
            panic!("expected a FETCH");
        };
        assert_eq!(fetch.how_many, FetchStmt::ALL);

        let parsed = crate::parse_plpgsql(
            "create function f() returns void language plpgsql as $$
            declare c refcursor;
            begin
              move all from c;
              move backward all from c;
            end $$",
        )
        .unwrap();
        let counts: Vec<_> = parsed
            .function()
            .unwrap()
            .statements()
            // PL/pgSQL adds a `RETURN` after them.
            .filter_map(|stmt| match &stmt.node {
                Some(Node::StmtFetch(fetch)) => Some(fetch.how_many),
                _ => None,
            })
            .collect();
        assert_eq!(counts, [FetchStmt::ALL, FetchStmt::ALL]);
    }
}
