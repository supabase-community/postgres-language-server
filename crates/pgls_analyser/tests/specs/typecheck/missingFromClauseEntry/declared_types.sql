-- PL/pgSQL compiles a variable of a type that is no row as a scalar, also outside
-- `pg_catalog`: a domain over a scalar, an enum or a range. It skips such a variable when more
-- names follow, so `d.x` needs a FROM item named `d`. A domain over a composite type is a
-- record, and a type the catalog doesn't know may be one.
create table items (id int8, label text);
create domain pos as int check (value > 0);
create type mood as enum ('sad', 'ok');
create type span as range (subtype = int4);
create type pair as (a int, b text);
create domain pair_d as pair;
create function declared_types() returns int language plpgsql as $$
declare
  d pos;
  m mood;
  s span;
  c information_schema.cardinal_number;
  pd pair_d;
  u not_a_type;
  r items;
begin
  -- expect_lint/missingFromClauseEntry
  perform d.x;
  -- expect_lint/missingFromClauseEntry
  perform m.x;
  -- expect_lint/missingFromClauseEntry
  perform s.x;
  -- expect_lint/missingFromClauseEntry
  perform c.x;
  perform pd.a, u.x;
  perform d.id from items d;
  declare r pos; begin perform r.id; end;
  return 1;
end
$$;
