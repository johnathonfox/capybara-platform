//! Postgres-gated auth DB integration. Run with a throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test auth_db_it -- --ignored`.

use core_api::auth::db;
use sqlx::postgres::PgPoolOptions;

/// These tests share one Postgres and each TRUNCATEs `users`/`sessions`
/// (and `create_admin_if_first` requires an empty table), so they must not run
/// concurrently. Serialize them regardless of `--test-threads`. tokio's Mutex
/// does not poison, so a failing test still releases the lock cleanly.
static DB_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("TRUNCATE users, sessions")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

#[tokio::test]
#[ignore]
async fn user_lifecycle_and_mfa_activation() {
    let _serial = DB_SERIAL.lock().await;
    let pool = pool().await;
    assert_eq!(db::user_count(&pool).await.unwrap(), 0);

    db::create_user(&pool, "admin", "$argon2id$phc", "SECRETBASE32", "admin", 1)
        .await
        .unwrap();
    assert_eq!(db::user_count(&pool).await.unwrap(), 1);

    let u = db::get_user(&pool, "admin").await.unwrap().unwrap();
    assert_eq!(u.password_hash, "$argon2id$phc");
    assert!(!u.mfa_enabled);

    db::activate_mfa(&pool, "admin").await.unwrap();
    assert!(
        db::get_user(&pool, "admin")
            .await
            .unwrap()
            .unwrap()
            .mfa_enabled
    );

    assert!(db::get_user(&pool, "ghost").await.unwrap().is_none());
}

#[tokio::test]
#[ignore]
async fn session_valid_expired_and_deleted() {
    let _serial = DB_SERIAL.lock().await;
    let pool = pool().await;
    db::create_user(&pool, "admin", "$argon2id$phc", "S", "admin", 1)
        .await
        .unwrap();

    // Live session: created at 100, expires at 1000.
    db::create_session(&pool, "hash-live", "admin", "csrf-1", 100, 1000)
        .await
        .unwrap();
    let s = db::get_session(&pool, "hash-live", 500)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(s.username, "admin");
    assert_eq!(s.role, "admin");
    assert_eq!(s.csrf_token, "csrf-1");

    // Same session queried past expiry → None.
    assert!(db::get_session(&pool, "hash-live", 1000)
        .await
        .unwrap()
        .is_none());

    // Unknown hash → None.
    assert!(db::get_session(&pool, "nope", 500).await.unwrap().is_none());

    // Delete removes it.
    db::delete_session(&pool, "hash-live").await.unwrap();
    assert!(db::get_session(&pool, "hash-live", 500)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
#[ignore]
async fn create_admin_if_first_is_single_shot() {
    let _serial = DB_SERIAL.lock().await;
    let pool = pool().await;
    assert!(
        db::create_admin_if_first(&pool, "admin", "$argon2id$phc", "S", "admin", 1)
            .await
            .unwrap()
    );
    // A second bootstrap (even a different username) is refused.
    assert!(
        !db::create_admin_if_first(&pool, "intruder", "$argon2id$phc", "S", "admin", 2)
            .await
            .unwrap()
    );
    assert_eq!(db::user_count(&pool).await.unwrap(), 1);
}
