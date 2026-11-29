-- found by the fuzzer: the tag of a string with a prefix, like `U&'...'`, mustn't run into the `U&`
-- before it: Postgres reads `u & U&'...'`
SELECT U&U&'%c';
