-- expect_lint/noCompositeOutParameter
-- expect_lint/noCompositeOutParameter
-- A domain over a composite type is a row too.
create type pair as (a int, b int);
create domain checked_pair as pair check ((value).a is not null);
create domain checked_again as checked_pair;

create function f(out p checked_pair, out n int) language plpgsql as $$
begin
end
$$;

create procedure p(out q checked_again) language plpgsql as $$
begin
end
$$;
