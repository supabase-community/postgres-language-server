create table accounts (id int8, owner text, balance numeric);
create table audit (account int8, change numeric, at timestamptz);

-- Variables, records, loops and exception handlers are in scope.
create function transfer(from_id int8, to_id int8, amount numeric) returns numeric
language plpgsql as $$
declare
  total numeric := 0;
  acc record;
begin
  for acc in select id, balance from accounts where id in (from_id, to_id) loop
    total := total + acc.balance;
  end loop;
  update accounts set balance = balance - amount where id = from_id;
  if not found then
    raise exception 'no account %', from_id;
  end if;
  begin
    insert into audit (account, change, at) values (to_id, amount, now());
  exception when others then
    raise notice '%: %', sqlstate, sqlerrm;
  end;
  return total;
end $$;

-- `NEW` and `OLD` of a trigger function.
create function audit_balance() returns trigger language plpgsql as $$
begin
  insert into audit (account, change, at) values (new.id, new.balance - old.balance, now());
  return new;
end $$;

-- A table that the body creates is known to the statements after it, but not to the file.
create function scratch() returns int8 language plpgsql as $$
declare
  n int8;
begin
  create temp table scratch_rows (id int8);
  insert into scratch_rows select id from accounts;
  select count(*) into n from scratch_rows where id > 0;
  return n;
end $$;

create function report(account_id int8) returns text language plpgsql as $$
declare
  result text;
begin
  -- expect_lint/unknownColumn
  select owner_name into result from accounts where id = account_id;
  return result;
end $$;

-- A field of a parameter of a composite type, also in a nested block.
create function account_owner(acc accounts) returns text language plpgsql as $$
begin
  if acc.balance > 0 then
    begin
      -- expect_lint/unknownColumn
      return acc.owner_name;
    exception when others then
      return acc.owner;
    end;
  end if;
  return null;
end $$;
