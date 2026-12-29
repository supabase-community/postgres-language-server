-- A commutator that doesn't exist yet is a shell operator, which a later CREATE OPERATOR fills in.
create function before(a int, b bool) returns bool immutable language sql as 'select b';
create function after(a bool, b int) returns bool immutable language sql as 'select a';
create operator <%% (leftarg = int, rightarg = bool, function = before, commutator = %%>);
-- expect_lint/operatorTypeMismatch
select 1 %%> 1;
create operator %%> (leftarg = bool, rightarg = int, function = after, commutator = <%%);
select true %%> 1;
-- expect_lint/operatorTypeMismatch
select 1 %%> true;

-- ALTER OPERATOR ... SET changes nothing that typing uses.
alter operator %%> (bool, int) set (restrict = eqsel, join = eqjoinsel);
-- expect_lint/operatorTypeMismatch
select 1 %%> true;

-- A dropped operator is gone.
drop operator <%% (int, bool);
-- expect_lint/operatorTypeMismatch
select 1 <%% true;
