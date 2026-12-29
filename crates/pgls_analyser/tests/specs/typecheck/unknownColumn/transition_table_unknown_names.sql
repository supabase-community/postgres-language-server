-- catalog: none
-- expect_no_diagnostics
-- Without a database and without a trigger of the function, any name may be a transition table.
create table t (a int);
create function t_changed() returns trigger language plpgsql as $$
begin
  perform b from t;
  return null;
end
$$;
