-- Calls anywhere in a statement, qualified or cast to text.
-- expect_lint/invalidFormatString
insert into log (message) values (pg_catalog.format('%d rows', 3));
-- expect_lint/invalidFormatString
-- expect_lint/invalidFormatString
update t set label = format('%s-%s'::text, id) where id in (select id from u where name = format('%I %', name));
-- expect_lint/invalidFormatString
create view v as select format('%s %s', a) as label from t;
-- With VARIADIC, only the string itself is checked.
-- expect_lint/invalidFormatString
select format('%s %d', variadic array['a', 'b']);
-- Each call is checked on its own; a call raises only its first error.
-- expect_lint/invalidFormatString
-- expect_lint/invalidFormatString
select format('%d %x'), format('%s', format('%q'));
