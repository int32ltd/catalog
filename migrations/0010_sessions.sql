-- =============================================================================
-- 0010_sessions.sql — browser sign-in state for the catalog UI.
--
-- The server signs people in for the UI (OIDC code flow with PKCE) and keeps
-- their tokens here, so the browser only ever holds an opaque cookie. Only
-- the database owner (the server's own connection) touches this schema: no
-- API, ingest, consumer or auditor role can read it.
--
-- session.login     one row per sign-in in progress: the PKCE verifier,
--                   nonce and where to go afterwards, keyed by a hash of the
--                   `state` parameter. Single use, 10 minutes.
-- session.session   one row per signed-in browser, keyed by a hash of the
--                   cookie value, so a dump yields no usable cookies. The
--                   tokens are encrypted by the server (AES-256-GCM, key
--                   from OpenBao) before they get here.
-- =============================================================================

create schema session;
revoke all on schema session from public;

create table session.login (
  state_hash  bytea primary key,
  verifier    text not null,
  nonce       text not null,
  return_to   text not null,
  created_at  timestamptz not null default now()
);

create table session.session (
  id_hash            bytea primary key,
  subject            text not null,
  name               text not null default '',
  -- nonce || ciphertext of {"access","refresh","id"}; the row's id_hash is
  -- the associated data, so a ciphertext can't be moved to another row.
  tokens             bytea not null,
  access_expires_at  timestamptz not null,
  expires_at         timestamptz not null,
  created_at         timestamptz not null default now(),
  last_used_at       timestamptz not null default now(),
  user_agent         text not null default ''
);

create index session_expires on session.session (expires_at);
create index session_subject on session.session (subject);
