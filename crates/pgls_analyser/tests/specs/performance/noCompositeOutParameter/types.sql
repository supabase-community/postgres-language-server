-- expect_lint/noCompositeOutParameter
-- expect_lint/noCompositeOutParameter
-- expect_lint/noCompositeOutParameter
-- expect_lint/noCompositeOutParameter
-- The row type of a table, two composite parameters, and the only OUT parameter of a procedure.
create table items (id int, name text);
create type pair as (a int, b int);

create function f(out item items, out n int) language plpgsql as $$
begin
end
$$;

create function g(out p pair, out q pair) language plpgsql as 'begin end';

create procedure p(out p pair) language plpgsql as $$
begin
end
$$;
