create function f(p int, name text) returns setof int language plpgsql as $$
declare
  i int;
  r record;
  n int;
  total bigint := 0;
  arr int[] := array[1, 2, 3];
  cur refcursor;
begin
  <<outer>>
  for i in 1..10 loop
    continue when i % 2 = 0;
    exit outer when i > p;
    total := total + i;
  end loop outer;
  for i in reverse 10..1 by 2 loop null; end loop;
  for r in select id, val from t where id > p order by id loop
    return next r.id;
  end loop;
  for r in execute format('select * from %I', name) using p loop end loop;
  foreach i slice 1 in array arr loop raise notice '%', i; end loop;
  while total > 0 loop total := total - 1; end loop;
  loop exit; end loop;
  case p when 1, 2 then raise notice 'small'; when 3 then null; else raise notice 'big'; end case;
  case when p > 10 then perform pg_sleep(0); end case;
  select count(*) into strict n from t where t.id = p;
  insert into t (id, val) values (p, 'x') returning id into n;
  update t set val = 'y' where id = p;
  delete from t where id = p;
  execute 'select 1' into n using p, name;
  get diagnostics n = row_count;
  perform f2(p);
  open cur for select * from t;
  fetch cur into r;
  fetch last from cur into r;
  move backward all from cur;
  fetch relative -1 from cur into r;
  close cur;
  open cur scroll for execute 'select 1' using p;
  close cur;
  assert p > 0, 'p must be positive';
  return query select 1;
  return query execute 'select $1' using p;
  raise exception 'failed: %', p using hint = 'check p', errcode = '22012';
  raise division_by_zero;
  raise sqlstate '22012' using message = 'x';
  return;
end $$;
