-- =============================================================================
-- 0007_api_lookups.sql — two read functions the API server needs.
--
-- api.who_owns_paths: the same answer as api.who_owns, with each path as
--   arrays (refs, links) instead of one formatted string, so the server can
--   return typed steps. A step the viewer may not see is null.
-- api.user_for_subject: the user a verified token belongs to. The server
--   matches the token's subject to the external id the identity source
--   reported for the user. Called before a viewer is set, so it is a security
--   definer function that returns refs only.
-- =============================================================================

create function api.who_owns_paths(p_ref text)
returns table (owner text, refs text[], links text[])
language sql stable security definer set search_path = pg_catalog as $$
  select p.owner_ref,
         array(select case when exists (select 1 from api.resource v where v.ref = u.ref) then u.ref end
                 from unnest(p.refs) with ordinality as u(ref, i)
                order by u.i),
         p.links
    from catalog.resource r
    cross join lateral catalog.owner_paths(r.id) p
   where r.ref = p_ref
     and exists (select 1 from api.resource v where v.ref = p_ref)
   order by 1, 2;
$$;

-- At most two rows: one is the answer, two means the subject is ambiguous.
create function api.user_for_subject(p_source text, p_subject text)
returns setof text
language sql stable security definer set search_path = pg_catalog as $$
  select r.ref
    from catalog.resource_source rs
    join catalog.resource r on r.id = rs.resource_id
   where rs.source_id = p_source
     and rs.external_id = p_subject
     and r.kind = 'user'
     and r.deleted_at is null
   order by r.ref
   limit 2;
$$;

create index resource_source_external on catalog.resource_source (source_id, external_id)
  where external_id is not null;

revoke execute on function api.who_owns_paths(text), api.user_for_subject(text, text) from public;
do $$ begin
  execute format('grant execute on function api.who_owns_paths(text), api.user_for_subject(text, text) to %I',
                 current_user || '_api');
end $$;
