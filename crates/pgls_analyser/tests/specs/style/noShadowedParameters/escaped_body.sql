-- expect_lint/noShadowedParameters
create function greet(name text) returns text language plpgsql as 'declare name text := ''x''; begin return name; end';
