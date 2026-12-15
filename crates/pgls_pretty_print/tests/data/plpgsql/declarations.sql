create function f(a int) returns int language plpgsql as $$
declare
  x   integer := a;
  y constant varchar(10) not null default 'abc';
  t text collate "C";
  n numeric(10,  2) = 1.5;
  r record;
  arr int[];
  c cursor (k int) for select k from generate_series(1, 10) k;
  s no scroll cursor for select 1;
  u t.col%type;
begin
  return x;
end
$$;
