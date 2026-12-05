-- expect_lint/noShadowedVariables
create function f() returns text language plpgsql as 'declare x text := ''a''; begin declare x text := ''b''; begin return x; end; end';
