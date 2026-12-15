-- An operator the file creates has the argument types it was created with.
create function same_id(a int, b int) returns bool immutable language sql as 'select a = b';
create operator <~~> (leftarg = int, rightarg = int, function = same_id);
select 1 <~~> 2;
-- expect_lint/operatorTypeMismatch
select 1 <~~> true;
