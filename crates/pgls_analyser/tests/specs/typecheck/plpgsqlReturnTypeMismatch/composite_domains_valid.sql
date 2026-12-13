-- expect_no_diagnostics
-- Rows of the columns of a domain over a composite type, NULL, a domain over a scalar, and a
-- domain the catalog doesn't know.
create type pair as (a int, b int);
create domain checked_pair as pair check ((value).a is not null);
create domain positive as int check (value > 0);

create function rows_of_pair(p pair, d checked_pair) returns setof checked_pair language plpgsql as $$
declare
  v checked_pair;
begin
  v := row(1, 2);
  return next v;
  return next p;
  return next d;
  return next row(1, 2);
  return query select 1, 2;
  return query select * from (values (1, 2)) as t(a, b);
end
$$;

create function null_pair() returns checked_pair language plpgsql as $$
begin
  return null;
end
$$;

create function one() returns positive language plpgsql as $$
begin
  return 1;
end
$$;

create function ones() returns setof positive language plpgsql as $$
begin
  return query select 1::positive;
end
$$;

create function unknown_domain() returns other_pair language plpgsql as $$
begin
  return 1;
end
$$;
