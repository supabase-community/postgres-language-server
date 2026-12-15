-- expect_no_diagnostics
-- No trigger runs the function yet, like when a later migration creates it: even with a
-- database, any name may be a transition table.
create table t (a int);
create function t_rows_changed() returns trigger language plpgsql as $$
begin
  perform count(*) from new_rows;
  perform b from t;
  return null;
end
$$;
