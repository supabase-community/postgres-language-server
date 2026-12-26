with functions as (
  select
    oid,
    proname,
    prorettype,
    proretset,
    pronargdefaults,
    provariadic,
    provolatile,
    prosecdef,
    prolang,
    pronamespace,
    prokind,
    -- proargmodes is null when all arg modes are IN
    coalesce(
      p.proargmodes,
      array_fill(
        'i' :: text,
        array [cardinality(coalesce(p.proallargtypes, p.proargtypes))]
      )
    ) as arg_modes,
    -- proargnames is null when all args are unnamed
    coalesce(
      p.proargnames,
      array_fill(
        '' :: text,
        array [cardinality(coalesce(p.proallargtypes, p.proargtypes))]
      )
    ) as arg_names,
    -- proallargtypes is null when all arg modes are IN
    coalesce(p.proallargtypes, string_to_array(proargtypes::text, ' ')::int[]) as arg_types,
    array_cat(
      array_fill(false, array [pronargs - pronargdefaults]),
      array_fill(true, array [pronargdefaults])
    ) as arg_has_defaults
  from
    pg_proc as p
)
select
  f.oid :: int8 as "id!",
  f.pronargdefaults as "input_defaults!",
  f.provariadic :: int8 as "variadic_type_id!",
  n.nspname as "schema!",
  f.proname as "name!",
  l.lanname as "language!",
  f.prokind as "kind!",
  case
    when l.lanname = 'internal' then null
    else pg_get_functiondef(f.oid)
  end as definition,
  -- `unnest` and not `generate_subscripts`, for which Postgres estimates 1,000 rows per function:
  -- that put the estimated cost over `jit_above_cost`, and the JIT took longer than the query.
  coalesce(
    (
      select
        jsonb_agg(
          -- An array and not an object, whose keys would repeat for every argument.
          -- `FunctionArgs` in `functions.rs` reads the values by position: keep the order in sync.
          jsonb_build_array(
            case arg.mode
              when 'i' then 'in'
              when 'o' then 'out'
              when 'b' then 'inout'
              when 'v' then 'variadic'
              else 'table'
            end,
            arg.name,
            arg.type_id :: int8,
            arg.has_default
          )
          order by
            arg.position
        )
      from
        rows from (
          unnest(f.arg_modes),
          unnest(f.arg_names),
          unnest(f.arg_types),
          unnest(f.arg_has_defaults)
        ) with ordinality as arg (mode, name, type_id, has_default, position)
    ),
    '[]'
  ) as args,
  nullif(pg_get_function_arguments(f.oid), '') as argument_types,
  nullif(pg_get_function_identity_arguments(f.oid), '') as identity_argument_types,
  f.prorettype :: int8 as return_type_id,
  pg_get_function_result(f.oid) as return_type,
  nullif(rt.typrelid :: int8, 0) as return_type_relation_id,
  f.proretset as "is_set_returning_function!",
  case
    when f.provolatile = 'i' then 'IMMUTABLE'
    when f.provolatile = 's' then 'STABLE'
    when f.provolatile = 'v' then 'VOLATILE'
  end as behavior,
  f.prosecdef as "security_definer!"
from
  functions f
  -- inner joins skip orphaned functions whose namespace or language is gone
  join pg_namespace n on f.pronamespace = n.oid
  join pg_language l on f.prolang = l.oid
  left join pg_type rt on rt.oid = f.prorettype
-- keep the order stable across query plans, consumers list overloads in this order
order by
  f.oid;