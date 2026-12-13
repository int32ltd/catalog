-- =============================================================================
-- 0009_feeder_modes.sql — what feeders that both listen and scan need.
--
-- Feeders learn about changes from webhooks, delta queries and watches, and
-- scan in full on a schedule as the safety net (docs/service-catalog,
-- "Feeder modes", in int32ltd/platform). This migration adds:
--
-- Ordering       catalog.ingest and catalog.retract take p_observed_at: when
--                the source's state was read. Per resource and source, the
--                latest observedAt applied is kept (resource_source.observed_at,
--                or source_retraction after a retraction), and anything older
--                is ignored. A late webhook can't overwrite newer state, and a
--                scan can't undo a webhook it raced with. Without
--                p_observed_at, the transaction's start time is used.
-- Cursors        catalog.source_cursor: delta tokens and stream positions,
--                stored by the catalog so feeders keep no state. Written in
--                the same transaction as the batch they cover.
-- One full run   at most one running full run per source (a partial unique
--                index), so feeder replicas need no leader election.
--                catalog.start_run raises 55006 (object_in_use) otherwise.
-- Idle runs      a run with no batch for the source's run_idle_timeout is
--                failed (catalog.fail_idle_runs, called by start_run and sweep).
-- Changes        ingestion_run.resources_changed: observations that changed
--                something. Near zero on a full scan means the events
--                delivered everything.
--
-- catalog.ingest and catalog.retract are replaced (new trailing parameter, so
-- existing calls work unchanged); their grants are re-applied below.
-- =============================================================================

-- -----------------------------------------------------------------------------
-- Ordering
-- -----------------------------------------------------------------------------
alter table catalog.resource_source add column observed_at timestamptz;
update catalog.resource_source set observed_at = last_seen_at;
alter table catalog.resource_source
  alter column observed_at set not null,
  alter column observed_at set default now();

-- A source's retraction of a resource, kept so an older observation from the
-- same source can't resurrect it. Removed when the source observes it again.
create table catalog.source_retraction (
  resource_id bigint not null references catalog.resource on delete cascade,
  source_id   text   not null references catalog.source on delete cascade,
  observed_at timestamptz not null,
  primary key (resource_id, source_id)
);

drop function catalog.ingest(text, text, text, text, jsonb, jsonb, text, bigint, catalog.actor_type, text, text);
drop function catalog.retract(text, text, catalog.actor_type, text, text);

create function catalog.ingest(
  p_source      text,
  p_kind        text,
  p_identifier  text,
  p_title       text    default null,
  p_properties  jsonb   default '{}',
  p_links       jsonb   default '{}',
  p_external_id text    default null,
  p_run_id      bigint  default null,
  p_actor_type  catalog.actor_type default 'source',
  p_actor       text    default null,
  p_reason      text    default null,
  p_observed_at timestamptz default null)
returns bigint
language plpgsql security definer set search_path = pg_catalog as $$
declare
  v_src        catalog.source;
  v_kind       catalog.kind;
  v_res        catalog.resource;
  v_lt         catalog.link_type;
  v_actor      text := coalesce(p_actor, p_source);
  v_op         text;
  v_key        text;
  v_name       text;
  v_val        jsonb;
  v_targets    text[];
  v_old        text[];
  v_prev_run   bigint;
  v_merged     jsonb;
  v_prov       jsonb;
  v_diff       jsonb := '{}';
  v_links_diff jsonb := '{}';
  v_owners_dirty     boolean := false;
  v_membership_dirty boolean := false;
  v_ph         record;
  v_ph_id      bigint;
  v_observed   timestamptz := coalesce(p_observed_at, now());
  v_newer      timestamptz;
begin
  select * into v_src from catalog.source where id = p_source;
  if not found then
    raise exception 'unknown source %', p_source;
  end if;
  if not (p_kind = any (v_src.writes_kinds) or '*' = any (v_src.writes_kinds)) then
    raise exception 'source % may not write kind %', p_source, p_kind using errcode = '42501';
  end if;
  select * into v_kind from catalog.kind where id = p_kind;
  if not found then
    raise exception 'unknown kind %', p_kind;
  end if;

  -- Identity resolution: 1. exact identifier, 2. the kind's identity keys,
  -- 3. a new resource.
  select * into v_res from catalog.resource
   where kind = p_kind and identifier = p_identifier for update;
  if v_res.id is null then
    foreach v_key in array v_kind.identity_keys loop
      continue when p_properties -> v_key is null;
      select * into v_res from catalog.resource
       where kind = p_kind and deleted_at is null
         and properties @> jsonb_build_object(v_key, p_properties -> v_key)
       limit 1 for update;
      exit when v_res.id is not null;
    end loop;
  end if;

  -- Ordering: ignore an observation older than what this source last said
  -- about the resource (an observation or a retraction). It still counts as
  -- seen by its run, so mark-and-sweep is unaffected.
  if v_res.id is not null then
    select greatest(
             (select observed_at from catalog.resource_source
               where resource_id = v_res.id and source_id = p_source),
             (select observed_at from catalog.source_retraction
               where resource_id = v_res.id and source_id = p_source))
      into v_newer;
    if v_newer > v_observed then
      if p_run_id is not null then
        update catalog.resource_source set last_run_id = p_run_id, stale_since = null
         where resource_id = v_res.id and source_id = p_source
           and last_run_id is distinct from p_run_id;
        if found then
          update catalog.ingestion_run set resources_seen = resources_seen + 1
           where id = p_run_id and status = 'running';
        end if;
      end if;
      return v_res.id;
    end if;
  end if;

  if v_res.id is null then
    insert into catalog.resource (kind, identifier, title)
    values (p_kind, p_identifier, coalesce(p_title, p_identifier))
    returning * into v_res;
    v_op := 'create';
  elsif v_res.deleted_at is not null then
    update catalog.resource set deleted_at = null where id = v_res.id returning * into v_res;
    v_op := 'restore';
  else
    v_op := 'update';
  end if;

  -- Provenance: this source has seen the resource now.
  select last_run_id into v_prev_run
    from catalog.resource_source where resource_id = v_res.id and source_id = p_source;
  insert into catalog.resource_source as rs (resource_id, source_id, external_id, observed, last_run_id, observed_at)
  values (v_res.id, p_source, p_external_id, jsonb_strip_nulls(coalesce(p_properties, '{}')), p_run_id, v_observed)
  on conflict (resource_id, source_id) do update
     set observed     = jsonb_strip_nulls(rs.observed || coalesce(p_properties, '{}')),
         external_id  = coalesce(excluded.external_id, rs.external_id),
         last_seen_at = now(),
         last_run_id  = coalesce(excluded.last_run_id, rs.last_run_id),
         stale_since  = null,
         observed_at  = excluded.observed_at;
  delete from catalog.source_retraction where resource_id = v_res.id and source_id = p_source;
  if p_run_id is not null and v_prev_run is distinct from p_run_id then
    update catalog.ingestion_run set resources_seen = resources_seen + 1
     where id = p_run_id and status = 'running';
  end if;

  -- Merge properties across sources.
  select m.properties, m.provenance into v_merged, v_prov from catalog.merge_properties(v_res.id) m;
  if v_merged is distinct from v_res.properties then
    v_diff := v_diff || jsonb_build_object('properties', catalog.jsonb_diff(v_res.properties, v_merged));
  end if;
  if p_title is not null and p_title <> v_res.title then
    v_diff := v_diff || jsonb_build_object('title', jsonb_build_object('from', v_res.title, 'to', p_title));
  end if;
  if v_res.unmatched then
    v_diff := v_diff || jsonb_build_object('unmatched', jsonb_build_object('from', true, 'to', false));
  end if;

  -- Links: replace this source's assertions for each link name given.
  for v_name, v_val in select key, value from jsonb_each(coalesce(p_links, '{}')) loop
    select * into v_lt from catalog.link_type where kind_id = p_kind and name = v_name;
    if not found then
      raise exception 'kind % declares no link %', p_kind, v_name using errcode = '23514';
    end if;
    v_targets := case jsonb_typeof(v_val)
                   when 'array'  then array(select distinct jsonb_array_elements_text(v_val))
                   when 'string' then array[v_val #>> '{}']
                   else '{}' end;
    if not v_lt.many and cardinality(v_targets) > 1 then
      raise exception 'link %.% is single-valued, got %', p_kind, v_name, v_targets using errcode = '23514';
    end if;

    select coalesce(array_agg(to_ref order by to_ref), '{}') into v_old
      from catalog.link where from_id = v_res.id and name = v_name and source_id = p_source;
    delete from catalog.link
     where from_id = v_res.id and name = v_name and source_id = p_source
       and not to_ref = any (v_targets);
    insert into catalog.link (from_id, name, to_ref, source_id)
    select v_res.id, v_name, t, p_source from unnest(v_targets) t
    on conflict (from_id, name, to_ref, source_id) do update set last_seen_at = now();
    if not v_lt.many then
      perform catalog.apply_single_link(v_res.id, v_name);
    end if;

    if not (v_old @> v_targets and v_targets @> v_old) then
      v_links_diff := v_links_diff || jsonb_build_object(v_name, jsonb_build_object(
        'added',   to_jsonb(array(select unnest(v_targets) except select unnest(v_old))),
        'removed', to_jsonb(array(select unnest(v_old) except select unnest(v_targets)))));
      v_owners_dirty := v_owners_dirty or v_lt.ownership is not null;
      v_membership_dirty := v_membership_dirty or v_lt.privileged;   -- access-bearing link
    end if;
  end loop;
  if v_links_diff <> '{}' then
    v_diff := v_diff || jsonb_build_object('links', v_links_diff);
  end if;

  -- Placeholders: a link to a missing resource of a materialise_on_reference
  -- kind (e.g. system) creates it, flagged unmatched until a source claims it.
  for v_ph in
    select distinct l.to_ref, split_part(l.to_ref, ':', 1) as kind,
           substr(l.to_ref, strpos(l.to_ref, ':') + 1) as identifier
      from catalog.link l
      join catalog.kind k on k.id = split_part(l.to_ref, ':', 1) and k.materialise_on_reference
     where l.from_id = v_res.id and l.to_id is null
  loop
    insert into catalog.resource (kind, identifier, title, unmatched)
    values (v_ph.kind, v_ph.identifier, v_ph.identifier, true)
    returning id into v_ph_id;
    perform catalog.log_change(v_ph_id, v_ph.to_ref, 1, 'create', 'system', 'dangling-edge-resolution',
              jsonb_build_object('unmatched', jsonb_build_object('from', null, 'to', true)),
              format('first referenced by %s', v_res.ref));
  end loop;

  if v_op <> 'update' or v_diff <> '{}' then
    update catalog.resource
       set title               = coalesce(p_title, title),
           properties          = v_merged,
           property_provenance = v_prov,
           unmatched           = false,
           version             = case when v_op = 'create' then 1 else version + 1 end,
           updated_at          = now()
     where id = v_res.id
    returning * into v_res;
    perform catalog.log_change(v_res.id, v_res.ref, v_res.version, v_op,
              p_actor_type, v_actor, v_diff, p_reason);
  end if;

  if v_owners_dirty or v_op <> 'update' then
    perform catalog.recompute_owners(v_res.id, p_actor_type, v_actor, coalesce(p_reason, 'ownership path changed'));
  end if;
  if v_membership_dirty or (v_op = 'restore' and p_kind in ('user', 'identity_group', 'team', 'platform', 'kind')) then
    perform authz.refresh_memberships();
  end if;

  if p_run_id is not null and (v_op <> 'update' or v_diff <> '{}') then
    update catalog.ingestion_run set resources_changed = resources_changed + 1
     where id = p_run_id and status = 'running';
  end if;
  return v_res.id;
end $$;

create function catalog.retract(
  p_source text, p_ref text,
  p_actor_type catalog.actor_type default 'source', p_actor text default null, p_reason text default null,
  p_observed_at timestamptz default null)
returns boolean
language plpgsql security definer set search_path = pg_catalog as $$
declare
  v_res    catalog.resource;
  v_actor  text := coalesce(p_actor, p_source);
  v_merged jsonb;
  v_prov   jsonb;
  v_link   record;
  v_observed timestamptz := coalesce(p_observed_at, now());
  v_seen   timestamptz;
begin
  select * into v_res from catalog.resource where ref = p_ref for update;
  if not found then
    return false;
  end if;
  -- Ordering: a retraction older than this source's last observation is
  -- ignored. Otherwise it is remembered, so an older observation arriving
  -- later can't bring the resource back.
  select observed_at into v_seen
    from catalog.resource_source where resource_id = v_res.id and source_id = p_source;
  if v_seen > v_observed then
    return false;
  end if;
  insert into catalog.source_retraction as r (resource_id, source_id, observed_at)
  values (v_res.id, p_source, v_observed)
  on conflict (resource_id, source_id) do update set observed_at = greatest(r.observed_at, excluded.observed_at);
  if v_res.deleted_at is not null or v_seen is null then
    return false;   -- already gone, or this source never had it
  end if;

  delete from catalog.resource_source where resource_id = v_res.id and source_id = p_source;
  for v_link in
    delete from catalog.link where from_id = v_res.id and source_id = p_source returning name
  loop
    perform catalog.apply_single_link(v_res.id, v_link.name);
  end loop;

  if exists (select 1 from catalog.resource_source where resource_id = v_res.id) then
    select m.properties, m.provenance into v_merged, v_prov from catalog.merge_properties(v_res.id) m;
    update catalog.resource
       set properties = v_merged, property_provenance = v_prov, version = version + 1, updated_at = now()
     where id = v_res.id;
    perform catalog.log_change(v_res.id, v_res.ref, v_res.version + 1, 'update', p_actor_type, v_actor,
      jsonb_build_object('properties', catalog.jsonb_diff(v_res.properties, v_merged),
                         'retractedBy', p_source), p_reason);
  else
    update catalog.resource
       set deleted_at = now(), effective_owners = '{}', version = version + 1, updated_at = now()
     where id = v_res.id;
    perform catalog.log_change(v_res.id, v_res.ref, v_res.version + 1, 'delete', p_actor_type, v_actor,
      jsonb_build_object('tombstoned', true), p_reason);
  end if;

  perform catalog.recompute_owners(v_res.id, p_actor_type, v_actor, coalesce(p_reason, format('%s retracted', p_ref)));
  if v_res.kind in ('user', 'identity_group', 'team', 'platform', 'kind') then
    perform authz.refresh_memberships();
  end if;
  return true;
end $$;

-- -----------------------------------------------------------------------------
-- Cursors
-- -----------------------------------------------------------------------------
create table catalog.source_cursor (
  source_id  text not null references catalog.source on delete cascade,
  stream     text not null check (stream ~ '^[a-z0-9][a-z0-9._/-]*$'),
  value      text not null,
  updated_at timestamptz not null default now(),
  primary key (source_id, stream)
);

-- Sets a cursor, or clears it when p_value is null (the source no longer
-- accepts it; the next full scan re-establishes it).
create function catalog.set_cursor(p_source text, p_stream text, p_value text) returns void
language plpgsql security definer set search_path = pg_catalog as $$
begin
  if p_value is null then
    delete from catalog.source_cursor where source_id = p_source and stream = p_stream;
  else
    insert into catalog.source_cursor (source_id, stream, value)
    values (p_source, p_stream, p_value)
    on conflict (source_id, stream) do update set value = excluded.value, updated_at = now();
  end if;
end $$;

create function catalog.source_cursors(p_source text)
returns table (stream text, value text, updated_at timestamptz)
language sql stable security definer set search_path = pg_catalog as $$
  select c.stream, c.value, c.updated_at from catalog.source_cursor c
   where c.source_id = p_source order by c.stream;
$$;

-- -----------------------------------------------------------------------------
-- Runs
-- -----------------------------------------------------------------------------
alter table catalog.source
  add column full_scan_interval interval,                       -- null: the source can't list (events only)
  add column run_idle_timeout   interval not null default '1 hour';

alter table catalog.ingestion_run
  add column last_activity_at  timestamptz,
  add column resources_changed int not null default 0;
update catalog.ingestion_run set last_activity_at = coalesce(finished_at, started_at);
alter table catalog.ingestion_run
  alter column last_activity_at set not null,
  alter column last_activity_at set default now();

-- Before the index can exist: fail all but the newest running full run of
-- each source.
update catalog.ingestion_run r
   set status = 'failed', finished_at = now(),
       note = 'failed by migration 0009: a newer full run of the source was running'
 where r.mode = 'full' and r.status = 'running'
   and exists (select 1 from catalog.ingestion_run n
                where n.source_id = r.source_id and n.mode = 'full' and n.status = 'running' and n.id > r.id);
create unique index ingestion_run_one_full on catalog.ingestion_run (source_id)
  where mode = 'full' and status = 'running';

-- Fails runs with no batch for their source's run_idle_timeout: a feeder that
-- crashed mid-run. p_source null means every source.
create function catalog.fail_idle_runs(p_source text default null, p_as_of timestamptz default now())
returns int
language sql security definer set search_path = pg_catalog as $$
  with failed as (
    update catalog.ingestion_run r
       set status = 'failed', finished_at = p_as_of,
           note = format('no batch for over %s: failed as abandoned', s.run_idle_timeout)
      from catalog.source s
     where s.id = r.source_id
       and r.status = 'running'
       and (p_source is null or r.source_id = p_source)
       and r.last_activity_at < p_as_of - s.run_idle_timeout
    returning 1)
  select count(*)::int from failed;
$$;

create or replace function catalog.start_run(p_source text, p_mode text default 'full') returns bigint
language plpgsql security definer set search_path = pg_catalog as $$
declare
  v_id bigint;
begin
  perform catalog.fail_idle_runs(p_source);
  insert into catalog.ingestion_run (source_id, mode, baseline)
  values (p_source, p_mode,
          (select resources_seen from catalog.ingestion_run
            where source_id = p_source and mode = 'full' and status = 'completed'
            order by started_at desc, id desc limit 1))
  returning id into v_id;
  return v_id;
exception when unique_violation then
  select id into v_id from catalog.ingestion_run
   where source_id = p_source and mode = 'full' and status = 'running';
  raise exception 'a full run of source % is already running (run %)', p_source, v_id
    using errcode = '55006';                                               -- object_in_use
end $$;

-- As in 0008, but locks the run FOR NO KEY UPDATE and records the activity.
-- Batches written to one run are serialised, and two concurrent batches
-- can no longer deadlock upgrading shared locks on the run row.
create or replace function catalog.claim_run(p_run_id bigint, p_source text) returns catalog.ingestion_run
language plpgsql security definer set search_path = pg_catalog as $$
declare
  v_run catalog.ingestion_run;
begin
  select * into v_run from catalog.ingestion_run where id = p_run_id for no key update;
  if not found or v_run.source_id <> p_source then
    raise exception 'run % not found', p_run_id using errcode = 'P0002';   -- no_data_found
  end if;
  if v_run.status <> 'running' then
    raise exception 'run % is %, not running', p_run_id, v_run.status
      using errcode = '55000';                                             -- object_not_in_prerequisite_state
  end if;
  update catalog.ingestion_run set last_activity_at = now() where id = p_run_id
  returning * into v_run;
  return v_run;
end $$;

-- What the API calls to finish a run: claim it for the source, finish it,
-- and return the finished run with its counts.
create function catalog.finish_source_run(p_run_id bigint, p_source text) returns catalog.ingestion_run
language plpgsql security definer set search_path = pg_catalog as $$
declare
  v_run catalog.ingestion_run;
begin
  perform catalog.claim_run(p_run_id, p_source);
  perform catalog.finish_run(p_run_id);
  select * into v_run from catalog.ingestion_run where id = p_run_id;
  return v_run;
end $$;

create or replace function catalog.sweep(p_as_of timestamptz default now()) returns int
language plpgsql as $$
declare
  r record;
  n int := 0;
begin
  perform catalog.fail_idle_runs(null, p_as_of);
  for r in
    select res.ref, array_agg(rs.source_id) as sources
      from catalog.resource res
      join catalog.kind k on k.id = res.kind
      join catalog.resource_source rs on rs.resource_id = res.id
     where res.deleted_at is null
     group by res.ref, k.stale_after
    having bool_and(rs.stale_since is not null)
       and max(rs.stale_since) < p_as_of - k.stale_after
  loop
    perform catalog.retract(s, r.ref, 'system', 'sweep', 'not seen by any source within stale_after')
       from unnest(r.sources) s;
    n := n + 1;
  end loop;
  return n;
end $$;

create or replace function catalog.define_source(p_doc jsonb, p_actor text default 'git') returns void
language plpgsql as $$
declare
  v_id text := p_doc ->> 'identifier';
  v_kind text;
  v_prop text;
begin
  insert into catalog.source (id, connector, config, mapping, writes_kinds, full_sync_drop_threshold, freshness_slo,
                              full_scan_interval, run_idle_timeout)
  values (v_id, p_doc ->> 'connector', coalesce(p_doc -> 'config', '{}'), coalesce(p_doc -> 'mapping', '[]'),
          array(select jsonb_array_elements_text(coalesce(p_doc #> '{writes,kinds}', '[]'))),
          coalesce((p_doc ->> 'fullSyncDropThreshold')::numeric, 0.20),
          (p_doc ->> 'freshnessSlo')::interval,
          (p_doc ->> 'fullScanInterval')::interval,
          coalesce((p_doc ->> 'runIdleTimeout')::interval, '1 hour'))
  on conflict (id) do update
     set connector = excluded.connector, config = excluded.config, mapping = excluded.mapping,
         writes_kinds = excluded.writes_kinds, full_sync_drop_threshold = excluded.full_sync_drop_threshold,
         freshness_slo = excluded.freshness_slo, full_scan_interval = excluded.full_scan_interval,
         run_idle_timeout = excluded.run_idle_timeout;

  delete from catalog.property_claim where source_id = v_id;
  for v_kind in select jsonb_object_keys(coalesce(p_doc #> '{writes,ownsProperties}', '{}')) loop
    for v_prop in select jsonb_array_elements_text(p_doc #> array['writes', 'ownsProperties', v_kind]) loop
      insert into catalog.property_claim (source_id, kind_id, property, priority)
      values (v_id, v_kind, v_prop, coalesce((p_doc #>> array['writes', 'priority', v_kind])::int, 100));
    end loop;
  end loop;

  if exists (select 1 from catalog.kind where id = 'source') then
    perform catalog.ingest('manual', 'source', v_id, v_id, jsonb_build_object('definition', p_doc),
                           p_actor_type => 'system', p_actor => p_actor);
  end if;
end $$;

-- -----------------------------------------------------------------------------
-- Privileges
-- -----------------------------------------------------------------------------
revoke execute on function
  catalog.ingest(text, text, text, text, jsonb, jsonb, text, bigint, catalog.actor_type, text, text, timestamptz),
  catalog.retract(text, text, catalog.actor_type, text, text, timestamptz),
  catalog.set_cursor(text, text, text), catalog.source_cursors(text),
  catalog.fail_idle_runs(text, timestamptz), catalog.finish_source_run(bigint, text)
  from public;
do $$ begin
  execute format($g$grant execute on function
      catalog.ingest(text, text, text, text, jsonb, jsonb, text, bigint, catalog.actor_type, text, text, timestamptz),
      catalog.retract(text, text, catalog.actor_type, text, text, timestamptz),
      catalog.set_cursor(text, text, text), catalog.source_cursors(text),
      catalog.finish_source_run(bigint, text)
    to %I$g$, current_user || '_ingest');
end $$;
