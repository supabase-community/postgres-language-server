-- COPY from or to the client run by EXECUTE.
-- expect_lint/noCopyClientInFunction
create procedure p() language plpgsql as $$
begin
  execute 'copy t from stdin';
end
$$;
