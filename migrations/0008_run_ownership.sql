-- =============================================================================
-- 0008_run_ownership.sql — runs belong to the source that started them.
--
-- catalog.ingest and catalog.finish_run take a run id on trust. Through the
-- API a feeder could otherwise name another source's run and inflate its
-- resources_seen, which defeats that run's mass-deletion guard. The API
-- server claims the run for the authenticated source first, in the same
-- transaction:
--
-- catalog.claim_run   the source's own running run, locked FOR SHARE so it
--                     can't finish while a batch is being written to it.
--                     Another source's run is reported as not found.
-- catalog.fail_run    a feeder gives up on its run (crash, partial read).
--                     Nothing is marked stale; the next full run counts from
--                     the last completed one.
-- =============================================================================

create function catalog.claim_run(p_run_id bigint, p_source text) returns catalog.ingestion_run
language plpgsql security definer set search_path = pg_catalog as $$
declare
  v_run catalog.ingestion_run;
begin
  select * into v_run from catalog.ingestion_run where id = p_run_id for share;
  if not found or v_run.source_id <> p_source then
    raise exception 'run % not found', p_run_id using errcode = 'P0002';   -- no_data_found
  end if;
  if v_run.status <> 'running' then
    raise exception 'run % is %, not running', p_run_id, v_run.status
      using errcode = '55000';                                             -- object_not_in_prerequisite_state
  end if;
  return v_run;
end $$;

create function catalog.fail_run(p_run_id bigint, p_source text, p_note text default null)
returns catalog.run_status
language plpgsql security definer set search_path = pg_catalog as $$
begin
  perform catalog.claim_run(p_run_id, p_source);
  update catalog.ingestion_run
     set status = 'failed', finished_at = now(), note = coalesce(p_note, 'failed by the source')
   where id = p_run_id;
  return 'failed'::catalog.run_status;
end $$;

revoke execute on function catalog.claim_run(bigint, text), catalog.fail_run(bigint, text, text) from public;
do $$ begin
  execute format('grant execute on function catalog.claim_run(bigint, text), catalog.fail_run(bigint, text, text) to %I',
                 current_user || '_ingest');
end $$;
