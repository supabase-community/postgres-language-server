-- found by the fuzzer: Go writes `select+%a0.SELECT ''::j`, a typed literal of the type `a0.select`.
-- The text with placeholders doesn't parse, and the splitter cuts it at `.SELECT`: the statements
-- stay as written
select+%%%t.SELECT $$$$::j;
select   1;
