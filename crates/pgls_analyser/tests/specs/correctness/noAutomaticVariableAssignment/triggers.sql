-- expect_lint/noAutomaticVariableAssignment
-- The TG_ variables of a trigger function, but not NEW and OLD.
create function t() returns trigger language plpgsql as $$
begin
  tg_op := 'INSERT';
  new.id := 1;
  return new;
end
$$;
