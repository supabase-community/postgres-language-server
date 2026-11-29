-- found by the fuzzer: Go writes `%%%` for `%%%%%`, one operator, so the statement doesn't end at
-- the blank line, and stays as written
SELECT%%%%%

revoke k from n;
