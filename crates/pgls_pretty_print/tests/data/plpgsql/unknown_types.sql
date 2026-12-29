create function first_of(variadic v numeric[], t public.mood) returns numeric language plpgsql as $$
declare
  m auth.users;
  x numeric;
begin
  foreach x in array v loop return x; end loop;
  return null;
end $$;
