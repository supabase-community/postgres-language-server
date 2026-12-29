-- The finding is on the value, also when it is subscripted.
create table typecheck_subscripted (id int);
insert into typecheck_subscripted (id) values
  -- expect_lint/assignmentTypeMismatch
  ((array[now()])[1]);
merge into typecheck_subscripted t using typecheck_subscripted u on t.id = u.id
when not matched then insert (id) values (
  -- expect_lint/assignmentTypeMismatch
  (array[now()])[1]);
