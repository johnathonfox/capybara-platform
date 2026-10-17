// `sqlx::migrate!` embeds the migration files at compile time, and cargo does
// not count a NEW file in that directory as a reason to recompile this crate.
// Without this line a cached build keeps shipping the old set: on 2026-10-17
// the paper host's consolidator was reused from before 0006 existed, so
// `universe_facts` was never created and universe-facts' first run failed.
// `scripts/check_migration_rebuilds.py` keeps every `migrate!` caller honest.
fn main() {
    println!("cargo:rerun-if-changed=migrations");
    // `tests/feeds_db_it.rs` embeds the consolidator's set too.
    println!("cargo:rerun-if-changed=../consolidator/migrations");
}
