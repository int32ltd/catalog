-- =============================================================================
-- 0006_serialize_membership_refresh.sql — one membership rebuild at a time.
--
-- authz.refresh_memberships() deletes and rebuilds authz.user_team,
-- authz.user_role and authz.user_kind_grant. Two transactions that both
-- change a privileged link used to collide: the second one's delete waited
-- for the first, then its insert met the rows the first had just committed
-- (unique violation on user_team_pkey), and the second write failed.
--
-- The rebuild now starts by taking a transaction-scoped advisory lock, so a
-- second rebuild waits until the first transaction commits or rolls back.
-- Under READ COMMITTED each following statement takes a fresh snapshot, so
-- the waiting rebuild then sees the first one's committed links and rows, and
-- replaces them.
--
-- Cost: transactions that change privileged links serialise at the rebuild.
-- That is the same cost the full rebuild already implied; refreshing only the
-- affected teams (data-store open question 3) would lift it.
--
-- Body otherwise unchanged from 0003_graph.sql. Owner and privileges carry
-- over with create or replace; the function has no other attributes.
-- Test: crates/catalog-store/tests/membership_concurrency.rs.
-- =============================================================================

create or replace function authz.refresh_memberships() returns void
language plpgsql as $$
begin
  -- Keyed by authz.user_team's oid: one lock for the whole projection set.
  perform pg_advisory_xact_lock('authz.user_team'::regclass::oid::bigint);

  delete from authz.user_team;
  insert into authz.user_team (user_ref, team_ref)
  with gu as materialized (select * from authz.group_user)
  select distinct gu.user_ref, t.ref
    from catalog.resource t
    join catalog.link l     on l.from_id = t.id and l.name = 'backedBy' and l.applied
    join catalog.resource g on g.id = l.to_id and g.deleted_at is null
    join gu                 on gu.group_ref = g.ref
   where t.kind = 'team' and t.deleted_at is null;

  -- platform --admins/auditors--> user | identity_group
  delete from authz.user_role;
  insert into authz.user_role (user_ref, role)
  with gu as materialized (select * from authz.group_user)
  select distinct u.user_ref, ag.relation
    from authz.access_grant ag
    cross join lateral (
      select ag.principal_ref as user_ref where ag.principal_kind = 'user'
      union
      select gu.user_ref from gu where gu.group_ref = ag.principal_ref
    ) u
   where ag.object_kind = 'platform';

  -- kind --editors--> team | identity_group
  delete from authz.user_kind_grant;
  insert into authz.user_kind_grant (user_ref, kind_id, relation)
  with gu as materialized (select * from authz.group_user)
  select distinct u.user_ref, ag.object_identifier, ag.relation
    from authz.access_grant ag
    cross join lateral (
      select ut.user_ref from authz.user_team ut where ut.team_ref = ag.principal_ref
      union
      select gu.user_ref from gu where gu.group_ref = ag.principal_ref
    ) u
   where ag.object_kind = 'kind';
end $$;
