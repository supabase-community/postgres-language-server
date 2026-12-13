-- A function that returns a domain over a composite type returns rows of the composite type's
-- columns, and fails on a value that isn't a row.
create type pair as (a int, b int);
create domain checked_pair as pair check ((value).a is not null);

create function scalar_pair() returns checked_pair language plpgsql as $$
begin
  -- expect_lint/plpgsqlReturnTypeMismatch
  return 1;
end
$$;

create function text_pair() returns checked_pair language plpgsql as $$
begin
  -- expect_lint/plpgsqlReturnTypeMismatch
  return row(1, 'x'::text);
end
$$;

create function pairs() returns setof checked_pair language plpgsql as $$
begin
  -- expect_lint/plpgsqlReturnTypeMismatch
  return query select 1, 2, 3;
  -- expect_lint/plpgsqlReturnTypeMismatch
  return next row(1::int8, 2);
end
$$;

create function out_pair(out p checked_pair) returns setof checked_pair language plpgsql as $$
begin
  -- expect_lint/plpgsqlReturnTypeMismatch
  return query select 1;
end
$$;
