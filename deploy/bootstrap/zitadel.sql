-- The definitions a fresh catalog needs before the ZITADEL feeder can write:
-- the built-in kinds it writes (and those they refer to) and the `zitadel`
-- source. Safe to re-run: every definition is an upsert.
--
-- Run as the database owner, after the server has applied the migrations:
-- see deploy/README.md, "Local environment".

set role catalog;

-- A kind is itself a resource written by `manual`, so that source comes
-- first.
insert into catalog.source (id, connector, writes_kinds)
values ('manual', 'manual', array['kind', 'source'])
on conflict (id) do nothing;

select catalog.define_kind('{"identifier": "kind", "title": "Kind", "builtIn": true, "visibility": "org",
  "description": "A kind definition",
  "links": {"editors": {"target": ["team", "identity_group"], "many": true, "privileged": true}}}');
select catalog.define_kind('{"identifier": "source", "title": "Source", "builtIn": true,
  "description": "An ingestion source and its mapping"}');
select catalog.define_kind('{"identifier": "platform", "title": "Platform", "builtIn": true, "visibility": "org",
  "description": "The platform; its admins and auditors",
  "links": {"admins":   {"target": ["user", "identity_group"], "many": true, "privileged": true},
            "auditors": {"target": ["user", "identity_group"], "many": true, "privileged": true}}}');
select catalog.define_kind('{
  "identifier": "user", "title": "User", "builtIn": true, "visibility": "org",
  "description": "A person or service principal",
  "schema": {"properties": {"email": {"type": "string"}, "jobTitle": {"type": "string"}}},
  "identity": {"keys": ["email"]}, "staleAfter": "1 day"}');
select catalog.define_kind('{
  "identifier": "identity_group", "title": "Identity group", "builtIn": true, "visibility": "org",
  "schema": {"properties": {"provider": {"type": "string"}, "objectId": {"type": "string"}}},
  "links": {"members": {"target": ["user", "identity_group"], "many": true, "privileged": true}},
  "staleAfter": "1 day"}');
select catalog.define_kind('{
  "identifier": "team", "title": "Team", "builtIn": true, "visibility": "org",
  "description": "The organisational unit that owns things",
  "schema": {"properties": {"orgUnitId": {"type": "string"}, "costCentre": {"type": "string"},
             "manager": {"type": "string"}, "slack": {"type": "string"}, "oncallRota": {"type": "string"}}},
  "sensitive": ["costCentre"],
  "links": {"backedBy": {"target": "identity_group", "many": true, "privileged": true}},
  "identity": {"keys": ["orgUnitId"]}}');

select catalog.define_source('{"identifier": "manual", "connector": "manual",
  "writes": {"kinds": ["kind", "source", "platform", "team"]}}');

-- ZITADEL is the identity source here (CATALOG_IDENTITY_SOURCE=zitadel):
-- users' token subjects are the external ids it reports.
select catalog.define_source('{"identifier": "zitadel", "connector": "zitadel", "freshnessSlo": "5 minutes",
  "writes": {"kinds": ["user", "identity_group"],
             "ownsProperties": {"user": ["email"], "identity_group": ["provider", "objectId"]}}}');
