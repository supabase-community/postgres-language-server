-- bpchar without a length isn't padded, but char without one is char(1).
create table codes (
    a bpchar,
    -- expect_lint/banCharField
    b char
);
