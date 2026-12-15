-- The field of a record of a composite type, and a variable of a domain.
-- expect_lint/noImplicitAssignmentCast
-- expect_lint/noImplicitAssignmentCast
-- expect_lint/noImplicitAssignmentCast
create type avg_state as (total bigint, count bigint);
create function avg_transfn(state avg_state, n int) returns avg_state language plpgsql as $$
declare
  new_state avg_state;
begin
  new_state.total := n;
  new_state.count := 1;
  return new_state;
end
$$;

create domain pos_int as int4 check (value > 0);
create function doubledecrement(p1 pos_int) returns pos_int language plpgsql as $$
declare
  v pos_int := 1;
  t text;
begin
  t := p1 - 1;
  v := t;
  return v;
end
$$;
