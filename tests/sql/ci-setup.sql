-- ci-setup.sql — what the local environment creates for an app with
-- `database: true` and `databaseRoles: [api, ingest, consumer, auditor]`:
-- an owner role that is not a superuser and cannot create roles, its database,
-- and NOLOGIN roles named <owner>_<role> that the owner may SET ROLE to
-- (without inheriting their privileges).
--
-- Run as a superuser on a throwaway server (CI). Not for real environments.

create role catalog login password 'catalog' nocreaterole nocreatedb;
create database catalog owner catalog;

create role catalog_api nologin;
create role catalog_ingest nologin;
create role catalog_consumer nologin;
create role catalog_auditor nologin;

grant catalog_api, catalog_ingest, catalog_consumer, catalog_auditor
  to catalog with inherit false, set true;
