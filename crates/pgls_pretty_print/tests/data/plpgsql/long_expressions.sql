create function f(a int, b int, c text) returns text language plpgsql stable as $$
declare
  result text;
begin
  if a > 0 and b > 0 and c is not null and length(c) > 10 and c not like '%forbidden%' and a + b < 1000 then
    result := concat(c, ' has ', a::text, ' and ', b::text, ' which together make ', (a + b)::text, ' units');
  elsif a < 0 then
    result := (select string_agg(name, ', ' order by name) from users where users.group_id = a and users.active);
  end if;
  return result;
end $$;
