grant ")", "MixedCase" to regress_bob;

revoke admin option for "a""b" from regress_bob;

grant usage, ")" on language c to public;

alter default privileges grant "MixedCase" on schemas to regress_bob;

create operator #@%# (")" = int8, procedure = numeric_fac);

create statistics s (")", ndistinct) on a, b from t;

create event trigger e on ")" when ")" in ('create table') execute procedure f();

create function f(int) returns int language internal strict parallel ")" as 'f';

create table t (a text storage ")", b text storage default);
