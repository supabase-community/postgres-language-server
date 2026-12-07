-- FOREACH over arrays, with loop variables that match the SLICE, and values whose type isn't known.
-- expect_no_diagnostics
create domain typecheck_int_list as int[];

create function typecheck_foreach_valid(numbers int[], grid int[], list typecheck_int_list, v anyarray) returns int language plpgsql as $$
declare
  total int := 0;
  item int;
  part int[];
  r record;
begin
  foreach item in array numbers loop
    total := total + item;
  end loop;
  foreach part slice 1 in array grid loop
    null;
  end loop;
  foreach item in array string_to_array('1,2', ',')::int[] loop
    null;
  end loop;
  foreach item in array list loop
    null;
  end loop;
  foreach r in array array[row(1, 2)] loop
    null;
  end loop;
  foreach item in array '{1,2}' loop
    null;
  end loop;
  return total;
end
$$;
