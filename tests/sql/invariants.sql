-- =============================================================================
-- invariants.sql — invariant checks for the catalog data store.
--
--   psql -v api_role=<owner>_api -f tests/sql/seed.sql -f tests/sql/invariants.sql
--
-- Run as the database owner on a freshly migrated database, after seed.sql.
-- Runs in one transaction and rolls back, so it leaves the seed untouched.
-- Some checks assume the seed state. Stops at the first failure.
-- =============================================================================

\set ON_ERROR_STOP on
\set QUIET on
\o /dev/null
begin;

-- ---------------------------------------------------------------------------
\echo 'materialised ownership matches the resolver for every live resource'
do $$ begin
  assert not exists (
    select 1 from catalog.resource
     where deleted_at is null and effective_owners is distinct from catalog.resolve_owners(id)),
    'effective_owners drifted from resolve_owners';
end $$;

-- ---------------------------------------------------------------------------
\echo 'flattened membership matches a fresh rebuild'
create temporary table ut_before as select * from authz.user_team;
select authz.refresh_memberships();
do $$ begin
  assert not exists ((table ut_before except table authz.user_team)
                     union all (table authz.user_team except table ut_before)),
    'authz.user_team is stale';
end $$;

-- (The comparison with OpenFGA lives in int32ltd/platform, demos/data-store/fga/drift.py:
-- it asks a real OpenFGA, rather than re-implementing the model here.)

-- ---------------------------------------------------------------------------
\echo 'owner-only kinds are invisible to non-owners; org kinds are redacted'
set local role :"api_role";
set local catalog.viewer = 'user:carol';
do $$ begin
  assert not exists (select 1 from api.resource where ref = 'aws_rds_instance:prod-4711/checkout-db'),
    'carol can see payments infrastructure';
  assert (select redacted from api.resource where ref = 'component:checkout-service') = '{oncallRota,monthlyCost}',
    'checkout-service not redacted for carol';
  assert not exists (select 1 from api.resource r, jsonb_object_keys(r.provenance) k
                      where r.ref = 'component:checkout-service' and k in ('oncallRota', 'monthlyCost')),
    'provenance leaks redacted property names';
  assert not exists (select 1 from api.link where from_ref like 'aws_%' or to_ref like 'aws_%'),
    'links leak hidden resources';
end $$;
set local catalog.viewer = '';
do $$ begin
  assert not exists (select 1 from api.resource), 'anonymous viewer sees resources';
end $$;
set local catalog.viewer = 'user:nobody';
do $$ begin
  assert not exists (select 1 from api.resource), 'unknown viewer sees resources';
end $$;
reset role;

-- ---------------------------------------------------------------------------
\echo 'unowned resources are visible to platform admins only'
set local role :"api_role";
set local catalog.viewer = 'user:alice';
do $$ begin
  assert not exists (select 1 from api.resource where ref = 'aws_sqs_queue:prod-4711/legacy-orders-dlq'), 'alice sees unowned queue';
end $$;
set local catalog.viewer = 'user:frank';
do $$ begin
  assert exists (select 1 from api.resource where ref = 'aws_sqs_queue:prod-4711/legacy-orders-dlq'), 'admin cannot see unowned queue';
end $$;
reset role;

-- ---------------------------------------------------------------------------
\echo 'the service role has no direct table access'
set local role :"api_role";
do $$ begin
  begin
    perform 1 from catalog.resource limit 1;
    assert false, 'the API role read catalog.resource';
  exception when insufficient_privilege then null;
  end;
  begin
    perform catalog.ingest('manual', 'component', 'x');
    assert false, 'the API role called catalog.ingest';
  exception when insufficient_privilege then null;
  end;
end $$;
reset role;

-- ---------------------------------------------------------------------------
\echo 'browser sessions are out of reach of the API role'
set local role :"api_role";
do $$ begin
  perform 1 from session.session limit 1;
  assert false, 'the API role read session.session';
exception when insufficient_privilege then null;
end $$;
reset role;

-- ---------------------------------------------------------------------------
\echo 'the change log is append-only'
do $$ begin
  begin
    update catalog.change_log set reason = 'tampered' where id = 1;
    assert false, 'change_log row updated';
  exception when raise_exception then null;
  end;
end $$;

-- ---------------------------------------------------------------------------
\echo 'write-path validation: kinds, link targets, cardinality, claimed properties'
do $$ begin
  begin
    perform catalog.ingest('github', 'user', 'mallory');
    assert false, 'github wrote a user';
  exception when insufficient_privilege then null;
  end;
  begin
    perform catalog.ingest('github', 'component', 'checkout-service', null, '{}', '{"owner": "system:commerce"}');
    assert false, 'owner link accepted a system';
  exception when check_violation then null;
  end;
  begin
    perform catalog.ingest('github', 'component', 'checkout-service', null, '{}', '{"owner": ["team:payments", "team:search"]}');
    assert false, 'single-valued link accepted two targets';
  exception when check_violation then null;
  end;
  begin
    perform catalog.ingest('github', 'component', 'checkout-service', null, '{}', '{"pager": "team:payments"}');
    assert false, 'undeclared link accepted';
  exception when check_violation then null;
  end;
end $$;
set local role :"api_role";
set local catalog.viewer = 'user:alice';
do $$ begin
  begin
    perform api.update('component:checkout-service', '{"tier": "tier-3"}');
    assert false, 'manual edit overwrote a github-owned property';
  exception when insufficient_privilege then null;
  end;
  begin
    perform api.update('aws_rds_instance:prod-4711/checkout-db', p_links => '{"component": "component:search-indexer"}');
    -- alice owns it, and component is an inherits link, not grants: allowed.
  end;
end $$;
reset role;

-- ---------------------------------------------------------------------------
\echo 'a manual override wins a single-valued link; removing it restores the source value'
set local role :"api_role";
set local catalog.viewer = 'user:frank';
select 1 from api.update('component:checkout-service', p_links => '{"owner": "team:search"}');
reset role;
do $$ begin
  assert (select effective_owners from catalog.resource where ref = 'component:checkout-service') = '{team:search}',
    'manual override did not win';
  assert (select effective_owners from catalog.resource where ref = 'aws_rds_instance:prod-4711/checkout-db') = '{team:search}',
    'override did not propagate down the inheritance path';
  assert (select count(*) from catalog.link l join catalog.resource r on r.id = l.from_id
           where r.ref = 'component:checkout-service' and l.name = 'owner' and not l.applied and l.source_id = 'github') = 1,
    'github assertion not retained as overridden';
end $$;
set local role :"api_role";
set local catalog.viewer = 'user:frank';
select 1 from api.update('component:checkout-service', p_links => '{"owner": null}');
reset role;
do $$ begin
  assert (select effective_owners from catalog.resource where ref = 'component:checkout-service') = '{team:payments}',
    'removing the override did not restore github''s owner';
end $$;

-- ---------------------------------------------------------------------------
\echo 'retract tombstones, re-ingest restores and reattaches'
do $$ begin
  perform catalog.retract('github', 'component:search-indexer');
  assert (select deleted_at is null from catalog.resource where ref = 'component:search-indexer'),
    'resource still seen by manual/pagerduty/finops should not be tombstoned';
  perform catalog.retract('manual', 'component:search-indexer');
  perform catalog.retract('pagerduty', 'component:search-indexer');
  perform catalog.retract('finops', 'component:search-indexer');
  assert (select deleted_at is not null from catalog.resource where ref = 'component:search-indexer'), 'not tombstoned';
  assert (select effective_owners from catalog.resource where ref = 'k8s_workload:prod-eu/search/indexer') = '{}',
    'workload kept an owner through a tombstoned component';
  perform catalog.ingest('github', 'component', 'search-indexer', null, '{}', '{"owner": "team:search"}');
  assert (select effective_owners from catalog.resource where ref = 'k8s_workload:prod-eu/search/indexer') = '{team:search}',
    'workload did not regain its owner after restore';
end $$;

-- ---------------------------------------------------------------------------
\echo 'resolver: cycles terminate, depth limit is 6'
select catalog.define_kind('{"identifier": "test_node", "title": "Test node",
  "links": {"parent": {"target": "test_node", "ownership": "inherits"},
            "owner":  {"target": "team", "ownership": "grants"}}}');
update catalog.source set writes_kinds = writes_kinds || '{test_node}' where id = 'manual';
select catalog.ingest('manual', 'test_node', 'a', null, '{}', '{"parent": "test_node:b"}');
select catalog.ingest('manual', 'test_node', 'b', null, '{}', '{"parent": "test_node:a"}');
select catalog.ingest('manual', 'test_node', 'n' || i, null, '{}',
                      case when i = 7 then '{"owner": "team:payments"}'::jsonb
                           else jsonb_build_object('parent', 'test_node:n' || (i + 1)) end)
  from generate_series(7, 0, -1) i;
do $$ begin
  assert (select effective_owners from catalog.resource where ref = 'test_node:a') = '{}', 'cycle resolved to an owner';
  assert (select effective_owners from catalog.resource where ref = 'test_node:n1') = '{team:payments}', '6 hops should resolve';
  assert (select effective_owners from catalog.resource where ref = 'test_node:n0') = '{}', '7 hops should not resolve';
end $$;

-- ---------------------------------------------------------------------------
\echo 'access grants are links: a kind editor grant gives access, is logged, and can be revoked'
select catalog.ingest('manual', 'kind', 'aws_sqs_queue', null, '{}', '{"editors": ["team:search"]}',
                      p_actor_type => 'system', p_actor => 'git', p_reason => 'test grant');
set local role :"api_role";
set local catalog.viewer = 'user:carol';
do $$ begin
  assert exists (select 1 from api.resource where ref = 'aws_sqs_queue:prod-4711/checkout-events' and sensitive_visible),
    'kind editor grant did not give carol access';
end $$;
reset role;
do $$ begin
  assert exists (select 1 from catalog.change_log
                  where resource_ref = 'kind:aws_sqs_queue' and reason = 'test grant' and diff ? 'links'),
    'grant not in the change log';
  assert exists (select 1 from authz.fga_tuples
                  where object = 'kind:aws_sqs_queue' and relation = 'editor' and subject = 'team:search#member'),
    'grant not projected to OpenFGA';
end $$;
select catalog.ingest('manual', 'kind', 'aws_sqs_queue', null, '{}', '{"editors": null}',
                      p_actor_type => 'system', p_actor => 'git');
set local role :"api_role";
set local catalog.viewer = 'user:carol';
do $$ begin
  assert not exists (select 1 from api.resource where ref = 'aws_sqs_queue:prod-4711/checkout-events'),
    'revoked kind editor grant still gives access';
end $$;
reset role;

\echo 'platform admins come from the admins link on platform:default'
select catalog.ingest('manual', 'platform', 'default', null, '{}', '{"admins": null}');
do $$ begin
  assert not exists (select 1 from authz.user_role where user_ref = 'user:frank'), 'frank kept admin after the link was removed';
end $$;
select catalog.ingest('manual', 'platform', 'default', null, '{}', '{"admins": ["identity_group:platform-engineering"]}');
do $$ begin
  assert exists (select 1 from authz.user_role where user_ref = 'user:frank' and role = 'admin'), 'admin not restored';
end $$;

\echo 'access-granting links are privileged: team members cannot change their own team''s backing groups'
set local role :"api_role";
set local catalog.viewer = 'user:alice';
do $$ begin
  begin
    perform api.update('team:payments', p_links => '{"backedBy": ["identity_group:eng-payments", "identity_group:eng-search"]}');
    assert false, 'alice widened her own team';
  exception when insufficient_privilege then null;
  end;
end $$;
set local catalog.viewer = 'user:frank';
select 1 from api.update('team:payments', p_links => '{"backedBy": ["identity_group:eng-payments", "identity_group:eng-search"]}');
do $$ begin
  assert exists (select 1 from api.resource where ref = 'aws_rds_instance:prod-4711/checkout-db'), 'admin lost sight of resources';
end $$;
reset role;
do $$ begin
  assert exists (select 1 from authz.user_team where user_ref = 'user:carol' and team_ref = 'team:payments'),
    'admin-approved backing group did not grant membership';
end $$;

-- ---------------------------------------------------------------------------
\echo 'a full run far smaller than the baseline is held, not swept'
do $$
declare run bigint := catalog.start_run('aws-prod-4711', 'full');
begin
  perform catalog.ingest('aws-prod-4711', 'aws_sqs_queue', 'prod-4711/checkout-events', p_run_id => run);
  assert catalog.finish_run(run) = 'held', 'run not held';
  assert not exists (select 1 from catalog.resource_source where source_id = 'aws-prod-4711' and stale_since is not null),
    'held run marked resources stale';
end $$;

-- ---------------------------------------------------------------------------
\echo 'older observations and retractions are ignored (observedAt)'
do $$
declare
  t0 timestamptz := now() + interval '1 minute';   -- later than anything the seed wrote
begin
  perform catalog.ingest('github', 'component', 'cart-service', null, '{"language": "rust"}',
                         p_observed_at => t0 + interval '2 seconds');
  -- A webhook delivered late: older than what github last said.
  perform catalog.ingest('github', 'component', 'cart-service', null, '{"language": "cobol"}',
                         p_observed_at => t0 + interval '1 second');
  assert (select properties ->> 'language' from catalog.resource where ref = 'component:cart-service') = 'rust',
    'an older observation overwrote a newer one';
  assert not catalog.retract('github', 'component:cart-service', p_observed_at => t0),
    'an older retraction was applied';
  assert exists (select 1 from catalog.resource_source rs join catalog.resource r on r.id = rs.resource_id
                  where r.ref = 'component:cart-service' and rs.source_id = 'github'),
    'an older retraction removed the observation';

  -- A newer retraction applies, and then blocks older observations...
  assert catalog.retract('github', 'component:cart-service', p_observed_at => t0 + interval '3 seconds'),
    'a newer retraction was ignored';
  perform catalog.ingest('github', 'component', 'cart-service', null, '{"language": "go"}',
                         p_observed_at => t0 + interval '2.5 seconds');
  assert not exists (select 1 from catalog.resource_source rs join catalog.resource r on r.id = rs.resource_id
                      where r.ref = 'component:cart-service' and rs.source_id = 'github'),
    'an observation older than the retraction brought it back';
  -- ...until a newer observation, which also clears the retraction.
  perform catalog.ingest('github', 'component', 'cart-service', null, '{"language": "go"}',
                         p_observed_at => t0 + interval '4 seconds');
  assert (select properties ->> 'language' from catalog.resource where ref = 'component:cart-service') = 'go',
    'a newer observation after a retraction was ignored';
  assert not exists (select 1 from catalog.source_retraction sr join catalog.resource r on r.id = sr.resource_id
                      where r.ref = 'component:cart-service' and sr.source_id = 'github'),
    'the retraction outlived a newer observation';
end $$;

-- ---------------------------------------------------------------------------
\echo 'an ignored observation still counts as seen by its full run'
do $$
declare
  run bigint := catalog.start_run('github', 'full');
  t0  timestamptz := now() + interval '1 minute';
begin
  perform catalog.ingest('github', 'component', 'checkout-service', null, '{}', p_observed_at => t0);
  perform catalog.ingest('github', 'component', 'checkout-service', null, '{}', p_run_id => run,
                         p_observed_at => t0 - interval '1 second');
  perform catalog.finish_run(run);
  assert (select stale_since from catalog.resource_source rs join catalog.resource r on r.id = rs.resource_id
           where r.ref = 'component:checkout-service' and rs.source_id = 'github') is null,
    'a full run marked stale what it saw but ignored as older';
end $$;

-- ---------------------------------------------------------------------------
\echo 'one running full run per source; idle runs are failed'
do $$
declare
  first  bigint := catalog.start_run('portfolio', 'full');
  delta  bigint := catalog.start_run('portfolio', 'delta');   -- delta runs don't count
  second bigint;
begin
  begin
    perform catalog.start_run('portfolio', 'full');
    assert false, 'a second full run started';
  exception when sqlstate '55006' then null;
  end;
  -- The first run goes quiet for longer than the source allows.
  update catalog.ingestion_run set last_activity_at = now() - interval '2 hours' where id = first;
  second := catalog.start_run('portfolio', 'full');
  assert (select status from catalog.ingestion_run where id = first) = 'failed', 'the idle run was not failed';
  assert (select status from catalog.ingestion_run where id = delta) = 'running', 'an active run was failed';
  assert second is not null;
end $$;

-- ---------------------------------------------------------------------------
\echo 'resources_changed counts observations that changed something'
do $$
declare
  run bigint := catalog.start_run('hris', 'delta');
  r   catalog.ingestion_run;
begin
  perform catalog.ingest('hris', 'team', 'payments', null, '{"costCentre": "CC-999"}', p_run_id => run);  -- a change
  perform catalog.ingest('hris', 'team', 'payments', null, '{"costCentre": "CC-999"}', p_run_id => run);  -- the same again
  perform catalog.ingest('hris', 'team', 'search', null, '{}', p_run_id => run);                          -- nothing new
  r := catalog.claim_run(run, 'hris');
  assert r.resources_seen = 2 and r.resources_changed = 1,
    format('seen %s, changed %s; expected 2 and 1', r.resources_seen, r.resources_changed);
end $$;

-- ---------------------------------------------------------------------------
\echo 'cursors are per source and stream, and clear on null'
do $$ begin
  perform catalog.set_cursor('entra-id', 'users', 'delta-1');
  perform catalog.set_cursor('entra-id', 'users', 'delta-2');
  perform catalog.set_cursor('entra-id', 'groups', 'g-1');
  assert (select array_agg(value order by stream) from catalog.source_cursors('entra-id')) = array['g-1', 'delta-2'],
    'cursors not kept per stream';
  perform catalog.set_cursor('entra-id', 'users', null);
  assert (select count(*) from catalog.source_cursors('entra-id')) = 1, 'a null cursor was not cleared';
  assert (select count(*) from catalog.source_cursors('github')) = 0, 'cursors leaked across sources';
end $$;

-- ---------------------------------------------------------------------------
\echo 'cursors are for the ingest role only'
set local role :"api_role";
do $$ begin
  perform catalog.source_cursors('github');
  assert false, 'the API role read cursors';
exception when insufficient_privilege then null;
end $$;
reset role;

rollback;
\echo
\echo 'all checks passed (transaction rolled back)'
