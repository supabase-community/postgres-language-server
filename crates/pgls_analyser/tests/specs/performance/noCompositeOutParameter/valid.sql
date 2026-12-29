-- expect_no_diagnostics
create type pair as (a int, b int);
create type mood as enum ('sad', 'happy');
create domain positive as int check (value > 0);

-- The only OUT parameter of a function.
create function f(out p pair) language plpgsql as $$
begin
end
$$;

-- Arrays, enums, domains, IN parameters, and types the catalog doesn't know.
create function g(p pair, out ps pair[], out m mood, out d positive, out u unknown_type) language plpgsql as $$
begin
end
$$;

-- A domain over a scalar, and a domain the catalog doesn't know.
create function g(out p positive, out q other_domain) language plpgsql as $$
begin
end
$$;
