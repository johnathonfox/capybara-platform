//! bank-sync end to end against a real Postgres and a fake Plaid.
//!
//! Postgres-gated: run with PG* set (CI's trading instance) as
//!   `cargo test -p bank-sync -- --ignored --test-threads=1`.
//! Each test uses its own throwaway database, created and dropped here.

use std::str::FromStr;
use std::sync::{Arc, Mutex};

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use bank_sync::bank::{Bank, BankAccount, BankError, ItemAccounts};
use bank_sync::config::PgConfig;
use bank_sync::seal::Sealer;
use bank_sync::sync::Syncer;
use bank_sync::{db, http};
use rust_decimal::Decimal;
use secrecy::{ExposeSecret, SecretString};
use sqlx::Row;
use tower::ServiceExt;

#[derive(Default)]
struct Fake {
    accounts: Mutex<Vec<BankAccount>>,
    item_error: Mutex<Option<(String, String)>>,
    fail_accounts: Mutex<Option<BankError>>,
    fail_remove: Mutex<Option<BankError>>,
    removed: Mutex<Vec<String>>,
}

impl Bank for Fake {
    async fn link_token(&self) -> Result<String, BankError> {
        Ok("link-sandbox-123".into())
    }
    async fn exchange(&self, public_token: &str) -> Result<(String, SecretString), BankError> {
        Ok((
            format!("item-{public_token}"),
            SecretString::from(format!("access-{public_token}")),
        ))
    }
    async fn accounts(&self, access_token: &SecretString) -> Result<ItemAccounts, BankError> {
        assert!(access_token.expose_secret().starts_with("access-"));
        if let Some(e) = self.fail_accounts.lock().unwrap().clone() {
            return Err(e);
        }
        Ok(ItemAccounts {
            institution_id: Some("ins_1".into()),
            item_error: self.item_error.lock().unwrap().clone(),
            accounts: self.accounts.lock().unwrap().clone(),
        })
    }
    async fn remove(&self, access_token: &SecretString) -> Result<(), BankError> {
        if let Some(e) = self.fail_remove.lock().unwrap().clone() {
            return Err(e);
        }
        self.removed
            .lock()
            .unwrap()
            .push(access_token.expose_secret().to_string());
        Ok(())
    }
}

fn d(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn acct(id: &str, t: &str, st: &str, current: &str) -> BankAccount {
    BankAccount {
        account_id: id.into(),
        name: id.into(),
        official_name: None,
        mask: Some("0000".into()),
        plaid_type: t.into(),
        subtype: Some(st.into()),
        current: Some(d(current)),
        available: None,
        limit: None,
        currency: Some("USD".into()),
    }
}

async fn fresh(name: &str) -> (sqlx::PgPool, PgConfig) {
    let mut cfg = PgConfig::from_env();
    cfg.database = name.into();
    let admin = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(
            sqlx::postgres::PgConnectOptions::new()
                .host(&cfg.host)
                .port(cfg.port)
                .username(&cfg.user)
                .password(&cfg.password)
                .database("postgres"),
        )
        .await
        .unwrap();
    sqlx::query(&format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
    db::ensure_database(&cfg).await.unwrap();
    db::ensure_database(&cfg).await.unwrap(); // idempotent
    let pool = db::connect(&cfg).await.unwrap();
    db::migrate(&pool).await.unwrap();
    (pool, cfg)
}

fn syncer(pool: sqlx::PgPool, fake: Arc<Fake>) -> Syncer<Fake> {
    Syncer {
        pool,
        bank: fake,
        sealer: Arc::new(Sealer::new(&[9u8; 32])),
    }
}

#[tokio::test]
#[ignore = "needs Postgres (PG*)"]
async fn link_sync_snapshot_and_remove() {
    let (pool, _) = fresh("banking_it_flow").await;
    let fake = Arc::new(Fake::default());
    *fake.accounts.lock().unwrap() = vec![
        acct("chk", "depository", "checking", "1000.10"),
        acct("ira", "investment", "roth", "50000.05"),
        acct("card", "credit", "credit card", "410.50"),
    ];
    let s = syncer(pool.clone(), Arc::clone(&fake));

    let item = s
        .link("pub1", Some("ins_1"), Some("First Bank"))
        .await
        .unwrap();
    assert_eq!(item, "item-pub1");

    // The token is stored sealed, never in clear.
    let sealed: Vec<u8> = sqlx::query("SELECT token_sealed FROM items")
        .fetch_one(&pool)
        .await
        .unwrap()
        .get("token_sealed");
    assert!(!sealed.windows(6).any(|w| w == b"access"));

    let sum = s.summary().await.unwrap();
    assert_eq!(sum.accounts.len(), 3);
    assert_eq!(sum.totals.net_worth, d("50589.65"));
    assert_eq!(sum.items[0].institution_name.as_deref(), Some("First Bank"));
    let ira = sum.accounts.iter().find(|a| a.account_id == "ira").unwrap();
    assert_eq!(ira.asset_class, "retirement");
    assert_eq!(ira.current, Some(d("50000.05")));

    // An account the bank no longer reports disappears; balances update;
    // the snapshot for today is replaced, not duplicated.
    *fake.accounts.lock().unwrap() = vec![acct("chk", "depository", "checking", "1200")];
    assert_eq!(s.sync_all().await.unwrap(), (1, 0));
    let sum = s.summary().await.unwrap();
    assert_eq!(sum.accounts.len(), 1);
    assert_eq!(sum.totals.net_worth, d("1200"));
    let hist = s
        .history(chrono::NaiveDate::from_ymd_opt(2000, 1, 1).unwrap())
        .await
        .unwrap();
    assert_eq!(hist.len(), 1);
    assert_eq!(hist[0].net_worth, d("1200"));

    // Remove: called at Plaid with the opened token, then gone locally with
    // its accounts (cascade).
    s.remove(&item).await.unwrap();
    assert_eq!(fake.removed.lock().unwrap().as_slice(), ["access-pub1"]);
    let sum = s.summary().await.unwrap();
    assert!(sum.items.is_empty() && sum.accounts.is_empty());
    assert_eq!(sum.totals.net_worth, Decimal::ZERO);
}

#[tokio::test]
#[ignore = "needs Postgres (PG*)"]
async fn failures_keep_last_good_balances_and_say_why() {
    let (pool, _) = fresh("banking_it_fail").await;
    let fake = Arc::new(Fake::default());
    *fake.accounts.lock().unwrap() = vec![acct("chk", "depository", "checking", "500")];
    let s = syncer(pool.clone(), Arc::clone(&fake));
    let item = s.link("pub2", None, Some("Bank")).await.unwrap();

    // A failed sync keeps the balance and records Plaid's code.
    *fake.fail_accounts.lock().unwrap() = Some(BankError {
        code: "INSTITUTION_DOWN".into(),
        message: "down".into(),
    });
    assert_eq!(s.sync_all().await.unwrap(), (1, 1));
    let sum = s.summary().await.unwrap();
    assert_eq!(sum.totals.net_worth, d("500"));
    assert_eq!(
        sum.items[0].last_error_code.as_deref(),
        Some("INSTITUTION_DOWN")
    );

    // Plaid's item.error (login required) is stored; a clean sync clears it.
    *fake.fail_accounts.lock().unwrap() = None;
    *fake.item_error.lock().unwrap() = Some(("ITEM_LOGIN_REQUIRED".into(), "re-login".into()));
    s.sync_all().await.unwrap();
    let sum = s.summary().await.unwrap();
    assert_eq!(
        sum.items[0].last_error_code.as_deref(),
        Some("ITEM_LOGIN_REQUIRED")
    );
    *fake.item_error.lock().unwrap() = None;
    s.sync_all().await.unwrap();
    assert_eq!(s.summary().await.unwrap().items[0].last_error_code, None);

    // Remove refused by Plaid for a real reason: nothing is deleted.
    *fake.fail_remove.lock().unwrap() = Some(BankError {
        code: "INTERNAL_SERVER_ERROR".into(),
        message: "x".into(),
    });
    assert!(s.remove(&item).await.is_err());
    assert_eq!(s.summary().await.unwrap().items.len(), 1);
    // Plaid already forgot it: local removal proceeds.
    *fake.fail_remove.lock().unwrap() = Some(BankError {
        code: "ITEM_NOT_FOUND".into(),
        message: "x".into(),
    });
    s.remove(&item).await.unwrap();
    assert!(s.summary().await.unwrap().items.is_empty());

    // A token sealed under another key is reported, not used.
    let other = Syncer {
        pool: pool.clone(),
        bank: Arc::clone(&fake),
        sealer: Arc::new(Sealer::new(&[1u8; 32])),
    };
    other.link("pub3", None, None).await.unwrap();
    assert_eq!(s.sync_all().await.unwrap(), (1, 1));
    assert_eq!(
        s.summary().await.unwrap().items[0]
            .last_error_code
            .as_deref(),
        Some("TOKEN_UNREADABLE")
    );
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    auth: Option<&str>,
    body: &str,
) -> (StatusCode, serde_json::Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(t) = auth {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let resp = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

#[tokio::test]
#[ignore = "needs Postgres (PG*)"]
async fn the_api_requires_the_token_and_maps_vendor_errors_to_502() {
    let (pool, _) = fresh("banking_it_http").await;
    let fake = Arc::new(Fake::default());
    *fake.accounts.lock().unwrap() = vec![acct("chk", "depository", "checking", "42.42")];
    let app = http::router(syncer(pool, Arc::clone(&fake)), SecretString::from("tok"));

    assert_eq!(
        call(&app, "GET", "/bank/summary", None, "").await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(&app, "GET", "/bank/summary", Some("wrong"), "")
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );

    let (st, j) = call(&app, "POST", "/bank/link-token", Some("tok"), "").await;
    assert_eq!(
        (st, j["link_token"].as_str()),
        (StatusCode::OK, Some("link-sandbox-123"))
    );

    let (st, j) = call(
        &app,
        "POST",
        "/bank/items",
        Some("tok"),
        r#"{"public_token":"p9","institution_name":"Nine Bank"}"#,
    )
    .await;
    assert_eq!(
        (st, j["item_id"].as_str()),
        (StatusCode::CREATED, Some("item-p9"))
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/bank/items",
            Some("tok"),
            r#"{"public_token":""}"#
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    let (st, j) = call(&app, "GET", "/bank/summary", Some("tok"), "").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(j["totals"]["net_worth"], "42.42");
    assert_eq!(j["accounts"][0]["current"], "42.42");

    let (st, j) = call(&app, "GET", "/bank/history?days=30", Some("tok"), "").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(j["snapshots"].as_array().unwrap().len(), 1);

    *fake.fail_remove.lock().unwrap() = Some(BankError {
        code: "RATE_LIMIT_EXCEEDED".into(),
        message: "slow down".into(),
    });
    let (st, j) = call(&app, "DELETE", "/bank/items/item-p9", Some("tok"), "").await;
    assert_eq!(
        (st, j["error"].as_str()),
        (StatusCode::BAD_GATEWAY, Some("RATE_LIMIT_EXCEEDED"))
    );
    *fake.fail_remove.lock().unwrap() = None;
    assert_eq!(
        call(&app, "DELETE", "/bank/items/item-p9", Some("tok"), "")
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(&app, "DELETE", "/bank/items/item-p9", Some("tok"), "")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
}
