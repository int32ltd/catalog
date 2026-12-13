//! Two writes that each change a privileged link, in overlapping transactions.
//!
//! Every such write calls `authz.refresh_memberships()`, which deletes and
//! rebuilds `authz.user_team`, `authz.user_role` and `authz.user_kind_grant`.
//! The second transaction's delete waits for the first; once the first
//! commits, both must succeed and the projections must match the final
//! graph.

mod common;

use std::time::Duration;

use sqlx::{Connection, Executor, PgConnection};

/// Removes dave from eng-search (backs team:search).
const REMOVE_DAVE: &str = r#"select catalog.ingest('entra-id', 'identity_group', 'eng-search',
    p_links => '{"members": ["user:carol"]}')"#;

/// Adds carol to eng-payments (backs team:payments).
const ADD_CAROL: &str = r#"select catalog.ingest('entra-id', 'identity_group', 'eng-payments',
    p_links => '{"members": ["user:bob", "user:carol", "identity_group:eng-payments-leads"]}')"#;

#[tokio::test]
async fn concurrent_membership_changes_both_commit() {
    let Some(db) = common::seeded().await else {
        return;
    };
    let pool = db.pool(3).await;
    let mut a = pool.acquire().await.expect("connection a");
    let mut b = pool.acquire().await.expect("connection b");
    let b_pid: i32 = sqlx::query_scalar("select pg_backend_pid()")
        .fetch_one(&mut *b)
        .await
        .expect("b pid");

    let mut tx_a = a.begin().await.expect("begin a");
    tx_a.execute(REMOVE_DAVE).await.expect("a: remove dave");

    // B runs while A holds its locks; it blocks inside refresh_memberships().
    let b_write = tokio::spawn(async move {
        let mut tx_b = b.begin().await.expect("begin b");
        let result = tx_b.execute(ADD_CAROL).await.map(|_| ());
        match result {
            Ok(()) => tx_b.commit().await.map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        }
    });
    wait_until_blocked(&pool, b_pid).await;

    tx_a.commit().await.expect("commit a");
    let b_result = b_write.await.expect("b task");
    assert!(
        b_result.is_ok(),
        "the second concurrent membership change failed: {}",
        b_result.unwrap_err()
    );

    // Both changes are in the projections, and they match a fresh rebuild.
    let mut check = PgConnection::connect_with(&db.owner).await.expect("check");
    let teams = |user: &'static str| {
        sqlx::query_scalar::<_, String>(
            "select team_ref from authz.user_team where user_ref = $1 order by 1",
        )
        .bind(user)
    };
    let dave: Vec<String> = teams("user:dave")
        .fetch_all(&mut check)
        .await
        .expect("dave");
    let carol: Vec<String> = teams("user:carol")
        .fetch_all(&mut check)
        .await
        .expect("carol");
    assert!(
        !dave.contains(&"team:search".to_owned()),
        "dave still in team:search: {dave:?}"
    );
    assert!(
        carol.contains(&"team:payments".to_owned()),
        "carol not in team:payments: {carol:?}"
    );

    let stale: i64 = sqlx::query_scalar(
        "with before as (select * from authz.user_team),
              rebuilt as (select authz.refresh_memberships()),
              after as (select * from authz.user_team, rebuilt)
         select count(*) from ((table before except select user_ref, team_ref from after)
                     union all (select user_ref, team_ref from after except table before)) d",
    )
    .fetch_one(&mut check)
    .await
    .expect("compare with rebuild");
    assert_eq!(stale, 0, "authz.user_team differs from a fresh rebuild");
}

/// Waits until the backend with `pid` is waiting on a lock.
async fn wait_until_blocked(pool: &sqlx::PgPool, pid: i32) {
    for _ in 0..200 {
        let waiting: bool = sqlx::query_scalar(
            "select coalesce(bool_or(wait_event_type = 'Lock'), false)
               from pg_stat_activity where pid = $1",
        )
        .bind(pid)
        .fetch_one(pool)
        .await
        .expect("pg_stat_activity");
        if waiting {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the second transaction never blocked on the first");
}
