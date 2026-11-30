use pgls_query::protobuf::TableLikeClause;

use super::prelude::*;

pub(super) fn emit_table_like_clause(e: &mut EventEmitter, n: &TableLikeClause) {
    e.group_start();

    e.token(TokenKind::LIKE_KW);
    e.space();

    if let Some(ref relation) = n.relation {
        super::emit_range_var(e, relation);
    }

    // Options bitmap for INCLUDING/EXCLUDING clauses
    // PostgreSQL CREATE_TABLE_LIKE_ constants from src/include/nodes/parsenodes.h (PG17+):
    // COMMENTS = 1 << 0, COMPRESSION = 1 << 1, CONSTRAINTS = 1 << 2, DEFAULTS = 1 << 3
    // GENERATED = 1 << 4, IDENTITY = 1 << 5, INDEXES = 1 << 6, STATISTICS = 1 << 7
    // STORAGE = 1 << 8, ALL = PG_INT32_MAX
    const CREATE_TABLE_LIKE_COMMENTS: u32 = 1 << 0;
    const CREATE_TABLE_LIKE_COMPRESSION: u32 = 1 << 1;
    const CREATE_TABLE_LIKE_CONSTRAINTS: u32 = 1 << 2;
    const CREATE_TABLE_LIKE_DEFAULTS: u32 = 1 << 3;
    const CREATE_TABLE_LIKE_GENERATED: u32 = 1 << 4;
    const CREATE_TABLE_LIKE_IDENTITY: u32 = 1 << 5;
    const CREATE_TABLE_LIKE_INDEXES: u32 = 1 << 6;
    const CREATE_TABLE_LIKE_STATISTICS: u32 = 1 << 7;
    const CREATE_TABLE_LIKE_STORAGE: u32 = 1 << 8;

    let option_flags = [
        (CREATE_TABLE_LIKE_COMMENTS, "COMMENTS"),
        (CREATE_TABLE_LIKE_COMPRESSION, "COMPRESSION"),
        (CREATE_TABLE_LIKE_CONSTRAINTS, "CONSTRAINTS"),
        (CREATE_TABLE_LIKE_DEFAULTS, "DEFAULTS"),
        (CREATE_TABLE_LIKE_GENERATED, "GENERATED"),
        (CREATE_TABLE_LIKE_IDENTITY, "IDENTITY"),
        (CREATE_TABLE_LIKE_INDEXES, "INDEXES"),
        (CREATE_TABLE_LIKE_STATISTICS, "STATISTICS"),
        (CREATE_TABLE_LIKE_STORAGE, "STORAGE"),
    ];

    // `ALL` also sets the bits that no option names, and `EXCLUDING` only clears the bit of its
    // option, so those bits tell `INCLUDING ALL EXCLUDING COMMENTS` from the options it includes:
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L4166
    let options = n.options;
    let named = option_flags.iter().fold(0, |named, (flag, _)| named | flag);
    let including_all = options & !named != 0;
    if including_all {
        e.space();
        e.token(TokenKind::INCLUDING_KW);
        e.space();
        e.token(TokenKind::ALL_KW);
    }
    for (flag, name) in &option_flags {
        let keyword = match (including_all, options & flag != 0) {
            (false, true) => TokenKind::INCLUDING_KW,
            (true, false) => TokenKind::EXCLUDING_KW,
            _ => continue,
        };
        e.line(LineType::SoftOrSpace);
        e.token(keyword);
        e.space();
        emit_keyword(e, name);
    }

    e.group_end();
}
