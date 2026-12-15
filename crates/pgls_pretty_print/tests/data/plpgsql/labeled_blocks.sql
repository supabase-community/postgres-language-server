create procedure p() language plpgsql as $$
<<main>>
declare
  x int := 1;
begin
  <<sub>>
  declare
    x int := 2;
  begin
    raise notice '% %', main.x, sub.x;
    exit sub;
  end sub;
  commit;
  rollback and chain;
  call other_proc(x);
end main $$;
