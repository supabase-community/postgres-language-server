create function f(in a int, out b int, out c text) language plpgsql as $$
begin
  b := a * 2;
  c := 'x';
  return;
end $$;
